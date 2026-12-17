#[cfg(all(
    any(feature = "shared-book", feature = "sharded"),
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
pub(crate) use concurrent::ShortGate;

/// Single-thread storage. A local book cannot be shared across threads.
pub struct Local;

mod private {
    pub trait Access {
        fn enter<R>(&self, run: impl FnOnce() -> R) -> R;
    }
}

/// Sealed storage modes keep arbitrary client code out of the critical section.
pub trait Gate: private::Access {}

impl Gate for Local {}

impl private::Access for Local {
    #[inline]
    fn enter<R>(&self, run: impl FnOnce() -> R) -> R {
        run()
    }
}

#[cfg(all(
    any(feature = "shared-book", feature = "sharded"),
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
mod concurrent {
    use core::sync::atomic::Ordering;

    #[cfg(not(all(test, not(miri))))]
    use core::{hint::spin_loop, sync::atomic::AtomicUsize};

    #[cfg(all(test, not(miri)))]
    use loom::{sync::atomic::AtomicUsize, thread};

    pub(crate) struct ShortGate {
        word: AtomicUsize,
    }

    struct Guard<'a>(&'a AtomicUsize);

    impl ShortGate {
        #[cfg(not(all(test, not(miri))))]
        pub(crate) const fn new() -> Self {
            Self {
                word: AtomicUsize::new(0),
            }
        }

        #[cfg(all(test, not(miri)))]
        pub(crate) fn new() -> Self {
            Self {
                word: AtomicUsize::new(0),
            }
        }

        #[inline]
        pub(crate) fn enter<R>(&self, run: impl FnOnce() -> R) -> R {
            #[cfg(not(all(test, not(miri))))]
            let mut pause = 1;
            while self
                .word
                .compare_exchange(0, 1, Ordering::Acquire, Ordering::Relaxed)
                .is_err()
            {
                // Observing zero never grants entry. Reduce invalidations while the owner runs.
                #[cfg(not(all(test, not(miri))))]
                while self.word.load(Ordering::Relaxed) != 0 {
                    for _ in 0..pause {
                        spin_loop();
                    }
                    pause = (pause * 2).min(64);
                }
                #[cfg(all(test, not(miri)))]
                thread::yield_now();
            }
            let _guard = Guard(&self.word);
            run()
        }
    }

    impl Drop for Guard<'_> {
        fn drop(&mut self) {
            self.0.store(0, Ordering::Release);
        }
    }
}

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
/// Exclusive, non-fair synchronization of the book only.
#[repr(align(128))]
pub struct Shared(ShortGate);

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
impl Shared {
    #[cfg(not(all(test, not(miri))))]
    pub(crate) const fn new() -> Self {
        Self(ShortGate::new())
    }

    #[cfg(all(test, not(miri)))]
    pub(crate) fn new() -> Self {
        Self(ShortGate::new())
    }
}

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
impl Gate for Shared {}

#[cfg(all(
    feature = "shared-book",
    target_has_atomic = "ptr",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86", target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]
impl private::Access for Shared {
    fn enter<R>(&self, run: impl FnOnce() -> R) -> R {
        self.0.enter(run)
    }
}
