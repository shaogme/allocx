//! Traversals over published physical slots. Swiss retain may erase the
//! current slot without moving any future slot; Chained uses a revisiting cursor.
use allocx_core::{BudgetPort, Rebuild, Release};

use crate::{
    backend::{Backend, Cursor, Hit},
    storage::Table,
    swiss::Groups,
};

#[cfg(feature = "tpht-chained")]
use crate::tpht::Chains;

pub(super) struct Traversal;

impl Traversal {
    pub(super) fn retain_swiss<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>>(
        table: &mut Table<K, V, A, B, P>,
        mut keep: impl FnMut(&K, &mut V) -> bool,
    ) {
        // Derive the representation from the sealed backend, not from caller data.
        assert_eq!(B::SLACK, 0);
        if table.raw.len == 0 {
            return;
        }
        let groups = table.raw.geometry.slots() / 16;
        for index in 0..groups {
            // Copy the controls: no slice into the allocation spans a callback
            // or edit. Swiss erase changes *only* the just-consumed slot.
            let group = table.raw.meta().as_chunks::<16>().0[index];
            let (marker, debt) = Groups::removal(&group);
            for lane in Groups::live_indices(&group) {
                let slot = index * 16 + lane;
                // SAFETY: Each lane is an exact live tag in this group. Earlier
                // erases never relocate entries; keep cannot change structure.
                let retained = unsafe {
                    keep(
                        &*table.raw.keys().as_ptr().add(slot),
                        &mut *table.raw.values.as_ptr().add(slot),
                    )
                };
                if !retained {
                    // Publish each individual erase before dropping its value;
                    // no delayed accounting or plan survives an unwinding callback.
                    table.raw.meta_mut()[slot] = marker;
                    table.raw.debris += debt;
                    table.raw.len -= 1;
                    // SAFETY: The previously live pair has just been retired.
                    drop(unsafe { table.raw.read(slot) });
                }
            }
        }
    }

    pub(super) fn cursor_hit<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>>(
        table: &Table<K, V, A, B, P>,
        cursor: &mut Cursor,
    ) -> Option<Hit> {
        let g = table.raw.geometry;
        #[cfg(feature = "tpht-chained")]
        if g.heads() != 0 {
            return Chains::scan(table.raw.meta(), g, cursor);
        }
        Groups::scan(&table.raw.meta()[..g.slots()], cursor)
    }

    pub(super) fn keep<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>>(
        _table: &Table<K, V, A, B, P>,
        cursor: &mut Cursor,
        hit: Hit,
    ) {
        #[cfg(feature = "tpht-chained")]
        if _table.raw.geometry.heads() != 0 {
            Chains::advance(cursor, hit);
        }
        #[cfg(not(feature = "tpht-chained"))]
        let _ = (cursor, hit);
    }

    // Caller must provide a hit on this table, without intervening edits.
    pub(super) unsafe fn remove<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>>(
        table: &mut Table<K, V, A, B, P>,
        hit: Hit,
    ) -> (K, V) {
        let tail = table.raw.erase(hit);
        // SAFETY: hit and the replacement tail both referred to initialized
        // slots before metadata was updated. No callback can observe the move.
        unsafe {
            let pair = table.raw.read(hit.slot);
            if tail != hit.slot {
                table.raw.write(hit.slot, table.raw.read(tail));
            }
            pair
        }
    }

    // Only the consuming iterator may call this. Its remaining entries are
    // visited by physical occupancy and the table must never again be probed.
    pub(super) unsafe fn consume<K, V, A: Release, B: Backend<K>, P: BudgetPort<Rebuild>>(
        table: &mut Table<K, V, A, B, P>,
        cursor: &mut usize,
    ) -> Option<(K, V)> {
        let slot = (*cursor..table.raw.geometry.slots()).find(|&i| table.raw.live(i))?;
        *cursor = slot + 1;
        table.raw.retire(slot);
        // SAFETY: One occupied slot was retired and will not be revisited.
        Some(unsafe { table.raw.read(slot) })
    }
}
