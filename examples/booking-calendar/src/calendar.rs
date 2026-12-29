use allocx::{
    arena::{Arena, Bump},
    buffer::BufferSource,
    core::{AllocRequest, Release},
    rangemap::{EditCause, RangeMap},
};
use std::{
    alloc::Layout,
    io::{self, Write},
    mem::MaybeUninit,
    ops::Range,
};

#[cfg(test)]
use allocx::core::{AllocError, ReserveError};
#[cfg(test)]
use allocx_testkit::FaultInjectingAllocator;
#[cfg(test)]
use std::num::NonZeroUsize;

const DAY: u16 = 1440;

#[derive(Debug, PartialEq, Eq)]
enum Edit {
    Assign(Range<u16>, u8),
    Erase(Range<u16>),
}

#[repr(align(64))]
struct Region([MaybeUninit<u8>; 32768]);

struct Calendar<A: Release> {
    bookings: RangeMap<u16, u8, A>,
}

impl Edit {
    fn range(lo: &str, hi: &str) -> Option<Range<u16>> {
        let (lo, hi) = (lo.parse().ok()?, hi.parse().ok()?);
        (lo <= DAY && hi <= DAY).then_some(lo..hi)
    }

    fn parse(line: &str) -> Option<Self> {
        let mut parts = line.split_ascii_whitespace();
        let op = parts.next()?;
        let range = Self::range(parts.next()?, parts.next()?)?;
        let edit = match op {
            "assign" => {
                let [id] = parts.next()?.as_bytes() else {
                    return None;
                };
                if !id.is_ascii_uppercase() {
                    return None;
                }
                Self::Assign(range, *id)
            }
            "erase" => Self::Erase(range),
            _ => return None,
        };
        parts.next().is_none().then_some(edit)
    }
}

impl<A: Release> Calendar<A> {
    fn new(allocator: A) -> Self {
        Self {
            bookings: RangeMap::new_in(allocator),
        }
    }

    fn apply(&mut self, edit: Edit) -> Result<(), (EditCause, Edit)> {
        match edit {
            Edit::Assign(range, id) => self.bookings.try_assign(range, id).map_err(|e| {
                let cause = e.cause();
                let (r, v) = e.into_input();
                (cause, Edit::Assign(r, v))
            }),
            Edit::Erase(range) => self
                .bookings
                .try_erase(range)
                .map_err(|e| (e.cause(), Edit::Erase(e.into_input()))),
        }
    }

    fn show(&self, out: &mut impl Write) -> io::Result<()> {
        for seg in self.bookings.segments() {
            writeln!(
                out,
                "booking {}..{} {}",
                seg.start,
                seg.end_exclusive,
                char::from(*seg.value)
            )?;
        }
        let stop = 60;
        for gap in self
            .bookings
            .gaps_within(&0..&stop)
            .map_err(|_| io::Error::other("invalid query window"))?
        {
            writeln!(out, "gap {}..{} (window=0..60)", gap.start, gap.end)?;
        }
        match self.bookings.value_at(&stop) {
            Some(id) => writeln!(out, "at 60 {}", char::from(*id)),
            None => writeln!(out, "at 60 free"),
        }
    }

    fn replay(&mut self, input: &str, out: &mut impl Write) -> io::Result<()> {
        for (i, line) in input.lines().enumerate() {
            if line.trim().is_empty() {
                continue;
            }
            let edit = Edit::parse(line)
                .ok_or_else(|| io::Error::other(format!("line {}: invalid command", i + 1)))?;
            if let Err((cause, returned)) = self.apply(edit) {
                self.show(out)?;
                return Err(io::Error::other(format!(
                    "line {}: {cause:?}; returned {returned:?}",
                    i + 1
                )));
            }
        }
        self.show(out)
    }
}

pub(crate) struct Day;

impl Day {
    pub(crate) fn run(input: &str, out: &mut impl Write) -> io::Result<()> {
        let mut region = Region([MaybeUninit::uninit(); 32768]);
        let layout = Layout::from_size_align(region.0.len(), 64).map_err(io::Error::other)?;
        let request = AllocRequest::try_new(layout).map_err(io::Error::other)?;
        let arena = Arena::try_new_in(BufferSource::new(&mut region.0), request, Bump)
            .map_err(|_| io::Error::other("calendar region unavailable"))?;
        let mut calendar = Calendar::new(&arena);
        calendar.replay(input, out)
    }
}

#[cfg(test)]
#[repr(align(64))]
struct Memory<const N: usize>([MaybeUninit<u8>; N]);

#[cfg(test)]
impl<const N: usize> Memory<N> {
    fn arena(&mut self) -> Arena<BufferSource<'_>, Bump> {
        let layout = Layout::from_size_align(N, 64).expect("aligned layout");
        let req = AllocRequest::try_new(layout).expect("nonempty");
        Arena::try_new_in(BufferSource::new(&mut self.0), req, Bump)
            .ok()
            .expect("memory")
    }
}

#[cfg(test)]
fn segments<A: Release>(calendar: &Calendar<A>) -> Vec<(Range<u16>, u8)> {
    calendar
        .bookings
        .segments()
        .map(|s| (*s.start..*s.end_exclusive, *s.value))
        .collect()
}

#[test]
fn replay_matches_an_independent_minute_oracle_after_each_edit() {
    let mut mem = Memory([MaybeUninit::uninit(); 8192]);
    let arena = mem.arena();
    let mut calendar = Calendar::new(&arena);
    let mut points = [None; 61];
    for line in include_str!("../fixtures/edits.txt").lines() {
        let edit = Edit::parse(line).expect("valid");
        let (r, v) = match &edit {
            Edit::Assign(r, v) => (r, Some(*v)),
            Edit::Erase(r) => (r, None),
        };
        points[usize::from(r.start)..usize::from(r.end)].fill(v);
        calendar.apply(edit).expect("room");
        let mut expected = Vec::new();
        let mut begin = 0;
        while begin < points.len() {
            let mut end = begin + 1;
            while end < points.len() && points[end] == points[begin] {
                end += 1;
            }
            if let Some(v) = points[begin] {
                expected.push((begin as u16..end as u16, v));
            }
            begin = end;
        }
        assert_eq!(segments(&calendar), expected);
        for (p, v) in points.iter().enumerate() {
            assert_eq!(calendar.bookings.value_at(&(p as u16)), v.as_ref());
        }
    }
}

#[cfg(test)]
fn attempt(size: u16, fail: Option<NonZeroUsize>) -> (usize, usize) {
    let mut mem = Memory([MaybeUninit::uninit(); 32768]);
    let arena = mem.arena();
    let faults = FaultInjectingAllocator::new(&arena, fail);
    let mut calendar = Calendar::new(&faults);
    for n in 0..size {
        calendar
            .apply(Edit::Assign(n * 4..n * 4 + 3, b'A'))
            .expect("fixture");
    }
    let before = segments(&calendar);
    let entry = faults.requests_seen();
    let result = calendar.apply(Edit::Assign(1..2, b'B'));
    if fail.is_some() {
        assert_eq!(
            result,
            Err((
                EditCause::Reserve(ReserveError::Alloc(AllocError::exhausted())),
                Edit::Assign(1..2, b'B')
            ))
        );
        assert_eq!(segments(&calendar), before);
    } else {
        result.expect("unrestricted baseline");
    }
    (entry, faults.requests_seen())
}

#[test]
fn each_measured_allocation_during_a_split_can_fail_without_partial_edits() {
    for n in 1..=200 {
        let (before, after) = attempt(n, None);
        if before < after {
            for k in before + 1..=after {
                attempt(n, NonZeroUsize::new(k));
            }
            return;
        }
    }
    panic!("fixture did not exercise an allocating split");
}

#[test]
fn tiny_real_bump_returns_exhaustion_without_fallback() {
    let mut mem = Memory([MaybeUninit::uninit(); 32]);
    let arena = mem.arena();
    let mut calendar = Calendar::new(&arena);
    assert_eq!(
        calendar.apply(Edit::Assign(0..1, b'A')),
        Err((
            EditCause::Reserve(ReserveError::Alloc(AllocError::exhausted())),
            Edit::Assign(0..1, b'A')
        ))
    );
    assert!(calendar.bookings.is_empty());
}
