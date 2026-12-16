use std::{
    cell::Cell,
    env,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr::eq,
    result::Result as Fallible,
};

use allocx_arc::{Arc, MakeMutError};
use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_core::{AllocError, ReserveError, TryClone};
use allocx_testkit::{FaultInjectingAllocator, TraceEvent, TracingAllocator};

type Trace = TracingAllocator<FaultInjectingAllocator<HostSystem>>;

fn ensure(condition: bool, reason: &'static str) -> Result<()> {
    if condition {
        Ok(())
    } else {
        Err(Error::other(reason))
    }
}

fn digest(words: impl Iterator<Item = u64>) -> u64 {
    words.fold(0xcbf2_9ce4_8422_2325, |h, word| {
        (h ^ word).wrapping_mul(0x100_0000_01b3)
    })
}

#[derive(Default)]
struct State {
    drops: Cell<usize>,
    reject_copy: Cell<bool>,
}

struct Ticket<'a> {
    word: u64,
    state: &'a State,
}

impl TryClone for Ticket<'_> {
    type Error = ();

    fn try_clone(&self) -> Fallible<Self, Self::Error> {
        if self.state.reject_copy.get() {
            return Err(());
        }
        Ok(Self {
            word: self.word,
            state: self.state,
        })
    }
}

impl Drop for Ticket<'_> {
    fn drop(&mut self) {
        self.state.drops.set(self.state.drops.get() + 1);
    }
}

#[derive(Default)]
struct Counts {
    live: u64,
    peak: u64,
    allocations: usize,
    releases: usize,
    rejected: usize,
}

impl Counts {
    fn check(trace: &Trace, made: usize, freed: usize, refused: usize) -> Result<Self> {
        let snapshot = trace.try_snapshot().map_err(Error::other)?;
        ensure(!snapshot.overflowed, "trace overflow")?;
        let mut counts = Self::default();
        let mut layout = None;
        for event in snapshot.events {
            let request = match event {
                TraceEvent::Allocate {
                    request,
                    result: Ok(()),
                    ..
                } => {
                    counts.allocations += 1;
                    counts.live += request.layout().size() as u64;
                    counts.peak = counts.peak.max(counts.live);
                    request
                }
                TraceEvent::Allocate {
                    request,
                    result: Err(e),
                    ..
                } if e == AllocError::exhausted() => {
                    counts.rejected += 1;
                    request
                }
                TraceEvent::Release { request, .. } => {
                    counts.releases += 1;
                    counts.live = counts
                        .live
                        .checked_sub(request.layout().size() as u64)
                        .ok_or_else(|| Error::other("Arc release underflow"))?;
                    request
                }
                _ => return Err(Error::other("unexpected event")),
            };
            ensure(
                *layout.get_or_insert(request) == request,
                "mismatched control block request",
            )?;
        }
        ensure(
            counts.allocations == made && counts.releases == freed && counts.rejected == refused,
            "unexpected allocation history",
        )?;
        ensure(
            (counts.live == 0) == (made == freed),
            "live byte/count mismatch",
        )?;
        Ok(counts)
    }

    fn emit(
        &self,
        output: &mut Output,
        work: &Workload<'_>,
        stage: &str,
        drops: usize,
    ) -> Result<()> {
        let mut emit = |key, value: u64, unit| {
            output.observation(
                work,
                "candidate",
                Observation {
                    key,
                    stage,
                    index: 0,
                    value: Some(value.into()),
                    unit,
                    quality: "exact",
                    reason: "",
                },
            )
        };
        emit("live_requested", self.live, "byte")?;
        emit("peak_requested", self.peak, "byte")?;
        emit(
            "control_blocks",
            (self.allocations - self.releases) as u64,
            "block",
        )?;
        emit("release_calls", self.releases as u64, "call")?;
        emit("payload_drops", drops as u64, "drop")
    }
}

#[derive(Clone, Copy)]
enum Refusal {
    New,
    Reserve,
    Payload,
}

impl Refusal {
    fn attempt(self, words: &[u64]) -> Result<Failure<'static>> {
        let n = words.len();
        let injecting = match self {
            Self::New => NonZeroUsize::new(n),
            Self::Reserve => NonZeroUsize::new(n + 1),
            Self::Payload => None,
        };
        let trace = Trace::new(
            FaultInjectingAllocator::new(HostSystem, injecting),
            n * 2 + 4,
        )
        .map_err(Error::other)?;
        let state = State::default();
        let count = n - usize::from(matches!(self, Self::New));
        let mut prefix = Vec::with_capacity(count);
        for &word in &words[..count] {
            prefix.push(
                Arc::try_new_in(
                    Ticket {
                        word,
                        state: &state,
                    },
                    &trace,
                )
                .map_err(|e| Error::other(e.error()))?,
            );
        }
        let before = Counts::check(&trace, count, 0, 0)?;
        let error = ReserveError::Alloc(AllocError::exhausted());
        let (after, cause) = match self {
            Self::New => {
                let ticket = Ticket {
                    word: words[count],
                    state: &state,
                };
                let Err(failure) = Arc::try_new_in(ticket, &trace) else {
                    return Err(Error::other("expected new rejection"));
                };
                let parts = failure.into_parts();
                ensure(
                    parts.error == error
                        && parts.value.word == words[count]
                        && eq(parts.allocator, &trace)
                        && state.drops.get() == 0,
                    "lost inputs",
                )?;
                let after = Counts::check(&trace, count, 0, 1)?;
                let retry = Arc::try_new_in(parts.value, parts.allocator)
                    .map_err(|e| Error::other(e.error()))?;
                ensure(retry.word == words[count], "bad retry")?;
                drop(retry);
                Counts::check(&trace, n, 1, 1)?;
                (after, "exhausted-return-inputs")
            }
            Self::Reserve | Self::Payload => {
                let original = &prefix[n - 1];
                let mut peer = original
                    .try_clone()
                    .map_err(|_| Error::other("unexpected count overflow"))?;
                let copy_failure = matches!(self, Self::Payload);
                state.reject_copy.set(copy_failure);
                let expected = if copy_failure {
                    MakeMutError::Payload(())
                } else {
                    MakeMutError::Reserve(error)
                };
                ensure(
                    Arc::try_make_mut_in(&mut peer, &trace).err() == Some(expected),
                    "wrong make_mut error",
                )?;
                ensure(
                    eq(original.get(), peer.get())
                        && Arc::strong_count(original) == 2
                        && state.drops.get() == 0,
                    "owner not restored",
                )?;
                let extra = usize::from(copy_failure);
                let after = Counts::check(&trace, n + extra, extra, 1 - extra)?;
                state.reject_copy.set(false);
                Arc::try_make_mut_in(&mut peer, &trace)
                    .map_err(|_| Error::other("separation retry failed"))?
                    .word ^= 1;
                ensure(
                    peer.word == (words[n - 1] ^ 1)
                        && original.word == words[n - 1]
                        && Arc::strong_count(original) == 1,
                    "bad separation retry",
                )?;
                drop(peer);
                Counts::check(&trace, n + extra + 1, extra + 1, 1 - extra)?;
                (
                    after,
                    if copy_failure {
                        "payload-rejected"
                    } else {
                        "separation-exhausted"
                    },
                )
            }
        };
        let observed = digest(prefix.iter().map(|o| o.word));
        ensure(
            observed == digest(words[..count].iter().copied())
                && before.live == after.live
                && state.drops.get() == 1,
            "prefix or live bytes changed",
        )?;
        drop(prefix);
        let total = after.allocations + 1;
        Counts::check(&trace, total, total, after.rejected)?;
        ensure(state.drops.get() == count + 1, "lost payload")?;
        Ok(Failure {
            step: count as u64,
            cause,
            expected: true,
            completed: count as u64,
            returned: u64::from(matches!(self, Self::New)),
            live_before: before.live,
            live_after: after.live,
            digest: observed,
        })
    }
}

pub(super) struct Audit {
    words: Vec<u64>,
    seed: u64,
}

impl Audit {
    fn case(
        &self,
        id: &'static str,
        setup: &'static str,
        lane: Stage,
        count: usize,
    ) -> Workload<'static> {
        Workload {
            id,
            lane,
            seed: self.seed,
            items: self.words.len() as u64,
            unit: if lane == Stage::Space {
                "owner"
            } else {
                "attempt"
            },
            setup,
            allocator: "TracingAllocator-FaultInjectingAllocator-HostSystem",
            trace_digest: digest(id.bytes().map(u64::from).chain(self.words.iter().copied())),
            expected: Datum {
                units_per_iter: count as u64 + u64::from(lane == Stage::Failure),
                digest: digest(self.words[..count].iter().copied()),
            },
            comparison: Comparison::Absolute,
        }
    }

    fn space(&self, config: &BenchConfig, output: &mut Output) -> Result<()> {
        let n = self.words.len();
        let case = self.case("arc.lifetime", "N Ticket blocks; add peers and weak; drop strong then weak; cumulative control-block requests include allocator handle", Stage::Space,n);
        match config.inputs().stage {
            Stage::Plan => return output.plan(config, &case),
            Stage::Verify | Stage::Space => {}
            _ => return Ok(()),
        }
        let trace = Trace::new(FaultInjectingAllocator::new(HostSystem, None), 2 * n)
            .map_err(Error::other)?;
        let state = State::default();
        let mut owners = Vec::with_capacity(n);
        let mut peers = Vec::with_capacity(n);
        let mut weak = Vec::with_capacity(n);
        for &word in &self.words {
            owners.push(
                Arc::try_new_in(
                    Ticket {
                        word,
                        state: &state,
                    },
                    &trace,
                )
                .map_err(|e| Error::other(e.error()))?,
            );
        }
        let fresh = Counts::check(&trace, n, 0, 0)?;
        for owner in &owners {
            peers.push(
                owner
                    .try_clone()
                    .map_err(|_| Error::other("unexpected count overflow"))?,
            );
            weak.push(
                owner
                    .try_downgrade()
                    .map_err(|_| Error::other("unexpected count overflow"))?,
            );
        }
        drop(owners);
        let checksum = digest(peers.iter().map(|o| o.word));
        ensure(
            checksum == case.expected.digest && state.drops.get() == 0,
            "premature drop",
        )?;
        let held = Counts::check(&trace, n, 0, 0)?;
        drop(peers);
        ensure(
            state.drops.get() == n
                && weak
                    .iter()
                    .all(|w| matches!(w.try_upgrade(), Ok(None)) && w.weak_count() == 1),
            "expired observer mismatch",
        )?;
        let expired = Counts::check(&trace, n, 0, 0)?;
        drop(weak);
        let freed = Counts::check(&trace, n, n, 0)?;
        ensure(state.drops.get() == n, "double drop")?;
        if config.inputs().stage == Stage::Verify {
            return output.check(
                &case,
                Datum {
                    units_per_iter: n as u64,
                    digest: checksum,
                },
            );
        }
        fresh.emit(output, &case, "fresh", 0)?;
        held.emit(output, &case, "peer-and-weak", 0)?;
        expired.emit(output, &case, "weak-only", n)?;
        freed.emit(output, &case, "released", n)
    }

    fn failures(&self, config: &BenchConfig, output: &mut Output) -> Result<()> {
        let n = self.words.len();
        for refusal in [Refusal::New, Refusal::Reserve, Refusal::Payload] {
            let (id, setup) = match refusal {
                Refusal::New => (
                    "arc.reject-new",
                    "N-1 owners; reject final reserve; retry returned value and allocator",
                ),
                Refusal::Reserve => (
                    "arc.reject-separation",
                    "N owners; keep peer, refuse new control; retry separation",
                ),
                Refusal::Payload => (
                    "arc.reject-payload",
                    "N owners; fail copying payload, release pending block; retry",
                ),
            };
            let count = n - usize::from(matches!(refusal, Refusal::New));
            let case = self.case(id, setup, Stage::Failure, count);
            match config.inputs().stage {
                Stage::Plan => output.plan(config, &case)?,
                Stage::Verify => {
                    let row = refusal.attempt(&self.words)?;
                    output.check(
                        &case,
                        Datum {
                            units_per_iter: row.completed + 1,
                            digest: row.digest,
                        },
                    )?;
                }
                Stage::Failure => output.failure(&case, refusal.attempt(&self.words)?)?,
                _ => {}
            }
        }
        Ok(())
    }

    pub(super) fn run() -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Use scripts/bench.py run -p allocx-arc --bench arc_audit --size smoke --out <fresh-path>"
            );
            return Ok(());
        };
        let args = config.inputs();
        ensure(
            !cfg!(feature = "panic-api"),
            "Arc audits require no panic-api",
        )?;
        if args.stage == Stage::Identity {
            println!("1,allocx-arc,arc_audit,fallible,ptr-atomic");
            return Ok(());
        }
        ensure(
            args.threads == 1 && args.cpus.len() == 1 && args.part == "all",
            "expected all and one worker",
        )?;
        let n = match (args.size.as_str(), args.items) {
            ("smoke", None) => 32,
            ("small", None) => 4096,
            ("custom", Some(n @ 1..=65536)) => n,
            _ => return Err(Error::other("unsupported size or items outside 1..=65536")),
        };
        ensure(
            args.memory_bytes
                .is_none_or(|limit| limit >= (4 << 20) + n as u64 * 1024),
            "insufficient audit buffer",
        )?;
        pin_current_worker(args.cpus[0])?;
        let mut output = Output::open(&config)?;
        for &seed in &args.seeds {
            let words = (0..n)
                .map(|i| seed.wrapping_add(i as u64).rotate_left(13))
                .collect();
            let audit = Self { words, seed };
            audit.space(&config, &mut output)?;
            audit.failures(&config, &mut output)?;
        }
        output.finish()
    }
}
