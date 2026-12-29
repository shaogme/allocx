use crate::backend::{Cursor, Geometry, Hit, Query, Search};

const END: u8 = 254;
const SPILL: u8 = 255;
const UNLINKED: usize = usize::MAX;

struct Candidate {
    first: usize,
    available: usize,
    code: u8,
}

pub(crate) struct Chains;

impl Chains {
    fn bitmap(g: Geometry) -> usize {
        g.slots() + g.heads()
    }

    fn flags(g: Geometry) -> usize {
        Self::bitmap(g) + g.slots().div_ceil(8)
    }

    fn bit(meta: &[u8], start: usize, slot: usize) -> bool {
        meta[start + slot / 8] & (1 << (slot % 8)) != 0
    }

    fn set_bit(meta: &mut [u8], start: usize, slot: usize, value: bool) {
        let byte = &mut meta[start + slot / 8];
        let bit = 1 << (slot % 8);
        if value {
            *byte |= bit;
        } else {
            *byte &= !bit;
        }
    }

    pub(crate) fn reset(meta: &mut [u8], g: Geometry) {
        meta[..Self::bitmap(g)].fill(END);
        meta[Self::bitmap(g)..].fill(0);
    }

    pub(crate) fn occupancy(meta: &[u8], g: Geometry) -> impl Iterator<Item = bool> + Clone {
        let count = if g.heads() == 0 { 0 } else { g.slots() };
        meta[Self::bitmap(g)..]
            .iter()
            .flat_map(|&byte| (0..8).map(move |bit| byte & (1 << bit) != 0))
            .take(count)
    }

    pub(crate) fn live(meta: &[u8], g: Geometry, slot: usize) -> bool {
        Self::bit(meta, Self::bitmap(g), slot)
    }

    pub(crate) fn mark_dead(meta: &mut [u8], g: Geometry, slot: usize) {
        Self::set_bit(meta, Self::bitmap(g), slot, false);
    }

    fn mix(mut x: u64) -> u64 {
        x = (x ^ (x >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
        x = (x ^ (x >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
        x ^ (x >> 31)
    }

    // IDs [0,M) are Next edges. [M,M+H) are Head edges. Codes only
    // have meaning relative to this identity; they cannot be spliced.
    fn start(g: Geometry, edge: usize, choice: usize) -> usize {
        let salt = if choice == 0 {
            0x9e37_79b9_7f4a_7c15
        } else {
            0xd1b5_4a32_d192_ed03
        };
        let bucket = Self::mix(edge as u64 ^ salt) as usize % (g.slots() / Geometry::bucket());
        bucket * Geometry::bucket()
    }

    fn decode(meta: &[u8], g: Geometry, edge: usize) -> Option<usize> {
        let code = meta[edge];
        if code == END {
            return None;
        }
        assert_ne!(code, SPILL);
        let slot = Self::start(g, edge, code as usize / Geometry::bucket())
            + code as usize % Geometry::bucket();
        assert!(slot < g.slots() && Self::live(meta, g, slot));
        Some(slot)
    }

    fn head(g: Geometry, hash: u64) -> usize {
        hash as usize & (g.heads() - 1)
    }

    pub(crate) fn find(
        meta: &[u8],
        g: Geometry,
        hash: u64,
        has_spills: bool,
        mut query: Query<'_, impl FnMut(usize) -> bool>,
    ) -> Search {
        let head = Self::head(g, hash);
        let mut edge = g.slots() + head;
        for _ in 0..g.slots() {
            let Some(slot) = Self::decode(meta, g, edge) else {
                break;
            };
            if query.eq(slot) {
                return Search::Occupied(Hit { slot, edge });
            }
            edge = slot;
        }
        assert_eq!(meta[edge], END);
        if has_spills && Self::bit(meta, Self::flags(g), head) {
            for slot in 0..g.slots() {
                query.scan();
                if meta[slot] == SPILL && Self::live(meta, g, slot) && query.eq(slot) {
                    return Search::Occupied(Hit {
                        slot,
                        edge: UNLINKED,
                    });
                }
            }
        }
        Search::Vacant(edge)
    }

    fn candidate(meta: &[u8], g: Geometry, edge: usize, choice: usize) -> Candidate {
        let start = Self::start(g, edge, choice);
        let mut remaining = Geometry::bucket();
        let mut current = start;
        let mut first = None;
        let mut available = 0;
        // Buckets usually straddle bytes. Mask each partial byte instead of
        // reading a padded 128-bit bitmap across the end of the allocation.
        while remaining > 0 {
            let skip = current % 8;
            let width = remaining.min(8 - skip);
            let mask = (u8::MAX >> (8 - width)) << skip;
            let free = !meta[Self::bitmap(g) + current / 8] & mask;
            if free != 0 && first.is_none() {
                first = Some(current - skip + free.trailing_zeros() as usize);
            }
            available += free.count_ones() as usize;
            current += width;
            remaining -= width;
        }
        let first = first.unwrap_or(start);
        Candidate {
            first,
            available,
            code: (choice * Geometry::bucket() + first - start) as u8,
        }
    }

    pub(crate) fn place(
        meta: &mut [u8],
        g: Geometry,
        hash: u64,
        edge: usize,
        spills: &mut usize,
    ) -> usize {
        let a = Self::candidate(meta, g, edge, 0);
        let b = Self::candidate(meta, g, edge, 1);
        let selected = if b.available > a.available { b } else { a };
        let slot = if selected.available > 0 {
            let slot = selected.first;
            meta[slot] = END;
            meta[edge] = selected.code;
            slot
        } else {
            // A fixed stash cannot guarantee reserve(k) for arbitrary key streams.
            let slot = (0..g.slots())
                .find(|&i| !Self::live(meta, g, i))
                .expect("vacant pool slot");
            meta[slot] = SPILL;
            *spills += 1;
            Self::set_bit(meta, Self::flags(g), Self::head(g, hash), true);
            slot
        };
        Self::set_bit(meta, Self::bitmap(g), slot, true);
        slot
    }

    // Return the physical tail to move into the removed slot. Incoming edges
    // and suffix links stay in place, even for adjacent target and tail.
    pub(crate) fn erase(meta: &mut [u8], g: Geometry, hit: Hit, spills: &mut usize) -> usize {
        let mut tail = hit.slot;
        if hit.edge == UNLINKED {
            *spills -= 1;
        } else {
            let mut link = hit.edge;
            for _ in 0..g.slots() {
                let Some(slot) = Self::decode(meta, g, tail) else {
                    break;
                };
                link = tail;
                tail = slot;
            }
            assert_eq!(meta[tail], END);
            meta[link] = END;
        }
        Self::mark_dead(meta, g, tail);
        tail
    }

    // After removal retry the same incoming edge: its replacement tail was
    // not visited yet. The overflow pass never relocates another slot.
    pub(crate) fn scan(meta: &[u8], g: Geometry, cursor: &mut Cursor) -> Option<Hit> {
        while cursor.head < g.heads() {
            let edge = cursor.edge.unwrap_or(g.slots() + cursor.head);
            if let Some(slot) = Self::decode(meta, g, edge) {
                cursor.edge = Some(edge);
                return Some(Hit { edge, slot });
            }
            cursor.edge = None;
            cursor.head += 1;
        }
        let slot =
            (cursor.slot..g.slots()).find(|&i| meta[i] == SPILL && Self::live(meta, g, i))?;
        cursor.slot = slot + 1;
        Some(Hit {
            slot,
            edge: UNLINKED,
        })
    }

    pub(crate) fn advance(cursor: &mut Cursor, hit: Hit) {
        if hit.edge != UNLINKED {
            cursor.edge = Some(hit.slot);
        }
    }

    #[cfg(any(feature = "inspect-ext", feature = "diagnostics"))]
    pub(crate) fn lengths(meta: &[u8], g: Geometry) -> (usize, usize) {
        let mut marks = 0;
        let mut longest = 0;
        for head in 0..g.heads() {
            marks += usize::from(Self::bit(meta, Self::flags(g), head));
            let mut edge = g.slots() + head;
            let mut len = 0;
            while let Some(slot) = Self::decode(meta, g, edge) {
                len += 1;
                assert!(len <= g.slots());
                edge = slot;
            }
            longest = longest.max(len);
        }
        (marks, longest)
    }
}
