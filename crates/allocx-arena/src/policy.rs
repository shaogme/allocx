use allocx_core::AllocRequest;

/// A pure bump cursor. No candidate record is stored. Resize always uses
/// allocate/copy/release and a logical release never retreats a cursor.
#[derive(Clone, Copy, Debug, Default)]
pub struct Bump;

/// Allow same-offset resizes of the most recent live candidate, but retain
/// the consumed space on release. A trial miss uses disjoint replacement.
#[derive(Clone, Copy, Debug, Default)]
pub struct TailResize;

/// Also reclaim a matching candidate's space, including preceding padding,
/// on release. This is one step only: no older candidate is resurrected.
#[derive(Clone, Copy, Debug, Default)]
pub struct TailReclaim;

#[derive(Clone, Copy)]
pub struct Candidate {
    pub slot: usize,
    pub depth: usize,
    pub before: usize,
    pub start: usize,
    pub request: AllocRequest,
}

pub trait Slot: Default {
    fn get(&self) -> Option<Candidate>;

    fn set(&mut self, candidate: Option<Candidate>);
}

impl Slot for () {
    fn get(&self) -> Option<Candidate> {
        None
    }

    fn set(&mut self, _: Option<Candidate>) {}
}

impl Slot for Option<Candidate> {
    fn get(&self) -> Option<Candidate> {
        *self
    }

    fn set(&mut self, candidate: Option<Candidate>) {
        *self = candidate;
    }
}

// Keep every operation on the release path under library control. The
// private module prevents downstream implementations of the supertrait.
pub trait Sealed {
    type Storage: Slot;

    const TRACK: bool;
    const RECLAIM: bool;
}

/// Sealed, compile-time selection of [`Bump`], [`TailResize`] or
/// [`TailReclaim`]. Independent of chunk count and scope nesting.
pub trait TailPolicy: Sealed + Copy {}

impl Sealed for Bump {
    type Storage = ();

    const TRACK: bool = false;
    const RECLAIM: bool = false;
}

impl Sealed for TailResize {
    type Storage = Option<Candidate>;

    const TRACK: bool = true;
    const RECLAIM: bool = false;
}

impl Sealed for TailReclaim {
    type Storage = Option<Candidate>;

    const TRACK: bool = true;
    const RECLAIM: bool = true;
}

impl TailPolicy for Bump {}

impl TailPolicy for TailResize {}

impl TailPolicy for TailReclaim {}

pub(crate) struct Mark {
    #[cfg(feature = "diagnostic-events")]
    pub(crate) padding: Option<usize>,
    pub(crate) top: Option<usize>,
    pub(crate) cursor: usize,
    pub(crate) used: usize,
}

#[derive(Clone, Copy)]
pub(crate) struct Frame<'a> {
    depth: usize,
    mark: Option<&'a Mark>,
}

impl<'a> Frame<'a> {
    pub(crate) const fn root() -> Self {
        Self {
            depth: 0,
            mark: None,
        }
    }

    pub(crate) fn scoped(depth: usize, mark: &'a Mark) -> Self {
        Self {
            depth,
            mark: Some(mark),
        }
    }

    pub(crate) fn depth(self) -> usize {
        self.depth
    }

    pub(crate) fn floor(self, slot: usize) -> usize {
        self.mark
            .filter(|mark| mark.top == Some(slot))
            .map_or(0, |mark| mark.cursor)
    }
}
