//! Packed, growable bits in an explicitly selected allocation domain.
//!
//! The logical bit order is independent of native byte order. Only whole
//! authorized machine words can hold bits; the current exact allocation
//! request is still the sole repayment layout. Spare words are never read.
//!
//! ```
//! use allocx_bitvec::{BitVec, ReserveError, ReservePolicy};
//! use allocx_core::Release;
//!
//! fn nine_bits<A: Release>(allocator: A) -> Result<(), ReserveError> {
//!     let mut bits = BitVec::new_in(allocator);
//!     bits.try_resize_bits(9, false, ReservePolicy::known())?;
//!     bits.replace_bit(8, true).expect("within the logical sequence");
//!     let mut bytes = [0; 2];
//!     bits.write_lsb0_bytes(&mut bytes).expect("exact byte length");
//!     assert_eq!(bytes, [0, 1]);
//!     Ok(())
//! }
//! ```
#![no_std]
#![forbid(unsafe_code)]

#[cfg(feature = "serde")]
mod serde_impl;
mod traversal;

#[cfg(feature = "serde")]
pub use serde_impl::BitVecDeserializeSeed;

pub use allocx_core::{
    ExactOnly, PushError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
pub use traversal::{Iter, Ones};

#[cfg(feature = "panic-api")]
use allocx_core::panic_report::{DescribePanic, PanicReport, Site};

#[cfg(feature = "serde")]
use serde::{Serialize, Serializer};
#[cfg(feature = "serde")]
use serde_impl::WireV1;

use allocx_core::{
    AllocRequest, AllocatorAware, CollectError, NewIn, Release, TryClone, TryCloneIn, TryExtend,
    TryFromIterIn, TryPush, TryReserve, TryWithCapacityIn,
};
use allocx_vec::Vec;
use core::{
    fmt::{self, Debug, Formatter},
    hash::{Hash, Hasher},
    mem::size_of,
};

const WIDTH: usize = usize::BITS as usize;

/// Packed bits. Unused high bits of the last initialized word are zero.
/// `len` counts logical bits, independently of the exact request and grant.
pub struct BitVec<A: Release> {
    words: Vec<usize, A>,
    len: usize,
}

/// An out-of-range bit was not read or modified.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitIndexError {
    index: usize,
    len: usize,
}

/// A binary operation needs equal lengths. Neither operand is changed on error.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BitLengthMismatch {
    left: usize,
    right: usize,
}

/// Invalid portable representation or insufficient memory to decode it.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum BitBytesError {
    /// The input/output buffer must have exactly ceil(bit length / 8) bytes.
    Length {
        /// Required byte count.
        expected: usize,
        /// Supplied byte count.
        actual: usize,
    },
    /// Unused high bits in the final input byte must be zero.
    NonZeroPadding,
    /// Allocation was rejected after input validation.
    Reserve(ReserveError),
}

/// Recoverable iterator construction, including the unconsumed tail.
pub type BitBuildError<A, I> = CollectError<BitVec<A>, Option<bool>, I>;

const fn word_count(n: usize) -> usize {
    n.div_ceil(WIDTH)
}

const fn low_mask(bits: usize) -> usize {
    if bits == 0 {
        usize::MAX
    } else {
        (1usize << bits) - 1
    }
}

impl BitIndexError {
    /// The rejected index.
    pub const fn index(self) -> usize {
        self.index
    }

    /// The number of bits at validation.
    pub const fn bit_len(self) -> usize {
        self.len
    }
}

impl BitLengthMismatch {
    /// Left operand length, in bits.
    pub const fn left_len(self) -> usize {
        self.left
    }

    /// Right operand length, in bits.
    pub const fn right_len(self) -> usize {
        self.right
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release> Extend<bool> for BitVec<A> {
    #[track_caller]
    fn extend<I: IntoIterator<Item = bool>>(&mut self, input: I) {
        let mut tail = input.into_iter();
        let result = TryExtend::try_extend(self, &mut tail).map_err(|error| error.panic_cause());
        if let Err(cause) = result {
            drop(tail);
            PanicReport::raise(PanicReport::new(
                const { Site::new("BitVec::extend") },
                cause,
            ));
        }
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release + Default> FromIterator<bool> for BitVec<A> {
    #[track_caller]
    fn from_iter<I: IntoIterator<Item = bool>>(input: I) -> Self {
        PanicReport::or_raise(
            <Self as TryFromIterIn>::try_from_iter(input),
            const { Site::new("BitVec::from_iter") },
        )
    }
}

#[cfg(feature = "panic-api")]
impl<A: Release> BitVec<A> {
    /// Like [`Self::try_with_capacity_bits_in`], but panics if storage for the requested number of bits cannot be reserved.
    #[track_caller]
    pub fn with_capacity_bits_in(bits: usize, allocator: A) -> Self {
        PanicReport::or_raise(
            Self::try_with_capacity_bits_in(bits, allocator),
            const { Site::new("BitVec::with_capacity_bits_in") },
        )
    }

    /// Like [`Self::try_reserve_bits`], but panics if additional bits cannot be reserved.
    #[track_caller]
    pub fn reserve_bits(&mut self, additional: usize) {
        PanicReport::or_raise(
            self.try_reserve_bits(additional),
            const { Site::new("BitVec::reserve_bits") },
        );
    }

    /// Like [`Self::try_push`], but panics if growth fails.
    #[track_caller]
    pub fn push(&mut self, bit: bool) {
        PanicReport::or_raise(self.try_push(bit), const { Site::new("BitVec::push") });
    }

    /// Like [`Self::try_resize_bits`], but panics if storage for the new bit length cannot be reserved.
    #[track_caller]
    pub fn resize_bits(&mut self, n: usize, fill: bool, policy: ReservePolicy) {
        PanicReport::or_raise(
            self.try_resize_bits(n, fill, policy),
            const { Site::new("BitVec::resize_bits") },
        );
    }
}

impl<A: Release> BitVec<A> {
    /// Constructs an empty sequence without allocating.
    pub fn new_in(allocator: A) -> Self {
        Self {
            words: Vec::new_in(allocator),
            len: 0,
        }
    }

    /// Requests enough whole words for `bits`, accepting explicit excess.
    pub fn try_with_capacity_bits_in(bits: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_bits_with_policy_in(bits, allocator, ReservePolicy::known())
    }

    /// Reserves word storage according to the supplied policy. The resulting length is zero.
    pub fn try_with_capacity_bits_with_policy_in(
        bits: usize,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let mut result = Self::new_in(allocator);
        result.try_reserve_bits_with(bits, policy)?;
        Ok(result)
    }

    /// Creates `bits` initialized to `value` using a known-size request.
    pub fn try_from_elem_in(bits: usize, value: bool, allocator: A) -> Result<Self, ReserveError> {
        Self::try_from_elem_with_policy_in(bits, value, allocator, ReservePolicy::known())
    }

    /// Creates a repeated sequence with explicit growth and authorization.
    pub fn try_from_elem_with_policy_in(
        bits: usize,
        value: bool,
        allocator: A,
        policy: ReservePolicy,
    ) -> Result<Self, ReserveError> {
        let mut result = Self::new_in(allocator);
        result.try_resize_bits(bits, value, policy)?;
        Ok(result)
    }

    /// Number of initialized bits.
    pub const fn len(&self) -> usize {
        self.len
    }

    /// Whether the sequence is empty. Empty need not mean unallocated.
    pub const fn is_empty(&self) -> bool {
        self.len == 0
    }

    /// Logical bits covered by whole requested words, capped at usize::MAX.
    pub const fn requested_capacity_bits(&self) -> usize {
        self.words.requested_capacity().saturating_mul(WIDTH)
    }

    /// Logical bits covered by whole authorized words, capped at usize::MAX.
    pub const fn usable_capacity_bits(&self) -> usize {
        self.words.usable_capacity().saturating_mul(WIDTH)
    }

    /// Bits that can be appended without allocator traffic.
    pub const fn spare_capacity_bits(&self) -> usize {
        self.usable_capacity_bits() - self.len
    }

    /// Minimum bytes of the current exact request.
    pub const fn requested_bytes(&self) -> usize {
        self.words.requested_bytes()
    }

    /// Accessible bytes, including a possible partial trailing word.
    pub const fn granted_bytes(&self) -> usize {
        self.words.granted_bytes()
    }

    /// Current exact repayment request; never reconstructed from a bit count.
    pub const fn allocation_request(&self) -> Option<AllocRequest> {
        self.words.allocation_request()
    }

    /// Allocator handle stored by the internal word owner.
    pub const fn allocator(&self) -> &A {
        self.words.allocator()
    }

    /// Returns a bit by value or None when the index is out of range.
    #[inline]
    pub fn get(&self, index: usize) -> Option<bool> {
        (index < self.len).then(|| self.words[index / WIDTH] & (1 << (index % WIDTH)) != 0)
    }

    /// Writes immediately and returns the old bit; an invalid index changes nothing.
    #[inline]
    pub fn replace_bit(&mut self, index: usize, value: bool) -> Result<bool, BitIndexError> {
        if index >= self.len {
            return Err(BitIndexError {
                index,
                len: self.len,
            });
        }
        let word = &mut self.words[index / WIDTH];
        let mask = 1 << (index % WIDTH);
        let old = *word & mask != 0;
        if value {
            *word |= mask;
        } else {
            *word &= !mask;
        }
        Ok(old)
    }

    /// Reserves space for additional bits with the default streaming growth policy.
    pub fn try_reserve_bits(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_bits_with(additional, ReservePolicy::grow())
    }

    /// Reserves once by whole words. Failure preserves the old ticket and content.
    pub fn try_reserve_bits_with(
        &mut self,
        additional: usize,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        let n = self
            .len
            .checked_add(additional)
            .ok_or(ReserveError::CapacityOverflow)?;
        if n > self.usable_capacity_bits() {
            self.words
                .try_reserve_with(word_count(n) - self.words.len(), policy)?;
        }
        Ok(())
    }

    /// Appends without requesting storage, or returns the uncommitted bit.
    #[inline]
    pub fn try_push_reserved(&mut self, bit: bool) -> Result<(), bool> {
        if self.len == usize::MAX {
            return Err(bit);
        }
        let offset = self.len % WIDTH;
        if offset == 0 {
            self.words
                .try_push_reserved(usize::from(bit))
                .map_err(|_| bit)?;
        } else if bit {
            self.words[self.len / WIDTH] |= 1 << offset;
        }
        self.len += 1;
        Ok(())
    }

    /// Appends with geometric word growth and explicit grant acceptance.
    #[inline]
    pub fn try_push(&mut self, bit: bool) -> Result<(), PushError<bool>> {
        self.try_push_with(bit, ReservePolicy::grow())
    }

    /// Appends using `policy` only if a new ticket is needed.
    #[inline]
    pub fn try_push_with(
        &mut self,
        bit: bool,
        policy: ReservePolicy,
    ) -> Result<(), PushError<bool>> {
        if self.try_push_reserved(bit).is_ok() {
            return Ok(());
        }
        self.try_reserve_bits_with(1, policy)
            .map_err(|err| PushError::new(err, bit))?;
        self.try_push_reserved(bit)
            .map_err(|v| PushError::new(ReserveError::CapacityOverflow, v))
    }

    fn append_word(&mut self, word: usize) {
        self.words
            .try_push_reserved(word)
            .expect("word was reserved before commit");
    }

    fn trim_tail(&mut self) {
        if let Some(last) = self.words.as_mut_slice().last_mut() {
            *last &= low_mask(self.len % WIDTH);
        }
    }

    /// Shrinks or grows, initializing each new bit to fill. No partial change on failure.
    pub fn try_resize_bits(
        &mut self,
        n: usize,
        fill: bool,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        if n <= self.len {
            self.truncate_bits(n);
            return Ok(());
        }
        self.try_reserve_bits_with(n - self.len, policy)?;
        let offset = self.len % WIDTH;
        if fill && offset != 0 {
            self.words[self.len / WIDTH] |= usize::MAX << offset;
        }
        let new_word = if fill { usize::MAX } else { 0 };
        for _ in self.words.len()..word_count(n) {
            self.append_word(new_word);
        }
        self.len = n;
        self.trim_tail();
        Ok(())
    }

    /// Truncates to at most n bits, zeroing the new padding and retaining the ticket.
    pub fn truncate_bits(&mut self, n: usize) {
        if n < self.len {
            self.words.truncate(word_count(n));
            self.len = n;
            self.trim_tail();
        }
    }

    /// Removes and returns the last bit, without shrinking storage.
    pub fn pop(&mut self) -> Option<bool> {
        let n = self.len.checked_sub(1)?;
        let bit = self.get(n);
        self.truncate_bits(n);
        bit
    }

    /// Removes all bits; retained storage is not securely erased.
    pub fn clear(&mut self) {
        self.words.clear();
        self.len = 0;
    }

    /// Sets every initialized bit without changing length or capacity.
    pub fn fill(&mut self, value: bool) {
        self.words
            .as_mut_slice()
            .fill(if value { usize::MAX } else { 0 });
        if value {
            self.trim_tail();
        }
    }

    /// Requests storage for just the live words, still permitting allocator excess.
    pub fn try_shrink_request(&mut self) -> Result<(), ReserveError> {
        self.words.try_shrink_request()
    }

    /// Reissues for exactly the live words, not necessarily exactly the logical bit count.
    pub fn try_shrink_to_exact_words(&mut self) -> Result<(), ReserveError> {
        self.words.try_shrink_exact()
    }

    /// Ordered, by-value iteration; no proxies or spare words are exposed.
    pub fn iter(&self) -> Iter<'_> {
        Iter::new(self.words.as_slice(), self.len)
    }

    /// Visits only set indices, in increasing order.
    pub fn ones(&self) -> Ones<'_> {
        Ones::new(self.words.as_slice())
    }

    /// Number of ones in the logical sequence.
    pub fn count_ones(&self) -> usize {
        self.words.iter().map(|v| v.count_ones() as usize).sum()
    }

    /// Whether any bit is set.
    pub fn any(&self) -> bool {
        self.words.iter().any(|&v| v != 0)
    }

    /// Whether all bits are set; true for the empty sequence.
    pub fn all(&self) -> bool {
        self.count_ones() == self.len
    }

    /// Flips logical bits only.
    pub fn invert(&mut self) {
        for word in self.words.as_mut_slice() {
            *word = !*word;
        }
        self.trim_tail();
    }

    fn apply<B: Release>(
        &mut self,
        rhs: &BitVec<B>,
        op: impl Fn(usize, usize) -> usize,
    ) -> Result<(), BitLengthMismatch> {
        if self.len != rhs.len {
            return Err(BitLengthMismatch {
                left: self.len,
                right: rhs.len,
            });
        }
        for (a, &b) in self.words.iter_mut().zip(rhs.words.iter()) {
            *a = op(*a, b);
        }
        Ok(())
    }

    /// Intersection; lengths must match.
    pub fn and_assign<B: Release>(&mut self, other: &BitVec<B>) -> Result<(), BitLengthMismatch> {
        self.apply(other, |a, b| a & b)
    }

    /// Union; lengths must match.
    pub fn or_assign<B: Release>(&mut self, other: &BitVec<B>) -> Result<(), BitLengthMismatch> {
        self.apply(other, |a, b| a | b)
    }

    /// Exclusive union; lengths must match.
    pub fn xor_assign<B: Release>(&mut self, other: &BitVec<B>) -> Result<(), BitLengthMismatch> {
        self.apply(other, |a, b| a ^ b)
    }

    /// Appends an entire borrowed sequence transactionally, using word-wise carry for misalignment.
    pub fn try_extend_bits_from<B: Release>(
        &mut self,
        other: &BitVec<B>,
        policy: ReservePolicy,
    ) -> Result<(), ReserveError> {
        self.try_reserve_bits_with(other.len, policy)?;
        if other.is_empty() {
            return Ok(());
        }
        let end = self.len + other.len;
        let shift = self.len % WIDTH;
        if shift == 0 {
            self.words
                .try_extend_from_slice_with(other.words.as_slice(), policy)?;
        } else {
            let n = word_count(end);
            let mut pos = self.words.len() - 1;
            for &word in other.words.iter() {
                self.words[pos] |= word << shift;
                pos += 1;
                if pos < n {
                    self.append_word(word >> (WIDTH - shift));
                }
            }
        }
        self.len = end;
        self.trim_tail();
        Ok(())
    }

    /// Strict portable low-bit-first input. Validate byte count and padding before allocating.
    pub fn try_from_lsb0_bytes_in(
        bytes: &[u8],
        bits: usize,
        allocator: A,
    ) -> Result<Self, BitBytesError> {
        let expected = bits.div_ceil(8);
        if bytes.len() != expected {
            return Err(BitBytesError::Length {
                expected,
                actual: bytes.len(),
            });
        }
        let tail = bits % 8;
        if tail != 0 && bytes.last().is_some_and(|&b| b >> tail != 0) {
            return Err(BitBytesError::NonZeroPadding);
        }
        let mut result =
            Self::try_with_capacity_bits_in(bits, allocator).map_err(BitBytesError::Reserve)?;
        for chunk in bytes.chunks(size_of::<usize>()) {
            let mut buffer = [0u8; size_of::<usize>()];
            buffer[..chunk.len()].copy_from_slice(chunk);
            result.append_word(usize::from_le_bytes(buffer));
        }
        result.len = bits;
        Ok(result)
    }

    /// Writes exactly ceil(len/8) low-bit-first bytes, leaving an incorrectly sized buffer untouched.
    pub fn write_lsb0_bytes(&self, out: &mut [u8]) -> Result<(), BitBytesError> {
        let expected = self.len.div_ceil(8);
        if out.len() != expected {
            return Err(BitBytesError::Length {
                expected,
                actual: out.len(),
            });
        }
        for (&word, dst) in self.words.iter().zip(out.chunks_mut(size_of::<usize>())) {
            dst.copy_from_slice(&word.to_le_bytes()[..dst.len()]);
        }
        Ok(())
    }

    /// Clones only logical content, using the destination allocator's current authorization.
    pub fn try_clone_in<B: Release>(&self, allocator: B) -> Result<BitVec<B>, ReserveError> {
        Ok(BitVec {
            words: self.words.try_clone_in(allocator)?,
            len: self.len,
        })
    }
}

impl<A: Release> Debug for BitVec<A> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.debug_list().entries(self.iter()).finish()
    }
}

impl<A: Release, B: Release> PartialEq<BitVec<B>> for BitVec<A> {
    fn eq(&self, rhs: &BitVec<B>) -> bool {
        self.len == rhs.len && self.words == rhs.words
    }
}

impl<A: Release> Eq for BitVec<A> {}

impl<A: Release> Hash for BitVec<A> {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.len.hash(state);
        self.words.as_slice().hash(state);
    }
}

impl<A: Release> AllocatorAware for BitVec<A> {
    type Allocator = A;

    fn allocator(&self) -> &A {
        self.allocator()
    }
}

impl<A: Release> NewIn for BitVec<A> {
    fn new_in(allocator: A) -> Self {
        Self::new_in(allocator)
    }
}

impl<A: Release> TryWithCapacityIn for BitVec<A> {
    fn try_with_capacity_in(n: usize, allocator: A) -> Result<Self, ReserveError> {
        Self::try_with_capacity_bits_in(n, allocator)
    }
}

impl<A: Release> TryReserve for BitVec<A> {
    fn try_reserve(&mut self, additional: usize) -> Result<(), ReserveError> {
        self.try_reserve_bits(additional)
    }
}

impl<A: Release> TryPush<bool> for BitVec<A> {
    fn try_push(&mut self, value: bool) -> Result<(), PushError<bool>> {
        self.try_push(value)
    }
}

impl<A: Release> TryExtend<bool> for BitVec<A> {
    fn try_extend<I: Iterator<Item = bool>>(
        &mut self,
        input: &mut I,
    ) -> Result<(), PushError<bool>> {
        for bit in input {
            self.try_push(bit)?;
        }
        Ok(())
    }
}

impl<A: Release> TryFromIterIn for BitVec<A> {
    type Item = bool;
    type Error<I: Iterator<Item = bool>> = BitBuildError<A, I>;

    fn try_from_iter_in<I: IntoIterator<Item = bool>>(
        input: I,
        allocator: A,
    ) -> Result<Self, Self::Error<I::IntoIter>> {
        let mut partial = Self::new_in(allocator);
        let mut remaining = input.into_iter();
        if let Err(e) =
            partial.try_reserve_bits_with(remaining.size_hint().0, ReservePolicy::known())
        {
            return Err(CollectError::new(e, partial, None, remaining));
        }
        if let Err(e) = partial.try_extend(&mut remaining) {
            return Err(CollectError::new(
                e.error(),
                partial,
                Some(e.into_value()),
                remaining,
            ));
        }
        Ok(partial)
    }
}

impl<A: Release> TryCloneIn for BitVec<A> {
    type Cloned<B: Release> = BitVec<B>;

    fn try_clone_in<B: Release>(&self, allocator: B) -> Result<Self::Cloned<B>, ReserveError> {
        self.try_clone_in(allocator)
    }
}

impl<A: Release + Clone> TryClone for BitVec<A> {
    type Error = ReserveError;

    fn try_clone(&self) -> Result<Self, ReserveError> {
        self.try_clone_in(self.allocator().clone())
    }
}

impl<'a, A: Release> IntoIterator for &'a BitVec<A> {
    type Item = bool;
    type IntoIter = Iter<'a>;

    fn into_iter(self) -> Iter<'a> {
        self.iter()
    }
}

#[cfg(feature = "serde")]
impl<A: Release> Serialize for BitVec<A> {
    fn serialize<S: Serializer>(&self, s: S) -> Result<S::Ok, S::Error> {
        WireV1::new(self).serialize(s)
    }
}
