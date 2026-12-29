//! A logical item is a uniquely owned request, a one-byte write and read,
//! and one release. A seed changes both the byte and the class sequence.

use std::{
    alloc::Layout,
    hint::black_box,
    io::{Error, Result},
    sync::mpsc::{Receiver, SyncSender},
};

use allocx_bench::Datum;
use allocx_cache::ContextError;
use allocx_core::{AllocRequest, BlockGuard};

use crate::fixture::{Cache, Contract, Policy};

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Case {
    Hit,
    Cold,
    Bypass,
    Late,
    Credit,
    Refill,
    Foreign,
    RegistryFull,
    Idle,
    Exit,
    Handoff,
}

impl Case {
    pub(super) const fn burst_size() -> usize {
        12
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Hit => "cache.hit",
            Self::Cold => "cache.cold",
            Self::Bypass => "cache.bypass",
            Self::Late => "cache.late",
            Self::Credit => "cache.credit",
            Self::Refill => "cache.refill",
            Self::Foreign => "cache.foreign",
            Self::RegistryFull => "cache.registry-full",
            Self::Idle => "cache.idle",
            Self::Exit => "cache.exit",
            Self::Handoff => "cache.handoff",
        }
    }

    pub(super) fn policy(self) -> Policy {
        match self {
            Self::Credit => Policy::Credits,
            Self::Refill => Policy::Refill,
            _ => Policy::Single,
        }
    }

    pub(super) fn lifecycle(self) -> bool {
        matches!(self, Self::Idle | Self::Exit | Self::Handoff)
    }

    pub(super) fn setup(self) -> &'static str {
        match self {
            Self::Hit => "registered, one prefilled block per class, hits only",
            Self::Cold => "each pair registers a fresh context, misses and retires; key primed",
            Self::Bypass => "unregistered TLS bypass, normalized upstream requests",
            Self::Late => "retire with live block, register a new generation, return, retire",
            Self::Credit => "flush before each <=12-pair burst; 8 credits vs single ticket",
            Self::Refill => "flush before each <=12-pair burst; refill7 vs no refill, both credit8",
            Self::Foreign => {
                "registered ring, includes capacity-one channel, peer directly returns upstream"
            }
            Self::RegistryFull => "one registered owner, other contexts observe Full and bypass",
            Self::Idle => "idle owners, manual epoch, poll <=2 blocks per step, retire",
            Self::Exit => {
                "normal native thread exit with a live binding, join then check TLS cleanup"
            }
            Self::Handoff => "explicit detach, reaper finishes <=2 blocks per claim",
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct Trace {
    case: Case,
    seed: u64,
    per_owner: usize,
    workers: usize,
}

impl Trace {
    pub(super) fn new(case: Case, seed: u64, items: usize, workers: usize) -> Self {
        let per_owner = if case.lifecycle() {
            items.min(Contract::slots())
        } else {
            items
        };
        Self {
            case,
            seed,
            per_owner,
            workers,
        }
    }

    pub(super) fn case(self) -> Case {
        self.case
    }

    pub(super) fn per_owner(self) -> usize {
        self.per_owner
    }

    pub(super) fn workers(self) -> usize {
        self.workers
    }

    pub(super) fn total(self) -> usize {
        self.per_owner * self.workers
    }

    pub(super) fn datum(self, sum: u64) -> Datum {
        Datum {
            digest: sum,
            units_per_iter: self.total() as u64,
        }
    }

    // No cache, channel, grouping, nor retirement logic in this oracle.
    pub(super) fn oracle(self) -> (u64, Datum) {
        let mut hash = self.seed ^ self.workers as u64;
        for byte in self.case.name().bytes() {
            hash = (hash ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
        }
        let mut sum = 0;
        for worker in 0..self.workers {
            for i in 0..self.per_owner {
                let byte = self.byte(worker, i);
                let size = if self.class(worker, i) == 0 { 48 } else { 192 };
                hash = (hash ^ (size << 8) ^ u64::from(byte)).wrapping_mul(0x100_0000_01b3);
                sum += u64::from(byte);
            }
        }
        (hash, self.datum(sum))
    }

    fn byte(self, worker: usize, i: usize) -> u8 {
        (self.seed.rotate_left((i & 63) as u32) as u8).wrapping_add((worker * 37 + i * 11) as u8)
    }

    fn class(self, worker: usize, i: usize) -> usize {
        (self.seed as usize ^ worker ^ i) & 1
    }
}

// Restrict Send to byte-only blocks from this particular Sync endpoint. No
// references survive a send. Even if the receiver disconnects, the armed guard
// owns the exact request and its original cache until the last drop.
pub(super) struct Packet<const A: bool>(BlockGuard<'static, Cache<A>>);

// SAFETY: The sole armed guard transfers ownership, not the TLS context.
unsafe impl<const A: bool> Send for Packet<A> {}

impl<const A: bool> Packet<A> {
    fn new(cache: &'static Cache<A>, req: AllocRequest, byte: u8) -> Result<Self> {
        let block = BlockGuard::try_new(cache, black_box(req)).map_err(Error::other)?;
        // SAFETY: Fresh exclusive, nonzero payload; only its first byte is touched.
        unsafe { black_box(block.pointer()).as_ptr().write(byte) };
        Ok(Self(block))
    }

    fn consume(self) -> u64 {
        // SAFETY: new initialized this byte. Transfer (when used) synchronizes
        // producer and consumer; the guard remains armed through this read.
        u64::from(unsafe { black_box(self.0.pointer()).as_ptr().read() })
    }
}

pub(super) struct Worker<const A: bool> {
    trace: Trace,
    index: usize,
    cache: &'static Cache<A>,
    requests: [AllocRequest; 2],
    next: SyncSender<Packet<A>>,
    inbox: Receiver<Packet<A>>,
}

impl<const A: bool> Worker<A> {
    pub(super) fn new(
        trace: Trace,
        index: usize,
        cache: &'static Cache<A>,
        next: SyncSender<Packet<A>>,
        inbox: Receiver<Packet<A>>,
    ) -> Self {
        let requests = [48, 192].map(|bytes| {
            AllocRequest::try_new(Layout::from_size_align(bytes, 16).expect("request layout"))
                .expect("nonempty request")
        });
        Self {
            trace,
            index,
            cache,
            requests,
            next,
            inbox,
        }
    }

    fn register(&self) -> Result<usize> {
        let reg = self
            .cache
            .try_register_current_thread()
            .map_err(Error::other)?;
        Contract::require(reg.created && reg.tag != 0, "registration was not fresh")?;
        Ok(reg.tag)
    }

    pub(super) fn retire(&self) -> Result<()> {
        if self.trace.case == Case::RegistryFull && self.index != 0 {
            return Contract::require(
                self.cache.retire_current_thread() == Err(ContextError::AlreadyDetached),
                "failed registration left a binding",
            );
        }
        let report = self.cache.retire_current_thread().map_err(Error::other)?;
        Contract::require(report.complete, "incomplete retirement")
    }

    pub(super) fn prepare(&self) -> Result<()> {
        if self.trace.case == Case::RegistryFull && self.index != 0 {
            return Contract::require(
                self.cache.try_register_current_thread() == Err(ContextError::Full),
                "single-owner registry did not reject another registration",
            );
        }
        if !matches!(self.trace.case, Case::Cold | Case::Bypass | Case::Late) {
            self.register()?;
            if self.trace.case == Case::Hit {
                for i in 0..2 {
                    let n = self
                        .cache
                        .prefill_current_thread(i, 1)
                        .map_err(Error::other)?;
                    Contract::require(n == 1, "hit prefill failed")?;
                }
            }
        }
        Ok(())
    }

    fn take(&self, i: usize) -> Result<Packet<A>> {
        let req = self.requests[self.trace.class(self.index, i)];
        Packet::new(self.cache, req, self.trace.byte(self.index, i))
    }

    fn burst(&self, start: usize, end: usize) -> Result<u64> {
        let mut slots = [const { None }; { Contract::slots() }];
        let blocks = &mut slots[..end - start];
        for (i, block) in blocks.iter_mut().enumerate() {
            *block = Some(self.take(start + i)?);
        }
        Ok(blocks
            .iter_mut()
            .filter_map(Option::take)
            .map(Packet::consume)
            .sum())
    }

    pub(super) fn run(&self) -> Result<u64> {
        let mut sum = 0;
        let n = self.trace.per_owner;
        match self.trace.case {
            Case::Credit | Case::Refill => {
                for i in (0..n).step_by(Case::burst_size()) {
                    self.cache
                        .try_flush_current_thread()
                        .map_err(Error::other)?;
                    sum += self.burst(i, (i + Case::burst_size()).min(n))?;
                }
            }
            Case::Idle | Case::Exit | Case::Handoff => return self.burst(0, n),
            Case::Foreign => {
                for i in 0..n {
                    self.next
                        .send(self.take(i)?)
                        .map_err(|_| Error::other("peer left"))?;
                    let packet = self.inbox.recv().map_err(Error::other)?;
                    let byte = packet.consume();
                    if A {
                        let previous = (self.index + self.trace.workers - 1) % self.trace.workers;
                        Contract::require(
                            byte == u64::from(self.trace.byte(previous, i)),
                            "wrong ring payload",
                        )?;
                    }
                    sum += byte;
                }
            }
            Case::Cold | Case::Late => {
                for i in 0..n {
                    let tag = self.register()?;
                    let block = self.take(i)?;
                    if self.trace.case == Case::Late {
                        self.retire()?;
                        Contract::require(tag != self.register()?, "registration tag reused")?;
                    }
                    sum += block.consume();
                    self.retire()?;
                }
            }
            Case::Hit | Case::Bypass | Case::RegistryFull => {
                for i in 0..n {
                    sum += self.take(i)?.consume();
                }
            }
        }
        Ok(sum)
    }
}
