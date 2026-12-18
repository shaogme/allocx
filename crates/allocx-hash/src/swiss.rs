use crate::backend::{Cursor, Hit, Query, Search};

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use allocx_simd::{Backend, Block16, Needles3};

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
    // Only a statically compiled SSE2 group changes the Hash implementation.
    // A merged runtime-dispatch feature must not affect this decision.
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    const VECTOR: bool = matches!(Block16::BACKEND, Backend::Sse2);
    #[cfg(not(all(feature = "simd", target_arch = "x86_64")))]
    const VECTOR: bool = false;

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

    #[inline]
    fn read(bytes: &[u8; WIDTH], tag: u8, reuse: bool) -> Self {
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if Self::VECTOR {
            if reuse {
                let [hit, empty, deleted] =
                    Block16::match3(bytes, Needles3([tag, EMPTY, DELETED])).0;
                return Self {
                    matches: hit.bits(),
                    empty: empty.bits(),
                    deleted: deleted.bits(),
                };
            }
            let [hit, empty] = Block16::match2(bytes, [tag, EMPTY]);
            return Self {
                matches: hit.bits(),
                empty: empty.bits(),
                deleted: 0,
            };
        }
        // Scalar probes keep the original three masks. The caller ignores
        // deleted unless reuse is enabled, so no conditional clear is needed.
        let _ = reuse;
        Self::scalar(bytes, tag)
    }

    // Read-only lookup uses neither an insertion position nor a tombstone mask.
    // Each bit i is set iff the corresponding byte is exactly equal; query.eq
    // may use this fact to borrow an initialized entry.
    #[inline]
    fn readonly(bytes: &[u8; WIDTH], tag: u8) -> Self {
        let mut matches = 0;
        let mut empty = 0;
        for (i, &byte) in bytes.iter().enumerate() {
            matches |= u16::from(byte == tag) << i;
            empty |= u16::from(byte == EMPTY) << i;
        }
        Self {
            matches,
            empty,
            deleted: 0,
        }
    }

    #[inline]
    fn empty(bytes: &[u8; WIDTH]) -> u16 {
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if Self::VECTOR {
            return Block16::match1(bytes, EMPTY).bits();
        }
        Self::scalar(bytes, 0).empty
    }

    // SAFETY invariant (SAFE-HASH → SAFE-SIMD): the pinned, concrete
    // Block16 implementation promises bit i iff bytes[i] == expected.
    // No user matcher or runtime dispatch participates. With bits != 0,
    // ctz is in 0..16 and the first set bit identifies that exact byte.
    // A seven-bit tag is live; neither vacancy sentinel can alias it.
    // The debug check is a tripwire, NOT the justification for live_pair.
    #[inline]
    fn lane(bytes: &[u8; WIDTH], bits: u16, expected: u8) -> usize {
        let lane = bits.trailing_zeros() as usize;
        debug_assert_eq!(bytes[lane], expected);
        lane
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
            let bits = Masks::read(bytes, Self::tag(hash), reuse_deleted);
            let mut matches = bits.matches;
            while matches != 0 {
                let slot = start + Masks::lane(bytes, matches, Self::tag(hash));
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
                free = Some(start + Masks::lane(bytes, bits.deleted, DELETED));
            }
            // EMPTY terminates only after *all* matches in this group.
            if bits.empty != 0 {
                if let Some(out) = vacant {
                    *out = free.unwrap_or(start + Masks::lane(bytes, bits.empty, EMPTY));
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
            let bits = if Masks::VECTOR {
                Masks::read(bytes, Self::tag(hash), false)
            } else {
                Masks::readonly(bytes, Self::tag(hash))
            };
            let mut matches = bits.matches;
            while matches != 0 {
                let slot = start + Masks::lane(bytes, matches, Self::tag(hash));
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
            let empty = Masks::empty(bytes);
            if empty != 0 {
                return start + Masks::lane(bytes, empty, EMPTY);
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

    #[inline]
    fn has_empty(group: &[u8; WIDTH]) -> bool {
        if Masks::VECTOR {
            return Masks::empty(group) != 0;
        }
        // Among valid controls only EMPTY has both top bits set.
        // DELETED has bit 6 clear; occupied tags have bit 7 clear.
        let bits = u128::from_ne_bytes(*group);
        bits & (bits << 1) & u128::from_ne_bytes([0x80; WIDTH]) != 0
    }

    // Removing entries never changes whether their group contains EMPTY:
    // an entry becomes EMPTY only if an EMPTY already exists, otherwise DELETED.
    pub(crate) fn removal(group: &[u8; WIDTH]) -> (u8, usize) {
        if Self::has_empty(group) {
            (EMPTY, 0)
        } else {
            (DELETED, 1)
        }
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
            let got = Masks::read(&bytes, tag, true);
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

#[cfg(test)]
#[test]
fn scalar_readonly_mask_identifies_the_exact_physical_lane() {
    // Every control value is exercised at both word boundaries and at every
    // physical lane, including EMPTY and DELETED in adjacent positions.
    for lane in 0..WIDTH {
        for value in 0..=u8::MAX {
            let tag = (value.rotate_left(3) ^ lane as u8) & 0x7f;
            let mut bytes = [tag ^ 1; WIDTH];
            bytes[(lane + 1) % WIDTH] = EMPTY;
            bytes[(lane + 2) % WIDTH] = DELETED;
            bytes[(lane + WIDTH - 1) % WIDTH] = tag;
            bytes[lane] = value;
            let full = Masks::scalar(&bytes, tag);
            let read = Masks::readonly(&bytes, tag);
            assert_eq!(read.matches, full.matches);
            assert_eq!(read.empty != 0, full.empty != 0);
        }
    }
}

#[cfg(test)]
#[test]
fn lookup_compares_later_half_even_when_first_half_contains_empty() {
    let tag = 37;
    let mut bytes = [EMPTY; WIDTH];
    for slot in [1, 5, 8, 15] {
        bytes[slot] = tag;
    }
    bytes[3] = DELETED;
    let mut visits = [0_usize; 4];
    let mut count = 0;
    let query = Query::new(
        |slot| {
            visits[count] = slot;
            count += 1;
            slot == 15
        },
        None,
    );
    let hit = Groups::lookup(&bytes, u64::from(tag) << 57, query).expect("last lane must match");
    assert_eq!(visits, [1, 5, 8, 15]);
    assert_eq!(hit.slot, 15);
}
