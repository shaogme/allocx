use core::{
    alloc::{Allocator, GlobalAlloc},
    marker::PhantomData,
    ptr::NonNull,
};

use allocx_core::{AllocError, AllocGoal, Allocate, BackendDomain, LiveBlock, Release};

const DECLINED: i32 = 1;

const fn backend_domain() -> BackendDomain {
    match BackendDomain::custom(129) {
        Some(domain) => domain,
        None => BackendDomain::unknown(),
    }
}

/// Capability state for an import without a verified retirement path.
pub struct AllocateOnly;

/// Capability state for an import whose retirement meets allocx's C6.
pub struct WithRelease;

/// Borrows one explicit `core::alloc::Allocator`.
///
/// The ordinary exact goal caps any returned excess. An explicit ceiling can
/// expose up to the actual returned length without changing the retirement
/// layout. Resize uses allocx's complete allocate-copy-release fallback.
pub struct FromAllocator<'a, A: ?Sized, M = AllocateOnly> {
    allocator: &'a A,
    mode: PhantomData<M>,
}

/// Borrows one explicit, static `core::alloc::GlobalAlloc`.
///
/// Calls the supplied instance directly, not Rust's global functions. No
/// length is returned by that interface, so only the request is authorized.
pub struct FromGlobalAlloc<G: ?Sized + 'static, M = AllocateOnly> {
    allocator: &'static G,
    mode: PhantomData<M>,
}

impl<'a, A: Allocator + ?Sized> FromAllocator<'a, A> {
    /// Error namespace for an opaque refusal from a Rust allocator.
    /// Code 1 is a decline, not an errno or an exhaustion claim.
    pub const fn backend_domain() -> BackendDomain {
        backend_domain()
    }

    /// Enables issuance only. Retain the issuing adapter with live records;
    /// a second configuration does not grant a right to retire them.
    ///
    /// ```compile_fail,E0277
    /// use allocx_core::Release;
    /// use allocx_interop::FromAllocator;
    /// fn needs_release(_: impl Release) {}
    /// needs_release(FromAllocator::allocate_only(&std::alloc::System));
    /// ```
    pub const fn allocate_only(allocator: &'a A) -> Self {
        Self {
            allocator,
            mode: PhantomData,
        }
    }

    /// Enables issuance and retirement through this same instance.
    ///
    /// # Safety
    /// Every valid `deallocate` through this allocator must satisfy allocx's
    /// C6: no allocation, unwind or invalidation of another live block.
    /// All supported calls and aliases must preserve the complete issuing
    /// domain. A generic bound of `Allocator` alone does not establish C6.
    pub const unsafe fn with_release(allocator: &'a A) -> FromAllocator<'a, A, WithRelease> {
        FromAllocator {
            allocator,
            mode: PhantomData,
        }
    }
}

impl<A: Allocator + ?Sized, M> FromAllocator<'_, A, M> {
    #[inline]
    fn issue<const ZEROED: bool>(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let layout = *goal.request().layout();
        let memory = if ZEROED {
            self.allocator.allocate_zeroed(layout)
        } else {
            self.allocator.allocate(layout)
        }
        .map_err(|_| AllocError::backend(backend_domain(), DECLINED))?;
        let granted = memory.len().min(goal.ceiling());
        // SAFETY: The entire external slice is writable and, for allocate_zeroed,
        // zeroed. Narrowing its length preserves the original retirement layout.
        Ok(unsafe { LiveBlock::issue(memory.cast(), goal, granted) })
    }
}

// SAFETY: The borrowed allocator guarantees the original layout, initialized
// extent for zeroed issuance, and provenance. Its identity cannot be replaced.
unsafe impl<A: Allocator + ?Sized, M> Allocate for FromAllocator<'_, A, M> {
    #[inline]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.issue::<false>(goal)
    }

    #[inline]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.issue::<true>(goal)
    }
}

// SAFETY: The constructor certifies C6; every ticket stores the original
// fitting layout. The default replacement remains entirely on this endpoint.
unsafe impl<A: Allocator + ?Sized> Release for FromAllocator<'_, A, WithRelease> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The caller submits its one current receipt. Even if the
        // allocator supplied excess, the original layout is a fitting layout.
        unsafe {
            self.allocator
                .deallocate(current.pointer(), *current.request().layout());
        }
    }
}

impl<G: GlobalAlloc + ?Sized> FromGlobalAlloc<G> {
    /// Error namespace for an opaque refusal from a Rust allocator.
    /// Code 1 is a decline, not an errno or an exhaustion claim.
    pub const fn backend_domain() -> BackendDomain {
        backend_domain()
    }

    /// Enables issuance from a specific, address-stable instance only.
    ///
    /// ```compile_fail,E0277
    /// use allocx_core::Release;
    /// use allocx_interop::FromGlobalAlloc;
    /// fn needs_release(_: impl Release) {}
    /// static SYSTEM: std::alloc::System = std::alloc::System;
    /// needs_release(FromGlobalAlloc::allocate_only(&SYSTEM));
    /// ```
    pub const fn allocate_only(allocator: &'static G) -> Self {
        Self {
            allocator,
            mode: PhantomData,
        }
    }

    /// Enables retirement through exactly the same instance as issuance.
    ///
    /// # Safety
    /// Valid `dealloc` calls must not allocate or unwind, must preserve
    /// other live blocks, and must work through this static instance for
    /// every supported borrow and call context. It must not delegate the
    /// return to an interchangeable-by-assumption or replaced domain.
    pub const unsafe fn with_release(allocator: &'static G) -> FromGlobalAlloc<G, WithRelease> {
        FromGlobalAlloc {
            allocator,
            mode: PhantomData,
        }
    }
}

impl<G: GlobalAlloc + ?Sized, M> FromGlobalAlloc<G, M> {
    #[inline]
    fn issue<const ZEROED: bool>(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        let layout = *goal.request().layout();
        // SAFETY: Both calls receive the unchanged validated nonzero layout.
        let raw = unsafe {
            if ZEROED {
                self.allocator.alloc_zeroed(layout)
            } else {
                self.allocator.alloc(layout)
            }
        };
        let pointer =
            NonNull::new(raw).ok_or_else(|| AllocError::backend(backend_domain(), DECLINED))?;
        // SAFETY: Only the original extent is known. alloc_zeroed initializes it all.
        Ok(unsafe { LiveBlock::issue(pointer, goal, layout.size()) })
    }
}

// SAFETY: The static reference fixes the issuing instance; GlobalAlloc guarantees
// the exact nonzero layout, and on zeroed issuance initializes its entire extent.
unsafe impl<G: GlobalAlloc + ?Sized, M> Allocate for FromGlobalAlloc<G, M> {
    #[inline]
    fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.issue::<false>(goal)
    }

    #[inline]
    fn try_allocate_zeroed(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
        self.issue::<true>(goal)
    }
}

// SAFETY: The constructor certifies C6 and the same issuing instance. Only
// exact layouts were issued; the default replacement acquires before retiring.
unsafe impl<G: GlobalAlloc + ?Sized> Release for FromGlobalAlloc<G, WithRelease> {
    unsafe fn release(&self, current: LiveBlock) {
        // SAFETY: The unique live pointer and unchanged exact layout go to
        // the same GlobalAlloc instance, not to the global functions.
        unsafe {
            self.allocator
                .dealloc(current.pointer().as_ptr(), *current.request().layout());
        }
    }
}
