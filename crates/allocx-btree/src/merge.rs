//! Decisions belong to the destination domain. No comparison, allocation or
//! destruction of user values is allowed between detachment and publication.

use crate::backend::Detached;
use allocx_core::{RawBuffer, Release, ReserveError};
use core::{cmp::Ordering, ptr::addr_of_mut};

#[repr(u8)]
#[derive(Clone, Copy)]
enum Step {
    Left,
    Right,
    Both,
}

pub(crate) struct Merge<'a, K, V, A: Release> {
    plan: RawBuffer<Step, &'a A>,
    conflicts: RawBuffer<(K, V), &'a A>,
    output: usize,
    cursor: usize,
    retired: usize,
}

impl<'a, K: Ord, V, A: Release> Merge<'a, K, V, A> {
    pub(crate) fn prepare<'b>(
        allocator: &'a A,
        left: impl ExactSizeIterator<Item = (&'b K, &'b V)>,
        right: impl ExactSizeIterator<Item = (&'b K, &'b V)>,
    ) -> Result<Self, ReserveError>
    where
        K: 'b,
        V: 'b,
    {
        let n = left.len();
        let m = right.len();
        let limit = n.checked_add(m).ok_or(ReserveError::CapacityOverflow)?;
        let mut plan = RawBuffer::<Step, _>::try_with_capacity(limit, allocator)?;
        let mut left = left.peekable();
        let mut right = right.peekable();
        let mut l = 0;
        let mut r = 0;
        let mut output = 0;
        while l < n || r < m {
            let step = match (left.peek(), right.peek()) {
                (Some((a, _)), Some((b, _))) => match a.cmp(b) {
                    Ordering::Less => Step::Left,
                    Ordering::Equal => Step::Both,
                    Ordering::Greater => Step::Right,
                },
                (Some(_), None) => Step::Left,
                (None, Some(_)) => Step::Right,
                (None, None) => return Err(ReserveError::CapacityOverflow),
            };
            if !matches!(step, Step::Right) {
                left.next();
                l += 1;
            }
            if !matches!(step, Step::Left) {
                right.next();
                r += 1;
            }
            if output == limit {
                return Err(ReserveError::CapacityOverflow);
            }
            // SAFETY: Each step advances at least one internal cursor, even
            // for inconsistent Ord. The first limit slots are writable and
            // this step was not written before.
            unsafe {
                plan.as_mut_ptr().add(output).write(step);
            }
            output += 1;
        }
        if l != n || r != m {
            return Err(ReserveError::CapacityOverflow);
        }
        let conflicts = RawBuffer::try_with_capacity(limit - output, allocator)?;
        Ok(Self {
            plan,
            conflicts,
            output,
            cursor: 0,
            retired: 0,
        })
    }

    pub(crate) fn len(&self) -> usize {
        self.output
    }

    pub(crate) fn take(
        &mut self,
        left: &mut impl Detached<K, V>,
        right: &mut impl Detached<K, V>,
    ) -> Option<(K, V)> {
        if self.cursor >= self.output {
            return None;
        }
        // SAFETY: Preparation initialized the complete decision prefix.
        let step = unsafe { self.plan.as_ptr().add(self.cursor).read() };
        self.cursor += 1;
        match step {
            Step::Left => left.take(),
            Step::Right => right.take(),
            Step::Both => {
                if self.retired >= self.conflicts.capacity() {
                    return None;
                }
                let (key, old) = left.take()?;
                let (unused, value) = right.take()?;
                // SAFETY: Each Both accounts for exactly one fewer output
                // than inputs, so its unique slot was reserved in prepare.
                unsafe {
                    self.conflicts
                        .as_mut_ptr()
                        .add(self.retired)
                        .write((unused, old));
                }
                self.retired += 1;
                Some((key, value))
            }
        }
    }

    pub(crate) fn discard(mut self) {
        // RawBuffer owns storage only. Move out and retire one field before
        // invoking its destructor, never create a tuple with drop glue:
        // on unwind the remaining fields leak but both buffers are released.
        for index in 0..self.retired {
            // SAFETY: Commit initialized precisely these pairs, and each
            // projection reads a distinct owned field exactly once.
            unsafe {
                let pair = self.conflicts.as_mut_ptr().add(index);
                drop(addr_of_mut!((*pair).0).read());
                drop(addr_of_mut!((*pair).1).read());
            }
        }
    }
}
