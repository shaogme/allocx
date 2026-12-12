mod class;
mod counters;
#[cfg(feature = "remote-free")]
mod remote;

pub use self::class::{ThreadCacheClass, ThreadCacheClassError, ThreadCacheTableError};

#[cfg(test)]
use core::alloc::Layout;

use core::{
    cell::UnsafeCell,
    error::Error as CoreError,
    fmt::{self, Display, Formatter},
    hint::spin_loop,
    mem::MaybeUninit,
    ptr::{self, NonNull},
    sync::atomic::{AtomicU8, Ordering},
};

use allocx_core::{
    AllocError, AllocRequest, Allocate, Inspect, InspectCounterSpec, InspectNodeIndex,
    InspectOutput, MemoryStats, MemoryStatsParts, Release,
};
use allocx_tls::LocalKey;

use self::{
    class::{HEADER_CACHED, HEADER_LIVE, HEADER_RELEASED, ThreadCacheHeader},
    counters::ThreadCacheCounters,
};

#[cfg(feature = "remote-free")]
use self::remote::{OwnerDescriptor, RemoteRecord};

#[cfg(all(feature = "remote-free", not(target_has_atomic = "ptr")))]
compile_error!("allocx-cache remote-free requires lock-free pointer-width atomics on this target");
#[cfg(all(
    feature = "remote-free",
    not(any(
        all(target_os = "linux", target_arch = "x86_64"),
        all(target_os = "linux", target_arch = "aarch64"),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    ))
))]
compile_error!("allocx-cache remote-free is unsupported on this target");

#[cfg(all(
    feature = "thread-local",
    not(all(
        target_has_atomic = "ptr",
        any(
            all(target_os = "linux", target_arch = "x86_64"),
            all(target_os = "linux", target_arch = "aarch64"),
            all(target_os = "android", target_arch = "aarch64"),
            all(target_os = "windows", target_arch = "x86_64")
        )
    ))
))]
compile_error!("allocx-cache thread-local is unsupported on this target");

const STORAGE_EMPTY: u8 = 0;
const STORAGE_INITIALIZING: u8 = 1;
const STORAGE_READY: u8 = 2;

/// Why static thread-cache storage could not be initialized.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum ThreadCacheInitError {
    /// The class table or its fixed retention bound is invalid.
    InvalidTable(ThreadCacheTableError),
    /// Another caller already initialized this storage.
    AlreadyInitialized,
}

struct ThreadCacheLocal<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const R: usize = 0,
> {
    upstream: &'static A,
    classes: [ThreadCacheClass; C],
    counters: &'static ThreadCacheCounters<C>,
    entries: [[Option<NonNull<u8>>; S]; C],
    counts: [usize; C],
    #[cfg(feature = "remote-free")]
    owner: Option<NonNull<OwnerDescriptor<R>>>,
}

struct ThreadCacheDrain<const C: usize, const S: usize> {
    entries: [[Option<NonNull<u8>>; S]; C],
    remote_released: usize,
}

/// A thread-local fixed-capacity cache over an explicit thread-safe allocator.
///
/// With `remote-free`, `R` is the number of fixed owner queue slots. The default `R = 0` keeps
/// owner-independent thread-local caching and does not allocate an owner descriptor.
pub struct ThreadCache<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const R: usize = 0,
> {
    upstream: &'static A,
    classes: [ThreadCacheClass; C],
    local_key: LocalKey<ThreadCacheLocal<A, C, S, R>, A>,
    counters: ThreadCacheCounters<C>,
}

/// Uninitialized, fixed storage for one process-lifetime [`ThreadCache`].
pub struct ThreadCacheStorage<
    A: Release + Sync + 'static,
    const C: usize,
    const S: usize,
    const R: usize = 0,
> {
    state: AtomicU8,
    value: UnsafeCell<MaybeUninit<ThreadCache<A, C, S, R>>>,
}

impl Display for ThreadCacheInitError {
    fn fmt(&self, formatter: &mut Formatter<'_>) -> fmt::Result {
        match self {
            Self::InvalidTable(error) => write!(formatter, "invalid thread-cache table: {error}"),
            Self::AlreadyInitialized => formatter.write_str("thread-cache storage is initialized"),
        }
    }
}

impl CoreError for ThreadCacheInitError {}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize>
    ThreadCacheLocal<A, C, S, R>
{
    fn new(
        upstream: &'static A,
        classes: [ThreadCacheClass; C],
        counters: &'static ThreadCacheCounters<C>,
    ) -> Self {
        #[cfg(feature = "remote-free")]
        let owner = if R == 0 {
            None
        } else {
            OwnerDescriptor::<R>::try_allocate(upstream)
        };
        Self {
            upstream,
            classes,
            counters,
            entries: [[None; S]; C],
            counts: [0; C],
            #[cfg(feature = "remote-free")]
            owner,
        }
    }

    fn pop(&mut self, class_index: usize) -> Option<NonNull<u8>> {
        let count = self.counts.get_mut(class_index)?;
        if *count == 0 {
            return None;
        }
        let slot_index = *count - 1;
        let entry = self.entries.get_mut(class_index)?.get_mut(slot_index)?;
        let base = entry.take()?;
        *count = slot_index;
        self.counters.remove_cached(class_index);
        Self::set_header_owner(base, ptr::null());
        Self::set_header_state(base, HEADER_LIVE);
        #[cfg(feature = "remote-free")]
        if let Some(owner) = self.owner
            // SAFETY: The local TLS state retains the descriptor's owner reference.
            && unsafe { owner.as_ref() }.try_acquire_reference()
        {
            Self::set_header_owner(base, owner.as_ptr().cast());
        }
        Some(base)
    }

    fn push(&mut self, class_index: usize, base: NonNull<u8>) -> bool {
        let Some(count) = self.counts.get_mut(class_index) else {
            return false;
        };
        if *count >= S {
            return false;
        }
        let Some(entry) = self
            .entries
            .get_mut(class_index)
            .and_then(|entries| entries.get_mut(*count))
        else {
            return false;
        };
        Self::set_header_owner(base, ptr::null());
        Self::set_header_state(base, HEADER_CACHED);
        *entry = Some(base);
        *count += 1;
        self.counters.add_cached(class_index);
        true
    }

    fn take_all(&mut self) -> ThreadCacheDrain<C, S> {
        let mut entries = [[None; S]; C];
        for class_index in 0..C {
            let count = self.counts[class_index];
            for slot_index in 0..count {
                if let Some(base) = self.entries[class_index][slot_index].take() {
                    Self::set_header_state(base, HEADER_RELEASED);
                    entries[class_index][slot_index] = Some(base);
                    self.counters.remove_cached(class_index);
                }
            }
            self.counts[class_index] = 0;
        }
        ThreadCacheDrain {
            entries,
            remote_released: 0,
        }
    }

    fn set_header_owner(base: NonNull<u8>, owner: *const ()) {
        // SAFETY: This context owns the live or cached block and no producer accesses its header.
        let header = unsafe { &mut *base.as_ptr().cast::<ThreadCacheHeader>() };
        header.set_owner(owner);
    }

    fn set_header_state(base: NonNull<u8>, state: u8) {
        // SAFETY: Every stored base was allocated with this class's header-prefixed request.
        let header = unsafe { &mut *base.as_ptr().cast::<ThreadCacheHeader>() };
        header.set_state(state);
    }

    #[cfg(feature = "remote-free")]
    fn acquire_owner_for_live_block(&self) -> Option<NonNull<OwnerDescriptor<R>>> {
        let owner = self.owner?;
        // SAFETY: The TLS state retains the descriptor's owner reference until its destructor ends.
        unsafe { owner.as_ref() }
            .try_acquire_reference()
            .then_some(owner)
    }

    #[cfg(feature = "remote-free")]
    fn drain_remote(&mut self) -> usize {
        let Some(owner) = self.owner else {
            return 0;
        };
        let mut released = 0usize;
        // SAFETY: The TLS owner's reference keeps the descriptor alive throughout the drain.
        let descriptor = unsafe { owner.as_ref() };
        for index in 0..R {
            let Some(read) = descriptor.take_ready(index) else {
                continue;
            };
            let record = read.record();
            let class_index = record.class_index();
            let Some(class) = self.classes.get(class_index).copied() else {
                // SAFETY: This record owns one counted block reference. Its class index cannot
                // prove an exact upstream request, so quarantine the block and retire only that
                // reference rather than retrying or releasing it with guessed metadata.
                OwnerDescriptor::<R>::release_reference(self.upstream, owner);
                drop(read);
                continue;
            };
            let base = record.base();
            let cached = self.push(class_index, base);
            if cached {
                // SAFETY: This queue record owns the block reference. The TLS owner reference
                // keeps the descriptor alive while this block reference is returned.
                OwnerDescriptor::<R>::release_reference(self.upstream, owner);
            } else {
                // SAFETY: The record carries the exact class index and normalized upstream owner.
                unsafe { self.upstream.release(base, class.storage_request()) };
                // SAFETY: The queue record owns exactly one counted block reference.
                OwnerDescriptor::<R>::release_reference(self.upstream, owner);
                self.counters.record_remote_fallback(class_index);
                released += 1;
            }
            self.counters.record_remote_drain(class_index);
            self.counters.remove_remote_queued(class_index);
            drop(read);
        }
        released
    }
}

// SAFETY: Raw cached blocks are uniquely owned by this TLS state. The TLS key's in-use guard
// serializes access, and its destructor is the only other code that drains this state.
unsafe impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Send
    for ThreadCacheLocal<A, C, S, R>
{
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Drop
    for ThreadCacheLocal<A, C, S, R>
{
    fn drop(&mut self) {
        #[cfg(feature = "remote-free")]
        if let Some(owner) = self.owner {
            // SAFETY: The TLS state's owner reference keeps this descriptor live through cleanup.
            if unsafe { owner.as_ref() }.close() {
                self.counters.record_owner_close_wait();
            }
            self.drain_remote();
        }
        for class_index in 0..C {
            let count = self.counts[class_index];
            for slot_index in 0..count {
                if let Some(base) = self.entries[class_index][slot_index].take() {
                    Self::set_header_state(base, HEADER_RELEASED);
                    self.counters.remove_cached(class_index);
                    // SAFETY: The TLS state uniquely owns this released block and its exact class request.
                    unsafe {
                        self.upstream
                            .release(base, self.classes[class_index].storage_request())
                    };
                }
            }
            self.counts[class_index] = 0;
        }
        #[cfg(feature = "remote-free")]
        if let Some(owner) = self.owner.take() {
            OwnerDescriptor::<R>::release_reference(self.upstream, owner);
        }
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize>
    ThreadCache<A, C, S, R>
{
    fn new(upstream: &'static A, classes: [ThreadCacheClass; C]) -> Self {
        Self {
            upstream,
            classes,
            local_key: LocalKey::new(upstream),
            counters: ThreadCacheCounters::new(),
        }
    }

    fn validate_classes(classes: &[ThreadCacheClass; C]) -> Result<(), ThreadCacheTableError> {
        let mut previous_key = None;
        let mut total_storage = 0usize;
        #[cfg(feature = "remote-free")]
        let mut maximum_storage = 0usize;
        for class in classes {
            let request = class.request();
            let layout = request.layout();
            let key = (layout.size(), layout.align());
            if previous_key.is_some_and(|previous| previous >= key) {
                return Err(ThreadCacheTableError::UnsortedOrDuplicate);
            }
            previous_key = Some(key);
            total_storage = total_storage
                .checked_add(class.storage_request().layout().size())
                .ok_or(ThreadCacheTableError::RetainedCapacityOverflow)?;
            #[cfg(feature = "remote-free")]
            {
                maximum_storage = maximum_storage.max(class.storage_request().layout().size());
            }
        }
        total_storage
            .checked_mul(S)
            .ok_or(ThreadCacheTableError::RetainedCapacityOverflow)?;
        #[cfg(feature = "remote-free")]
        maximum_storage
            .checked_mul(R)
            .ok_or(ThreadCacheTableError::RetainedCapacityOverflow)?;
        #[cfg(feature = "remote-free")]
        if R > 0 && OwnerDescriptor::<R>::request().is_none() {
            return Err(ThreadCacheTableError::RetainedCapacityOverflow);
        }
        Ok(())
    }

    fn class_for(&self, request: AllocRequest) -> Option<usize> {
        self.classes.iter().position(|class| {
            request.layout().size() <= class.request().layout().size()
                && request.layout().align() <= class.request().layout().align()
        })
    }

    fn class_payload(&self, class_index: usize, base: NonNull<u8>) -> Option<NonNull<u8>> {
        let prefix = self.classes.get(class_index)?.prefix();
        // SAFETY: The normalized storage layout covers the prefix and payload, with alignment
        // chosen to preserve the class payload's alignment.
        let payload = unsafe { base.as_ptr().add(prefix) };
        NonNull::new(payload)
    }

    fn write_header(&self, class_index: usize, base: NonNull<u8>, state: u8) {
        let header = ThreadCacheHeader::new(class_index, state);
        // SAFETY: Upstream allocated this base using the matching class's normalized request,
        // which provides enough space and alignment for `ThreadCacheHeader`.
        unsafe { base.as_ptr().cast::<ThreadCacheHeader>().write(header) };
    }

    fn valid_live_header(&self, class_index: usize, base: NonNull<u8>) -> bool {
        // SAFETY: A valid `Release` call supplies a live payload returned by this cache. Reversing
        // its immutable class prefix reaches the header written by `write_header`.
        let header = unsafe { &*base.as_ptr().cast::<ThreadCacheHeader>() };
        header.matches_live_class(class_index)
    }

    fn set_header_state(base: NonNull<u8>, state: u8) {
        // SAFETY: The caller has reconstructed the base of a live class block from its exact request.
        let header = unsafe { &mut *base.as_ptr().cast::<ThreadCacheHeader>() };
        header.set_state(state);
    }

    fn retained_bytes(&self) -> (usize, bool) {
        let mut total = 0usize;
        let mut saturated = self.counters.is_saturated();
        for (index, class) in self.classes.iter().enumerate() {
            let Some((count, _)) = self.counters.cached_stat(index) else {
                saturated = true;
                continue;
            };
            #[cfg(feature = "remote-free")]
            let count = {
                let Some(queued) = self.counters.remote_queued_count(index) else {
                    saturated = true;
                    continue;
                };
                let Some(total_count) = count.checked_add(queued) else {
                    saturated = true;
                    total = usize::MAX;
                    continue;
                };
                total_count
            };
            let Some(class_bytes) = count.checked_mul(class.storage_request().layout().size())
            else {
                saturated = true;
                total = usize::MAX;
                continue;
            };
            let Some(next_total) = total.checked_add(class_bytes) else {
                saturated = true;
                total = usize::MAX;
                continue;
            };
            total = next_total;
        }
        (total, saturated)
    }

    fn increment_cache_counter(&self, is_hit: bool) {
        if is_hit {
            self.counters.record_hit();
        } else {
            self.counters.record_miss();
        }
    }

    fn static_ref(&self) -> &'static Self {
        let pointer = ptr::from_ref(self);
        // SAFETY: This type has a private constructor and is published only from static
        // `ThreadCacheStorage`. No safe API moves or drops the initialized value.
        unsafe { &*pointer }
    }

    /// Returns the number of class blocks retained by the current TLS context.
    pub fn cached_blocks_current_thread(&'static self) -> usize {
        let Ok(count) = self.local_key.try_with_if_initialized(|local| {
            local.counts.iter().copied().fold(0, usize::saturating_add)
        }) else {
            return 0;
        };
        count
    }

    /// Releases every cached block owned by the current TLS context and returns the block count.
    ///
    /// If this context has no initialized TLS state or TLS access is unavailable, the method
    /// returns zero. It does not create a native key or TLS state.
    pub fn flush_current_thread(&'static self) -> usize {
        let drain = match self.local_key.try_with_if_initialized(|local| {
            #[cfg(feature = "remote-free")]
            let remote_released = local.drain_remote();
            #[cfg(not(feature = "remote-free"))]
            let remote_released = 0;
            let mut drain = local.take_all();
            drain.remote_released = remote_released;
            drain
        }) {
            Ok(drain) => drain,
            Err(_) => return 0,
        };
        let mut released = drain.remote_released;
        for (class_index, entries) in drain.entries.into_iter().enumerate() {
            let Some(class) = self.classes.get(class_index) else {
                continue;
            };
            for base in entries.into_iter().flatten() {
                // SAFETY: `take_all` transferred this uniquely owned block out of the TLS state.
                unsafe { self.upstream.release(base, class.storage_request()) };
                released += 1;
            }
        }
        released
    }
}

// SAFETY: Initialization is serialized by `state`; the value is immutable after READY. Readers
// acquire READY before forming a reference, and storage is only accessed through a static borrow.
unsafe impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Sync
    for ThreadCacheStorage<A, C, S, R>
{
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize>
    ThreadCacheStorage<A, C, S, R>
{
    /// Creates empty static storage without allocating.
    pub const fn new() -> Self {
        Self {
            state: AtomicU8::new(STORAGE_EMPTY),
            value: UnsafeCell::new(MaybeUninit::uninit()),
        }
    }

    /// Initializes this storage once and returns the process-lifetime thread cache.
    pub fn try_init_in(
        &'static self,
        upstream: &'static A,
        classes: [ThreadCacheClass; C],
    ) -> Result<&'static ThreadCache<A, C, S, R>, ThreadCacheInitError> {
        ThreadCache::<A, C, S, R>::validate_classes(&classes)
            .map_err(ThreadCacheInitError::InvalidTable)?;
        loop {
            match self.state.load(Ordering::Acquire) {
                STORAGE_EMPTY => {
                    if self
                        .state
                        .compare_exchange(
                            STORAGE_EMPTY,
                            STORAGE_INITIALIZING,
                            Ordering::AcqRel,
                            Ordering::Acquire,
                        )
                        .is_err()
                    {
                        continue;
                    }
                    // SAFETY: The successful EMPTY -> INITIALIZING transition grants this caller
                    // exclusive write access; no reference is published until READY is stored.
                    unsafe {
                        (*self.value.get()).write(ThreadCache::new(upstream, classes));
                    }
                    self.state.store(STORAGE_READY, Ordering::Release);
                    return self.get().ok_or(ThreadCacheInitError::AlreadyInitialized);
                }
                STORAGE_INITIALIZING => spin_loop(),
                STORAGE_READY => return Err(ThreadCacheInitError::AlreadyInitialized),
                _ => return Err(ThreadCacheInitError::AlreadyInitialized),
            }
        }
    }

    /// Returns the initialized cache, if initialization has completed.
    pub fn get(&'static self) -> Option<&'static ThreadCache<A, C, S, R>> {
        if self.state.load(Ordering::Acquire) != STORAGE_READY {
            return None;
        }
        // SAFETY: READY is published only after the value is fully initialized and it is never moved.
        Some(unsafe { (&*self.value.get()).assume_init_ref() })
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Default
    for ThreadCacheStorage<A, C, S, R>
{
    fn default() -> Self {
        Self::new()
    }
}

// SAFETY: Every allocation miss uses the exact normalized class request. Hits return a payload
// aligned for the original request, while unmatched layouts pass through unchanged.
unsafe impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Allocate
    for ThreadCache<A, C, S, R>
{
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        let Some(class_index) = self.class_for(request) else {
            return self.upstream.try_allocate(request);
        };
        let cache = self.static_ref();
        let cached = cache.local_key.try_with_or_init(
            || ThreadCacheLocal::new(cache.upstream, cache.classes, &cache.counters),
            |local| {
                #[cfg(feature = "remote-free")]
                local.drain_remote();
                local.pop(class_index)
            },
        );
        match cached {
            Ok(Some(base)) => {
                cache.increment_cache_counter(true);
                cache
                    .class_payload(class_index, base)
                    .ok_or_else(AllocError::corrupt_state)
            }
            Ok(None) => {
                cache.increment_cache_counter(false);
                cache.allocate_class(class_index)
            }
            Err(_) => {
                cache.increment_cache_counter(false);
                cache.counters.record_tls_fallback();
                cache.allocate_class(class_index)
            }
        }
    }
}

impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize>
    ThreadCache<A, C, S, R>
{
    fn allocate_class(&self, class_index: usize) -> Result<NonNull<u8>, AllocError> {
        let Some(class) = self.classes.get(class_index).copied() else {
            return Err(AllocError::corrupt_state());
        };
        let base = self.upstream.try_allocate(class.storage_request())?;
        self.write_header(class_index, base, HEADER_LIVE);
        #[cfg(feature = "remote-free")]
        if let Ok(Some(owner)) = self
            .static_ref()
            .local_key
            .try_with_if_initialized(|local| local.acquire_owner_for_live_block())
        {
            ThreadCacheLocal::<A, C, S, R>::set_header_owner(base, owner.as_ptr().cast());
        }
        self.class_payload(class_index, base)
            .ok_or_else(AllocError::corrupt_state)
    }
}

// SAFETY: Release receives the exact client request, reconstructs its unique class header, and
// either stores the base once in the current TLS state or releases the normalized request upstream.
unsafe impl<A: Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Release
    for ThreadCache<A, C, S, R>
{
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        let Some(class_index) = self.class_for(request) else {
            // SAFETY: Unmatched requests were forwarded unchanged by `try_allocate`.
            unsafe { self.upstream.release(pointer, request) };
            return;
        };
        let class = self.classes[class_index];
        // SAFETY: The exact client request selects the same class and prefix as allocation.
        let base_pointer = unsafe { pointer.as_ptr().sub(class.prefix()) };
        let Some(base) = NonNull::new(base_pointer) else {
            return;
        };
        if !self.valid_live_header(class_index, base) {
            // Header damage prevents proving the owner reference and release state.
            return;
        }
        #[cfg(feature = "remote-free")]
        {
            // SAFETY: A valid live block's owner reference keeps this descriptor alive until
            // either upstream release completes or ownership transfers to a published queue slot.
            let header = unsafe { &*base.as_ptr().cast::<ThreadCacheHeader>() };
            let owner_pointer = header.owner().cast_mut().cast::<OwnerDescriptor<R>>();
            let owner = NonNull::new(owner_pointer);
            Self::set_header_state(base, HEADER_RELEASED);
            let Some(owner) = owner else {
                if R == 0 {
                    let cache = self.static_ref();
                    let cached = cache
                        .local_key
                        .try_with_if_initialized(|local| local.push(class_index, base))
                        .unwrap_or(false);
                    if !cached {
                        // SAFETY: R=0 disables owner-directed queues, retaining the original
                        // owner-independent local-cache policy.
                        unsafe { self.upstream.release(base, class.storage_request()) };
                    }
                    return;
                }
                self.counters.record_remote_fallback(class_index);
                // SAFETY: Owner-null blocks use the same exact normalized class request.
                unsafe { self.upstream.release(base, class.storage_request()) };
                return;
            };
            let cache = self.static_ref();
            let local_result = cache
                .local_key
                .try_with_if_initialized(|local| {
                    (local.owner == Some(owner)).then(|| local.push(class_index, base))
                })
                .unwrap_or(None);
            if let Some(cached) = local_result {
                if !cached {
                    // SAFETY: The local cache is full and this block remains uniquely owned here.
                    unsafe { self.upstream.release(base, class.storage_request()) };
                }
                // SAFETY: The client block reference is relinquished only after local retain or
                // exact upstream release; the TLS owner reference keeps the descriptor live.
                OwnerDescriptor::<R>::release_reference(self.upstream, owner);
                return;
            }
            // SAFETY: The live block's counted reference protects the descriptor during admission.
            let permit = {
                // SAFETY: The block reference remains live until enqueue transfers it to the slot.
                unsafe { owner.as_ref() }.enqueue(RemoteRecord::new(base, class_index), || {
                    self.counters.add_remote_queued(class_index)
                })
            };
            if let Some(permit) = permit {
                self.counters.record_remote_enqueue(class_index);
                drop(permit);
                return;
            }
            self.counters.record_remote_fallback(class_index);
            // SAFETY: Failed admission leaves the block owner here with its exact class request.
            unsafe { self.upstream.release(base, class.storage_request()) };
            // SAFETY: Upstream release is complete, so this block's owner reference can be returned.
            OwnerDescriptor::<R>::release_reference(self.upstream, owner);
        }
        #[cfg(not(feature = "remote-free"))]
        {
            Self::set_header_state(base, HEADER_RELEASED);
            let cache = self.static_ref();
            let cached = cache
                .local_key
                .try_with_if_initialized(|local| local.push(class_index, base))
                .unwrap_or(false);
            if !cached {
                // SAFETY: The exact class header was validated and the block was not retained locally.
                unsafe { self.upstream.release(base, class.storage_request()) };
            }
        }
    }
}

impl<A: Inspect + Release + Sync + 'static, const C: usize, const S: usize, const R: usize> Inspect
    for ThreadCache<A, C, S, R>
{
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        let (retained_bytes, retained_saturated) = self.retained_bytes();
        let stats = MemoryStats::from_parts(MemoryStatsParts {
            retained_bytes: Some(retained_bytes),
            counters_saturated: retained_saturated,
            ..MemoryStatsParts::default()
        });
        let Some(node) = output.push_node("allocx-cache::ThreadCache", None, parent, stats) else {
            return;
        };
        for index in 0..C {
            let Some((count, saturated)) = self.counters.cached_stat(index) else {
                continue;
            };
            output.push_indexed_counter(
                node,
                InspectCounterSpec::new(
                    Some(index),
                    "allocx-cache::cached_blocks",
                    count,
                    saturated,
                ),
            );
        }
        #[cfg(feature = "remote-free")]
        for index in 0..C {
            if let Some((count, saturated)) = self.counters.remote_enqueued_stat(index) {
                output.push_indexed_counter(
                    node,
                    InspectCounterSpec::new(
                        Some(index),
                        "allocx-cache::remote_enqueued",
                        count,
                        saturated,
                    ),
                );
            }
        }
        #[cfg(feature = "remote-free")]
        for index in 0..C {
            if let Some((count, saturated)) = self.counters.remote_drained_stat(index) {
                output.push_indexed_counter(
                    node,
                    InspectCounterSpec::new(
                        Some(index),
                        "allocx-cache::remote_drained",
                        count,
                        saturated,
                    ),
                );
            }
        }
        #[cfg(feature = "remote-free")]
        for index in 0..C {
            if let Some((count, saturated)) = self.counters.remote_fallback_stat(index) {
                output.push_indexed_counter(
                    node,
                    InspectCounterSpec::new(
                        Some(index),
                        "allocx-cache::remote_fallback",
                        count,
                        saturated,
                    ),
                );
            }
        }
        let (hits, hits_saturated) = self.counters.hits_stat();
        output.push_counter(node, "allocx-cache::hits", hits, hits_saturated);
        let (misses, misses_saturated) = self.counters.misses_stat();
        output.push_counter(node, "allocx-cache::misses", misses, misses_saturated);
        let (tls_fallbacks, tls_fallbacks_saturated) = self.counters.tls_fallback_stat();
        output.push_counter(
            node,
            "allocx-cache::tls_fallback",
            tls_fallbacks,
            tls_fallbacks_saturated,
        );
        #[cfg(feature = "remote-free")]
        let (owner_close_waits, owner_close_waits_saturated) =
            self.counters.owner_close_waits_stat();
        #[cfg(feature = "remote-free")]
        output.push_counter(
            node,
            "allocx-cache::owner_close_waits",
            owner_close_waits,
            owner_close_waits_saturated,
        );
        self.upstream.inspect(output, Some(node));
    }
}

#[cfg(test)]
struct InspectAllocator;

// SAFETY: This fixture never returns a pointer or creates a live allocation.
#[cfg(test)]
unsafe impl Allocate for InspectAllocator {
    fn try_allocate(&self, _request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: This fixture never returns a pointer that could be released.
#[cfg(test)]
unsafe impl Release for InspectAllocator {
    unsafe fn release(&self, _pointer: NonNull<u8>, _request: AllocRequest) {}
}

#[cfg(test)]
impl Inspect for InspectAllocator {
    fn inspect(&self, output: &mut InspectOutput<'_>, parent: Option<InspectNodeIndex>) {
        output.push_node(
            "allocx-cache::InspectAllocator",
            None,
            parent,
            MemoryStats::default(),
        );
    }
}

#[cfg(test)]
#[test]
fn inspect_reports_thread_cache_counter_saturation() {
    static UPSTREAM: InspectAllocator = InspectAllocator;
    static STORAGE: ThreadCacheStorage<InspectAllocator, 1, 1> = ThreadCacheStorage::new();
    let class_layout = Layout::from_size_align(16, 8)
        .unwrap_or_else(|_| panic!("valid thread-cache class layout"));
    let class = ThreadCacheClass::try_new(class_layout)
        .unwrap_or_else(|_| panic!("valid thread-cache class"));
    let cache = STORAGE
        .try_init_in(&UPSTREAM, [class])
        .unwrap_or_else(|_| panic!("static cache storage must initialize"));
    cache.counters.saturate_hits();

    let mut nodes = [None; 2];
    let mut counters = [None; 16];
    let mut output = InspectOutput::new(&mut nodes, &mut counters)
        .unwrap_or_else(|_| panic!("empty inspect buffers must be accepted"));
    let report = output.capture(cache);
    assert!(!report.counters_truncated());
    assert_eq!(
        output
            .nodes()
            .first()
            .and_then(Option::as_ref)
            .map(|node| node.stats().counters_saturated()),
        Some(true)
    );
    let hits = output
        .counters()
        .iter()
        .flatten()
        .find(|counter| counter.name() == "allocx-cache::hits");
    assert!(hits.is_some_and(|counter| counter.value() == usize::MAX && counter.saturated()));
}

#[cfg(test)]
#[test]
fn class_header_detects_owner_pointer_corruption_before_use() {
    let mut header = ThreadCacheHeader::new(2, HEADER_LIVE);
    assert!(header.matches_live_class(2));

    header.corrupt_owner_for_test(ptr::without_provenance(1));

    assert!(!header.matches_live_class(2));
}
