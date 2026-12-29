use core::{
    array,
    ops::{BitAnd, BitOr, BitXor, Not},
};

use crate::engine::Backend;

#[cfg(all(
    not(miri),
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse2"
))]
use crate::x86::Sse2;

#[cfg(all(
    not(miri),
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
use crate::neon::Neon;

macro_rules! vector {
    ($ty:ident, $mask:ident, $n:literal, $elem:ty, $bits:ty, $valid:expr) => {
        #[doc = concat!("Mask with one active bit per lane of `", stringify!($ty), "`.")]
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $mask($bits);

        impl $mask {
            /// Ignore bits above the last lane.
            #[inline]
            pub const fn from_bits(bits: $bits) -> Self {
                Self(bits & $valid)
            }

            /// Lane zero is the least significant bit.
            #[inline]
            pub const fn bits(self) -> $bits {
                self.0
            }

            /// Index of the lowest set bit, if any.
            #[inline]
            pub const fn first(self) -> Option<usize> {
                if self.0 == 0 {
                    None
                } else {
                    Some(self.0.trailing_zeros() as usize)
                }
            }

            /// Count the true lanes.
            #[inline]
            pub const fn count(self) -> u32 {
                self.0.count_ones()
            }

            /// Select from the first input on true lanes, the second on false.
            #[inline]
            pub fn select(self, yes: $ty, no: $ty) -> $ty {
                $ty(array::from_fn(|i| {
                    if self.0 & (1 << i) != 0 {
                        yes.0[i]
                    } else {
                        no.0[i]
                    }
                }))
            }
        }

        impl Not for $mask {
            type Output = Self;

            #[inline]
            fn not(self) -> Self {
                Self::from_bits(!self.0)
            }
        }

        #[doc = concat!("A portable logical vector of ", stringify!($n), " unsigned lanes.")]
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        pub struct $ty([$elem; $n]);

        impl $ty {
            /// Construct from lanes in increasing index order.
            #[inline]
            pub const fn from_array(lanes: [$elem; $n]) -> Self {
                Self(lanes)
            }

            /// Return lanes in increasing index order.
            #[inline]
            pub const fn to_array(self) -> [$elem; $n] {
                self.0
            }

            /// Broadcast one value.
            #[inline]
            pub const fn splat(value: $elem) -> Self {
                Self([value; $n])
            }

            #[inline]
            fn zip(self, other: Self, f: impl Fn($elem, $elem) -> $elem) -> Self {
                Self(array::from_fn(|i| f(self.0[i], other.0[i])))
            }

            /// Add independently modulo the lane width.
            #[inline]
            pub fn wrapping_add(self, other: Self) -> Self {
                self.zip(other, <$elem>::wrapping_add)
            }

            /// Subtract independently modulo the lane width.
            #[inline]
            pub fn wrapping_sub(self, other: Self) -> Self {
                self.zip(other, <$elem>::wrapping_sub)
            }

            #[inline]
            fn compare(self, other: Self, f: impl Fn($elem, $elem) -> bool) -> $mask {
                let mut bits = 0;
                for i in 0..$n {
                    bits |= (f(self.0[i], other.0[i]) as $bits) << i;
                }
                $mask(bits)
            }

            /// Mask equal lanes.
            #[inline]
            pub fn eq_mask(self, other: Self) -> $mask {
                self.compare(other, |a, b| a == b)
            }

            /// Mask lanes that compare less using unsigned ordering.
            #[inline]
            pub fn lt_mask(self, other: Self) -> $mask {
                self.compare(other, |a, b| a < b)
            }
        }

        impl Not for $ty {
            type Output = Self;

            #[inline]
            fn not(self) -> Self {
                Self(self.0.map(Not::not))
            }
        }

        bit_op!($ty, $mask, BitAnd, bitand);
        bit_op!($ty, $mask, BitOr, bitor);
        bit_op!($ty, $mask, BitXor, bitxor);
    };
}

macro_rules! bit_op {
    ($ty:ident,$mask:ident,$trait:ident,$op:ident) => {
        impl $trait for $ty {
            type Output = Self;

            #[inline]
            fn $op(self, other: Self) -> Self {
                self.zip(other, $trait::$op)
            }
        }

        impl $trait for $mask {
            type Output = Self;

            #[inline]
            fn $op(self, other: Self) -> Self {
                Self(self.0.$op(other.0))
            }
        }
    };
}

vector!(U8x16, Mask16, 16, u8, u16, u16::MAX);
vector!(U32x4, Mask4, 4, u32, u8, 0xf);

/// Three byte values in result order. Duplicates are permitted.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Needles3(pub [u8; 3]);

/// Independent equality masks, one for each corresponding needle.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct Masks3(pub [Mask16; 3]);

cfg_select! {
    all(not(miri), any(target_arch = "x86", target_arch = "x86_64"), target_feature = "sse2") => {
        type Fixed = Sse2;
    }
    all(not(miri), target_arch = "aarch64", target_endian = "little", target_feature = "neon") => {
        type Fixed = Neon;
    }
    _ => {
        type Fixed = U8x16;

        impl U8x16 {
            const fn backend() -> Backend {
                Backend::Scalar
            }

            #[inline]
            fn masks<const N: usize>(bytes: &[u8; 16], needles: [u8; N]) -> [u16; N] {
                needles.map(|v| Self(*bytes).eq_mask(Self::splat(v)).bits())
            }
        }
    }
}

/// Fixed-size byte operations, without dynamic dispatch.
///
/// # Exactness guarantee
///
/// Unsafe consumers may rely on the following invariant of these concrete
/// functions: for each needle, bit `i` of its result is set **if and only if**
/// `bytes[i]` equals that needle, for all 16 lanes. Repeated needles give
/// equal masks. This is not an approximate candidate filter. Neither a
/// caller-supplied matcher nor process initialization can affect this path.
pub struct Block16;

impl Block16 {
    /// Compiled implementation of fixed masks; independent of slice policies.
    pub const fn backend() -> Backend {
        Fixed::backend()
    }

    /// Exact byte equality. Bit zero names the first input byte.
    #[inline]
    pub fn match1(bytes: &[u8; 16], needle: u8) -> Mask16 {
        Mask16::from_bits(Fixed::masks(bytes, [needle])[0])
    }

    /// Two independent masks in needle order, including equal needles.
    #[inline]
    pub fn match2(bytes: &[u8; 16], needles: [u8; 2]) -> [Mask16; 2] {
        Fixed::masks(bytes, needles).map(Mask16::from_bits)
    }

    /// Compare precisely the given sixteen bytes with each needle.
    #[inline]
    pub fn match3(bytes: &[u8; 16], needles: Needles3) -> Masks3 {
        Masks3(Fixed::masks(bytes, needles.0).map(Mask16::from_bits))
    }
}
