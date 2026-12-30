#![no_std]
#![no_main]
#![deny(unsafe_op_in_unsafe_fn)]

mod graph_paths;
mod indextree_paths;
#[cfg(feature = "panic-api")]
mod panic_paths;
mod regex_paths;

#[cfg(feature = "serde")]
mod serde_coverage;
#[cfg(feature = "serde")]
mod serde_paths;

use allocx_simd::Engine;

use core::{
    alloc::Layout,
    ffi::{c_int, c_void},
    hash::{BuildHasher, BuildHasherDefault, Hasher},
    mem::MaybeUninit,
    panic::PanicInfo,
    ptr::{NonNull, addr_of_mut, read_volatile, write_volatile},
    slice::from_raw_parts_mut,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

use allocx::{
    arc::Arc,
    arena::{Arena, Bump, ScopeOutcome, TailReclaim},
    binary_heap::BinaryHeap,
    boxed::Box,
    btree::{BTreeMap as OrderedMap, BTreeSet as OrderedSet, Classic, Entry},
    buddy::{Allocated, Borrowed, Buddy, BuddyOptions, Geometry, Index16, Index32, Inline4K},
    buffer::BufferSource,
    cache::{
        Cache, CacheBudget, CacheClass, CacheConfig, CachePolicy, OwnerRegistry, ReapBudget,
        ThreadCacheClass, ThreadCacheStorage,
    },
    classes::{SizeClass, SizeClasses},
    core::{
        AllocError, AllocGoal, AllocRequest, Allocate, Domain, DomainMember, Endpoint,
        InspectCounter, InspectNode, InspectOutput, LiveBlock, Rebuild, Release, Trim, TryClone,
        TryDefaultIn, TryFromIterIn, TryMapIn, TryPush, Vm,
    },
    cow::Cow,
    deque::{LinkedList, VecDeque},
    hash::{Backend, HashMap, HashSet, Swiss, TphtChained},
    hasher::{FoldBuild, Sip13Build, Xxh3Bytes},
    indexmap::{IndexMap, IndexSet},
    interop::{FromAllocator, LocalStdBridge, StdOps},
    numa::{Enforcement, NumaPolicy, NumaSetup, NumaVmSource, PlacementPolicy, PlacementResult},
    quota::{BudgetLimits, Overlap, Quota, QuotaLimits, ShardedQuota, SharedBook, Watermarks},
    rc::Rc,
    route::{Fallback, FallbackPolicy},
    scratch::try_with_vec,
    shard::{Bucket, FixedHome, FixedPools, ProbePolicy, ShardedAllocator},
    slab::{Borrowed as SlabBorrowed, Slab, SlabOptions, WindowSlab},
    slotmap::SlotMap,
    source::ExtentSource,
    stats::{AtomicStats, PeakMode, Stats},
    string::String,
    sync::{AllocMutex, FairAllocMutex, Mutex, SpinLock},
    thinvec::ThinVec,
    tls::LocalKey,
    vec::Vec,
    vm::{PageState, PurgeLimits, VmMode, VmOptions, VmPlan, VmSource},
};
use allocx_lock::RawMutex;

#[repr(align(4))]
struct ScratchBytes([MaybeUninit<u8>; 64]);

#[derive(Default)]
struct FixtureHash(u64);

type Builder = BuildHasherDefault<FixtureHash>;

impl Hasher for FixtureHash {
    fn finish(&self) -> u64 {
        self.0
    }

    fn write(&mut self, bytes: &[u8]) {
        for &byte in bytes {
            self.0 = self.0.rotate_left(7) ^ u64::from(byte);
        }
    }
}

type BTreeMap<K, V, A> = OrderedMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedSet<K, A, Classic>;
type PlusMap<K, V, A> = OrderedMap<K, V, A>;
type PlusSet<K, A> = OrderedSet<K, A>;

fn budget_roundtrip<A: Release>(allocator: &A) -> bool {
    let book = SharedBook::<2>::new(
        BudgetLimits::unlimited()
            .with_overlap(4096, 3)
            .with_metadata(4096)
            .with_transient(4096),
    );
    let Ok(endpoint) = book.bind::<Endpoint>() else {
        return false;
    };
    let Ok(rebuild) = book.bind::<Rebuild>() else {
        return false;
    };
    let mut table = HashMap::<u32, u8, _, _, Swiss, _>::with_budget_in(
        Builder::default(),
        Overlap::new(allocator, endpoint),
        rebuild,
    );
    let ok = table.try_insert(5, 8).is_ok()
        && table.try_reserve(64).is_ok()
        && table.get(&5) == Some(&8);
    drop(table);
    book.stop_admission();
    ok && book.is_drained() && book.snapshot().transient().peak_charged != 0
}

fn hash_roundtrip<B: Backend<u32>, A: Release>(alloc: &A) -> bool {
    let Ok(mut map) = HashMap::<u32, u8, _, Builder, B>::try_from_iter_in([(1, 7)], alloc) else {
        return false;
    };
    let Ok(mut set) = HashSet::<u32, _, Builder, B>::try_from_iter_in([2], alloc) else {
        return false;
    };
    #[cfg(feature = "panic-api")]
    {
        let empty: HashMap<u32, u8, CacheAllocator, Builder, B> = [].into_iter().collect();
        let keys: HashSet<u32, CacheAllocator, Builder, B> = [].into_iter().collect();
        map.extend(empty);
        set.extend(keys);
    }
    map.try_reserve(124).is_ok()
        && map.get(&1) == Some(&7)
        && map.remove(&1) == Some(7)
        && set.contains(&2)
        && set.remove(&2)
}

fn indexmap_roundtrip<A: Release>(alloc: &A) -> bool {
    let mut map = IndexMap::with_hasher_in(Builder::default(), alloc);
    let mut set = IndexSet::with_hasher_in(Builder::default(), alloc);
    map.try_insert(11_u32, 5_u32).is_ok()
        && map.try_insert(8, 7).is_ok()
        && map.try_reserve(19).is_ok()
        && map.get_at(0) == Some((&11, &5))
        && map.shift_remove_key(&11) == Some((11, 5))
        && map.rank_of(&8) == Some(0)
        && set.try_insert(25_u32).is_ok()
        && set.try_insert(17).is_ok()
        && set.swap_remove_at(0) == Some(25)
        && set.into_iter().next() == Some(17)
}

#[inline(never)]
fn capability_roundtrip<A: Release>(alloc: &A) -> bool {
    let Ok(mut source) = Vec::<u8, _>::try_default_in(alloc);
    if source.try_extend_from_slice(&[1, 2, 3]).is_err() {
        return false;
    }
    let Ok(mapped) = TryMapIn::try_map_in(&source, alloc, |n| Ok::<_, ()>(u32::from(*n))) else {
        return false;
    };
    let Ok(mut thin) = ThinVec::try_default_in(alloc);
    if thin.try_push(5_u8).is_err() {
        return false;
    }
    let Ok(thin) = thin.try_map_in(alloc, |n| Ok::<_, ()>(u16::from(*n) + 1)) else {
        return false;
    };
    let Ok(mut ring) = VecDeque::try_default_in(alloc);
    if ring.try_push_back(9_u8).is_err() {
        return false;
    }
    let Ok(ring) = ring.try_map_in(alloc, |n| Ok::<_, ()>(u32::from(*n))) else {
        return false;
    };
    let Ok(slots) = SlotMap::<u8, _>::try_from_iter_in([3, 4], alloc) else {
        return false;
    };
    let Ok(b) = Box::<u32, _>::try_default_in(alloc) else {
        return false;
    };
    let Ok(rc) = Rc::<u32, _>::try_default_in(alloc) else {
        return false;
    };
    let Ok(arc) = Arc::<u32, _>::try_default_in(alloc) else {
        return false;
    };
    let Ok(table) = HashMap::<u8, u8, _, Builder>::try_default_in(alloc);
    mapped.as_slice() == [1, 2, 3]
        && thin.as_slice() == [6]
        && ring.get(0) == Some(&9)
        && slots.len() == 2
        && *b == 0
        && *rc == 0
        && *arc == 0
        && table.is_empty()
}

struct TlsAllocator {
    allocated: AtomicBool,
}

const CACHE_BACKING_SIZE: usize = 16384;

#[repr(align(4096))]
struct CacheBacking([MaybeUninit<u8>; CACHE_BACKING_SIZE]);

#[cfg_attr(feature = "panic-api", derive(Default))]
struct CacheAllocator;

#[repr(align(16))]
struct TlsStorage([MaybeUninit<u8>; 128]);

static CACHE_NEXT: AtomicUsize = AtomicUsize::new(0);
static OWNERS: OwnerRegistry<CacheAllocator, 1, 1, 2> = OwnerRegistry::new();
#[cfg(not(feature = "inspect-ext"))]
static CACHE_STORAGE: ThreadCacheStorage<CacheAllocator, 1, 1> = ThreadCacheStorage::new();
#[cfg(feature = "inspect-ext")]
static CACHE_STORAGE: ThreadCacheStorage<
    CacheAllocator,
    1,
    1,
    allocx::core::Unmetered,
    allocx::cache::ClassEvents<1>,
> = ThreadCacheStorage::new();
static CACHE_UPSTREAM: CacheAllocator = CacheAllocator;
static mut CACHE_BACKING: CacheBacking =
    CacheBacking([const { MaybeUninit::uninit() }; CACHE_BACKING_SIZE]);

static TLS_ALLOCATOR: TlsAllocator = TlsAllocator {
    allocated: AtomicBool::new(false),
};

// SAFETY: The atomic bump pointer gives each successful request a disjoint, aligned range.
unsafe impl Allocate for CacheAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        let layout = request.layout();
        // SAFETY: The bump pointer grants each caller a disjoint range in this static backing.
        let base = unsafe {
            addr_of_mut!(CACHE_BACKING.0)
                .cast::<MaybeUninit<u8>>()
                .cast::<u8>()
        };
        let base_address = base as usize;
        let mut current = CACHE_NEXT.load(Ordering::Relaxed);
        loop {
            let Some(current_address) = base_address.checked_add(current) else {
                return Err(AllocError::exhausted());
            };
            let Some(aligned_address) = current_address
                .checked_add(layout.align() - 1)
                .map(|address| address & !(layout.align() - 1))
            else {
                return Err(AllocError::exhausted());
            };
            let Some(end_address) = aligned_address.checked_add(layout.size()) else {
                return Err(AllocError::exhausted());
            };
            let Some(end_offset) = end_address.checked_sub(base_address) else {
                return Err(AllocError::exhausted());
            };
            if end_offset > CACHE_BACKING_SIZE {
                return Err(AllocError::exhausted());
            }
            match CACHE_NEXT.compare_exchange_weak(
                current,
                end_offset,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    let pointer = unsafe { base.add(aligned_address - base_address) };
                    let pointer = NonNull::new(pointer).ok_or_else(AllocError::exhausted)?;
                    return {
                        // SAFETY: The fresh disjoint allocation meets the exact layout.
                        Ok(unsafe {
                            LiveBlock::issue(pointer, goal, goal.request().layout().size())
                        })
                    };
                }
                Err(next) => current = next,
            }
        }
    }
}

// SAFETY: This link fixture holds process-lifetime storage and does not reclaim bump allocations.
unsafe impl Release for CacheAllocator {
    unsafe fn release(&self, _: LiveBlock) {}
}

static TLS_KEY: LocalKey<usize, TlsAllocator> = LocalKey::new(&TLS_ALLOCATOR);
static mut TLS_STORAGE: TlsStorage = TlsStorage([const { MaybeUninit::uninit() }; 128]);
static mut VM_METADATA: [PageState; 16] = [PageState::ReservedFree; 16];

// SAFETY: The atomic flag grants one live block, and the fixed storage meets its checked layout.
unsafe impl Allocate for TlsAllocator {
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let request = goal.request();
        if request.layout().size() > 128
            || request.layout().align() > 16
            || self
                .allocated
                .compare_exchange(false, true, Ordering::AcqRel, Ordering::Acquire)
                .is_err()
        {
            return Err(AllocError::exhausted());
        }
        // SAFETY: The fixed storage is 16-byte aligned, large enough, and has a single live owner.
        let pointer = unsafe {
            addr_of_mut!(TLS_STORAGE.0)
                .cast::<MaybeUninit<u8>>()
                .cast::<u8>()
        };
        match NonNull::new(pointer) {
            Some(pointer) => {
                // SAFETY: The fresh disjoint allocation meets the exact layout.
                Ok(unsafe { LiveBlock::issue(pointer, goal, goal.request().layout().size()) })
            }
            None => {
                self.allocated.store(false, Ordering::Release);
                Err(AllocError::exhausted())
            }
        }
    }
}

// SAFETY: Release is called only for the unique fixed block allocated by this allocator.
unsafe impl Release for TlsAllocator {
    unsafe fn release(&self, _: LiveBlock) {
        self.allocated.store(false, Ordering::Release);
    }
}

#[repr(align(4096))]
struct AlignedSlabStorage([MaybeUninit<u8>; 4096]);

static mut STORAGE: [MaybeUninit<u8>; 4096] = [const { MaybeUninit::uninit() }; 4096];
static mut SLAB_STORAGE: AlignedSlabStorage =
    AlignedSlabStorage([const { MaybeUninit::uninit() }; 4096]);
#[repr(align(4096))]
struct AlignedLargeStorage([MaybeUninit<u8>; 4096]);

static mut LARGE_STORAGE: AlignedLargeStorage =
    AlignedLargeStorage([const { MaybeUninit::uninit() }; 4096]);

fn interop_roundtrip() -> bool {
    // SAFETY: This fixed fixture performs checked bump allocation and
    // block retirement without doing any allocation or unwinding on release.
    let ops = unsafe { StdOps::certify(&CACHE_UPSTREAM) };
    let root = LocalStdBridge::<_, 1>::exact(ops);
    let view = root.allocator();
    // SAFETY: The bridge root is fixed and releases through this same
    // non-allocating endpoint.
    let allocator = unsafe { FromAllocator::with_release(&view) };
    let Ok(request) = AllocRequest::try_new(Layout::new::<u32>()) else {
        return false;
    };
    let Ok(block) = allocator.try_allocate(request.exact()) else {
        return false;
    };
    let ok = block.granted_len() == request.layout().size();
    // SAFETY: No values or references were created, and the record is unique.
    unsafe { allocator.release(block) };
    ok && root.try_unbind().is_ok()
}

fn linked_algorithms<A: Release>(a: &A) -> bool {
    use allocx::core::{ViaClone, typed::ReservePolicy};

    let mut data = [Some((1_u32, 2)), Some((3, 4))];
    let Ok(mut index) = BTreeMap::try_from_sorted_slots_with_backend_in(&mut data, a) else {
        return false;
    };
    let Ok(mut right) = index.try_split_off_in(&2, a) else {
        return false;
    };
    let mut keys = [Some(1_u32), Some(3)];
    let Ok(mut set) = PlusSet::try_from_sorted_slots_in(&mut keys, a) else {
        return false;
    };
    let Ok(mut rest) = set.try_split_off_in(&2, a) else {
        return false;
    };
    if index.try_append(&mut right).is_err() || set.try_append(&mut rest).is_err() {
        return false;
    }
    let mut text = String::new_in(a);
    let mut list = LinkedList::new_in(a);
    let mut batch = Vec::new_in(a);
    let mut values = Vec::new_in(a);
    let mut ring = VecDeque::new_in(a);
    if ring
        .try_extend_from_slice_with(&[3u8, 1], ReservePolicy::grow())
        .is_err()
        || ring.pop_front() != Some(3)
        || text
            .try_write_fmt_with(format_args!("{}", index.len()), ReservePolicy::grow())
            .is_err()
        || text.as_str() != "2"
        || list.cursor_front_mut().try_insert(set.len()).is_err()
        || batch.try_push(5_u32).is_err()
        || values.try_push(4_u32).is_err()
        || values.try_drain(0..1).is_err()
    {
        return false;
    }
    let mut heap = BinaryHeap::from_vec(values);
    let mut lookup = HashMap::<u32, u8, _, _, Swiss>::with_hasher_in(
        BuildHasherDefault::<FixtureHash>::default(),
        a,
    );
    let Ok(mut owner) = Arc::try_new_cyclic_in(|_| Ok::<_, ()>(ViaClone::new(7_u32)), a) else {
        return false;
    };
    heap.try_append_batch_with(&mut batch, &mut [0], ReservePolicy::known())
        .is_ok()
        && heap.pop() == Some(5)
        && lookup.try_insert(1, 2).is_ok()
        && lookup.get_many([&1, &0]) == [Some(&2), None]
        && lookup.try_get_disjoint_mut([&1, &0]).is_ok()
        && Arc::try_make_mut_in(&mut owner, a).is_ok()
}

fn linked_sharding() -> bool {
    let mut backing = [MaybeUninit::uninit(); 2 * 65536];
    let home = FixedHome::default();
    let policy = ProbePolicy::OnlyHome;
    let Ok(pool) = FixedPools::<1>::try_buddy(&mut backing, home, policy) else {
        return false;
    };
    let mut buckets = [Bucket::<2>::new()];
    // SAFETY: The only endpoint is a private, immutable, disjoint fixed
    // pool. Its backing is separate from the directory and lives longer.
    let Ok(root) = (unsafe { ShardedAllocator::try_table([pool], &mut buckets, home, policy) })
    else {
        return false;
    };
    let Ok(req) = AllocRequest::try_new(Layout::new::<u64>()) else {
        return false;
    };
    let Some(lane) = root.lane(0) else {
        return false;
    };
    let Ok(ptr) = lane.try_allocate(req.exact()) else {
        return false;
    };
    // SAFETY: Exactly the unique allocation of this request from the root.
    unsafe { root.release(ptr) };
    true
}

fn linked_accounting() -> bool {
    let limits = QuotaLimits::new(1024, 8);
    let marks = Watermarks::new(QuotaLimits::new(128, 1), QuotaLimits::new(256, 2));
    let Ok(quota) = ShardedQuota::<_, 2>::try_new(&CACHE_UPSTREAM, limits, marks) else {
        return false;
    };
    // Exercise the opt-in joint ledger in the actual freestanding caller.
    let Ok(access) =
        ShardedQuota::<_, 2>::try_with_access_limit(&CACHE_UPSTREAM, limits, marks, 32)
    else {
        return false;
    };
    let Ok(spec) = AllocRequest::try_new(Layout::new::<u64>()) else {
        return false;
    };
    let Ok(goal) = spec.with_ceiling(32) else {
        return false;
    };
    let Ok(live) = access.try_allocate(goal) else {
        return false;
    };
    let actual = live.granted_len();
    let matched = access.try_access_snapshot().is_ok_and(|s| {
        s.live_accessible_bytes() == actual && s.quota().live_requested_bytes() == 8
    });
    // SAFETY: This exact endpoint issued the one live record above.
    unsafe { access.release(live) };
    if !matched
        || !access
            .try_access_snapshot()
            .is_ok_and(|s| s.live_accessible_bytes() == 0)
    {
        return false;
    }
    let Ok(stats) = AtomicStats::<_, 2>::try_new(quota, PeakMode::Exact) else {
        return false;
    };
    let Some(worker) = stats.quota_lane(1) else {
        return false;
    };
    let Ok(request) = AllocRequest::try_new(Layout::new::<u64>()) else {
        return false;
    };
    let Ok(mut block) = worker.try_allocate(request.exact()) else {
        return false;
    };
    // SAFETY: The same domain owns this block; no initialized payload is retained.
    let _ = unsafe { stats.try_resize(&mut block, request.exact(), &[]) };
    // SAFETY: Both resize outcomes have this exact request and the same root.
    unsafe { stats.release(block) };
    stats
        .try_snapshot()
        .is_ok_and(|sample| sample.stats().live_blocks() == Some(0))
}

fn iterator_roundtrip<A: Release>(a: &A) -> bool {
    let Ok(mut ring) = VecDeque::try_from_iter_in([1_u32, 2], a) else {
        return false;
    };
    for item in &mut ring {
        *item += 1;
    }
    let Ok(mut list) = LinkedList::try_from_iter_in(ring, a) else {
        return false;
    };
    if list.try_extend(&mut [4].into_iter()).is_err() {
        return false;
    }
    let Ok(mut heap) = BinaryHeap::try_from_iter_in(list, a) else {
        return false;
    };
    if heap.try_extend(&mut [5].into_iter()).is_err() || heap.pop() != Some(5) {
        return false;
    }
    #[cfg(feature = "panic-api")]
    {
        let mut text: String<CacheAllocator> = [].into_iter().collect();
        let mut vector: Vec<(), CacheAllocator> = [()].into_iter().collect();
        let mut ring: VecDeque<(), CacheAllocator> = [()].into_iter().collect();
        let mut list: LinkedList<u32, CacheAllocator> = [].into_iter().collect();
        let empty: BinaryHeap<u32, CacheAllocator> = [].into_iter().collect();
        vector.extend([()]);
        ring.extend(vector);
        text.extend([]);
        list.extend(empty);
        heap.extend(list);
        if ring.len() != 3 || !text.is_empty() {
            return false;
        }
        let mut live = String::new_in(a);
        live.extend(['a', '林']);
        let mut queue = VecDeque::new_in(a);
        queue.extend([6_u32]);
        let mut nodes = LinkedList::new_in(a);
        nodes.extend(queue);
        heap.extend(nodes);
        if live.as_str() != "a林" || heap.pop() != Some(6) {
            return false;
        }
    }
    heap.into_sorted_vec().as_slice() == [2, 3, 4]
}

fn linked_transfer<A: Release>(endpoint: A) -> bool {
    let domain = Domain::new(endpoint);
    let handle = domain.handle();
    let erased: &dyn DomainMember = &handle;
    let mut dst = LinkedList::new_in(erased);
    let mut src = LinkedList::new_in(domain.handle());
    src.try_push_back(5_u32).is_ok()
        && src.try_push_back(6_u32).is_ok()
        && dst.try_splice_range(0, &mut src, 0..1).is_ok()
        && dst.try_append(&mut src).is_ok()
        && src.is_empty()
        && dst.pop_front() == Some(5)
        && dst.pop_back() == Some(6)
}

#[unsafe(no_mangle)]
pub extern "C" fn main() -> i32 {
    #[cfg(feature = "panic-api")]
    if !panic_paths::exercise() {
        return -119;
    }
    if Engine::current().count_byte(&[0x80; 129], 0x80) != 129 {
        return -109;
    }
    if !linked_transfer(AllocMutex::new(CacheAllocator))
        || !linked_transfer(FairAllocMutex::new(CacheAllocator))
    {
        return -103;
    }
    if !linked_sharding() {
        return -104;
    }
    if !linked_accounting() {
        return 74;
    }
    // These operations must link with no std, no OS entropy and no global allocator.
    let key = core::hint::black_box(42u64);
    let digest = FoldBuild::with_seed(7).hash_one(key)
        ^ Sip13Build::with_key([3; 16]).hash_one(key)
        ^ Xxh3Bytes::new(11).hash_bytes(&key.to_le_bytes());
    core::hint::black_box(digest);
    if !indextree_paths::exercise() {
        return -110;
    }
    let lock = Mutex::new(());
    drop(lock.lock());

    let metadata_pointer = addr_of_mut!(VM_METADATA).cast::<PageState>();
    // SAFETY: The VM source exclusively borrows the fixed metadata table for its lifetime.
    let metadata = unsafe { from_raw_parts_mut(metadata_pointer, 16) };
    let vm_source = match VmSource::try_new(1, metadata) {
        Ok(source) => source,
        Err(_) => return -53,
    };
    let mut numa_source = match NumaVmSource::try_new(
        vm_source,
        PlacementPolicy::new(NumaPolicy::Default, Enforcement::Strict),
    ) {
        NumaSetup::Configured(source) => source,
        NumaSetup::Rejected(_) => return -59,
    };
    #[cfg(feature = "inspect-ext")]
    {
        use allocx::core::{InspectOutput, diagnostics::DiagnosticRequest};
        let profiled = allocx::sync::ProfiledFairMutex::new(());
        drop(profiled.lock());
        let mut nodes = [None; 3];
        let mut records = [None; 32];
        let Ok(mut output) = InspectOutput::with_diagnostics(
            &mut nodes,
            &mut [],
            &mut records,
            DiagnosticRequest::cheap(),
        ) else {
            return -106;
        };
        output.capture(&numa_source);
        output.capture(&profiled.view());
        if output.diagnostics().is_empty() {
            return -107;
        }
    }
    let vm_layout = match Layout::from_size_align(1, 1) {
        Ok(layout) => layout,
        Err(_) => return -55,
    };
    let vm_request = match AllocRequest::try_new(vm_layout) {
        Ok(request) => request,
        Err(_) => return -56,
    };
    let vm_outcome = match numa_source.try_acquire_with_report(vm_request) {
        Ok(outcome) => outcome,
        Err(_) => return -57,
    };
    if vm_outcome.report.result != PlacementResult::Accepted {
        return -60;
    }
    // SAFETY: The exact extent was just acquired from this source and no block was derived from it.
    unsafe { numa_source.release_extent(vm_outcome.extent) };
    if numa_source.try_close().is_err() {
        return -54;
    }

    #[repr(align(8))]
    struct VmStorage([MaybeUninit<u8>; 128]);

    let mut storage = VmStorage([MaybeUninit::uninit(); 128]);
    for mode in [VmMode::Bitmap, VmMode::Runs] {
        let Ok(plan) = VmPlan::try_new(1, mode, VmOptions::default()) else {
            return -55;
        };
        let book = SharedBook::<1>::new(
            BudgetLimits::unlimited()
                .with_reservation(plan.reserved_len())
                .with_committed(plan.page_size())
                .with_metadata(storage.0.len()),
        );
        let Ok(port) = book.bind::<Vm>() else {
            return -53;
        };
        let Ok(mut indexed) = VmSource::try_indexed_budgeted_in(plan, &mut storage.0, port) else {
            return -53;
        };
        let Ok(extent) = indexed.try_acquire(vm_request) else {
            return -57;
        };
        // SAFETY: No block was derived from this exact live lease.
        unsafe { indexed.release_extent(extent) };
        let limits = PurgeLimits {
            max_pages: 1,
            max_calls: 1,
            max_checks: 1,
        };
        if indexed
            .try_purge_step(limits)
            .map(|report| report.completed_pages)
            != Ok(1)
            || indexed.try_close().is_err()
        {
            return -54;
        }
        if book.snapshot().committed().charged != 0 || book.snapshot().reservation().charged != 0 {
            return -54;
        }
        drop(indexed);
        book.stop_admission();
        if !book.is_drained() {
            return -54;
        }
    }

    if TLS_KEY.try_with_or_init(|| 53, |value| *value).ok() != Some(53) {
        return -52;
    }

    let cache_class_layout = match Layout::from_size_align(32, 8) {
        Ok(layout) => layout,
        Err(_) => return -61,
    };
    let cache_class = match ThreadCacheClass::try_new(cache_class_layout) {
        Ok(class) => class,
        Err(_) => return -62,
    };
    let cache = match CACHE_STORAGE.try_init_in(
        &CACHE_UPSTREAM,
        &OWNERS,
        CacheConfig {
            classes: [cache_class],
            budget: Some(CacheBudget::new(512, [512], 128, 384)),
            policy: CachePolicy::default().with_managed(true),
        },
    ) {
        Ok(cache) => cache,
        Err(_) => return -63,
    };
    if cache.try_register_current_thread().is_err() {
        return -95;
    }
    let cache_request_layout = match Layout::from_size_align(8, 8) {
        Ok(layout) => layout,
        Err(_) => return -64,
    };
    let cache_request = match AllocRequest::try_new(cache_request_layout) {
        Ok(request) => request,
        Err(_) => return -65,
    };
    let cached = match cache.try_allocate(cache_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => return -66,
    };
    // SAFETY: `cached` is the unique live request returned by this cache.
    unsafe { cache.release(cached) };
    if cache.handoff_current_thread().is_err() {
        return -96;
    }
    let Ok(scan) = cache.reap_retired(ReapBudget {
        slots: 2,
        classes: 1,
        blocks: 1,
    }) else {
        return -97;
    };
    if !scan.work.is_some_and(|work| work.finish().complete)
        || cache.snapshot().charged_bytes != Some(0)
    {
        return -98;
    }
    if cache.try_register_current_thread().is_err() || cache.retire_current_thread().is_err() {
        return -99;
    }

    let lock = RawMutex::new();
    // SAFETY: This local lock remains alive and is used by this thread only.
    unsafe { lock.lock() };
    // SAFETY: The main function owns the lock acquired immediately above.
    unsafe { lock.unlock() };

    let storage_pointer = addr_of_mut!(STORAGE).cast::<MaybeUninit<u8>>();
    // SAFETY: `STORAGE` is exclusively borrowed for this call and the slice covers its full size.
    let storage = unsafe { from_raw_parts_mut(storage_pointer, 4096) };
    let layout = match Layout::from_size_align(4096, 1) {
        Ok(layout) => layout,
        Err(_) => return -1,
    };
    let request = match AllocRequest::try_new(layout) {
        Ok(request) => request,
        Err(_) => return -2,
    };
    let mut temporary = ScratchBytes([MaybeUninit::uninit(); 64]);
    let Ok(layout) = Layout::from_size_align(64, 4) else {
        return -103;
    };
    let Ok(tail_request) = AllocRequest::try_new(layout) else {
        return -104;
    };
    let Ok(mut tail) = Arena::try_new_in(
        BufferSource::new(&mut temporary.0),
        tail_request,
        TailReclaim,
    ) else {
        return -105;
    };
    let result = try_with_vec(&mut tail, |v| {
        for value in 0..16_u32 {
            if v.try_push(value).is_err() {
                return false;
            }
        }
        v.pop() == Some(15)
    });
    if !matches!(result, Ok(ScopeOutcome::Rewound(true))) || tail.used() != 0 {
        return -106;
    }

    let Ok(root) = Vec::<u32, _>::try_with_capacity_in(16, &tail) else {
        return -107;
    };
    drop(root);
    if tail.used() != 0 {
        return -108;
    }

    let mut arena = match Arena::try_new_in(BufferSource::new(storage), request, Bump) {
        Ok(arena) => arena,
        Err(_) => return -3,
    };
    let scoped = arena.try_scope(|frame| {
        let mut scratch = Vec::new_in(frame);
        TryPush::try_push(&mut scratch, 7_u32).is_ok() && TryClone::try_clone(&scratch).is_ok()
    });
    if !matches!(scoped, Ok(ScopeOutcome::Rewound(true))) || arena.used() != 0 {
        return -101;
    }
    let iterated = arena.try_scope(|frame| iterator_roundtrip(frame));
    if !matches!(iterated, Ok(ScopeOutcome::Rewound(true))) || arena.used() != 0 {
        return -109;
    }
    #[cfg(feature = "serde")]
    if !matches!(
        arena.try_scope(|frame| serde_paths::exercise(&frame) && serde_coverage::exercise(&frame)),
        Ok(ScopeOutcome::Rewound(true))
    ) || arena.used() != 0
    {
        return -120;
    }
    let budgeted = arena.try_scope(|frame| budget_roundtrip(frame));
    if !matches!(budgeted, Ok(ScopeOutcome::Rewound(true))) || arena.used() != 0 {
        return -110;
    }
    let swiss = arena.try_scope(|frame| hash_roundtrip::<Swiss, _>(frame));
    let chained = arena.try_scope(|frame| hash_roundtrip::<TphtChained, _>(frame));
    if !matches!(swiss, Ok(ScopeOutcome::Rewound(true)))
        || !matches!(chained, Ok(ScopeOutcome::Rewound(true)))
        || arena.used() != 0
    {
        return -102;
    }
    if !matches!(
        arena.try_scope(|frame| indexmap_roundtrip(frame)),
        Ok(ScopeOutcome::Rewound(true))
    ) || arena.used() != 0
    {
        return -121;
    }
    if !matches!(
        arena.try_scope(|frame| capability_roundtrip(frame)),
        Ok(ScopeOutcome::Rewound(true))
    ) || arena.used() != 0
    {
        return -124;
    }
    let mut values = Vec::new_in(&arena);
    for value in [7_u32, 8, 9, 10, 11] {
        if values.try_push(value).is_err() {
            return -4;
        }
    }
    let mut index = BTreeMap::with_backend_in(&arena);
    if index
        .try_extend(&mut [(3_u32, 12_u32)].into_iter())
        .is_err()
    {
        return -5;
    }
    if index.get(&3) != Some(&12) {
        return -6;
    }
    let Ok(Entry::Vacant(entry)) = index.try_entry(4) else {
        return -70;
    };
    if entry.try_insert(16).is_err() {
        return -71;
    }
    let Ok(range) = index.try_range_mut(3..=4) else {
        return -72;
    };
    for (_, value) in range {
        *value += 1;
    }
    if index.extract_if(|key, _| *key == 4).next() != Some((4, 17)) {
        return -73;
    }
    let mut keys = BTreeSet::with_backend_in(&arena);
    if keys.try_extend(&mut [17_u32].into_iter()).is_err() {
        return -7;
    }
    if !keys.contains(&17) {
        return -8;
    }
    let mut plus_index = PlusMap::new_in(&arena);
    if plus_index
        .try_extend(&mut (0_u32..96).map(|key| (key, key * 2)))
        .is_err()
    {
        return -67;
    }
    if plus_index.get(&73) != Some(&146) || plus_index.iter().len() != 96 {
        return -68;
    }
    let mut plus_keys = PlusSet::new_in(&arena);
    if plus_keys.try_extend(&mut [23_u32].into_iter()).is_err() || !plus_keys.contains(&23) {
        return -69;
    }
    let boxed = match Box::try_new_in(19_u32, &arena) {
        Ok(boxed) => boxed,
        Err(_) => return -21,
    };
    if *boxed != 19 {
        return -22;
    }
    drop(boxed);
    let mut text = String::new_in(&arena);
    if text.try_push_str("allocx UTF-8").is_err() || text.as_str() != "allocx UTF-8" {
        return -9;
    }
    let mut cow = Cow::borrowed("borrowed", &arena);
    let Ok(owned_text) = cow.try_to_mut() else {
        return -23;
    };
    if owned_text.try_push_str(" owned").is_err() || &*cow != "borrowed owned" {
        return -24;
    }
    let mut queue = VecDeque::new_in(&arena);
    if queue.try_push_back(21_u32).is_err() || queue.try_push_front(20_u32).is_err() {
        return -10;
    }
    if queue.pop_front() != Some(20) || queue.pop_back() != Some(21) {
        return -11;
    }
    let mut heap = BinaryHeap::new_in(&arena);
    if heap.try_push(4_u32).is_err() || heap.try_push(9_u32).is_err() {
        return -12;
    }
    if heap.pop() != Some(9) {
        return -13;
    }
    let sorted = heap.into_sorted_vec();
    if sorted.as_slice() != [4] {
        return -14;
    }
    drop(sorted);
    let shared = match Rc::try_new_in(31_u32, &arena) {
        Ok(shared) => shared,
        Err(_) => return -15,
    };
    let weak = match shared.try_downgrade() {
        Ok(weak) => weak,
        Err(_) => return -16,
    };
    drop(shared);
    if !matches!(weak.try_upgrade(), Ok(None)) {
        return -17;
    }
    drop(weak);
    let atomic_shared = match Arc::try_new_in(37_u32, &arena) {
        Ok(shared) => shared,
        Err(_) => return -18,
    };
    let atomic_weak = match atomic_shared.try_downgrade() {
        Ok(weak) => weak,
        Err(_) => return -19,
    };
    drop(atomic_shared);
    if !matches!(atomic_weak.try_upgrade(), Ok(None)) {
        return -20;
    }
    drop(atomic_weak);

    // SAFETY: `SLAB_STORAGE` is exclusively accessed during this call.
    let slab_storage_pointer = unsafe { addr_of_mut!(SLAB_STORAGE.0).cast::<MaybeUninit<u8>>() };
    // SAFETY: `SLAB_STORAGE` is exclusively borrowed for this call and is 4096-byte aligned.
    let slab_storage = unsafe { from_raw_parts_mut(slab_storage_pointer, 4096) };
    let geometry = match Geometry::try_new(
        BuddyOptions {
            root_order: 12,
            min_order: 4,
        },
        1,
    ) {
        Ok(g) => g,
        Err(_) => return -75,
    };
    // A separate arena-backed table precedes the data lease; dropping the
    // engine must return both before the same buffer can be used again.
    let trial = match Buddy::try_new_in(
        BufferSource::new(&mut *slab_storage),
        geometry,
        Allocated::<_, Index32>::new(&arena),
    ) {
        Ok(b) => b,
        Err(_) => return -76,
    };
    drop(trial);
    // The window really runs without global alloc: caller-owned directory
    // plus a page with enough byte slots to require the summary path.
    {
        let start = slab_storage.as_ptr().addr();
        let mut bytes = [MaybeUninit::uninit(); 128];
        let padding = bytes.as_ptr().align_offset(8);
        let mut window = match WindowSlab::try_in_window(
            BufferSource::new(&mut *slab_storage),
            start,
            SlabOptions {
                slot_size: 1,
                slot_align: 1,
                slab_size: 4096,
            },
            SlabBorrowed::new(1, &mut bytes[padding..]),
        ) {
            Ok(window) => window,
            Err(_) => return -77,
        };
        let Ok(byte) = AllocRequest::try_new(Layout::new::<u8>()) else {
            return -78;
        };
        let Ok(p) = window.try_allocate(byte.exact()) else {
            return -79;
        };
        // SAFETY: Return the sole live slot with its exact original request.
        unsafe { window.release(p) };
        if window.try_trim(1).map(|report| report.bytes_released()) != Ok(4096) {
            return -80;
        }
    }
    let slab_buddy =
        match Buddy::try_new_in(BufferSource::new(slab_storage), geometry, Inline4K::new()) {
            Ok(buddy) => buddy,
            Err(_) => return -25,
        };
    let mut slab = match Slab::try_new_in(
        slab_buddy,
        SlabOptions {
            slot_size: 32,
            slot_align: 16,
            slab_size: 256,
        },
    ) {
        Ok(slab) => slab,
        Err(_) => return -26,
    };
    let slab_layout = match Layout::from_size_align(24, 8) {
        Ok(layout) => layout,
        Err(_) => return -27,
    };
    let slab_request = match AllocRequest::try_new(slab_layout) {
        Ok(request) => request,
        Err(_) => return -28,
    };
    // SAFETY: `LARGE_STORAGE` is exclusively accessed during this call.
    let large_storage_pointer = unsafe { addr_of_mut!(LARGE_STORAGE.0).cast::<MaybeUninit<u8>>() };
    // SAFETY: `LARGE_STORAGE` is exclusively borrowed for this call and is 4096-byte aligned.
    let large_storage = unsafe { from_raw_parts_mut(large_storage_pointer, 4096) };
    let mut table = [MaybeUninit::uninit(); 256];
    let start = table.as_ptr().align_offset(16);
    let mut large_buddy = match Buddy::try_new_in(
        BufferSource::new(large_storage),
        geometry,
        Borrowed::<Index16>::new(&mut table[start..]),
    ) {
        Ok(buddy) => buddy,
        Err(_) => return -32,
    };
    // SAFETY: The slab and large-object backends own separate static storage buffers.
    let router = match unsafe {
        SizeClasses::try_new(
            [SizeClass {
                slot_size: 32,
                slot_align: 16,
                allocator: &mut slab as &mut dyn Release,
            }],
            &mut large_buddy as &mut dyn Release,
        )
    } {
        Ok(router) => router,
        Err(_) => return -33,
    };
    let slot = match router.try_allocate(slab_request.exact()) {
        Ok(slot) => slot,
        Err(_) => return -29,
    };
    // SAFETY: The route returned a unique live slot covering the full request.
    unsafe { slot.pointer().as_ptr().write_bytes(0x5A, 24) };
    // SAFETY: This is the unique live slot returned by this route for slab_request.
    unsafe { router.release(slot) };
    let routed_box = match Box::try_new_in(41_u32, &router) {
        Ok(value) => value,
        Err(_) => return -38,
    };
    if *routed_box != 41 {
        return -39;
    }
    drop(routed_box);
    let large_layout = match Layout::from_size_align(512, 256) {
        Ok(layout) => layout,
        Err(_) => return -34,
    };
    let large_request = match AllocRequest::try_new(large_layout) {
        Ok(request) => request,
        Err(_) => return -35,
    };
    let large_block = match router.try_allocate(large_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => return -36,
    };
    if large_block.pointer().as_ptr().align_offset(256) != 0 {
        return -37;
    }
    // SAFETY: The routed large allocation covers this exact request and is uniquely owned.
    unsafe {
        large_block.pointer().as_ptr().write_bytes(0x6B, 512);
        router.release(large_block);
    }
    drop(router);

    // SAFETY: The slab and large-object backends own separate static storage buffers.
    let fallback = unsafe { Fallback::new(&mut slab, &mut large_buddy, FallbackPolicy::default()) };
    let fallback_layout = match Layout::from_size_align(8, 8) {
        Ok(layout) => layout,
        Err(_) => return -40,
    };
    let fallback_request = match AllocRequest::try_new(fallback_layout) {
        Ok(request) => request,
        Err(_) => return -41,
    };
    let fallback_pointer = match fallback.try_allocate(fallback_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => return -42,
    };
    // SAFETY: The fallback pointer covers the exact request and is uniquely owned here.
    unsafe { fallback.release(fallback_pointer) };
    let mut fallback_nodes: [Option<InspectNode>; 8] = [None; 8];
    let mut fallback_counters: [Option<InspectCounter>; 2] = [None; 2];
    let mut fallback_output = match InspectOutput::new(&mut fallback_nodes, &mut fallback_counters)
    {
        Ok(output) => output,
        Err(_) => return -43,
    };
    if fallback_output.capture(&fallback).nodes_written() != 6 {
        return -44;
    }
    drop(fallback_output);
    drop(fallback);

    let report = match slab.try_trim(256) {
        Ok(report) => report,
        Err(_) => return -30,
    };
    if report.bytes_released() != 256 || report.blocks_released() != 1 {
        return -31;
    }
    drop(slab);

    let cache_layout = match Layout::from_size_align(16, 8) {
        Ok(layout) => layout,
        Err(_) => return -45,
    };
    let cache_class = match CacheClass::try_new(cache_layout) {
        Ok(class) => class,
        Err(_) => return -46,
    };
    let cache = match Cache::<_, 1, 1>::try_new_in(SpinLock::new(large_buddy), [cache_class]) {
        Ok(cache) => cache,
        Err(_) => return -47,
    };
    let stats = Stats::new(Quota::new(cache, QuotaLimits::new(64, 4)));
    let cache_request = match AllocRequest::try_new(cache_layout) {
        Ok(request) => request,
        Err(_) => return -48,
    };
    let cached_pointer = match stats.try_allocate(cache_request.exact()) {
        Ok(pointer) => pointer,
        Err(_) => return -49,
    };
    // SAFETY: This is the unique request-sized allocation returned by the composed wrappers.
    unsafe { stats.release(cached_pointer) };
    let mut composition_nodes: [Option<InspectNode>; 8] = [None; 8];
    let mut composition_counters: [Option<InspectCounter>; 8] = [None; 8];
    let mut composition_output =
        match InspectOutput::new(&mut composition_nodes, &mut composition_counters) {
            Ok(output) => output,
            Err(_) => return -50,
        };
    if composition_output.capture(&stats).nodes_written() != 5 {
        return -51;
    }
    drop(composition_output);
    drop(stats);

    drop(queue);
    drop(cow);
    drop(text);
    drop(plus_keys);
    drop(plus_index);
    drop(keys);
    if index.into_iter().next() != Some((3, 13)) {
        return -74;
    }
    drop(values);
    drop(arena);
    if !interop_roundtrip() {
        return -109;
    }
    if !regex_paths::exercise(&CACHE_UPSTREAM) || !graph_paths::exercise(&CACHE_UPSTREAM) {
        return -110;
    }
    if !linked_algorithms(&CACHE_UPSTREAM) {
        return -107;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn _start() -> ! {
    let _ = main();
    loop {}
}

/// Provides the byte-copy primitive that a hosted C runtime normally supplies.
///
/// # Safety
/// Both pointers must cover `count` bytes, and the source and destination ranges must not overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcpy(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    let result = destination;
    let destination = destination.cast::<u8>();
    let source = source.cast::<u8>();
    let mut offset = 0;
    while offset < count {
        // SAFETY: The caller guarantees both byte ranges cover `count` bytes and do not overlap.
        let byte = unsafe { read_volatile(source.add(offset)) };
        // SAFETY: The destination range is valid for the same offset under the function contract.
        unsafe { write_volatile(destination.add(offset), byte) };
        offset += 1;
    }
    result
}

/// Provides the byte-fill primitive normally supplied by a hosted C runtime.
///
/// # Safety
/// `destination` must cover `count` writable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memset(
    destination: *mut c_void,
    value: c_int,
    count: usize,
) -> *mut c_void {
    let result = destination;
    let destination = destination.cast::<u8>();
    let byte = value as u8;
    let mut offset = 0;
    while offset < count {
        // SAFETY: The caller guarantees the destination covers this byte offset.
        unsafe { write_volatile(destination.add(offset), byte) };
        offset += 1;
    }
    result
}

/// Provides the overlap-safe byte-move primitive normally supplied by a hosted C runtime.
///
/// # Safety
/// Both pointers must cover `count` bytes; their ranges may overlap.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memmove(
    destination: *mut c_void,
    source: *const c_void,
    count: usize,
) -> *mut c_void {
    let result = destination;
    let destination_bytes = destination.cast::<u8>();
    let source_bytes = source.cast::<u8>();
    if (destination_bytes as usize) <= (source_bytes as usize) {
        let mut offset = 0;
        while offset < count {
            // SAFETY: The caller guarantees both ranges cover this forward-copy offset.
            let byte = unsafe { read_volatile(source_bytes.add(offset)) };
            // SAFETY: The destination range covers the same offset by the function contract.
            unsafe { write_volatile(destination_bytes.add(offset), byte) };
            offset += 1;
        }
    } else {
        let mut remaining = count;
        while remaining > 0 {
            remaining -= 1;
            // SAFETY: The caller guarantees both ranges cover this backward-copy offset.
            let byte = unsafe { read_volatile(source_bytes.add(remaining)) };
            // SAFETY: The destination range covers the same offset by the function contract.
            unsafe { write_volatile(destination_bytes.add(remaining), byte) };
        }
    }
    result
}

/// Provides the byte-comparison primitive normally supplied by a hosted C runtime.
///
/// # Safety
/// Both pointers must cover `count` readable bytes.
#[unsafe(no_mangle)]
pub unsafe extern "C" fn memcmp(left: *const c_void, right: *const c_void, count: usize) -> c_int {
    let left = left.cast::<u8>();
    let right = right.cast::<u8>();
    let mut offset = 0;
    while offset < count {
        // SAFETY: The caller guarantees both readable byte ranges cover this offset.
        let left_byte = unsafe { read_volatile(left.add(offset)) };
        // SAFETY: The caller guarantees both readable byte ranges cover this offset.
        let right_byte = unsafe { read_volatile(right.add(offset)) };
        if left_byte != right_byte {
            return c_int::from(left_byte) - c_int::from(right_byte);
        }
        offset += 1;
    }
    0
}

#[unsafe(no_mangle)]
pub extern "C" fn rust_eh_personality() {}

#[panic_handler]
fn panic_handler(info: &PanicInfo<'_>) -> ! {
    #[cfg(feature = "panic-api")]
    panic_paths::record(info);
    #[cfg(not(feature = "panic-api"))]
    let _ = info;
    loop {}
}
