use crate::backend::{Cursor, Hit, Query, Search};

#[cfg(all(
    feature = "simd",
    target_arch = "x86_64",
    target_feature = "sse2",
    not(miri)
))]
use core::arch::x86_64::{_mm_cmpeq_epi8, _mm_loadu_si128, _mm_movemask_epi8, _mm_set1_epi8};

const WIDTH: usize = 16;
const EMPTY: u8 = 0xff;
const DELETED: u8 = 0x80;

pub(crate) struct Groups;

struct Masks {
    matches: u16,
    empty: u16,
    deleted: u16,
}

impl Masks {
    #[cfg(any(
        test,
        not(all(
            feature = "simd",
            target_arch = "x86_64",
            target_feature = "sse2",
            not(miri)
        ))
    ))]
    #[inline]
    fn scalar(bytes: &[u8; WIDTH], tag: u8) -> Self {
        let mut matches = 0;
        let mut empty = 0;
        let mut deleted = 0;
        for (i, &byte) in bytes.iter().enumerate() {
            matches |= u16::from(byte == tag) << i;
            empty |= u16::from(byte == EMPTY) << i;
            deleted |= u16::from(byte == DELETED) << i;
        }
        Self {
            matches,
            empty,
            deleted,
        }
    }

    #[cfg(all(
        feature = "simd",
        target_arch = "x86_64",
        target_feature = "sse2",
        not(miri)
    ))]
    #[inline]
    fn read(bytes: &[u8; WIDTH], tag: u8) -> Self {
        // SAFETY: Fixed, complete unaligned group, with SSE2 enabled for this target.
        unsafe {
            let data = _mm_loadu_si128(bytes.as_ptr().cast());
            let mask = |byte: u8| {
                _mm_movemask_epi8(_mm_cmpeq_epi8(data, _mm_set1_epi8(byte as i8))) as u16
            };
            Self {
                matches: mask(tag),
                empty: mask(EMPTY),
                deleted: mask(DELETED),
            }
        }
    }

    #[cfg(not(all(
        feature = "simd",
        target_arch = "x86_64",
        target_feature = "sse2",
        not(miri)
    )))]
    #[inline]
    fn read(bytes: &[u8; WIDTH], tag: u8) -> Self {
        Self::scalar(bytes, tag)
    }
}

impl Groups {
    pub(crate) const FULL_MASK: u64 = {
        assert!(DELETED == 0x80);
        u64::from_le_bytes([DELETED; 8])
    };

    // Each Swiss group contains two whole words. A live tag has its high
    // bit clear; little-endian decoding keeps physical slot order on all targets.
    pub(crate) fn live_mask(bytes: [u8; 8]) -> u64 {
        !u64::from_le_bytes(bytes) & Self::FULL_MASK
    }

    pub(crate) fn reset(ctrl: &mut [u8]) {
        ctrl.fill(EMPTY);
    }

    // The same frozen walk serves planning and commit. Every complete
    // word yields unique slots in address order. For each word, 8*word + lane
    // is bounded by ctrl.len() - 1, even with overflow checks enabled.
    pub(crate) fn live_indices(ctrl: &[u8]) -> impl Iterator<Item = usize> + Clone {
        use core::iter::from_fn;

        let (words, tail) = ctrl.as_chunks::<8>();
        assert!(tail.is_empty());
        words.iter().enumerate().flat_map(|(word, &bytes)| {
            let mut bits = Self::live_mask(bytes);
            from_fn(move || {
                if bits == 0 {
                    return None;
                }
                let lane = bits.trailing_zeros() as usize / 8;
                bits &= bits.wrapping_sub(1);
                Some(word * 8 + lane)
            })
        })
    }

    pub(crate) fn live(ctrl: &[u8], slot: usize) -> bool {
        ctrl[slot] < DELETED
    }

    pub(crate) fn reuses(ctrl: &[u8], slot: usize) -> bool {
        ctrl[slot] == DELETED
    }

    fn tag(hash: u64) -> u8 {
        (hash >> 57) as u8
    }

    // One bounded triangular walk for all three intents. The table geometry
    // has a nonzero power-of-two number of complete groups.
    #[inline]
    fn walk(ctrl: &[u8], hash: u64) -> impl Iterator<Item = (usize, &[u8; WIDTH])> {
        let (groups, rest) = ctrl.as_chunks::<WIDTH>();
        assert!(rest.is_empty());
        let count = groups.len();
        let mask = count - 1;
        let mut group = hash as usize & mask;
        (0..count).map(move |step| {
            let current = group;
            group = (group + step + 1) & mask;
            (current * WIDTH, &groups[current])
        })
    }

    #[inline]
    fn search(
        ctrl: &[u8],
        hash: u64,
        mut query: Query<'_, impl FnMut(usize) -> bool>,
        vacant: Option<&mut usize>,
        reuse_deleted: bool,
    ) -> Option<Hit> {
        let mut free = None;
        for (start, bytes) in Self::walk(ctrl, hash) {
            query.group();
            let bits = Masks::read(bytes, Self::tag(hash));
            let mut matches = bits.matches;
            while matches != 0 {
                let slot = start + matches.trailing_zeros() as usize;
                if query.eq(slot) {
                    return Some(Hit {
                        slot,
                        #[cfg(feature = "tpht-chained")]
                        edge: 0,
                    });
                }
                matches &= matches - 1;
            }
            if reuse_deleted && free.is_none() && bits.deleted != 0 {
                free = Some(start + bits.deleted.trailing_zeros() as usize);
            }
            // EMPTY terminates only after *all* matches in this group.
            if bits.empty != 0 {
                if let Some(out) = vacant {
                    *out = free.unwrap_or(start + bits.empty.trailing_zeros() as usize);
                }
                return None;
            }
        }
        panic!("Swiss occupancy invariant violated")
    }

    #[inline]
    pub(crate) fn lookup(
        ctrl: &[u8],
        hash: u64,
        mut query: Query<'_, impl FnMut(usize) -> bool>,
    ) -> Option<Hit> {
        let mut walk = Self::walk(ctrl, hash);
        // No insertion state here. The callback may rely on this exact tag
        // match: only live lanes have their high bit clear. Check every
        // candidate before EMPTY; an empty lane need not be the last lane.
        let probe = |(start, bytes)| {
            query.group();
            let bits = Masks::read(bytes, Self::tag(hash));
            let mut matches = bits.matches;
            while matches != 0 {
                let slot = start + matches.trailing_zeros() as usize;
                if query.eq(slot) {
                    return Some(Some(Hit {
                        slot,
                        #[cfg(feature = "tpht-chained")]
                        edge: 0,
                    }));
                }
                matches &= matches - 1;
            }
            (bits.empty != 0).then_some(None)
        };
        walk.find_map(probe)
            .expect("Swiss occupancy invariant violated")
    }

    #[inline]
    pub(crate) fn find(
        ctrl: &[u8],
        hash: u64,
        query: Query<'_, impl FnMut(usize) -> bool>,
    ) -> Search {
        Self::insertion(ctrl, hash, query, true)
    }

    #[inline]
    pub(crate) fn insertion(
        ctrl: &[u8],
        hash: u64,
        query: Query<'_, impl FnMut(usize) -> bool>,
        reuse_deleted: bool,
    ) -> Search {
        let mut slot = 0;
        match Self::search(ctrl, hash, query, Some(&mut slot), reuse_deleted) {
            Some(hit) => Search::Occupied(hit),
            None => Search::Vacant(slot),
        }
    }

    // Consecutive source slots often share a home. The clone may have a
    // different builder and geometry; validate both the home and vacancy.
    #[inline]
    pub(crate) fn clone_vacancy(ctrl: &[u8], hash: u64, hint: usize) -> usize {
        let (home, group) = Self::walk(ctrl, hash).next().expect("nonempty table");
        if hint & !(WIDTH - 1) == home && group[hint % WIDTH] == EMPTY {
            return hint;
        }
        Self::fresh_vacancy(ctrl, hash)
    }

    // Fresh, tombstone-free destination. No key comparisons or payload
    // reads: during migration the marked slots are not yet initialized.
    #[inline]
    pub(crate) fn fresh_vacancy(ctrl: &[u8], hash: u64) -> usize {
        for (start, bytes) in Self::walk(ctrl, hash) {
            let empty = Masks::read(bytes, 0).empty;
            if empty != 0 {
                return start + empty.trailing_zeros() as usize;
            }
        }
        panic!("Swiss occupancy invariant violated")
    }

    // A new migration destination contains only live tags and EMPTY.
    // It is not searchable: claiming a slot does not initialize its value.
    #[inline]
    pub(crate) fn plan_slot(ctrl: &mut [u8], hash: u64) -> usize {
        let slot = Self::fresh_vacancy(ctrl, hash);
        ctrl[slot] = Self::tag(hash);
        slot
    }

    pub(crate) fn place(ctrl: &mut [u8], slot: usize, hash: u64, deleted: &mut usize) {
        if ctrl[slot] == DELETED {
            *deleted -= 1;
        }
        ctrl[slot] = Self::tag(hash);
    }

    #[cfg(all(
        feature = "simd",
        target_arch = "x86_64",
        target_feature = "sse2",
        not(miri)
    ))]
    #[inline]
    fn has_empty(group: &[u8; WIDTH]) -> bool {
        Masks::read(group, 0).empty != 0
    }

    #[cfg(not(all(
        feature = "simd",
        target_arch = "x86_64",
        target_feature = "sse2",
        not(miri)
    )))]
    #[inline]
    fn has_empty(group: &[u8; WIDTH]) -> bool {
        // Among valid controls only EMPTY has both top bits set.
        // DELETED has bit 6 clear; occupied tags have bit 7 clear.
        let bits = u128::from_ne_bytes(*group);
        bits & (bits << 1) & u128::from_ne_bytes([0x80; WIDTH]) != 0
    }

    pub(crate) fn erase(ctrl: &mut [u8], slot: usize, deleted: &mut usize) {
        let group = &ctrl.as_chunks::<WIDTH>().0[slot / WIDTH];
        // Fixed group boundaries: a group containing EMPTY has never been full
        // since the last rebuild. No lookup relies on probing beyond it.
        if Self::has_empty(group) {
            ctrl[slot] = EMPTY;
        } else {
            ctrl[slot] = DELETED;
            *deleted += 1;
        }
    }

    pub(crate) fn scan(ctrl: &[u8], cursor: &mut Cursor) -> Option<Hit> {
        let slot = (cursor.slot..ctrl.len()).find(|&i| Self::live(ctrl, i))?;
        cursor.slot = slot + 1;
        Some(Hit {
            slot,
            #[cfg(feature = "tpht-chained")]
            edge: 0,
        })
    }
}

#[cfg(test)]
#[test]
fn transposed_group_masks_match_scalar() {
    for step in 0..256 {
        let mut bytes = [0u8; WIDTH];
        for (i, b) in bytes.iter_mut().enumerate() {
            *b = match (step + i * 7) % 5 {
                0 => EMPTY,
                1 => DELETED,
                _ => ((step * i) % 128) as u8,
            };
        }
        for tag in 0..128 {
            let got = Masks::read(&bytes, tag);
            let want = Masks::scalar(&bytes, tag);
            assert_eq!(got.matches, want.matches);
            assert_eq!(got.empty, want.empty);
            assert_eq!(got.deleted, want.deleted);
        }
    }
}

#[cfg(test)]
#[test]
fn erase_only_reuses_empty_in_its_own_group() {
    let mut controls = [EMPTY; WIDTH * 3];
    for lane in 0..WIDTH {
        for byte in (0..=127).chain([DELETED, EMPTY]) {
            controls[WIDTH..2 * WIDTH].fill(127);
            controls[WIDTH + lane] = byte;
            let slot = WIDTH + (lane + 1) % WIDTH;
            let mut before = controls;
            let mut deleted = usize::from(byte == DELETED);
            Groups::erase(&mut controls, slot, &mut deleted);
            before[slot] = if byte == EMPTY { EMPTY } else { DELETED };
            assert_eq!(controls, before);
            assert_eq!(
                deleted,
                usize::from(byte == DELETED) + usize::from(byte != EMPTY)
            );
        }
    }
}

#[cfg(test)]
#[test]
fn migration_walk_preserves_physical_order() {
    let mut ctrl = [EMPTY; 3 * WIDTH];
    for pattern in 0..=u8::MAX {
        for (i, b) in ctrl.iter_mut().enumerate() {
            *b = match i / 8 {
                0 | 3 => EMPTY,
                2 => DELETED,
                _ if pattern & (1 << (i % 8)) != 0 => (i * 17 % 128) as u8,
                _ if i % 2 == 0 => EMPTY,
                _ => DELETED,
            };
        }
        let walk = Groups::live_indices(&ctrl);
        let expected = (0..ctrl.len()).filter(|&i| Groups::live(&ctrl, i));
        assert!(walk.clone().eq(expected.clone()));
        assert!(walk.eq(expected));
    }
}

#[cfg(test)]
#[test]
fn migration_claims_the_first_empty_without_changing_placement() {
    let mut ctrl = [EMPTY; 4 * WIDTH];
    let mut reference = ctrl;
    let mut deleted = 0;
    for i in 0..56_u64 {
        let hash = ((i * 33) << 57) | 3;
        let slot = Groups::fresh_vacancy(&reference, hash);
        assert_eq!(Groups::plan_slot(&mut ctrl, hash), slot);
        Groups::place(&mut reference, slot, hash, &mut deleted);
        assert_eq!(ctrl, reference);
    }
}
