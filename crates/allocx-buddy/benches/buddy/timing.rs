//! Paired arms differ only in where they bind the same native table.

use std::{hint::black_box, io::Result, mem::MaybeUninit};

use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_buddy::{Allocated, Borrowed, Buddy, Geometry, Metadata};
use allocx_core::{AllocRequest, Allocate, LiveBlock, Release, Trim};

use super::pool::{Backing, Engine, Page, Pool, Table};

const ROOTS: usize = Pool::roots();
const PAGE: usize = Pool::page_size();
const LEAF: usize = Pool::leaf_size();
const LEAVES: usize = Pool::leaves_per_page();

trait Policy {
    type Storage<'a>: Metadata;

    fn input(buffer: &mut [MaybeUninit<u8>]) -> Self::Storage<'_>;
}

struct Fixed;

struct Loan;

struct External;

impl Policy for Fixed {
    type Storage<'a> = Table;

    fn input(_: &mut [MaybeUninit<u8>]) -> Table {
        Table::new()
    }
}

impl Policy for Loan {
    type Storage<'a> = Borrowed<'a>;

    fn input(buffer: &mut [MaybeUninit<u8>]) -> Borrowed<'_> {
        Borrowed::new(buffer)
    }
}

impl Policy for External {
    type Storage<'a> = Allocated<HostSystem>;

    fn input(_: &mut [MaybeUninit<u8>]) -> Allocated<HostSystem> {
        Allocated::new(HostSystem)
    }
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    Bind,
    Hit,
    Split,
    Scatter,
    Trim,
}

struct Arm {
    pages: Backing,
    table: Page,
    size: usize,
    layout: Geometry,
}

impl Arm {
    fn new() -> Self {
        Self {
            pages: Backing::new(),
            table: Page::new(),
            size: Pool::table_bytes(),
            layout: Pool::geometry(),
        }
    }

    fn engine<P: Policy>(&mut self) -> Engine<'_, P::Storage<'_>> {
        let input = P::input(self.table.prefix(self.size));
        Buddy::try_new_in(Pool::new(&mut self.pages), self.layout, input)
            .expect("bind exact native table")
    }

    fn bind<P: Policy>(&mut self, count: usize) -> Datum {
        let mut capacity = 0;
        for _ in 0..count {
            let buddy = self.engine::<P>();
            capacity = black_box(&buddy).capacity();
            drop(buddy);
        }
        result(capacity, 0)
    }
}

impl Op {
    fn setup(self) -> &'static str {
        match self {
            Self::Bind => {
                "bind source + metadata + first lease, then drop; backing and geometry ready"
            }
            Self::Hit => "one pinned leaf; exact free sibling allocate/release; pin outside",
            Self::Split => "skip 8 empty orders, split to a leaf, release to fully coalesced root",
            Self::Scatter => "allocate N leaves, release in seeded permutation; one prebound root",
            Self::Trim => "start empty, grow 4 whole roots, release and trim all 4; no OS reclaim",
        }
    }

    fn bytes(self, seed: u64) -> usize {
        match self {
            Self::Bind => 0,
            Self::Hit | Self::Split | Self::Scatter => 9 + seed as usize % 8,
            Self::Trim => 2049 + seed as usize % 2048,
        }
    }

    fn expected(self, bytes: usize, order: &[usize]) -> Datum {
        match self {
            Self::Bind => result(PAGE, 0),
            Self::Hit => result(LEAF, bytes),
            Self::Split => result(0, bytes),
            Self::Scatter => {
                let offset = order.last().expect("nonempty order") * LEAF;
                result(offset, bytes)
            }
            Self::Trim => result(ROOTS * PAGE, bytes),
        }
    }

    pub(super) fn run(
        config: &BenchConfig,
        output: &mut Output,
        seed: u64,
        order: &[usize],
    ) -> Result<()> {
        for (op, [borrowed, allocated]) in [
            (
                Op::Bind,
                ["buddy.borrowed.bind.v1", "buddy.allocated.bind.v1"],
            ),
            (Op::Hit, ["buddy.borrowed.hit.v1", "buddy.allocated.hit.v1"]),
            (
                Op::Split,
                ["buddy.borrowed.split.v1", "buddy.allocated.split.v1"],
            ),
            (
                Op::Scatter,
                ["buddy.borrowed.scatter.v1", "buddy.allocated.scatter.v1"],
            ),
            (
                Op::Trim,
                ["buddy.borrowed.trim.v1", "buddy.allocated.trim.v1"],
            ),
        ] {
            let bytes = op.bytes(seed);
            let items = match op {
                Op::Trim => ROOTS,
                Op::Scatter => order.len(),
                _ => 1,
            };
            let mut trace_digest = ((op as u64 + 1) << 48) | ((ROOTS as u64) << 32) | bytes as u64;
            if matches!(op, Op::Scatter) {
                for &slot in order {
                    trace_digest = trace_digest.rotate_left(9).wrapping_add(slot as u64);
                }
            }
            for (id, policy) in [
                (borrowed, "borrowed.native.exact"),
                (allocated, "allocated.native.system"),
            ] {
                let spec = Workload {
                    id,
                    lane: Stage::Timing,
                    seed,
                    items: items as u64,
                    unit: "cycle",
                    setup: op.setup(),
                    allocator: policy,
                    trace_digest,
                    expected: op.expected(bytes, order),
                    comparison: Comparison::Paired("inline.native.exact"),
                };
                match config.inputs().stage {
                    Stage::Plan => output.plan(config, &spec)?,
                    Stage::Verify | Stage::Timing if id == borrowed => {
                        compare::<Loan>(config, output, &spec, op, order)?
                    }
                    Stage::Verify | Stage::Timing => {
                        compare::<External>(config, output, &spec, op, order)?
                    }
                    _ => {}
                }
            }
        }
        Ok(())
    }
}

// Addresses from different fixtures are not comparable. Only the in-root
// offset, capacity or number of lease bytes returned contributes to the result.
fn result(observed: usize, bytes: usize) -> Datum {
    Datum {
        units_per_iter: 1,
        digest: (observed as u64) << 32 | bytes as u64,
    }
}

fn prepare<M: Metadata>(buddy: &mut Engine<'_, M>, op: Op, req: AllocRequest) -> Option<LiveBlock> {
    if matches!(op, Op::Trim) {
        assert_eq!(
            buddy
                .try_trim(usize::MAX)
                .expect("initial trim")
                .bytes_released(),
            PAGE
        );
    }
    if matches!(op, Op::Hit) {
        let pin = buddy
            .try_allocate(req.exact())
            .expect("pinned left sibling");
        assert_eq!(pin.pointer().addr().get() % PAGE, 0);
        // SAFETY: Exclusive first byte of a newly allocated nonempty block.
        unsafe { pin.pointer().write(0xA5) };
        Some(pin)
    } else {
        None
    }
}

fn cycle<M: Metadata>(
    buddy: &mut Engine<'_, M>,
    op: Op,
    req: AllocRequest,
    n: usize,
    order: &[usize],
) -> Datum {
    let mut observed = 0;
    if matches!(op, Op::Trim) {
        for _ in 0..n {
            let blocks = [(); ROOTS]
                .map(|_| black_box(buddy.try_allocate(req.exact()).expect("whole root")));
            for block in blocks {
                // SAFETY: Each distinct block is returned once to this engine with its request.
                unsafe { buddy.release(block) };
            }
            observed =
                black_box(buddy.try_trim(usize::MAX).expect("release all roots")).bytes_released();
        }
    } else if matches!(op, Op::Scatter) {
        // One stack scratch array per batch; no process heap or random draw in the loop.
        let mut slots = [const { None }; LEAVES];
        for _ in 0..n {
            for slot in &mut slots[..order.len()] {
                *slot = Some(black_box(
                    buddy.try_allocate(req.exact()).expect("batch leaf"),
                ));
            }
            for &index in order {
                let ptr = slots[index].take().expect("unique permutation");
                observed = ptr.pointer().addr().get() % PAGE;
                // SAFETY: Taking a live slot consumes exactly one block in this domain.
                unsafe { buddy.release(ptr) };
            }
        }
    } else {
        for _ in 0..n {
            let ptr = black_box(
                buddy
                    .try_allocate(black_box(req).exact())
                    .expect("hot leaf"),
            );
            observed = ptr.pointer().addr().get() % PAGE;
            // SAFETY: This is the only release of this successful request in this engine.
            unsafe { buddy.release(ptr) };
        }
    }
    result(observed, req.layout().size())
}

/// # Safety
/// The pin must be the initialized leaf returned by prepare on this engine.
unsafe fn finish<M: Metadata>(buddy: Engine<'_, M>, pin: Option<LiveBlock>, op: Op) {
    assert_eq!(buddy.root_count(), usize::from(!matches!(op, Op::Trim)));
    assert_eq!(buddy.live_blocks(), usize::from(pin.is_some()));
    if let Some(pin) = pin {
        // SAFETY: prepare retained this exact block, wrote its first byte
        // and no cycle had authority to release it.
        unsafe {
            assert_eq!(pin.pointer().read(), 0xA5);
            buddy.release(pin);
        }
    }
    Pool::close(buddy);
}

fn compare<P: Policy>(
    config: &BenchConfig,
    output: &mut Output,
    spec: &Workload<'_>,
    op: Op,
    order: &[usize],
) -> Result<()> {
    let mut left = Arm::new();
    let mut right = Arm::new();
    let verify = config.inputs().stage == Stage::Verify;
    if matches!(op, Op::Bind) {
        if verify {
            Pool::close(left.engine::<Fixed>());
            Pool::close(right.engine::<P>());
            let reference = left.bind::<Fixed>(2);
            let actual = right.bind::<P>(2);
            check_pair(reference, actual);
            return output.check(spec, actual);
        }
        return output.execute(
            config,
            spec,
            |n| Ok(left.bind::<Fixed>(n)),
            |n| Ok(right.bind::<P>(n)),
        );
    }
    let req = Pool::request(op.bytes(spec.seed));
    let mut a = left.engine::<Fixed>();
    let mut b = right.engine::<P>();
    let pin_a = prepare(&mut a, op, req);
    let pin_b = prepare(&mut b, op, req);
    if verify {
        let reference = cycle(&mut a, op, req, 2, order);
        let actual = cycle(&mut b, op, req, 2, order);
        check_pair(reference, actual);
        output.check(spec, actual)?;
    } else {
        output.execute(
            config,
            spec,
            |n| Ok(cycle(&mut a, op, req, n, order)),
            |n| Ok(cycle(&mut b, op, req, n, order)),
        )?;
    }
    // SAFETY: The two engines retain their own respective initialized pins;
    // cycle never receives either pin or changes the request.
    unsafe {
        finish(a, pin_a, op);
        finish(b, pin_b, op);
    }
    Ok(())
}

fn check_pair(reference: Datum, candidate: Datum) {
    assert_eq!(reference.units_per_iter, candidate.units_per_iter);
    assert_eq!(reference.digest, candidate.digest);
}
