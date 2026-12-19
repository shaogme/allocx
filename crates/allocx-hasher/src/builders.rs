use core::hash::{BuildHasher, Hasher};
use foldhash::fast::FixedState;
use siphasher::sip::{SipHasher13, SipHasher24};

#[cfg(target_pointer_width = "64")]
use rustc_hash::FxHasher;

/// Fast, seeded foldhash-0.2 `fast` builder for trusted keys.
#[derive(Clone)]
pub struct FoldBuild(FixedState);

impl FoldBuild {
    /// Construct with a caller-selected seed; never reads an entropy source.
    pub const fn with_seed(seed: u64) -> Self {
        Self(FixedState::with_seed(seed))
    }
}

impl BuildHasher for FoldBuild {
    type Hasher = <FixedState as BuildHasher>::Hasher;

    #[inline]
    fn build_hasher(&self) -> Self::Hasher {
        self.0.build_hasher()
    }
}

/// The 64-bit rustc-hash 2.1.5 algorithm; intentionally unavailable on 32-bit targets.
#[cfg(target_pointer_width = "64")]
#[derive(Clone, Copy)]
pub struct Fx2Build(u64);

#[cfg(target_pointer_width = "64")]
impl Fx2Build {
    /// Construct with a caller-selected seed; never reads an entropy source.
    pub const fn with_seed(seed: u64) -> Self {
        Self(seed)
    }

    pub(crate) const fn seed(self) -> u64 {
        self.0
    }
}

#[cfg(target_pointer_width = "64")]
impl BuildHasher for Fx2Build {
    type Hasher = FxHasher;

    #[inline]
    fn build_hasher(&self) -> FxHasher {
        FxHasher::with_seed(self.0 as usize)
    }
}

/// A fallible entropy supplier failed or did not initialize precisely the requested length.
#[derive(Debug, Eq, PartialEq)]
pub enum SeedError<E> {
    /// The caller supplied this error.
    Source(E),
    /// The callback did not report exactly sixteen initialized bytes.
    Incomplete {
        /// Number of bytes reported by the supplier.
        supplied: usize,
    },
}

/// A hashing stream with no key getter or implicit serialization.
pub struct Stream<H>(H);

macro_rules! forward_words {
    ($($name:ident:$ty:ty),*) => {$(#[inline] fn $name(&mut self, x: $ty) { self.0.$name(x); })*};
}

impl<H: Hasher> Hasher for Stream<H> {
    fn finish(&self) -> u64 {
        self.0.finish()
    }

    #[inline]
    fn write(&mut self, input: &[u8]) {
        self.0.write(input);
    }
    forward_words!(write_u8:u8, write_u16:u16, write_u32:u32, write_u64:u64,
        write_u128:u128, write_usize:usize, write_i8:i8, write_i16:i16,
        write_i32:i32, write_i64:i64, write_i128:i128, write_isize:isize);
}

macro_rules! keyed_builder {
    ($name:ident, $inner:ident, $doc:literal) => {
        #[doc=$doc]
        #[derive(Clone)]
        pub struct $name([u8; 16]);
        impl $name {
            /// The caller is responsible for supplying an appropriate secret key.
            pub const fn with_key(key: [u8; 16]) -> Self {
                Self(key)
            }

            /// Explicit entropy injection, with no fallback on error or short fill.
            pub fn try_from_source<E>(
                source: impl FnOnce(&mut [u8]) -> Result<usize, E>,
            ) -> Result<Self, SeedError<E>> {
                let mut key = [0; 16];
                let supplied = source(&mut key).map_err(SeedError::Source)?;
                if supplied != key.len() {
                    return Err(SeedError::Incomplete { supplied });
                }
                Ok(Self(key))
            }
        }

        impl BuildHasher for $name {
            type Hasher = Stream<$inner>;
            #[inline]
            fn build_hasher(&self) -> Self::Hasher {
                Stream($inner::new_with_key(&self.0))
            }
        }
    };
}
keyed_builder!(
    Sip13Build,
    SipHasher13,
    "Explicitly keyed SipHash-1-3 table builder, not a MAC API."
);
keyed_builder!(
    Sip24Build,
    SipHasher24,
    "Explicitly keyed SipHash-2-4 table builder, not a MAC API."
);

// Only platforms for which the entropy dependency is enabled receive this constructor.
#[cfg(all(
    feature = "os-seed",
    any(
        target_os = "linux",
        target_os = "android",
        target_os = "windows",
        target_vendor = "apple",
        target_os = "wasi",
        target_os = "freebsd",
        target_os = "netbsd",
        target_os = "openbsd",
        target_os = "dragonfly",
        target_os = "illumos",
        target_os = "solaris"
    )
))]
mod os_seed {
    use super::{Sip13Build, Sip24Build};
    use getrandom::{Error, fill};
    macro_rules! os {
        ($t:ty) => {
            impl $t {
                /// Obtain a new independent key from the operating system at construction only.
                pub fn try_from_os() -> Result<Self, Error> {
                    let mut key = [0; 16];
                    fill(&mut key)?;
                    Ok(Self::with_key(key))
                }
            }
        };
    }
    os!(Sip13Build);
    os!(Sip24Build);
}
