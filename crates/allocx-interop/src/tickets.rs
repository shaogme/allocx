use core::{alloc::Layout, cell::RefCell, mem, ptr::NonNull};

use allocx_core::{AllocError, LiveBlock};

enum Entry {
    Vacant,
    InFlight,
    Live(LiveBlock),
}

pub(crate) struct Tickets<const N: usize> {
    entries: [RefCell<Entry>; N],
}

// The slot is identified directly rather than by address, so a newly issued
// ticket can be published there even when its address changed.
pub(crate) struct Reservation<'a> {
    entry: &'a RefCell<Entry>,
    completion: Entry,
}

impl<const N: usize> Tickets<N> {
    pub(crate) const fn new() -> Self {
        Self {
            entries: [const { RefCell::new(Entry::Vacant) }; N],
        }
    }

    pub(crate) fn reserve(&self) -> Result<Reservation<'_>, AllocError> {
        let entry = self
            .entries
            .iter()
            .find(|entry| matches!(*entry.borrow(), Entry::Vacant))
            .ok_or_else(AllocError::metadata_exhausted)?;
        entry.replace(Entry::InFlight);
        Ok(Reservation::new(entry))
    }

    pub(crate) fn checkout(
        &self,
        pointer: NonNull<u8>,
        fitting: Layout,
    ) -> Option<(Reservation<'_>, LiveBlock)> {
        let entry = self.entries.iter().find(|entry| match &*entry.borrow() {
            Entry::Live(block) => {
                let original = block.request();
                let layout = original.layout();
                block.pointer().addr() == pointer.addr()
                    && fitting.align() == layout.align()
                    && (layout.size()..=block.granted_len()).contains(&fitting.size())
            }
            Entry::Vacant | Entry::InFlight => false,
        })?;
        // No external call or mutable borrow escapes lookup; in this local
        // table the found entry is still live and cannot be reused.
        if let Entry::Live(block) = entry.replace(Entry::InFlight) {
            Some((Reservation::new(entry), block))
        } else {
            None
        }
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.entries
            .iter()
            .all(|entry| matches!(*entry.borrow(), Entry::Vacant))
    }
}

impl<'a> Reservation<'a> {
    fn new(entry: &'a RefCell<Entry>) -> Self {
        Self {
            entry,
            completion: Entry::Vacant,
        }
    }

    pub(crate) fn publish(mut self, block: LiveBlock) {
        self.completion = Entry::Live(block);
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        // No callback or scan occurs here. The slot is InFlight until this
        // reservation ends and cannot have an outstanding RefCell borrow.
        self.entry
            .replace(mem::replace(&mut self.completion, Entry::Vacant));
    }
}
