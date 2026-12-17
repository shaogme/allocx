//! Differential checks against a slow address-space model. The oracle uses
//! physical lease numbers and event timestamps, not allocator slot numbers,
//! the radix, intrusive queues or a saved tail candidate.
use core::{alloc::Layout, any::type_name, cell::Cell, mem::MaybeUninit, slice::from_raw_parts};
use std::panic::{AssertUnwindSafe, catch_unwind, resume_unwind};

use allocx_arena::{
    Arena, ArenaResetError, Bump, ScopeOutcome, TailPolicy, TailReclaim, TailResize,
};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocRequest, InspectOutput, LiveBlock, Release, ResizeRange, Trim, TrimReport,
};
use allocx_source::{Extent, ExtentSource, SourceError};

const CHUNK: usize = 64;
const LEASE: usize = CHUNK * 2;
const COUNT: usize = 4;

#[repr(align(128))]
struct Memory([[MaybeUninit<u8>; LEASE]; COUNT]);

#[derive(Debug, Default, Clone, Copy, PartialEq, Eq)]
struct Log {
    active: usize,
    returns: [usize; COUNT],
}

struct Pool<'a> {
    parts: [BufferSource<'a>; COUNT],
    base: usize,
    log: &'a Cell<Log>,
}

// SAFETY: Distinct BufferSources for adjacent non-overlapping leases,
// addressed by physical order, independent of directory slot recycling.
unsafe impl ExtentSource for Pool<'_> {
    fn try_acquire(&mut self, r: AllocRequest) -> Result<Extent, SourceError> {
        for (i, part) in self.parts.iter_mut().enumerate() {
            if !part.is_leased() {
                let extent = part.try_acquire(r)?;
                let mut log = self.log.get();
                log.active |= 1 << i;
                self.log.set(log);
                return Ok(extent);
            }
        }
        Err(SourceError::Exhausted)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let i = (extent.base().addr().get() - self.base) / LEASE;
        let mut log = self.log.get();
        log.active &= !(1 << i);
        log.returns[i] += 1;
        self.log.set(log);
        // SAFETY: This exact lease came from part i.
        unsafe { self.parts[i].release_extent(extent) };
    }
}

#[derive(Clone, Copy, Default)]
struct Lane {
    cursor: usize,
    padding: usize,
    pushed: usize,
    idle: usize,
}

#[derive(Clone, Copy)]
struct Piece {
    id: usize,
    lease: usize,
    before: usize,
    start: usize,
    request: AllocRequest,
    depth: usize,
}

struct Live {
    piece: Piece,
    block: LiveBlock,
    bytes: Vec<u8>,
}

struct Model {
    base: usize,
    log: Log,
    lanes: [Lane; COUNT],
    history: Vec<Option<Piece>>,
    live: Vec<Live>,
    resize: bool,
    reclaim: bool,
    depth: usize,
    blocked: usize,
    clock: usize,
}

impl Model {
    fn at(&self, i: usize) -> bool {
        self.log.active & (1 << i) != 0
    }

    fn empty(&self, i: usize) -> bool {
        self.at(i) && self.live.iter().all(|b| b.piece.lease != i)
    }

    fn idle(&self, spare: bool) -> Option<usize> {
        (0..COUNT)
            .filter(|&i| self.empty(i) && (self.lanes[i].pushed == 0) == spare)
            .max_by_key(|&i| self.lanes[i].idle)
    }

    fn addr(&self, p: Piece) -> usize {
        self.base + p.lease * LEASE + p.start
    }

    fn bump(&mut self, r: AllocRequest) -> Result<Piece, AllocError> {
        let size = r.layout().size();
        let align = r.layout().align();
        if size > CHUNK || align > CHUNK {
            return Err(AllocError::unsupported_layout());
        }
        let top = (0..COUNT)
            .filter(|&i| self.at(i) && self.lanes[i].pushed != 0)
            .max_by_key(|&i| self.lanes[i].pushed);
        let slot = if let Some(i) =
            top.filter(|&i| self.lanes[i].cursor.next_multiple_of(align) + size <= CHUNK)
        {
            i
        } else {
            let slot = self
                .idle(true)
                .or_else(|| {
                    if self.depth == 0 {
                        self.idle(false)
                    } else {
                        None
                    }
                })
                .or_else(|| (0..COUNT).find(|&i| !self.at(i)))
                .ok_or(AllocError::exhausted())?;
            self.log.active |= 1 << slot;
            self.clock += 1;
            self.lanes[slot] = Lane {
                pushed: self.clock,
                ..Lane::default()
            };
            slot
        };
        let before = self.lanes[slot].cursor;
        let start = before.next_multiple_of(align);
        self.lanes[slot].cursor = start + size;
        self.lanes[slot].padding += start - before;
        let p = Piece {
            id: self.history.len(),
            lease: slot,
            before,
            start,
            request: r,
            depth: self.depth,
        };
        self.history.push(Some(p));
        Ok(p)
    }

    fn remember(&mut self, piece: Piece, block: LiveBlock) {
        assert_eq!(block.pointer().addr().get(), self.addr(piece));
        assert_eq!(block.request(), piece.request);
        assert_eq!(block.granted_len(), piece.request.layout().size());
        let bytes: Vec<_> = (0..piece.request.layout().size())
            .map(|n| n.wrapping_add(piece.id) as u8)
            .collect();
        // SAFETY: Only this newly acquired block is written. The oracle's
        // byte tags have a separate allocation.
        unsafe {
            block
                .pointer()
                .as_ptr()
                .copy_from_nonoverlapping(bytes.as_ptr(), bytes.len())
        };
        self.live.push(Live {
            piece,
            block,
            bytes,
        });
    }

    fn allocate(&mut self, endpoint: &dyn Release, r: AllocRequest) -> bool {
        let expected = self.bump(r);
        let actual = endpoint.try_allocate(r.exact());
        assert_eq!(
            actual
                .as_ref()
                .map(|p| p.pointer().addr().get())
                .map_err(|e| *e),
            expected.map(|p| self.addr(p))
        );
        if let (Ok(p), Ok(ptr)) = (expected, actual) {
            self.remember(p, ptr);
            return true;
        }
        false
    }

    fn latest(&self, p: Piece) -> bool {
        self.history
            .last()
            .is_some_and(|entry| entry.is_some_and(|last| last.id == p.id))
    }

    fn retire(&mut self, i: usize) -> LiveBlock {
        let live = self.live.swap_remove(i);
        let p = live.piece;
        if self.reclaim && self.latest(p) {
            self.lanes[p.lease].cursor = p.before;
            self.lanes[p.lease].padding -= p.start - p.before;
        }
        if self.empty(p.lease) {
            self.clock += 1;
            self.lanes[p.lease].idle = self.clock;
        }
        live.block
    }

    fn release(&mut self, endpoint: &dyn Release, i: usize) {
        let block = self.retire(i);
        // SAFETY: Only the endpoint owning this still-live block is used.
        unsafe { endpoint.release(block) };
    }

    fn change(&mut self, endpoint: &dyn Release, i: usize, r: AllocRequest, shift: bool) {
        let old = self.live[i].piece;
        let bytes = self.live[i].bytes.clone();
        let n = bytes.len().min(r.layout().size());
        let offset = usize::from(shift && n > 1);
        let map = ResizeRange {
            source_offset: 0,
            destination_offset: offset,
            len: n - offset,
        };
        // SAFETY: All bytes are independent initialized u8s. The source
        // and destination fit, and our oracle reads only its own snapshot.
        let actual = unsafe { endpoint.try_resize(&mut self.live[i].block, r.exact(), &[map]) };
        let expected = if self.resize
            && self.latest(old)
            && offset == 0
            && old.start + r.layout().size() <= CHUNK
            && r.layout().align() <= CHUNK
            && old.start.is_multiple_of(r.layout().align())
        {
            self.lanes[old.lease].cursor = old.start + r.layout().size();
            Ok(Piece { request: r, ..old })
        } else {
            self.bump(r)
        };
        assert_eq!(
            actual.map(|()| self.live[i].block.pointer().addr().get()),
            expected.map(|p| self.addr(p))
        );
        if let (Ok(p), Ok(())) = (expected, actual) {
            let ptr = self.live[i].block.pointer();
            for (at, &value) in bytes[..n - offset].iter().enumerate() {
                // SAFETY: Each read lies inside a preserved byte mapping.
                unsafe { assert_eq!(ptr.add(at + offset).read(), value) };
            }
            let block = if old.id == p.id {
                self.live.swap_remove(i).block
            } else {
                self.retire(i)
            };
            self.remember(p, block);
        }
    }

    fn enter(&mut self) -> [Lane; COUNT] {
        self.depth += 1;
        self.history.push(None);
        self.lanes
    }

    fn exit(&mut self, mark: [Lane; COUNT], blocked: bool) {
        self.depth -= 1;
        self.history.push(None);
        if blocked {
            self.blocked += 1;
            return;
        }
        let mut added: Vec<_> = (0..COUNT)
            .filter(|&i| self.lanes[i].pushed > mark[i].pushed)
            .collect();
        added.sort_by_key(|&i| self.lanes[i].pushed);
        for i in added.into_iter().rev() {
            assert!(self.empty(i));
            self.clock += 1;
            self.lanes[i] = Lane {
                idle: self.clock,
                ..Lane::default()
            };
        }
        for (lane, old) in self.lanes.iter_mut().zip(mark) {
            lane.cursor = old.cursor;
            lane.padding = old.padding;
        }
    }

    fn verify<P: TailPolicy>(&self, arena: &Arena<Pool<'_>, P, COUNT>, log: Log) {
        assert_eq!(log, self.log);
        assert_eq!(arena.live_blocks(), self.live.len());
        assert_eq!(arena.blocked_scopes(), self.blocked);
        assert_eq!(arena.chunk_count(), log.active.count_ones() as usize);
        assert_eq!(arena.capacity(), arena.chunk_count() * CHUNK);
        assert_eq!(
            arena.used(),
            self.lanes.iter().map(|l| l.cursor).sum::<usize>()
        );
        let mut nodes = [None; 1];
        let mut counters = [];
        let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("inspect");
        output.capture(arena);
        assert_eq!(
            output.nodes()[0].expect("arena").stats().retained_bytes(),
            Some(arena.chunk_count() * LEASE)
        );
        #[cfg(all(feature = "inspect-ext", feature = "diagnostic-events"))]
        {
            use allocx_arena::diag::{BLOCKED, CAPACITY, DEAD, PADDING, REQUESTED, USED};
            use allocx_core::diagnostics::{DiagnosticRequest, Reading::Exact};
            let mut nodes = [None];
            let mut rows = [None; 6];
            let defs = [CAPACITY, USED, REQUESTED, PADDING, DEAD, BLOCKED];
            let mut out = InspectOutput::with_diagnostics(
                &mut nodes,
                &mut [],
                &mut rows,
                DiagnosticRequest::selected(&defs).with_scan_budget(COUNT),
            )
            .expect("output");
            out.capture(arena);
            let live = self.live.iter().map(|v| v.bytes.len()).sum::<usize>();
            let padding = self.lanes.iter().map(|l| l.padding).sum::<usize>();
            for (def, val) in [
                (&CAPACITY, arena.capacity()),
                (&USED, arena.used()),
                (&REQUESTED, live),
                (&PADDING, padding),
                (&DEAD, arena.used() - live - padding),
                (&BLOCKED, self.blocked),
            ] {
                let got = out
                    .diagnostics()
                    .iter()
                    .flatten()
                    .find(|d| d.def == def)
                    .expect("metric");
                assert_eq!(got.value, Exact(val), "{}", def.name());
            }
            assert_eq!(out.diagnostic_report().expect("bound").scan_used, COUNT);
        }
        let mut occupied = [0_u64; COUNT];
        for live in &self.live {
            let p = live.piece;
            assert!(self.at(p.lease));
            assert_ne!(self.lanes[p.lease].pushed, 0);
            assert!(p.start + live.bytes.len() <= self.lanes[p.lease].cursor);
            let mask = (u64::MAX >> (CHUNK - live.bytes.len())) << p.start;
            assert_eq!(occupied[p.lease] & mask, 0);
            occupied[p.lease] |= mask;
            if p.depth == 0 {
                // SAFETY: Only initialized, still accessible root owners
                // are read. Deliberately forgotten child data is never read.
                unsafe {
                    assert_eq!(
                        from_raw_parts(live.block.pointer().as_ptr(), live.bytes.len()),
                        live.bytes
                    )
                };
            }
        }
    }

    fn step<P: TailPolicy>(&mut self, arena: &mut Arena<Pool<'_>, P, COUNT>, event: u32) {
        let size = 1 + ((event >> 8) % 68) as usize;
        let align = 1 << ((event >> 16) % 8);
        let r = request(size, align);
        let i = ((event >> 19) as usize) % self.live.len().max(1);
        let ours = self.live.get(i).is_some_and(|b| b.piece.depth == 0);
        match event % 12 {
            0..=3 if ours => self.release(arena, i),
            4..=6 if ours => self.change(arena, i, r, event & 256 != 0),
            7 => {
                let target = (event >> 20) as usize % 400;
                let mut removed = 0;
                while removed * LEASE < target {
                    let Some(i) = self.idle(true).or_else(|| self.idle(false)) else {
                        break;
                    };
                    self.log.active &= !(1 << i);
                    self.log.returns[i] += 1;
                    self.lanes[i] = Lane::default();
                    removed += 1;
                }
                assert_eq!(
                    arena.try_trim(target),
                    Ok(TrimReport::new(removed * LEASE, removed))
                );
            }
            8 => {
                if self.live.is_empty() {
                    arena.try_reset().expect("empty");
                    self.enter();
                    self.exit([Lane::default(); COUNT], false);
                } else {
                    assert_eq!(
                        arena.try_reset(),
                        Err(ArenaResetError::OutstandingAllocations)
                    );
                }
            }
            9 => {
                let mut blocked = false;
                let mark = self.enter();
                let result = arena.try_scope(|outer| {
                    let n = self.live.len();
                    let first = self.allocate(outer, request(7, 2));
                    let child = self.enter();
                    let nested = outer.try_scope(|inner| {
                        if first {
                            self.release(outer, n);
                        }
                        if self.allocate(inner, r) {
                            blocked = event >> 28 == 0;
                            if !blocked {
                                self.change(inner, n, request(31, 4), false);
                                self.release(inner, n);
                            }
                        }
                    });
                    self.exit(child, blocked);
                    assert_eq!(nested, Ok(outcome(blocked)));
                });
                self.exit(mark, blocked);
                assert_eq!(result, Ok(outcome(blocked)));
            }
            _ => {
                self.allocate(arena, r);
            }
        }
    }
}

fn outcome(blocked: bool) -> ScopeOutcome<()> {
    if blocked {
        ScopeOutcome::OutstandingAllocations(())
    } else {
        ScopeOutcome::Rewound(())
    }
}

fn request(n: usize, align: usize) -> AllocRequest {
    AllocRequest::try_new(Layout::from_size_align(n, align).expect("layout")).expect("nonzero")
}

fn run<P: TailPolicy>(policy: P, resize: bool, reclaim: bool, events: &[u32]) {
    let mut memory = Memory([[MaybeUninit::uninit(); LEASE]; COUNT]);
    let base = memory.0.as_ptr().addr();
    let log = Cell::new(Log {
        active: 0,
        returns: [0; COUNT],
    });
    let pool = Pool {
        parts: memory.0.each_mut().map(|part| BufferSource::new(part)),
        base,
        log: &log,
    };
    let mut arena = Arena::<_, _, COUNT>::try_chunked_in(pool, 6, policy)
        .ok()
        .expect("pool");
    let mut model = Model {
        base,
        log: Log {
            active: 1,
            returns: [0; COUNT],
        },
        lanes: [Lane::default(); COUNT],
        history: Vec::new(),
        live: Vec::new(),
        resize,
        reclaim,
        depth: 0,
        blocked: 0,
        clock: 1,
    };
    model.lanes[0].idle = 1;
    let mut consumed = 0;
    let result = catch_unwind(AssertUnwindSafe(|| {
        for &event in events {
            consumed += 1;
            model.step(&mut arena, event);
            model.verify(&arena, log.get());
        }
    }));
    if let Err(payload) = result {
        eprintln!(
            "{} first failing prefix: {:?}",
            type_name::<P>(),
            &events[..consumed]
        );
        resume_unwind(payload);
    }
}

fn trace(events: &[u32]) {
    run(Bump, false, false, events);
    run(TailResize, true, false, events);
    run(TailReclaim, true, true, events);
}

#[test]
fn differential_seeded_histories() {
    let seeds = if cfg!(miri) { 1 } else { 32 };
    let (epochs, steps) = if cfg!(miri) { (1, 24) } else { (100, 100) };
    for mut seed in 1..=seeds {
        for _ in 0..epochs {
            let events: Vec<_> = (0..steps)
                .map(|_| {
                    seed = u32::wrapping_mul(seed, 1664525).wrapping_add(1013904223);
                    seed
                })
                .collect();
            trace(&events);
        }
    }
}

#[test]
fn exhaustive_small_histories() {
    let choices = [
        11 + 12 * 400,
        11 + 12 * 800,
        0,
        4 + 12 * 1250,
        7 + 12 * 100000,
        8,
        9 + 12 * 400,
    ];
    let length = if cfg!(miri) { 1 } else { 4 };
    for mut code in 0..choices.len().pow(length) {
        let events: Vec<_> = (0..length)
            .map(move |_| {
                let op = choices[code % choices.len()];
                code /= choices.len();
                op
            })
            .collect();
        trace(&events);
    }
}
