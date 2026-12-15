//! Cache ownership transitions shared by native and model execution.

use core::sync::atomic::{AtomicUsize, Ordering};

pub(super) const FREE: usize = 0;
pub(super) const BINDING: usize = 1;
pub(super) const ACTIVE: usize = 2;
pub(super) const BUSY: usize = 3;
pub(super) const CLOSING: usize = 4;
pub(super) const DRAINING: usize = 5;
pub(super) const QUARANTINED: usize = 6;
pub(super) const EXHAUSTED: usize = 7;

#[cfg(feature = "managed-retire")]
pub(super) const READY: usize = 8;

#[cfg(feature = "managed-retire")]
pub(super) const CLAIMED: usize = 9;

const BITS: usize = 4;
pub(super) const MAX_TAG: usize = usize::MAX >> BITS;

pub(super) trait Word {
    fn read(&self, order: Ordering) -> usize;
    fn write(&self, value: usize, order: Ordering);
    fn cas(&self, old: usize, new: usize, order: Ordering) -> Result<usize, usize>;
}

impl Word for AtomicUsize {
    fn read(&self, order: Ordering) -> usize {
        self.load(order)
    }

    fn write(&self, value: usize, order: Ordering) {
        self.store(value, order);
    }

    fn cas(&self, old: usize, new: usize, order: Ordering) -> Result<usize, usize> {
        self.compare_exchange(old, new, order, Ordering::Acquire)
    }
}

#[cfg(test)]
impl Word for loom::sync::atomic::AtomicUsize {
    fn read(&self, order: Ordering) -> usize {
        self.load(order)
    }

    fn write(&self, value: usize, order: Ordering) {
        self.store(value, order);
    }

    fn cas(&self, old: usize, new: usize, order: Ordering) -> Result<usize, usize> {
        self.compare_exchange(old, new, order, Ordering::Acquire)
    }
}

// Every transition compares the phase AND the non-wrapping incarnation in one word.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) struct State(usize);

pub(super) struct Control<W>(W);

impl State {
    pub(super) const fn free(tag: usize) -> Self {
        Self(tag << BITS)
    }

    pub(super) const fn tag(self) -> usize {
        self.0 >> BITS
    }

    pub(super) const fn phase(self) -> usize {
        self.0 & ((1 << BITS) - 1)
    }

    pub(super) const fn at(self, phase: usize) -> Self {
        Self((self.tag() << BITS) | phase)
    }

    pub(super) fn next(self, stride: usize) -> Self {
        match self.tag().checked_add(stride) {
            Some(tag) if tag <= MAX_TAG => Self::free(tag),
            _ => self.at(EXHAUSTED),
        }
    }
}

impl<W: Word> Control<W> {
    pub(super) const fn new(value: W) -> Self {
        Self(value)
    }

    pub(super) fn load(&self) -> State {
        State(self.0.read(Ordering::Acquire))
    }

    pub(super) fn claim(&self, state: State, new_phase: usize) -> bool {
        self.0
            .cas(state.0, state.at(new_phase).0, Ordering::AcqRel)
            .is_ok()
    }

    // Only a party that has exclusive rights over this state may publish a successor.
    pub(super) fn publish(&self, state: State) {
        self.0.write(state.0, Ordering::Release);
    }
}

#[cfg(test)]
mod tests {
    use super::{ACTIVE, BUSY, CLOSING, Control, EXHAUSTED, MAX_TAG, State};
    use core::sync::atomic::AtomicUsize;

    #[test]
    fn old_incarnation_cannot_claim_or_wrap() {
        let cell = Control::new(AtomicUsize::new(0));
        let old = State::free(2).at(ACTIVE);
        cell.publish(old);
        assert!(cell.claim(old, BUSY));
        assert!(!cell.claim(old, CLOSING));
        cell.publish(old);
        assert!(cell.claim(old, CLOSING));
        cell.publish(old.next(3).at(ACTIVE));
        assert!(!cell.claim(old, CLOSING));
        assert_eq!(cell.load().tag(), 5);
        assert_eq!(State::free(MAX_TAG).next(1).phase(), EXHAUSTED);
    }
}
