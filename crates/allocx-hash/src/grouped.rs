//! Fixed Swiss control groups shared with the ordered hash index.
//!
//! This narrow interface describes bytes and integer slots, not ownership,
//! allocation, key equality, stored values or a public serialized format.

#[cfg(all(feature = "simd", target_arch = "x86_64"))]
use allocx_simd::{Backend, Block16, Needles3};

/// Width of a complete control group in bytes.
const WIDTH: usize = 16;

/// A vacant control byte that terminates the probe after its group.
const EMPTY: u8 = 0xff;

/// A vacant control byte that does not terminate the probe.
const DELETED: u8 = 0x80;

/// Shared control-group primitives. Only integer slots and byte masks
/// cross the crate boundary, not values, raw pointers or tickets.
pub struct ControlGroup16;

impl ControlGroup16 {
    /// Width in bytes.
    pub const fn width() -> usize {
        WIDTH
    }

    /// Vacancy which terminates lookup after visiting the complete group.
    pub const fn empty_byte() -> u8 {
        EMPTY
    }

    /// Vacancy which does not terminate lookup.
    pub const fn deleted_byte() -> u8 {
        DELETED
    }

    /// The seven-bit tag; cannot be confused with either vacancy byte.
    #[inline]
    pub const fn tag(hash: u64) -> u8 {
        (hash >> 57) as u8
    }

    /// The bounded triangular probe of complete groups for one hash.
    ///
    /// Use a power-of-two number of groups (or an empty slice); entries must
    /// be inserted and looked up with the same geometry. With any input the
    /// returned groups are in bounds. A length not divisible by WIDTH panics.
    #[inline]
    pub fn walk(ctrl: &[u8], hash: u64) -> impl Iterator<Item = (usize, &[u8; WIDTH])> {
        let (groups, rest) = ctrl.as_chunks::<WIDTH>();
        assert!(rest.is_empty());
        let count = groups.len();
        let mask = count.wrapping_sub(1);
        let mut group = hash as usize & mask;
        (0..count).map(move |step| {
            let current = group;
            group = (group + step + 1) & mask;
            (current * WIDTH, &groups[current])
        })
    }

    /// Returns exact lane masks for the tag and EMPTY, respectively.
    #[inline]
    pub fn read_masks(bytes: &[u8; WIDTH], hash: u64) -> [u16; 2] {
        let tag = Self::tag(hash);
        let masks = if Masks::vector() {
            Masks::read(bytes, tag, false)
        } else {
            Masks::readonly(bytes, tag)
        };
        [masks.matches, masks.empty]
    }

    /// Returns exact lane masks for the tag, EMPTY and DELETED, respectively.
    #[inline]
    pub fn write_masks(bytes: &[u8; WIDTH], hash: u64) -> [u16; 3] {
        let masks = Masks::read(bytes, Self::tag(hash), true);
        [masks.matches, masks.empty, masks.deleted]
    }

    /// Returns the exact lane mask for EMPTY, independent of stored tags.
    #[inline]
    pub fn empty_mask(bytes: &[u8; WIDTH]) -> u16 {
        Masks::empty(bytes)
    }
}

pub(crate) struct Masks {
    matches: u16,
    empty: u16,
    deleted: u16,
}

impl Masks {
    // Only a statically compiled SSE2 group changes the Hash implementation.
    // A merged runtime-dispatch feature must not affect this decision.
    #[cfg(all(feature = "simd", target_arch = "x86_64"))]
    pub(crate) const fn vector() -> bool {
        matches!(Block16::backend(), Backend::Sse2)
    }
    #[cfg(not(all(feature = "simd", target_arch = "x86_64")))]
    pub(crate) const fn vector() -> bool {
        false
    }

    #[inline]
    pub(crate) const fn bits(self) -> [u16; 3] {
        [self.matches, self.empty, self.deleted]
    }

    #[inline]
    pub(crate) fn scalar(bytes: &[u8; WIDTH], tag: u8) -> Self {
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
    pub(crate) fn read(bytes: &[u8; WIDTH], tag: u8, reuse: bool) -> Self {
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if Self::vector() {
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
    pub(crate) fn readonly(bytes: &[u8; WIDTH], tag: u8) -> Self {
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
    pub(crate) fn empty(bytes: &[u8; WIDTH]) -> u16 {
        #[cfg(all(feature = "simd", target_arch = "x86_64"))]
        if Self::vector() {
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
    pub(crate) fn lane(bytes: &[u8; WIDTH], bits: u16, expected: u8) -> usize {
        let lane = bits.trailing_zeros() as usize;
        debug_assert_eq!(bytes[lane], expected);
        lane
    }
}
