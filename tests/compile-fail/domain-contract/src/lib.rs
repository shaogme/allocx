#![no_std]

use allocx::{
    core::{
        AllocError, AllocGoal, Allocate, Domain, DomainMember, DomainRef, LiveBlock, Release,
        SameDomain, TaggedDomainRef, prove_same_domain,
    },
    deque::LinkedList,
    stats::Stats,
    sync::{AllocMutex, FairAllocMutex, FairMutex, Mutex},
};

pub struct Leaf;

// SAFETY: This endpoint never creates a live allocation.
unsafe impl Allocate for Leaf {
    fn try_allocate(&self, _: AllocGoal) -> Result<LiveBlock, AllocError> {
        Err(AllocError::exhausted())
    }
}

// SAFETY: No block is live in this endpoint.
unsafe impl Release for Leaf {
    unsafe fn release(&self, _: LiveBlock) {}
}

fn needs_allocate<T: Allocate>() {}

fn needs_release<T: Release>() {}

fn needs_member<T: DomainMember>() {}

fn needs_send<T: Send>() {}

fn needs_sync<T: Sync>() {}

pub fn controls(root: &Domain<Leaf>) {
    needs_allocate::<AllocMutex<Leaf>>();
    needs_allocate::<FairAllocMutex<Leaf>>();
    needs_release::<AllocMutex<Leaf>>();
    needs_release::<FairAllocMutex<Leaf>>();
    needs_member::<DomainRef<'_, Leaf>>();
    needs_send::<DomainRef<'_, Leaf>>();
    needs_member::<TaggedDomainRef<'_, Leaf, *mut ()>>();
    needs_send::<TaggedDomainRef<'_, Leaf, *mut ()>>();
    needs_sync::<TaggedDomainRef<'_, Leaf, *mut ()>>();
    let handle = root.handle();
    let erased: &dyn DomainMember = &handle;
    let _: Option<SameDomain<'_, _, _>> = prove_same_domain(&handle, erased);
    let mut dst = LinkedList::<u8, _>::new_in(handle);
    let mut src = LinkedList::new_in(erased);
    let _ = dst.try_append(&mut src);
    let _ = Stats::new(AllocMutex::new(Leaf)).inner();
    *Mutex::new(Leaf).lock() = Leaf;
    *FairMutex::new(Leaf).lock() = Leaf;

    #[cfg(feature = "tagged-forge")]
    let _ = TaggedDomainRef::<_, ()> {
        inner: handle,
        tag: core::marker::PhantomData,
    };
    #[cfg(feature = "tagged-erased")]
    {
        let tagged = handle.tagged::<()>();
        let erased: &dyn Release = &tagged;
        let _ = prove_same_domain(erased, &tagged);
    }
    #[cfg(feature = "tagged-local-send")]
    needs_send::<TaggedDomainRef<'_, Stats<Leaf>, ()>>();
    #[cfg(feature = "tagged-local-sync")]
    needs_sync::<TaggedDomainRef<'_, Stats<Leaf>, ()>>();
    #[cfg(feature = "tagged-inspect")]
    {
        fn needs_inspect<T: allocx::core::Inspect>() {}
        needs_inspect::<TaggedDomainRef<'_, Leaf, ()>>();
    }
    #[cfg(feature = "tagged-in-place")]
    {
        fn needs_in_place<T: allocx::core::InPlaceResize>() {}
        needs_in_place::<TaggedDomainRef<'_, Leaf, ()>>();
    }
    #[cfg(feature = "lifo")]
    needs_allocate::<Mutex<Leaf>>();
    #[cfg(feature = "fifo")]
    needs_allocate::<FairMutex<Leaf>>();
    #[cfg(feature = "lifo-release")]
    needs_release::<Mutex<Leaf>>();
    #[cfg(feature = "fifo-release")]
    needs_release::<FairMutex<Leaf>>();
    #[cfg(feature = "alias")]
    let _ = Stats::new(AllocMutex::new(Leaf)).inner().lock();
    #[cfg(feature = "fair-alias")]
    let _ = Stats::new(FairAllocMutex::new(Leaf)).inner().try_lock();
    #[cfg(feature = "inner-lock")]
    let _ = AllocMutex::new(Leaf).lock;
    #[cfg(feature = "alias-lock")]
    needs_allocate::<AllocMutex<&Mutex<Leaf>>>();
    #[cfg(feature = "forged-handle")]
    let _ = DomainRef { root };
    #[cfg(feature = "forged-proof")]
    let _ = SameDomain {
        _destination: &handle,
        _source: &handle,
    };
    #[cfg(feature = "proof-argument")]
    let _ = dst.try_append(&mut src, prove_same_domain(&handle, erased));
    #[cfg(feature = "erase")]
    let _ = LinkedList::new_in(erased as &dyn Release).try_append(&mut dst);
    #[cfg(feature = "wrapper")]
    let _ = LinkedList::new_in(Stats::new(handle)).try_append(&mut dst);
    #[cfg(feature = "local")]
    needs_send::<DomainRef<'static, Stats<Leaf>>>();
    #[cfg(feature = "anchor")]
    needs_release::<Domain<Leaf>>();
    #[cfg(feature = "same-list")]
    let _ = dst.try_append(&mut dst);
    #[cfg(feature = "iterator")]
    {
        let mut iter = src.iter();
        let _ = dst.try_append(&mut src);
        let _ = iter.next();
    }
}

#[cfg(feature = "sealed")]
impl DomainMember for Leaf {}

#[cfg(feature = "access")]
pub use allocx::core::domain::Sealed;

#[cfg(feature = "move")]
pub fn moved(root: Domain<Leaf>) {
    let handle = root.handle();
    drop(root);
    let _ = prove_same_domain(&handle, &handle);
}

#[cfg(feature = "escape")]
pub fn escaped() -> DomainRef<'static, Leaf> {
    Domain::new(Leaf).handle()
}

#[cfg(feature = "scope")]
pub fn escape_scope(arena: &mut allocx::arena::Arena<allocx::buffer::BufferSource<'_>>) {
    let _ = arena.try_scope(|scope| Domain::new(scope));
}

#[cfg(feature = "reset")]
pub fn reset(arena: &mut allocx::arena::Arena<allocx::buffer::BufferSource<'_>>) {
    let root = Domain::new(&*arena);
    let list = LinkedList::<u8, _>::new_in(root.handle());
    let _ = arena.try_reset();
    drop(list);
}

#[cfg(feature = "trim")]
pub fn shared_trim<T: allocx::core::Trim>() {
    fn needs_trim<M: allocx::core::Trim>() {}
    needs_trim::<DomainRef<'_, T>>();
}

#[cfg(feature = "stamp")]
pub fn raw_stamp(handle: &dyn DomainMember) {
    let _ = handle.stamp();
}

#[cfg(feature = "tagged-escape")]
pub fn escaped_tag() -> TaggedDomainRef<'static, Leaf, ()> {
    Domain::new(Leaf).handle().tagged::<()>()
}

#[cfg(feature = "tagged-proof-escape")]
pub fn stale_proof(root: &Domain<Leaf>) {
    let proof;
    let plain = root.handle();
    {
        let peer = plain.tagged::<()>();
        proof = prove_same_domain(&plain, &peer);
    }
    assert!(proof.is_some());
}

#[cfg(feature = "tagged-trim")]
pub fn tagged_trim<T: allocx::core::Trim>() {
    fn needs_trim<M: allocx::core::Trim>() {}
    needs_trim::<TaggedDomainRef<'_, T, ()>>();
}
