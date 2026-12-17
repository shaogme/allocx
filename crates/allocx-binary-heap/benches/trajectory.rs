//! One implementation per operation, shared by bare samples, independent
//! comparison counters, and uninstrumented-key capacity replays.

use std::{
    collections::BinaryHeap as StdHeap,
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{Datum, HostSystem};
use allocx_binary_heap::BinaryHeap;
use allocx_core::Release;
use allocx_vec::Vec as AxVec;

pub(super) struct Fixture;

impl Fixture {
    pub(super) fn ensure(ok: bool, message: &'static str) -> Result<()> {
        if ok {
            Ok(())
        } else {
            Err(Error::other(message))
        }
    }

    pub(super) fn digest(values: impl IntoIterator<Item = u64>) -> u64 {
        values.into_iter().fold(0x7b1d_7ed8_294b_7901, |state, v| {
            (state ^ v)
                .rotate_left(19)
                .wrapping_mul(0x9e37_79b9_7f4a_7c15)
        })
    }

    pub(super) fn trace(id: &str, data: &[u64]) -> u64 {
        Fixture::digest(id.bytes().map(u64::from).chain(data.iter().copied()))
    }

    pub(super) fn vector<T: Copy, A: Release>(
        values: &[T],
        capacity: usize,
        alloc: A,
    ) -> Result<AxVec<T, A>> {
        let mut buf = AxVec::try_with_capacity_in(capacity, alloc).map_err(Error::other)?;
        buf.try_extend_from_slice(values).map_err(Error::other)?;
        Ok(buf)
    }

    pub(super) fn ordered<T: Copy + Into<u64>>(heap: &[T]) -> Result<()> {
        Self::ensure(
            (1..heap.len()).all(|i| heap[(i - 1) / 2].into() >= heap[i].into()),
            "broken max-heap edge",
        )
    }
}

// Every call prepares fresh inputs and invokes measure exactly once. A counting
// replay substitutes a different window; the timed keys are plain u64.
pub(super) trait Window {
    const CHECK_ALL: bool = true;

    fn measure<R>(&mut self, body: impl FnOnce() -> R) -> R;
}

#[derive(Default)]
struct Clock<const CHECK: bool>(Duration);

impl<const CHECK: bool> Window for Clock<CHECK> {
    const CHECK_ALL: bool = CHECK;

    fn measure<R>(&mut self, body: impl FnOnce() -> R) -> R {
        let start = Instant::now();
        let result = black_box(body());
        self.0 += start.elapsed();
        result
    }
}

#[derive(Clone, Copy)]
pub(super) enum Op {
    Push { reserved: bool },
    Floyd,
    Pop,
    Peek,
    Batch { old: usize, reserved: bool },
}

impl Op {
    fn cases(n: usize) -> [(&'static str, Self); 9] {
        [
            ("push", Self::Push { reserved: true }),
            ("push-grow", Self::Push { reserved: false }),
            ("floyd", Self::Floyd),
            ("pop", Self::Pop),
            ("peek", Self::Peek),
            (
                "batch-small",
                Self::Batch {
                    old: n - n / 8,
                    reserved: false,
                },
            ),
            (
                "batch-equal",
                Self::Batch {
                    old: n / 2,
                    reserved: false,
                },
            ),
            (
                "batch-large",
                Self::Batch {
                    old: n / 8,
                    reserved: false,
                },
            ),
            (
                "batch-reserved",
                Self::Batch {
                    old: n / 2,
                    reserved: true,
                },
            ),
        ]
    }

    pub(super) fn paired(self) -> bool {
        !matches!(self, Self::Batch { .. } | Self::Push { reserved: false })
    }

    pub(super) fn setup(self, n: usize) -> String {
        let action = match self {
            Self::Push { reserved: true } => "empty reserved heap; push one by one".into(),
            Self::Push { reserved: false } => {
                "empty unallocated heap; push including growth".into()
            }
            Self::Floyd => "in-place Floyd from prepared owned vector".into(),
            Self::Pop => "Floyd heap; pop to empty into prepared output slice".into(),
            Self::Peek => "Floyd heap; read max N times into prepared output slice".into(),
            Self::Batch { old, reserved } => {
                let cap = if reserved { n } else { old };
                format!(
                    "atomic try_append_batch; heap={old}, cap={cap}, incoming={}, scratch={n} words preallocated; batch keeps capacity",
                    n - old
                )
            }
        };
        format!("u64; {action}; excludes preparation, validation and drop")
    }

    pub(super) fn units(self, n: usize) -> (&'static str, u64) {
        match self {
            Self::Batch { old, .. } => ("incoming-item", (n - old) as u64),
            Self::Pop | Self::Peek => ("call", n as u64),
            _ => ("input-item", n as u64),
        }
    }
}

pub(super) struct Case<'a> {
    op: Op,
    data: &'a [u64],
    descending: &'a [u64],
}

// Different valid heap layouts need not match. Tag the maximum and a
// commutative fingerprint of the multiset; verification also checks every
// edge and the complete sorted contents. Read outputs are order-sensitive.
fn heap_digest(keys: impl IntoIterator<Item = u64>) -> u64 {
    let mut keys = keys.into_iter();
    let first = keys.next().expect("nonempty result");
    keys.fold(first.rotate_left(31), |acc, x| {
        acc.wrapping_add((x ^ x.rotate_left(33)).wrapping_mul(x.wrapping_add(1)))
    })
}

impl<'a> Case<'a> {
    pub(super) fn workloads(data: &'a [u64], descending: &'a [u64]) -> [(&'static str, Self); 9] {
        Op::cases(data.len()).map(|(name, op)| {
            (
                name,
                Self {
                    op,
                    data,
                    descending,
                },
            )
        })
    }

    pub(super) fn op(&self) -> Op {
        self.op
    }

    pub(super) fn data(&self) -> &[u64] {
        self.data
    }

    pub(super) fn expected(&self) -> Datum {
        let n = self.data.len();
        let digest = match self.op {
            Op::Pop => Fixture::digest(self.descending.iter().copied()),
            Op::Peek => Fixture::digest((0..n).map(|_| self.descending[0])),
            _ => heap_digest(self.descending.iter().copied()),
        };
        Datum {
            units_per_iter: self.op.units(n).1,
            digest,
        }
    }

    fn terminal<T: Copy + Into<u64>>(&self, heap: &[T], reads: &[T], check: bool) -> Result<Datum> {
        let n = self.data.len();
        let pop = matches!(self.op, Op::Pop);
        let read = matches!(self.op, Op::Pop | Op::Peek);
        Fixture::ensure(
            heap.len() == if pop { 0 } else { n },
            "incorrect terminal size",
        )?;
        let keys = heap.iter().copied().map(Into::into);
        let observed = reads.iter().copied().map(Into::into);
        if check {
            if !pop {
                let mut values: Vec<u64> = keys.clone().collect();
                Fixture::ordered(&values)?;
                values.sort_unstable();
                Fixture::ensure(
                    values.into_iter().rev().eq(self.descending.iter().copied()),
                    "wrong multiset",
                )?;
            }
            if pop {
                Fixture::ensure(
                    observed.clone().eq(self.descending.iter().copied()),
                    "incorrect pop order",
                )?;
            } else if read {
                Fixture::ensure(
                    observed.clone().all(|x| x == self.descending[0]),
                    "incorrect peek value",
                )?;
            }
        }
        Ok(Datum {
            units_per_iter: if read {
                reads.len() as u64
            } else {
                self.op.units(heap.len()).1
            },
            digest: if read {
                Fixture::digest(observed)
            } else {
                heap_digest(keys)
            },
        })
    }

    pub(super) fn candidate<T: Copy + Ord + Into<u64>, A: Copy + Release, W: Window>(
        &self,
        keys: &[T],
        alloc: A,
        span: &mut W,
    ) -> Result<Datum> {
        let n = keys.len();
        let mut reads = Vec::new();
        let heap = match self.op {
            Op::Push { reserved } => {
                let mut heap =
                    BinaryHeap::try_with_capacity_in(if reserved { n } else { 0 }, alloc)
                        .map_err(Error::other)?;
                span.measure(|| {
                    for &value in black_box(keys) {
                        heap.try_push(value)
                            .map_err(|_| Error::other("push failed"))?;
                    }
                    Ok::<_, Error>(heap)
                })?
            }
            Op::Floyd => {
                let buf = Fixture::vector(keys, n, alloc)?;
                let ptr = buf.as_ptr();
                let heap = span.measure(|| BinaryHeap::from_vec(black_box(buf)));
                Fixture::ensure(
                    heap.iter().as_slice().as_ptr() == ptr,
                    "heapify replaced storage",
                )?;
                heap
            }
            Op::Pop | Op::Peek => {
                let mut heap = BinaryHeap::from_vec(Fixture::vector(keys, n, alloc)?);
                if W::CHECK_ALL {
                    Fixture::ordered(heap.iter().as_slice())?;
                }
                reads.resize(n, keys[0].min(keys[1]));
                span.measure(|| {
                    for slot in &mut reads {
                        *slot = match self.op {
                            Op::Pop => heap.pop(),
                            _ => black_box(&heap).peek().copied(),
                        }
                        .expect("non-empty heap");
                    }
                    black_box(&reads);
                });
                heap
            }
            Op::Batch { old, reserved } => {
                let mut heap = BinaryHeap::from_vec(Fixture::vector(
                    &keys[..old],
                    if reserved { n } else { old },
                    alloc,
                )?);
                let mut batch = Fixture::vector(&keys[old..], n - old, alloc)?;
                if W::CHECK_ALL {
                    Fixture::ordered(heap.iter().as_slice())?;
                    Fixture::ensure(batch.as_slice() == &keys[old..], "wrong batch input")?;
                }
                let ptr = batch.as_ptr();
                let mut scratch = vec![usize::MAX; n];
                span.measure(|| {
                    heap.try_append_batch(black_box(&mut batch), black_box(&mut scratch))
                })
                .map_err(|_| Error::other("batch failed"))?;
                Fixture::ensure(
                    batch.is_empty() && batch.as_ptr() == ptr && batch.usable_capacity() == n - old,
                    "batch lost its allocation",
                )?;
                heap
            }
        };
        self.terminal(heap.iter().as_slice(), &reads, W::CHECK_ALL)
    }

    pub(super) fn reference<T: Copy + Ord + Into<u64>, W: Window>(
        &self,
        keys: &[T],
        span: &mut W,
    ) -> Result<Datum> {
        let mut reads = Vec::new();
        let heap = match self.op {
            Op::Push { reserved: true } => {
                let mut heap = StdHeap::with_capacity(keys.len());
                span.measure(|| {
                    for &value in black_box(keys) {
                        heap.push(value);
                    }
                    heap
                })
            }
            Op::Floyd => {
                let buf = keys.to_vec();
                let ptr = buf.as_ptr();
                let heap = span.measure(|| StdHeap::from(black_box(buf)));
                Fixture::ensure(
                    heap.as_slice().as_ptr() == ptr,
                    "std heapify replaced storage",
                )?;
                heap
            }
            Op::Pop | Op::Peek => {
                let mut heap = StdHeap::from(keys.to_vec());
                if W::CHECK_ALL {
                    Fixture::ordered(heap.as_slice())?;
                }
                reads.resize(keys.len(), keys[0].min(keys[1]));
                span.measure(|| {
                    for slot in &mut reads {
                        *slot = match self.op {
                            Op::Pop => heap.pop(),
                            _ => black_box(&heap).peek().copied(),
                        }
                        .expect("non-empty heap");
                    }
                    black_box(&reads);
                });
                heap
            }
            _ => return Err(Error::other("no matching std storage contract")),
        };
        self.terminal(heap.as_slice(), &reads, W::CHECK_ALL)
    }

    pub(super) fn sample<const CHECK: bool>(
        &self,
        iterations: usize,
        reference: bool,
    ) -> Result<(Datum, Duration)> {
        let mut span = Clock::<CHECK>::default();
        let mut last = None;
        for _ in 0..iterations {
            let datum = if reference {
                self.reference(self.data, &mut span)?
            } else {
                self.candidate(self.data, HostSystem, &mut span)?
            };
            last = Some(black_box(datum));
        }
        Ok((last.ok_or_else(|| Error::other("empty batch"))?, span.0))
    }
}
