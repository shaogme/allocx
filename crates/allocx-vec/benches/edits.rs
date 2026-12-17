//! Destructive edits run on fresh prepared buffers. A shift measures 32
//! operations in one span. The reference outcome is built by concatenating
//! slices, not by replaying the measured edit loop on another collection.

use std::{
    hint::black_box,
    io::{Error, Result},
    ops::Range,
    time::{Duration, Instant},
};

use allocx_bench::{Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_vec::Vec as AxVec;

use super::suite::Run;

const COUNT: usize = 32;

#[derive(Clone, Copy)]
pub(super) enum Place {
    Head,
    Middle,
    Tail,
}

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Insert(Place),
    Remove(Place),
    Clone,
    Drain,
    Grow,
    Shrink,
}

struct Expected<T> {
    source: Vec<T>,
    result: Vec<T>,
}

impl Place {
    fn at(self, n: usize, removing: bool) -> usize {
        match self {
            Self::Head => 0,
            Self::Middle => n / 2,
            Self::Tail => n - usize::from(removing),
        }
    }
}

impl Edit {
    fn units(self) -> u64 {
        if matches!(self, Self::Insert(_) | Self::Remove(_)) {
            COUNT as u64
        } else {
            1
        }
    }

    fn setup(self) -> &'static str {
        match self {
            Self::Insert(_) => "32 inserts, spare capacity; middle uses fixed original midpoint",
            Self::Remove(_) => {
                "32 removes into preallocated scratch; middle uses fixed original midpoint"
            }
            Self::Clone => "clone full buffer including allocation, not drop",
            Self::Drain => "drain middle half into preallocated scratch",
            Self::Grow => {
                "exchange middle quarter for half, exact initial capacities; destination grows"
            }
            Self::Shrink => {
                "exchange middle half for quarter, exact initial capacities; exchange grows"
            }
        }
    }

    fn exchange<T>(self, data: &[T]) -> &[T] {
        match self {
            Self::Grow => &data[..data.len() / 2],
            Self::Shrink => &data[..data.len() / 4],
            _ => &[],
        }
    }

    fn span(self, n: usize) -> Range<usize> {
        let start = n / 4;
        let count = if matches!(self, Self::Grow) {
            n / 4
        } else {
            n / 2
        };
        start..start + count
    }

    fn expected<T: Copy>(self, data: &[T]) -> Expected<T> {
        let n = data.len();
        let mut source = Vec::new();
        let mut result = Vec::new();
        match self {
            Self::Insert(place) => {
                let at = place.at(n, false);
                source.extend_from_slice(&data[..at]);
                if matches!(place, Place::Tail) {
                    source.extend_from_slice(&data[..COUNT]);
                } else {
                    source.extend(data[..COUNT].iter().rev());
                }
                source.extend_from_slice(&data[at..]);
            }
            Self::Remove(place) => {
                let tail = matches!(place, Place::Tail);
                let at = if tail { n - COUNT } else { place.at(n, true) };
                source.extend_from_slice(&data[..at]);
                source.extend_from_slice(&data[at + COUNT..]);
                result.extend_from_slice(&data[at..at + COUNT]);
                if tail {
                    result.reverse();
                }
            }
            Self::Clone => {
                source.extend_from_slice(data);
                result.extend_from_slice(data);
            }
            Self::Drain | Self::Grow | Self::Shrink => {
                let range = self.span(n);
                source.extend_from_slice(&data[..range.start]);
                source.extend_from_slice(self.exchange(data));
                source.extend_from_slice(&data[range.end..]);
                result.extend_from_slice(&data[range]);
            }
        }
        Expected { source, result }
    }
}

type Item<const N: usize> = [u32; N];

trait Buffer<const N: usize>: Sized {
    fn prepare(data: &[Item<N>], spare: usize) -> Self;

    fn view(&self) -> &[Item<N>];

    fn insert(&mut self, at: usize, item: Item<N>);

    fn remove(&mut self, at: usize) -> Item<N>;

    fn duplicate(&self) -> Self;

    fn drain_to(&mut self, range: Range<usize>, result: &mut Vec<Item<N>>);

    fn exchange(&mut self, range: Range<usize>, rhs: &mut Self);
}

impl<const N: usize> Buffer<N> for Vec<Item<N>> {
    fn prepare(data: &[Item<N>], spare: usize) -> Self {
        let mut v = Self::with_capacity(data.len() + spare);
        v.extend_from_slice(data);
        v
    }

    fn view(&self) -> &[Item<N>] {
        self.as_slice()
    }

    fn insert(&mut self, at: usize, item: Item<N>) {
        self.insert(at, item);
    }

    fn remove(&mut self, at: usize) -> Item<N> {
        self.remove(at)
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }

    fn drain_to(&mut self, range: Range<usize>, result: &mut Vec<Item<N>>) {
        result.extend(self.drain(range));
    }

    fn exchange(&mut self, range: Range<usize>, rhs: &mut Self) {
        // Verification oracle only: std splice consumes a replacement iterator,
        // not an exchange buffer. Its timing is not a comparable transaction.
        *rhs = self.splice(range, rhs.drain(..)).collect();
    }
}

impl<const N: usize> Buffer<N> for AxVec<Item<N>, HostSystem> {
    fn prepare(data: &[Item<N>], spare: usize) -> Self {
        let mut v =
            Self::try_with_capacity_in(data.len() + spare, HostSystem).expect("prefill capacity");
        v.try_extend_from_slice(data).expect("prefill slice");
        v
    }

    fn view(&self) -> &[Item<N>] {
        self.as_slice()
    }

    fn insert(&mut self, at: usize, item: Item<N>) {
        self.try_insert(at, item).expect("insert");
    }

    fn remove(&mut self, at: usize) -> Item<N> {
        self.try_remove(at).expect("remove")
    }

    fn duplicate(&self) -> Self {
        self.try_clone().expect("duplicate")
    }

    fn drain_to(&mut self, range: Range<usize>, result: &mut Vec<Item<N>>) {
        result.extend(self.try_drain(range).expect("drain"));
    }

    fn exchange(&mut self, range: Range<usize>, rhs: &mut Self) {
        self.try_exchange_range(range, rhs).expect("exchange");
    }
}

fn signature<const N: usize>(items: &[Item<N>]) -> u64 {
    if items.is_empty() {
        return 0;
    }
    let n = items.len();
    ((items[0][0] as u64) << 32)
        ^ items[n - 1][N - 1] as u64
        ^ (items[n / 2][0] as u64).rotate_left(13)
        ^ n as u64
}

fn datum<const N: usize>(op: Edit, source: &[Item<N>], result: &[Item<N>]) -> Datum {
    Datum {
        units_per_iter: op.units(),
        digest: signature(source) ^ signature(result).rotate_left(19),
    }
}

fn samples<const N: usize, B: Buffer<N>>(
    op: Edit,
    data: &[Item<N>],
    n: usize,
    expected: Option<&Expected<Item<N>>>,
) -> Result<(Datum, Duration)> {
    let mut elapsed = Duration::ZERO;
    let mut last = None;
    for _ in 0..n {
        let extra = if matches!(op, Edit::Insert(_)) {
            COUNT
        } else {
            0
        };
        let mut v = black_box(B::prepare(black_box(data), extra));
        let mut rhs = B::prepare(op.exchange(data), 0);
        let mut removed = Vec::with_capacity(if matches!(op, Edit::Drain) {
            data.len() / 2
        } else {
            COUNT
        });
        let start = Instant::now();
        match op {
            Edit::Insert(place) => {
                for &value in &data[..COUNT] {
                    let len = if matches!(place, Place::Tail) {
                        v.view().len()
                    } else {
                        data.len()
                    };
                    v.insert(place.at(len, false), value);
                }
            }
            Edit::Remove(place) => {
                for _ in 0..COUNT {
                    let len = if matches!(place, Place::Tail) {
                        v.view().len()
                    } else {
                        data.len()
                    };
                    removed.push(v.remove(place.at(len, true)));
                }
            }
            Edit::Clone => rhs = v.duplicate(),
            Edit::Drain => v.drain_to(op.span(data.len()), &mut removed),
            Edit::Grow | Edit::Shrink => v.exchange(op.span(data.len()), &mut rhs),
        }
        black_box((&v, &rhs));
        black_box(&removed);
        elapsed += start.elapsed();
        let result = if matches!(op, Edit::Remove(_) | Edit::Drain) {
            removed.as_slice()
        } else {
            rhs.view()
        };
        if let Some(model) = expected {
            Run::ensure(
                v.view() == model.source && result == model.result,
                "edit differs from slice model",
            )?;
        }
        last = Some(black_box(datum(op, v.view(), result)));
    }
    Ok((
        last.ok_or_else(|| Error::other("empty edit batch"))?,
        elapsed,
    ))
}

fn case<const N: usize>(
    run: &Run<'_>,
    out: &mut Output,
    op: Edit,
    id: &str,
    data: &[Item<N>],
) -> Result<()> {
    let model = op.expected(data);
    let comparison = if matches!(op, Edit::Grow | Edit::Shrink) {
        Comparison::Absolute
    } else {
        Comparison::Paired("std-allocate-copy-release")
    };
    let setup = format!(
        "{} B; fresh prefill and drop excluded; {}",
        N * size_of::<u32>(),
        op.setup()
    );
    let work = Workload {
        id,
        lane: Stage::Timing,
        seed: run.seed(),
        items: data.len() as u64,
        unit: "operation",
        setup: &setup,
        allocator: "System default allocate-copy-release",
        trace_digest: run.trace(id),
        expected: datum(op, &model.source, &model.result),
        comparison,
    };
    match run.stage() {
        Stage::Plan => out.plan(run.config(), &work)?,
        Stage::Verify => {
            samples::<N, Vec<_>>(op, data, 1, Some(&model))?;
            let (checked, _) = samples::<N, AxVec<_, HostSystem>>(op, data, 1, Some(&model))?;
            out.check(&work, checked)?;
        }
        Stage::Timing => out.execute_timed(
            run.config(),
            &work,
            |n| samples::<N, Vec<_>>(op, data, n, None),
            |n| samples::<N, AxVec<_, HostSystem>>(op, data, n, None),
        )?,
        _ => {}
    }
    Ok(())
}

impl Edit {
    pub(super) fn run(run: &Run<'_>, out: &mut Output) -> Result<()> {
        let words: Vec<_> = run.data().iter().map(|&x| [x]).collect();
        let wide: Vec<_> = run.data().iter().map(|&x| [x; 8]).collect();
        for (pos, place) in [
            ("head", Place::Head),
            ("middle", Place::Middle),
            ("tail", Place::Tail),
        ] {
            for (name, op) in [
                ("insert", Edit::Insert(place)),
                ("remove", Edit::Remove(place)),
            ] {
                case(run, out, op, &format!("vec.{name}.{pos}.4.v1"), &words)?;
                case(run, out, op, &format!("vec.{name}.{pos}.32.v1"), &wide)?;
            }
        }
        for (id, op) in [
            ("vec.clone.v1", Edit::Clone),
            ("vec.drain.v1", Edit::Drain),
            ("vec.splice-grow.v1", Edit::Grow),
            ("vec.splice-shrink.v1", Edit::Shrink),
        ] {
            case(run, out, op, id, &words)?;
        }
        Ok(())
    }
}
