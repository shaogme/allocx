use core::{
    array,
    error::Error,
    fmt::{self, Display, Formatter},
    mem::MaybeUninit,
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline64K};
use allocx_buffer::BufferSource;
use allocx_core::{AllocError, Release};
use allocx_slab::{Slab, SlabOptions};
use allocx_sync::AllocMutex;

use crate::{ConfigError, FixedHome, HomeHint, ProbePolicy, ShardedAllocator, Window, Windows};

const ROOT_BYTES: usize = 1 << 16;

type Engine<'a> = Buddy<BufferSource<'a>, Inline64K>;

/// N independent, individually locked Buddy engines.
pub type BuddyPool<'a, const N: usize, H = FixedHome> =
    ShardedAllocator<AllocMutex<Engine<'a>>, N, H>;

/// Each slab has a private Buddy upstream; only the outer Slab is locked.
pub type SlabPool<'a, const N: usize, H = FixedHome> =
    ShardedAllocator<AllocMutex<Slab<Engine<'a>>>, N, H>;

/// Safe, fixed-geometry constructors over disjoint borrowed storage.
///
/// Each shard has a single 64 KiB root with a minimum block of 16 bytes.
/// Budget N × 64 KiB plus up to 65535 bytes of leading alignment space if
/// the backing isn't already aligned. Unused prefix and tail bytes aren't
/// supplied to any engine; the whole borrow lasts for the pool lifetime.
/// Directory storage and engine metadata are inline in the returned value,
/// not in the caller's payload budget. Size the stack for N engines.
///
/// ```
/// use core::{alloc::Layout, mem::MaybeUninit};
/// use allocx_core::{AllocRequest, Allocate, Release};
/// use allocx_shard::{FixedHome, FixedPools, ProbePolicy};
/// let mut bytes = vec![MaybeUninit::uninit(); 3 * 65536];
/// let pool = FixedPools::<2>::try_buddy(
///     &mut bytes, FixedHome::default(), ProbePolicy::OnlyHome,
/// ).expect("aligned room");
/// let layout = Layout::from_size_align(24, 16).expect("layout");
/// let request = AllocRequest::try_new(layout).expect("non-zero");
/// let ptr = pool.lane(1).expect("lane").try_allocate(request).expect("space");
/// // SAFETY: This is the unique unmodified block from lane 1 of this root.
/// unsafe { pool.release(ptr, request) };
/// ```
///
/// ```compile_fail
/// use core::mem::MaybeUninit;
/// use allocx_shard::{BuddyPool, FixedHome, FixedPools, ProbePolicy};
/// fn escape() -> BuddyPool<'static, 1> {
///     let mut bytes = [MaybeUninit::uninit(); 2 * 65536];
///     FixedPools::<1>::try_buddy(&mut bytes, FixedHome::default(),
///                               ProbePolicy::OnlyHome).expect("space")
/// }
/// ```
pub struct FixedPools<const N: usize>;

/// Error constructing a complete pool. No partially built pool is published.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum PoolError {
    /// Invalid placement, probe policy or window geometry.
    Config(ConfigError),
    /// The required byte span is not representable.
    Overflow,
    /// Not enough backing after alignment.
    InsufficientStorage,
    /// An individual engine rejected its configuration.
    Engine {
        /// Zero-based shard index.
        index: usize,
        /// Original error from the engine.
        cause: AllocError,
    },
}

impl Display for PoolError {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "sharded pool setup failed: {self:?}")
    }
}

impl Error for PoolError {}

impl<const N: usize> FixedPools<N> {
    /// Size and alignment of each backing region in bytes.
    pub const STRIDE: usize = ROOT_BYTES;

    /// Constructs disjoint locked Buddy shards. Returns a configuration
    /// or storage error before publishing any shard.
    pub fn try_buddy<H: HomeHint>(
        backing: &mut [MaybeUninit<u8>],
        home: H,
        policy: ProbePolicy,
    ) -> Result<BuddyPool<'_, N, H>, PoolError> {
        // SAFETY: The only source of each Buddy is its own exact slice;
        // the nonreplaceable mutex remains the only public endpoint.
        unsafe {
            Self::build(backing, home, policy, |bytes| {
                buddy(bytes).map(AllocMutex::new)
            })
        }
    }

    /// Constructs locked Slabs with the same geometry and a separate Buddy
    /// per shard. Each Slab uses its default inline 16-page directory. Slab
    /// page sizes larger than the root are rejected during construction.
    pub fn try_slab<H: HomeHint>(
        backing: &mut [MaybeUninit<u8>],
        options: SlabOptions,
        home: H,
        policy: ProbePolicy,
    ) -> Result<SlabPool<'_, N, H>, PoolError> {
        // SAFETY: Each Slab obtains all pages from the private Buddy bound
        // to the exact slice. Neither that engine nor the lock is exposed.
        unsafe {
            Self::build(backing, home, policy, |bytes| {
                if options.slab_size > Self::STRIDE {
                    return Err(AllocError::unsupported_layout());
                }
                Slab::try_new_in(buddy(bytes)?, options)
                    .map(AllocMutex::new)
                    .map_err(|error| error.alloc_error())
            })
        }
    }

    // SAFETY: The closed factory must confine every returned engine to the
    // exact slice supplied for it and never leak a replacement/reset handle.
    unsafe fn build<'a, A: Release, H: HomeHint>(
        backing: &'a mut [MaybeUninit<u8>],
        home: H,
        policy: ProbePolicy,
        mut factory: impl FnMut(&'a mut [MaybeUninit<u8>]) -> Result<A, AllocError>,
    ) -> Result<ShardedAllocator<A, N, H>, PoolError> {
        policy.check(N, &home).map_err(PoolError::Config)?;
        let offset = backing.as_ptr().align_offset(Self::STRIDE);
        let end = pool_end(offset, N)?;
        let region = backing
            .get_mut(offset..end)
            .ok_or(PoolError::InsufficientStorage)?;
        let base = region.as_ptr().addr();
        base.checked_add(region.len()).ok_or(PoolError::Overflow)?;
        let ranges = array::from_fn(|i| Window::new(base + i * Self::STRIDE, Self::STRIDE));
        let owners = Windows::validate(ranges).map_err(PoolError::Config)?;
        let mut engines: [Option<A>; N] = [const { None }; N];
        for (index, bytes) in region
            .as_chunks_mut::<ROOT_BYTES>()
            .0
            .iter_mut()
            .enumerate()
        {
            match factory(bytes) {
                Ok(engine) => engines[index] = Some(engine),
                Err(cause) => {
                    for slot in engines[..index].iter_mut().rev() {
                        drop(slot.take());
                    }
                    return Err(PoolError::Engine { index, cause });
                }
            }
        }
        // The checked region has exactly N whole disjoint chunks. All
        // factories succeeded; address order matches the validated windows.
        let shards = engines.map(|engine| engine.expect("one private engine per chunk"));
        // SAFETY: Checked policy and matching exclusive sources above;
        // the factory contract preserves their ownership through moves.
        Ok(unsafe { ShardedAllocator::bind_windows(shards, home, owners, policy) })
    }
}

fn buddy(bytes: &mut [MaybeUninit<u8>]) -> Result<Engine<'_>, AllocError> {
    let geometry = Geometry::try_new(
        BuddyOptions {
            root_order: 16,
            min_order: 4,
        },
        1,
    )?;
    Buddy::try_new_in(BufferSource::new(bytes), geometry, Inline64K::new())
        .map_err(|error| error.alloc_error())
}

fn pool_end(offset: usize, count: usize) -> Result<usize, PoolError> {
    count
        .checked_mul(ROOT_BYTES)
        .and_then(|bytes| offset.checked_add(bytes))
        .ok_or(PoolError::Overflow)
}

#[cfg(test)]
mod tests {
    extern crate std;

    use core::{cell::Cell, mem::MaybeUninit, ptr::NonNull};

    use allocx_core::{AllocError, AllocRequest, Allocate, Release};

    use super::{FixedHome, FixedPools, PoolError, ProbePolicy, pool_end};

    struct FailedShard<'a> {
        dropped: &'a Cell<usize>,
        index: usize,
    }

    impl Drop for FailedShard<'_> {
        fn drop(&mut self) {
            self.dropped.set(self.dropped.get() * 10 + self.index + 1);
        }
    }

    // SAFETY: No successful allocations or live blocks.
    unsafe impl Allocate for FailedShard<'_> {
        fn try_allocate(&self, _: AllocRequest) -> Result<NonNull<u8>, AllocError> {
            Err(AllocError::exhausted())
        }
    }

    // SAFETY: The always-failing endpoint has no valid release calls.
    unsafe impl Release for FailedShard<'_> {
        unsafe fn release(&self, _: NonNull<u8>, _: AllocRequest) {}
    }

    #[test]
    fn checked_geometry_and_reverse_rollback_of_every_partial_prefix() {
        assert_eq!(pool_end(0, usize::MAX), Err(PoolError::Overflow));
        assert_eq!(pool_end(usize::MAX, 1), Err(PoolError::Overflow));
        let mut backing = std::vec![MaybeUninit::uninit(); 4 * 65536];
        for (fail, expected) in [0, 1, 21].into_iter().enumerate() {
            let dropped = Cell::new(0);
            let mut index = 0;
            // SAFETY: These closed test endpoints can never expose any allocation.
            let result = unsafe {
                FixedPools::<3>::build(
                    &mut backing,
                    FixedHome::default(),
                    ProbePolicy::OnlyHome,
                    |_| {
                        if index == fail {
                            return Err(AllocError::exhausted());
                        }
                        let shard = FailedShard {
                            dropped: &dropped,
                            index,
                        };
                        index += 1;
                        Ok(shard)
                    },
                )
            };
            assert_eq!(
                result.err(),
                Some(PoolError::Engine {
                    index: fail,
                    cause: AllocError::exhausted(),
                })
            );
            assert_eq!(dropped.get(), expected);
        }
    }
}
