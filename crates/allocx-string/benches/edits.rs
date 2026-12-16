//! Index selection and prefill are not timed. Repeated UTF-8 edits start at
//! the original middle boundary; the model comes from slicing the input once.

use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

use allocx_bench::{Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_core::Release;
use allocx_string::String as Text;

use super::{storage::Meter, suite::Run};

const COUNT: usize = 16;
const INSERT: &str = "🦀";

#[derive(Clone, Copy)]
pub(super) enum Edit {
    Insert,
    Remove,
    Clone,
}

trait Editable: AsRef<str> + Sized {
    fn insert_scalar(&mut self, at: usize);

    fn remove_scalar(&mut self, at: usize) -> char;

    fn duplicate(&self) -> Self;
}

impl Editable for String {
    fn insert_scalar(&mut self, at: usize) {
        self.insert_str(at, INSERT);
    }

    fn remove_scalar(&mut self, at: usize) -> char {
        self.remove(at)
    }

    fn duplicate(&self) -> Self {
        self.clone()
    }
}

impl<A: Release + Clone> Editable for Text<A> {
    fn insert_scalar(&mut self, at: usize) {
        self.try_insert_str(at, INSERT).expect("valid insertion");
    }

    fn remove_scalar(&mut self, at: usize) -> char {
        self.remove(at).expect("valid removal")
    }

    fn duplicate(&self) -> Self {
        self.try_clone().expect("deep copy")
    }
}

struct Prepared<'a> {
    edit: Edit,
    source: &'a str,
    at: usize,
    capacity: usize,
    expected: String,
    removed: [char; COUNT],
}

impl Prepared<'_> {
    fn new<'a>(edit: Edit, run: &'a Run<'_>) -> Prepared<'a> {
        let source = run.text();
        let mut positions = source.char_indices().skip(run.items() as usize / 2);
        let (at, _) = positions.next().expect("middle UTF-8 boundary");
        let (end, _) = positions.nth(COUNT - 1).expect("trailing boundary");
        let (prefix, rest) = source.split_at(at);
        let mut removed = ['\0'; COUNT];
        let expected = match edit {
            Edit::Insert => [prefix, &INSERT.repeat(COUNT), rest].concat(),
            Edit::Remove => {
                for (slot, c) in removed.iter_mut().zip(source[at..end].chars()) {
                    *slot = c;
                }
                let suffix = &source[end..];
                [prefix, suffix].concat()
            }
            Edit::Clone => source.to_owned(),
        };
        let capacity = expected.len().max(source.len());
        Prepared {
            edit,
            source,
            at,
            capacity,
            expected,
            removed,
        }
    }

    fn candidate<A: Release>(&self, owner: A) -> Text<A> {
        let mut value = Text::try_with_capacity_in(self.capacity, owner).expect("capacity");
        value.try_push_str(self.source).expect("prefill");
        value
    }

    fn reference(&self) -> String {
        let mut value = String::with_capacity(self.capacity);
        value.push_str(self.source);
        value
    }

    fn datum(&self, result: &str, removed: &[char; COUNT]) -> Datum {
        let digest = removed.iter().fold(Run::tag(result.as_bytes()), |d, &c| {
            d.rotate_left(9) ^ c as u64
        });
        Datum {
            digest,
            units_per_iter: if matches!(self.edit, Edit::Clone) {
                1
            } else {
                COUNT as u64
            },
        }
    }

    fn samples<W: Editable>(
        &self,
        n: usize,
        fresh: impl Fn() -> W,
        verify: bool,
    ) -> Result<(Datum, Duration)> {
        let mut elapsed = Duration::ZERO;
        let mut last = None;
        for _ in 0..n {
            let mut text = black_box(fresh());
            let mut removed = ['\0'; COUNT];
            let mut copy = None;
            let start = Instant::now();
            match self.edit {
                Edit::Insert => {
                    for _ in 0..COUNT {
                        text.insert_scalar(self.at);
                    }
                }
                Edit::Remove => {
                    for slot in &mut removed {
                        *slot = text.remove_scalar(self.at);
                    }
                }
                Edit::Clone => copy = Some(text.duplicate()),
            }
            black_box((&text, &copy));
            black_box(&removed);
            elapsed += start.elapsed();

            let result = copy.as_ref().unwrap_or(&text).as_ref();
            if verify {
                Run::ensure(
                    result == self.expected && removed == self.removed,
                    "UTF-8 edit content differs from slice model",
                )?;
                if matches!(self.edit, Edit::Clone) {
                    Run::ensure(
                        text.as_ref() == self.source && result.as_ptr() != text.as_ref().as_ptr(),
                        "clone changed source or reused live block",
                    )?;
                }
            }
            last = Some(black_box(self.datum(result, &removed)));
        }
        Ok((
            last.ok_or_else(|| Error::other("empty edit batch"))?,
            elapsed,
        ))
    }

    fn execute(&self, run: &Run<'_>, out: &mut Output, id: &str, description: &str) -> Result<()> {
        let setup = format!(
            "{description}; fresh byte capacity {}; prefill, digest and drop excluded",
            self.capacity
        );
        let work = Workload {
            id,
            seed: run.seed(),
            lane: Stage::Timing,
            items: run.items(),
            unit: "operation",
            expected: self.datum(&self.expected, &self.removed),
            comparison: Comparison::Paired("std-allocate-copy-release"),
            allocator: "System default helper",
            trace_digest: run.trace(id, self.source.as_bytes()),
            setup: &setup,
        };
        match run.stage() {
            Stage::Plan => out.plan(run.config(), &work)?,
            Stage::Verify => {
                self.samples(1, || self.reference(), true)?;
                let (checked, _) = self.samples(1, || self.candidate(HostSystem), true)?;
                let meter = Meter::<HostSystem>::new(false, self.capacity);
                self.samples(1, || self.candidate(&meter), true)?;
                meter.released(0)?;
                out.check(&work, checked)?;
            }
            Stage::Timing => out.execute_timed(
                run.config(),
                &work,
                |n| self.samples(n, || self.reference(), false),
                |n| self.samples(n, || self.candidate(HostSystem), false),
            )?,
            _ => {}
        }
        Ok(())
    }
}

impl Edit {
    fn label(self) -> (&'static str, &'static str) {
        match self {
            Self::Insert => (
                "string.utf8.insert.v1",
                "insert 16 four-byte scalars at fixed middle boundary",
            ),
            Self::Remove => (
                "string.utf8.remove.v1",
                "remove 16 successive scalars at fixed middle boundary",
            ),
            Self::Clone => ("string.utf8.clone.v1", "deep copy including allocation"),
        }
    }

    pub(super) fn run(run: &Run<'_>, out: &mut Output) -> Result<()> {
        for edit in [Self::Insert, Self::Remove, Self::Clone] {
            let (id, description) = edit.label();
            Prepared::new(edit, run).execute(run, out, id, description)?;
        }
        Ok(())
    }
}
