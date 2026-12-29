use core::{
    alloc::Layout,
    array::from_fn,
    mem::{MaybeUninit, size_of_val},
};

use allocx_buddy::{Buddy, BuddyOptions, Geometry, Inline};
use allocx_buffer::BufferSource;
use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectOutput, LiveBlock, Release, ResizeRange,
    Trim,
};
use allocx_shard::{FixedHome, ProbePolicy, ShardedAllocator, Window};
use allocx_slab::{Inline as PageTable, Slab, SlabOptions};
use allocx_source::{Extent, ExtentSource, SourceError};
use allocx_sync::{AllocMutex, FairAllocMutex, Mutex, SpinLock};

#[cfg(feature = "owner-table")]
use allocx_shard::{Bucket, OwnerTable};

#[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
use super::meter::{Ledger, Metered};

const ROOT: usize = 65_536;
const PAGE: usize = 4096;
const BACKING: usize = 8 * ROOT;
const BATCH: usize = 8;

// Eight roots in every experiment. Subdivide the same backing instead of
// comparing a one-root allocator against eight times as much storage.
struct Bank<'a, const R: usize> {
    start: usize,
    buffers: [BufferSource<'a>; R],
}

// SAFETY: Each sub-source holds an exclusive borrow of its aligned root.
// The bank is moved with the allocator; the original storage never moves.
unsafe impl<const R: usize> ExtentSource for Bank<'_, R> {
    fn try_acquire(&mut self, req: AllocRequest) -> Result<Extent, SourceError> {
        let lease = self
            .buffers
            .iter_mut()
            .find(|b| !b.is_leased())
            .ok_or(SourceError::Exhausted)?
            .try_acquire(req)?;
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        Ledger::acquire();
        Ok(lease)
    }

    unsafe fn release_extent(&mut self, extent: Extent) {
        let i = (extent.base().addr().get() - self.start) / ROOT;
        // SAFETY: Only the unique issuer can produce a base in range i.
        unsafe { self.buffers[i].release_extent(extent) };
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        Ledger::release();
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Engine {
    Buddy,
    Slab16,
    Slab24,
    Slab64,
}

impl Engine {
    pub(crate) fn requests(self) -> [AllocRequest; BATCH] {
        let sizes = match self {
            Self::Buddy => [16, 17, 31, 32, 48, 64, 65, 256],
            Self::Slab16 => [16; BATCH],
            Self::Slab24 => [24; BATCH],
            Self::Slab64 => [64; BATCH],
        };
        let align = if self == Self::Slab64 { 64 } else { 16 };
        sizes.map(|size| {
            AllocRequest::try_new(Layout::from_size_align(size, align).expect("layout"))
                .expect("request")
        })
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum Path {
    Global,
    Serial,
    Windows,
    Fair,
    Spin,
    #[cfg(feature = "owner-table")]
    Directory,
    #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
    Collision,
    #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
    Tight,
}

#[derive(Clone, Copy)]
pub(crate) struct Fixture {
    engine: Engine,
    shards: usize,
    path: Path,
    policy: ProbePolicy,
}

pub(crate) struct Snapshot {
    live: usize,
    retained: usize,
}

impl Snapshot {
    pub(crate) fn live(&self) -> usize {
        self.live
    }

    pub(crate) fn retained(&self) -> usize {
        self.retained
    }

    fn capture(allocator: &impl Inspect) -> Vec<Self> {
        let mut nodes = [None; 64];
        let mut counters = [None; 64];
        let mut output = InspectOutput::new(&mut nodes, &mut counters).expect("empty");
        let report = output.capture(allocator);
        assert!(!report.nodes_truncated());
        output
            .nodes()
            .iter()
            .flatten()
            .filter(|n| matches!(n.component(), "allocx-buddy::Buddy" | "allocx-slab::Slab"))
            .map(|n| Self {
                live: n.stats().live_blocks().expect("count"),
                retained: n.stats().retained_bytes().expect("retained"),
            })
            .collect()
    }
}

// One virtual call in every timed arm. The benchmark never manufactures
// allocator pointers from addresses or uses home to choose a release endpoint.
pub(crate) trait Driver: Sync {
    fn grab(&self, home: usize, req: AllocRequest) -> Result<LiveBlock, AllocError>;

    /// Caller transfers unique ownership of an exact successful grab.
    unsafe fn give(&self, p: LiveBlock);

    /// The same unique ownership rule; the first byte must be initialized.
    unsafe fn grow(&self, home: usize, p: &mut LiveBlock, new: AllocRequest);

    fn snapshot(&self) -> Vec<Snapshot>;

    fn trim(&mut self) -> usize;
}

const KEEP: [ResizeRange; 1] = [ResizeRange {
    source_offset: 0,
    destination_offset: 0,
    len: 1,
}];

struct Global<A>(AllocMutex<A>);

impl<A: Trim + Inspect + Send> Driver for Global<A> {
    fn grab(&self, _: usize, req: AllocRequest) -> Result<LiveBlock, AllocError> {
        self.0.try_allocate(req.exact())
    }

    unsafe fn give(&self, p: LiveBlock) {
        // SAFETY: All grabs went through this same endpoint.
        unsafe { self.0.release(p) };
    }

    unsafe fn grow(&self, _: usize, p: &mut LiveBlock, new: AllocRequest) {
        // SAFETY: Same allocation domain, unique live block, exact old request,
        // and one initialized byte represented by the sole range.
        unsafe { self.0.try_resize(p, new.exact(), &KEEP) }.expect("resize")
    }

    fn snapshot(&self) -> Vec<Snapshot> {
        Snapshot::capture(&self.0)
    }

    fn trim(&mut self) -> usize {
        self.0
            .try_trim(usize::MAX)
            .expect("trim global")
            .bytes_released()
    }
}

// No nested engine locks. This fixture owns the mutex and never lends
// its guard or a mutable reference to its inner allocator to a caller.
struct Serial<A, const N: usize>(Mutex<ShardedAllocator<A, N>>);

impl<A: Trim + Inspect + Send, const N: usize> Driver for Serial<A, N> {
    fn grab(&self, home: usize, req: AllocRequest) -> Result<LiveBlock, AllocError> {
        self.0
            .lock()
            .lane(home)
            .expect("lane")
            .try_allocate(req.exact())
    }

    unsafe fn give(&self, p: LiveBlock) {
        // SAFETY: The exclusive lock covers the same stable set of shards.
        unsafe { self.0.lock().release(p) };
    }

    unsafe fn grow(&self, home: usize, p: &mut LiveBlock, new: AllocRequest) {
        // SAFETY: Same allocation domain, unique live block, exact old request,
        // and one initialized byte represented by the sole range.
        unsafe {
            self.0
                .lock()
                .lane(home)
                .expect("lane")
                .try_resize(p, new.exact(), &KEEP)
        }
        .expect("resize")
    }

    fn snapshot(&self) -> Vec<Snapshot> {
        Snapshot::capture(&*self.0.lock())
    }

    fn trim(&mut self) -> usize {
        let root = self.0.get_mut();
        (0..N)
            .map(|i| {
                root.try_trim_shard(i, usize::MAX)
                    .expect("shard")
                    .expect("trim serial")
                    .bytes_released()
            })
            .sum()
    }
}

struct Split<A, const N: usize>(ShardedAllocator<A, N>);

#[cfg(feature = "owner-table")]
struct Recorded<'a, A, const N: usize, const K: usize>(
    ShardedAllocator<A, N, FixedHome, OwnerTable<'a, K>>,
);

macro_rules! distributed {
    ($mode:ty $(, $k:ident)?) => {
        impl<A: Trim + Inspect + Sync, const N: usize $(, const $k: usize)?> Driver for $mode {
            fn grab(&self, home: usize, req: AllocRequest) -> Result<LiveBlock, AllocError> {
                self.0.lane(home).expect("lane").try_allocate(req.exact())
            }

            unsafe fn give(&self, p: LiveBlock) {
                // SAFETY: The root owns all lanes, including the original issuer.
                unsafe { self.0.release(p) };
            }

            unsafe fn grow(
                &self,
                home: usize,
                p: &mut LiveBlock,
                new: AllocRequest,
            ) {
                // SAFETY: Same allocation domain, unique live block, exact old request,
                // and one initialized byte represented by the sole range.
                unsafe {
                    self.0
                        .lane(home)
                        .expect("lane")
                        .try_resize(p, new.exact(), &KEEP)
                }
                .expect("resize")
            }

            fn snapshot(&self) -> Vec<Snapshot> {
                Snapshot::capture(&self.0)
            }

            fn trim(&mut self) -> usize {
                (0..N)
                    .map(|i| {
                        self.0
                            .try_trim_shard(i, usize::MAX)
                            .expect("shard")
                            .expect("trim split")
                            .bytes_released()
                    })
                    .sum()
            }
        }
    };
}

distributed!(Split<A,N>);

#[cfg(feature = "owner-table")]
distributed!(Recorded<'_, A, N, K>, K);

pub(crate) struct LayoutInfo {
    pub(crate) base: usize,
    pub(crate) metadata: usize,
}

impl Fixture {
    #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
    pub(crate) const fn root_size() -> usize {
        ROOT
    }

    #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
    pub(crate) const fn page_size() -> usize {
        PAGE
    }

    pub(crate) const fn backing_size() -> usize {
        BACKING
    }

    pub(crate) const fn batch_size() -> usize {
        BATCH
    }

    pub(crate) fn new(engine: Engine, shards: usize, path: Path, policy: ProbePolicy) -> Self {
        Self {
            engine,
            shards,
            path,
            policy,
        }
    }

    pub(crate) fn run<T>(self, mut task: impl FnMut(&mut dyn Driver, LayoutInfo) -> T) -> T {
        let mut result = None;
        let mut measure = |driver: &mut dyn Driver, info| result = Some(task(driver, info));
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        Ledger::begin();
        let mut bytes = vec![MaybeUninit::<u8>::uninit(); BACKING + ROOT - 1];
        let offset = bytes.as_ptr().align_offset(ROOT);
        let buf = &mut bytes[offset..offset + BACKING];
        let count = if self.path == Path::Global {
            1
        } else {
            self.shards
        };
        match count {
            // One spare page descriptor lets Slab reach its real upstream limit.
            // The tight control instead returns MetadataExhausted without retry.
            1 => self.build::<1, 8, 129>(buf, &mut measure),
            4 => self.build::<4, 2, 33>(buf, &mut measure),
            #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
            8 if self.path == Path::Tight => self.build::<8, 1, 16>(buf, &mut measure),
            8 => self.build::<8, 1, 17>(buf, &mut measure),
            _ => panic!("unsupported geometry"),
        }
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        assert_eq!(Ledger::leased_bytes(), 0, "extent outstanding after drop");
        result.expect("fixture ran")
    }

    fn build<const N: usize, const R: usize, const P: usize>(
        &self,
        buf: &mut [MaybeUninit<u8>],
        measure: &mut dyn FnMut(&mut dyn Driver, LayoutInfo),
    ) {
        assert_eq!(N * R * ROOT, buf.len());
        assert!(matches!(P - R * ROOT / PAGE, 0 | 1));
        let base = buf.as_ptr().addr();
        let mut parts = buf.chunks_exact_mut(R * ROOT);
        let buddies: [_; N] = from_fn(|_| {
            let bytes = parts.next().expect("shard");
            let start = bytes.as_ptr().addr();
            let mut chunks = bytes.as_chunks_mut::<ROOT>().0.iter_mut();
            let buffers = from_fn(|_| BufferSource::new(chunks.next().expect("root")));
            let geometry = Geometry::try_new(
                BuddyOptions {
                    root_order: 16,
                    min_order: 4,
                },
                R,
            )
            .expect("geometry");
            Buddy::try_new_in(
                Bank::<R> { start, buffers },
                geometry,
                Inline::<R, 1024, 13>::new(),
            )
            .expect("bank")
        });
        if self.engine == Engine::Buddy {
            self.dispatch(buddies, base, measure);
        } else {
            let req = self.engine.requests()[0];
            let options = SlabOptions {
                slot_size: req.layout().size(),
                slot_align: req.layout().align(),
                slab_size: PAGE,
            };
            let slabs = buddies
                .map(|b| Slab::try_indexed_in(b, options, PageTable::<P>::new()).expect("slab"));
            self.dispatch(slabs, base, measure);
        }
    }

    fn dispatch<A: Trim + Inspect + Send, const N: usize>(
        &self,
        shards: [A; N],
        base: usize,
        measure: &mut dyn FnMut(&mut dyn Driver, LayoutInfo),
    ) {
        let width = BACKING / N;
        #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
        let shards = {
            let mut iter = shards.into_iter().enumerate();
            let endpoints: [_; N] = from_fn(|_| {
                let (slot, inner) = iter.next().expect("slot");
                Metered::new(inner, slot, base + slot * width, width)
            });
            endpoints
        };
        let windows = from_fn(|i| Window::new(base + i * width, width));
        let home = FixedHome::new(0);
        let mut use_pool = |pool: &mut dyn Driver, extra: usize| {
            let metadata = size_of_val(pool) + extra;
            measure(pool, LayoutInfo { base, metadata });
        };
        macro_rules! locked {
            ($wrapper: ident) => {{
                // SAFETY: build split disjoint exclusive buffers, in this order,
                // into distinct banks. The engine never grows outside its bank.
                let root = unsafe {
                    ShardedAllocator::try_windows(
                        shards.map($wrapper::new),
                        windows,
                        home,
                        self.policy,
                    )
                }
                .expect("windows");
                use_pool(&mut Split(root), 0)
            }};
        }
        match self.path {
            Path::Global => use_pool(
                &mut Global(AllocMutex::new(shards.into_iter().next().expect("global"))),
                0,
            ),
            Path::Serial => {
                // SAFETY: Same fixed bank invariant, with one lock outside.
                let root =
                    unsafe { ShardedAllocator::try_windows(shards, windows, home, self.policy) }
                        .expect("serial");
                use_pool(&mut Serial(Mutex::new(root)), 0);
            }
            Path::Windows => locked!(AllocMutex),
            #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
            Path::Tight => locked!(AllocMutex),
            Path::Spin => locked!(SpinLock),
            Path::Fair => locked!(FairAllocMutex),
            #[cfg(feature = "owner-table")]
            Path::Directory => {
                // 16 workers x 8 records x at most 3 resident packets (thread,
                // inbound channel and blocked send). Even one bucket suffices.
                let mut buckets: Vec<_> = (0..16).map(|_| Bucket::<384>::new()).collect();
                let extra = size_of_val(buckets.as_slice());
                // SAFETY: Exclusive banks, disjoint directory, fixed endpoints.
                let root = unsafe {
                    ShardedAllocator::try_table(
                        shards.map(AllocMutex::new),
                        &mut buckets,
                        home,
                        self.policy,
                    )
                }
                .expect("directory");
                use_pool(&mut Recorded(root), extra);
            }
            #[cfg(all(feature = "owner-table", feature = "inspect-ext"))]
            Path::Collision => {
                let mut buckets = [Bucket::<16>::new()];
                let extra = size_of_val(&buckets);
                // SAFETY: The same invariants hold for a single small bucket.
                let root = unsafe {
                    ShardedAllocator::try_table(
                        shards.map(AllocMutex::new),
                        &mut buckets,
                        home,
                        self.policy,
                    )
                }
                .expect("directory");
                use_pool(&mut Recorded(root), extra);
            }
        }
    }
}
