//! Cow-v1. Each operation acts on one non-empty view of N bytes (including
//! UTF-8 for str). Read probes take a single byte of a hot view. Promotion,
//! whole-view ASCII uppercasing, and owned-payload cloning have fresh inputs;
//! no operation times fixture setup, verification or final destruction.
//! Cow has no Clone convenience here: clone-owner explicitly
//! clones the contained String or Vec, retaining the original in both arms.
//! Repository contract: `docs/spec/ownership.md#OWNER-COW`.

mod audit;

use std::{
    alloc::System,
    borrow::{BorrowMut, Cow as StdCow},
    env,
    hint::black_box,
    io::{Error, Result},
    num::NonZeroUsize,
    ptr,
    time::{Duration, Instant},
};

use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_core::{AllocError, Release, ReserveError, TryClone};
use allocx_cow::{Cow, ToOwnedIn};

use audit::{Audit, Counts};

#[global_allocator]
static SYSTEM: System = System;

pub fn require(ok: bool, message: &'static str) -> Result<()> {
    if ok {
        Ok(())
    } else {
        Err(Error::other(message))
    }
}

fn digest(bytes: impl IntoIterator<Item = u8>) -> u64 {
    bytes.into_iter().fold(0xcbf29ce484222325, |h, byte| {
        (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
    })
}

trait Payload: ToOwned {
    fn raw(&self) -> &[u8];

    fn uppercase(&mut self);
}

impl Payload for str {
    fn raw(&self) -> &[u8] {
        self.as_bytes()
    }

    fn uppercase(&mut self) {
        self.make_ascii_uppercase();
    }
}

impl Payload for [u8] {
    fn raw(&self) -> &[u8] {
        self
    }

    fn uppercase(&mut self) {
        self.make_ascii_uppercase();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Op {
    BorrowedRead,
    OwnedRead,
    Promote,
    FirstWrite,
    OwnedWrite,
    CloneOwner,
}

impl Op {
    fn starts_owned(self) -> bool {
        matches!(self, Self::OwnedRead | Self::OwnedWrite | Self::CloneOwner)
    }

    fn reads(self) -> bool {
        matches!(self, Self::BorrowedRead | Self::OwnedRead)
    }

    fn writes(self) -> bool {
        matches!(self, Self::FirstWrite | Self::OwnedWrite)
    }

    fn setup(self) -> &'static str {
        match self {
            Self::BorrowedRead => "hot borrowed view: read byte 0",
            Self::OwnedRead => "hot owned view: read byte 0",
            Self::Promote => "fresh borrowed view: acquire mutable owner without editing",
            Self::FirstWrite => "fresh borrowed view: acquire mutable owner and uppercase ASCII",
            Self::OwnedWrite => "fresh owned view: acquire mutable owner and uppercase ASCII",
            Self::CloneOwner => "fresh owned view: clone payload into second Cow, keep both",
        }
    }
}

trait View: Sized {
    fn raw(&self) -> &[u8];

    fn owned(&self) -> bool;

    fn acquire(&mut self, edit: bool) -> Result<()>;

    fn clone_owner(&self) -> Result<Self>;
}

impl<'a, A: Release, B: ?Sized> View for Cow<'a, B, A>
where
    B: Payload + ToOwnedIn<&'a A>,
    <B as ToOwnedIn<&'a A>>::Owned: TryClone<Error = ReserveError>,
{
    fn raw(&self) -> &[u8] {
        self.as_ref().raw()
    }

    fn owned(&self) -> bool {
        self.is_owned()
    }

    fn acquire(&mut self, edit: bool) -> Result<()> {
        let owner = self.try_to_mut().map_err(|e| Error::other(e.error()))?;
        if edit {
            B::uppercase(owner.borrow_mut());
        }
        Ok(())
    }

    fn clone_owner(&self) -> Result<Self> {
        let Self::Owned(value) = self else {
            return Err(Error::other("clone requires an owned payload"));
        };
        Ok(Self::owned(value.try_clone().map_err(Error::other)?))
    }
}

impl<B: Payload + ?Sized> View for StdCow<'_, B>
where
    B::Owned: Clone + BorrowMut<B>,
{
    fn raw(&self) -> &[u8] {
        self.as_ref().raw()
    }

    fn owned(&self) -> bool {
        matches!(self, Self::Owned(_))
    }

    fn acquire(&mut self, edit: bool) -> Result<()> {
        let owner = self.to_mut();
        if edit {
            B::uppercase(owner.borrow_mut());
        }
        Ok(())
    }

    fn clone_owner(&self) -> Result<Self> {
        let Self::Owned(value) = self else {
            return Err(Error::other("clone requires an owned payload"));
        };
        Ok(Self::Owned(value.clone()))
    }
}

struct Fixture<V> {
    value: V,
    copy: Option<V>,
    read: Option<u8>,
}

impl<V: View> Fixture<V> {
    fn new(value: V) -> Self {
        Self {
            value,
            copy: None,
            read: None,
        }
    }

    fn apply(&mut self, op: Op) -> Result<()> {
        match op {
            Op::BorrowedRead | Op::OwnedRead => self.read = Some(black_box(self.value.raw()[0])),
            Op::Promote | Op::FirstWrite | Op::OwnedWrite => self.value.acquire(op.writes())?,
            Op::CloneOwner => self.copy = Some(self.value.clone_owner()?),
        }
        Ok(())
    }

    fn validate(&self, op: Op, original: &[u8], expected: &[u8]) -> Result<Datum> {
        let raw = self.value.raw();
        let borrowed = op == Op::BorrowedRead;
        require(
            self.value.owned() != borrowed
                && (raw.as_ptr() == original.as_ptr()) == borrowed
                && raw == expected
                && self.read == op.reads().then_some(original[0]),
            "unexpected Cow content, ownership, aliasing or probe",
        )?;
        require(
            self.copy.is_some() == (op == Op::CloneOwner),
            "missing or unexpected copy",
        )?;
        if let Some(copy) = &self.copy {
            require(
                copy.owned()
                    && copy.raw() == raw
                    && copy.raw().as_ptr() != raw.as_ptr()
                    && copy.raw().as_ptr() != original.as_ptr(),
                "cloned payload not independent",
            )?;
        }
        Ok(Datum {
            units_per_iter: 1,
            digest: digest(raw.iter().copied()),
        })
    }
}

struct Case<'a, B: ?Sized> {
    source: &'a B,
    expected: &'a [u8],
    op: Op,
}

impl<'a, B: Payload + ?Sized> Case<'a, B> {
    fn candidate<'s, A: Release>(&'s self, allocator: &'s A) -> Result<Fixture<Cow<'s, B, A>>>
    where
        B: ToOwnedIn<&'s A>,
        <B as ToOwnedIn<&'s A>>::Owned: TryClone<Error = ReserveError>,
    {
        Ok(Fixture::new(if self.op.starts_owned() {
            Cow::owned(
                self.source
                    .try_to_owned_in(allocator)
                    .map_err(|e| Error::other(e.error()))?,
            )
        } else {
            Cow::borrowed(self.source, allocator)
        }))
    }

    fn reference(&self) -> Result<Fixture<StdCow<'a, B>>>
    where
        B::Owned: Clone + BorrowMut<B>,
    {
        Ok(Fixture::new(if self.op.starts_owned() {
            StdCow::Owned(self.source.to_owned())
        } else {
            StdCow::Borrowed(self.source)
        }))
    }

    fn measure<V: View>(
        &self,
        iterations: usize,
        prepare: impl Fn() -> Result<Fixture<V>>,
    ) -> Result<(Datum, Duration)> {
        let raw = self.source.raw();
        if self.op.reads() {
            let mut hot = prepare()?;
            let start = Instant::now();
            for _ in 0..iterations {
                black_box(&mut hot).apply(self.op)?;
            }
            let elapsed = start.elapsed();
            return Ok((hot.validate(self.op, raw, self.expected)?, elapsed));
        }
        let width = (262144 / raw.len()).clamp(1, 256);
        let mut left = iterations;
        let mut elapsed = Duration::ZERO;
        let mut datum = None;
        while left > 0 {
            let count = left.min(width);
            let mut batch = (0..count).map(|_| prepare()).collect::<Result<Vec<_>>>()?;
            let start = Instant::now();
            for item in black_box(&mut batch) {
                black_box(item).apply(self.op)?;
            }
            black_box(&batch);
            elapsed += start.elapsed();
            left -= count;
            if left == 0 {
                datum = Some(batch[count - 1].validate(self.op, raw, self.expected)?);
            }
        }
        Ok((datum.ok_or_else(|| Error::other("empty batch"))?, elapsed))
    }
}

impl<B> Case<'_, B>
where
    B: Payload + ?Sized + for<'a> ToOwnedIn<&'a Audit>,
    for<'a> <B as ToOwnedIn<&'a Audit>>::Owned: TryClone<Error = ReserveError>,
{
    fn space(&self, out: &mut Output, work: &Workload<'_>, stage: Stage) -> Result<()> {
        let trace = Counts::trace(None)?;
        let raw = self.source.raw();
        let mut item = self.candidate(&trace)?;
        let before = Counts::read(&trace, raw.len())?;
        before.check(u64::from(self.op.starts_owned()), 0, 0)?;
        let address = item.value.raw().as_ptr();
        item.apply(self.op)?;
        let result = item.validate(self.op, raw, self.expected)?;
        require(
            result.digest == work.expected.digest,
            "space replay diverged",
        )?;
        if self.op.starts_owned() {
            require(item.value.raw().as_ptr() == address, "owned storage moved")?;
        }
        let after = Counts::read(&trace, raw.len())?;
        let blocks = match self.op {
            Op::BorrowedRead => 0,
            Op::CloneOwner => 2,
            _ => 1,
        };
        after.check(blocks, 0, 0)?;
        drop(item);
        let dropped = Counts::read(&trace, raw.len())?;
        dropped.check(blocks, 0, blocks)?;
        require(dropped.live() == 0, "leaked Cow owner")?;
        if stage == Stage::Verify {
            out.check(work, result)
        } else {
            before.emit(out, work, "prepare")?;
            after.emit(out, work, "operation")?;
            dropped.emit(out, work, "drop")
        }
    }

    fn reject(&self) -> Result<Failure<'static>> {
        let owned = self.op.starts_owned();
        let trace = Counts::trace(NonZeroUsize::new(1 + usize::from(owned)))?;
        let raw = self.source.raw();
        let mut item = self.candidate(&trace)?;
        let address = item.value.raw().as_ptr();
        let before = Counts::read(&trace, raw.len())?;
        before.check(u64::from(owned), 0, 0)?;
        let refusal = ReserveError::Alloc(AllocError::exhausted());
        let (cause, returned) = if let Cow::Owned(value) = &item.value {
            require(
                value.try_clone().err() == Some(refusal),
                "owned clone must fail",
            )?;
            ("clone-allocation-refused", 0)
        } else {
            let error = item
                .value
                .try_to_mut()
                .err()
                .ok_or_else(|| Error::other("first promotion must fail"))?;
            let (error, handle) = error.into_parts();
            require(
                error == refusal
                    && ptr::eq(handle, &trace)
                    && matches!(&item.value, Cow::Borrowed { allocator, .. } if ptr::eq(*allocator, handle)),
                "promotion failed to return and preserve original allocator",
            )?;
            ("promotion-allocation-refused", 1)
        };
        let after = Counts::read(&trace, raw.len())?;
        after.check(u64::from(owned), 1, 0)?;
        require(
            before.live() == after.live()
                && item.value.is_owned() == owned
                && item.value.raw().as_ptr() == address
                && item.value.raw() == raw,
            "refusal changed original Cow",
        )?;
        let digest = digest(item.value.raw().iter().copied());
        item.apply(self.op)?;
        item.validate(self.op, raw, self.expected)?;
        drop(item);
        let dropped = Counts::read(&trace, raw.len())?;
        let blocks = 1 + u64::from(owned);
        dropped.check(blocks, 1, blocks)?;
        require(dropped.live() == 0, "retry leaked Cow storage")?;
        Ok(Failure {
            step: 0,
            cause,
            expected: true,
            completed: 0,
            returned,
            live_before: before.live(),
            live_after: after.live(),
            digest,
        })
    }
}

enum Flow {
    Compare(Op),
    Reject(Op),
}

fn run<B>(config: &BenchConfig, out: &mut Output, seed: u64, family: &str, source: &B) -> Result<()>
where
    <B as ToOwned>::Owned: Clone + BorrowMut<B>,
    B: Payload + ?Sized + for<'a> ToOwnedIn<&'a HostSystem> + for<'a> ToOwnedIn<&'a Audit>,
    for<'a> <B as ToOwnedIn<&'a HostSystem>>::Owned: TryClone<Error = ReserveError>,
    for<'a> <B as ToOwnedIn<&'a Audit>>::Owned: TryClone<Error = ReserveError>,
{
    let bytes = source.raw();
    let upper: Vec<_> = bytes.iter().map(u8::to_ascii_uppercase).collect();
    require(upper != bytes, "fixture must contain lowercase ASCII")?;
    let stage = config.inputs().stage;
    for (suffix, flow) in [
        ("read-borrowed", Flow::Compare(Op::BorrowedRead)),
        ("read-owned", Flow::Compare(Op::OwnedRead)),
        ("promote", Flow::Compare(Op::Promote)),
        ("write-first", Flow::Compare(Op::FirstWrite)),
        ("write-owned", Flow::Compare(Op::OwnedWrite)),
        ("clone-owner", Flow::Compare(Op::CloneOwner)),
        ("reject-promote", Flow::Reject(Op::Promote)),
        ("reject-clone", Flow::Reject(Op::CloneOwner)),
    ] {
        let (op, refusal) = match flow {
            Flow::Compare(op) => (op, false),
            Flow::Reject(op) => (op, true),
        };
        let id = format!("cow.{family}.{suffix}");
        let case = Case {
            source,
            expected: if op.writes() { &upper } else { bytes },
            op,
        };
        let work = Workload {
            id: &id,
            lane: if refusal {
                Stage::Failure
            } else {
                Stage::Timing
            },
            seed,
            items: bytes.len() as u64,
            unit: if refusal { "attempt" } else { "call" },
            setup: if refusal {
                if op == Op::Promote {
                    "reject first promotion, return allocator and retry"
                } else {
                    "reject owned payload clone, preserve original and retry"
                }
            } else {
                op.setup()
            },
            allocator: if refusal {
                "TracingAllocator over FaultInjectingAllocator over HostSystem"
            } else {
                "HostSystem vs System; preparation and final drops excluded"
            },
            trace_digest: digest(
                id.bytes()
                    .chain(seed.to_le_bytes())
                    .chain(bytes.iter().copied()),
            ),
            expected: Datum {
                units_per_iter: 1,
                digest: digest(case.expected.iter().copied()),
            },
            comparison: if refusal {
                Comparison::Absolute
            } else {
                Comparison::Paired("std::borrow::Cow")
            },
        };
        if refusal {
            match stage {
                Stage::Plan => out.plan(config, &work)?,
                Stage::Verify | Stage::Failure => {
                    let row = case.reject()?;
                    require(
                        row.digest == work.expected.digest,
                        "refusal changed payload",
                    )?;
                    if stage == Stage::Verify {
                        out.check(
                            &work,
                            Datum {
                                units_per_iter: 1,
                                digest: row.digest,
                            },
                        )?;
                    } else {
                        out.failure(&work, row)?;
                    }
                }
                _ => {}
            }
            continue;
        }
        let reference = |n| case.measure(n, || case.reference());
        let candidate = |n| case.measure(n, || case.candidate(&HostSystem));
        match stage {
            Stage::Plan => out.plan(config, &work)?,
            Stage::Verify => {
                let (std, _) = reference(1)?;
                let (ax, _) = candidate(1)?;
                require(
                    std.units_per_iter == ax.units_per_iter && std.digest == ax.digest,
                    "reference and candidate differ",
                )?;
                out.check(&work, ax)?;
            }
            Stage::Timing => out.execute_timed(config, &work, reference, candidate)?,
            _ => {}
        }
        let space = Workload {
            lane: Stage::Space,
            comparison: Comparison::Absolute,
            allocator: "TracingAllocator over inactive fault adapter over HostSystem; candidate request bytes only",
            ..work
        };
        match stage {
            Stage::Plan => out.plan(config, &space)?,
            Stage::Verify | Stage::Space => case.space(out, &space, stage)?,
            _ => {}
        }
    }
    Ok(())
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!("Run python3 scripts/bench.py run -p allocx-cow --size smoke --out <fresh-path>");
        return Ok(());
    };
    let args = config.inputs();
    if args.stage == Stage::Identity {
        println!("1,allocx-cow,cow_ops,fallible,none");
        return Ok(());
    }
    require(
        args.threads == 1 && args.cpus.len() == 1 && args.part == "all" && args.params.is_empty(),
        "expected one CPU, --part all and no extra parameters",
    )?;
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 63,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=65536)) => n,
        _ => {
            return Err(Error::other(
                "use smoke, small or --items 1..65536; no full sizing rule",
            ));
        }
    };
    require(
        args.memory_bytes.is_none_or(|limit| limit >= 4 << 20),
        "insufficient memory for fixtures",
    )?;
    pin_current_worker(args.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &args.seeds {
        let mut state = seed;
        let mut bytes: Vec<u8> = (0..n)
            .map(|_| {
                state = state
                    .wrapping_mul(6364136223846793005)
                    .wrapping_add(1442695040888963407);
                (state >> 32) as u8
            })
            .collect();
        bytes[0] = b'a' + bytes[0] % 26;
        let mut text: String = bytes.iter().map(|b| char::from(b'a' + b % 26)).collect();
        if n >= 4 {
            text.replace_range(1..4, "界");
            bytes[1..4].copy_from_slice(&[0, 0xfe, 0xff]);
        }
        run(&config, &mut out, seed, "str", text.as_str())?;
        run(&config, &mut out, seed, "bytes", bytes.as_slice())?;
    }
    out.finish()
}
