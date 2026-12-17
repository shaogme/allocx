use core::{
    array,
    ops::{BitAnd, BitOr, BitXor, Not},
};

#[cfg(all(
    not(miri),
    target_arch = "aarch64",
    target_endian = "little",
    target_feature = "neon"
))]
use crate::neon::Neon;

#[cfg(all(
    not(miri),
    any(target_arch = "x86", target_arch = "x86_64"),
    target_feature = "sse2"
))]
use crate::x86::Sse2;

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

/// Fixed-size byte operations, without dynamic dispatch.
pub struct Block16;

impl Block16 {
    /// Compare precisely the given sixteen bytes with each needle.
    #[inline]
    pub fn match3(bytes: &[u8; 16], needles: Needles3) -> Masks3 {
        #[cfg(all(
            not(miri),
            any(target_arch = "x86", target_arch = "x86_64"),
            target_feature = "sse2"
        ))]
        let masks = Sse2::match3(bytes, needles.0);
        #[cfg(all(
            not(miri),
            target_arch = "aarch64",
            target_endian = "little",
            target_feature = "neon"
        ))]
        let masks = Neon::match3(bytes, needles.0);
        #[cfg(not(any(
            all(
                not(miri),
                any(target_arch = "x86", target_arch = "x86_64"),
                target_feature = "sse2"
            ),
            all(
                not(miri),
                target_arch = "aarch64",
                target_endian = "little",
                target_feature = "neon"
            )
        )))]
        let masks = needles
            .0
            .map(|v| U8x16(*bytes).eq_mask(U8x16::splat(v)).bits());
        Masks3(masks.map(Mask16::from_bits))
    }
}
