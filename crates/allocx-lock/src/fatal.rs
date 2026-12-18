use core::{
    arch::asm,
    ptr::{from_ref, null_mut},
    sync::atomic::{AtomicPtr, AtomicU32, AtomicUsize, Ordering},
};

#[cfg(any(target_os = "linux", target_os = "android"))]
use core::num::NonZeroU8;

#[cfg(test)]
use std::{ptr::eq, sync::Barrier, thread};

const EMPTY: u32 = 0;
const WRITING: u32 = 1;
const READY: u32 = 2;
const VERSION: u32 = 1;

// Keep the diagnostic tags and their checked decoding in one place. A
// reader never transmutes an externally observed integer into a Rust enum.
macro_rules! diagnostic_tag {
    ($(#[$doc:meta])* enum $name:ident { $($(#[$field:meta])* $tag:ident = $id:literal,)+ }) => {
        $(#[$doc])*
        #[derive(Clone, Copy, Debug, Eq, PartialEq)]
        #[repr(u32)]
        #[non_exhaustive]
        pub enum $name {
            $($(#[$field])* $tag = $id,)+
        }

        impl $name {
            fn decode(value: u32) -> Option<Self> {
                match value {
                    $($id => Some(Self::$tag),)+
                    _ => None,
                }
            }
        }
    };
}

diagnostic_tag! {
    /// Raw lock that detected the error.
    enum FatalLock {
        /// Barging waiter stack.
        Lifo = 1,
        /// FIFO queue with direct handoff.
        Fifo = 2,
    }
}

diagnostic_tag! {
    /// Target-specific backend that produced a diagnostic.
    enum FatalPlatform {
        /// Linux x86_64.
        LinuxX86_64 = 1,
        /// Linux aarch64.
        LinuxAarch64 = 2,
        /// Android aarch64.
        AndroidAarch64 = 3,
        /// Windows x86_64.
        WindowsX86_64 = 4,
    }
}

diagnostic_tag! {
    /// Operation or internal invariant that failed.
    enum FatalOperation {
        /// The blocking wait returned an unexpected status.
        Wait = 1,
        /// A single-waiter futex wake returned neither zero nor one.
        Wake = 2,
        /// The event was neither idle nor already being notified when armed.
        Arm = 3,
        /// The waiter observed a value outside the armed/notification states.
        Observe = 4,
        /// The notifier replaced an event that was neither idle nor armed.
        Notify = 5,
        /// The FIFO queue contained a waiter while the mutex was unlocked.
        UnlockedQueue = 6,
        /// An attempted release found no owner.
        UnownedRelease = 7,
        /// The FIFO tail was present without a head on release.
        MissingHead = 8,
        /// The FIFO head was present without a tail on release.
        MissingTail = 9,
        /// The head's successor disagreed with the tail on release.
        HeadLink = 10,
        /// The FIFO endpoints disagreed on whether the queue was empty on insertion.
        EnqueueEndpoints = 11,
        /// The FIFO tail already had a successor on insertion.
        TailLink = 12,
        /// A tracked FIFO queue was already empty when a waiter was removed.
        QueueDepth = 13,
        /// The LIFO queue nonempty bit disagreed with the stored head.
        QueuePresence = 14,
    }
}

/// A copy of the already-observed result. No lock or waiter address is retained.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[non_exhaustive]
pub enum FatalResult {
    /// The signed raw syscall return, including negative error values.
    Futex(isize),
    /// The complete last-error DWORD captured after WaitOnAddress failed.
    Win32(u32),
    /// The previous or observed value of the event word.
    Event(u32),
    /// Internal queue or ownership contradiction; no OS result.
    Invariant,
}

impl FatalResult {
    fn encode(self) -> (u32, usize) {
        match self {
            Self::Futex(raw) => (1, raw as usize),
            Self::Win32(code) => (2, code as usize),
            Self::Event(value) => (3, value as usize),
            Self::Invariant => (4, 0),
        }
    }

    fn decode(kind: u32, raw: usize) -> Option<Self> {
        match kind {
            1 => Some(Self::Futex(raw as isize)),
            2 => Some(Self::Win32(raw as u32)),
            3 => Some(Self::Event(raw as u32)),
            4 => Some(Self::Invariant),
            _ => None,
        }
    }
}

/// Value snapshot of one fatal error. The snapshot is not a stable OS ABI.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct FatalInfo {
    /// Diagnostic format version.
    pub version: u32,
    /// Lock algorithm.
    pub lock: FatalLock,
    /// Source of the error.
    pub operation: FatalOperation,
    /// Backend platform.
    pub platform: FatalPlatform,
    /// Original result or protocol violation.
    pub result: FatalResult,
}

impl FatalLock {
    pub(crate) fn failure(self, operation: FatalOperation, result: FatalResult) -> FatalInfo {
        #[cfg(all(target_os = "linux", target_arch = "x86_64"))]
        let platform = FatalPlatform::LinuxX86_64;
        #[cfg(all(target_os = "linux", target_arch = "aarch64"))]
        let platform = FatalPlatform::LinuxAarch64;
        #[cfg(target_os = "android")]
        let platform = FatalPlatform::AndroidAarch64;
        #[cfg(target_os = "windows")]
        let platform = FatalPlatform::WindowsX86_64;

        FatalInfo {
            version: VERSION,
            lock: self,
            operation,
            platform,
            result,
        }
    }
}

/// A preallocated, write-once diagnostic slot.
///
/// Recording is best effort. A competing failure can terminate the process
/// before the first writer finishes. Ordinary static storage vanishes at
/// process exit: an application needing postmortem access must arrange for
/// externally observable storage. No flushing, logging or dump is guaranteed.
///
/// The version-1 slot contains six atomic u32s (state, version, lock,
/// operation, platform, result kind) followed by an atomic usize (raw bits).
/// Only state 2 is complete. Result kinds are 1 = signed futex return,
/// 2 = Win32 DWORD, 3 = event value and 4 = invariant (no raw value).
/// An in-process reader should always use [`Self::load`].
#[repr(C)]
pub struct FatalSlot {
    state: AtomicU32,
    version: AtomicU32,
    lock: AtomicU32,
    operation: AtomicU32,
    platform: AtomicU32,
    kind: AtomicU32,
    raw: AtomicUsize,
}

impl FatalSlot {
    /// Creates an empty slot suitable for static storage.
    pub const fn new() -> Self {
        Self {
            state: AtomicU32::new(EMPTY),
            version: AtomicU32::new(0),
            lock: AtomicU32::new(0),
            operation: AtomicU32::new(0),
            platform: AtomicU32::new(0),
            kind: AtomicU32::new(0),
            raw: AtomicUsize::new(0),
        }
    }

    fn try_record(&self, info: FatalInfo) {
        // No retry, even for reentry. Only the winner ever writes these
        // fields, and a reader ignores them until the final release store.
        if self
            .state
            .compare_exchange(EMPTY, WRITING, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            return;
        }
        let (kind, raw) = info.result.encode();
        self.version.store(info.version, Ordering::Relaxed);
        self.lock.store(info.lock as u32, Ordering::Relaxed);
        self.operation
            .store(info.operation as u32, Ordering::Relaxed);
        self.platform.store(info.platform as u32, Ordering::Relaxed);
        self.kind.store(kind, Ordering::Relaxed);
        self.raw.store(raw, Ordering::Relaxed);
        self.state.store(READY, Ordering::Release);
    }

    /// Returns the complete published record, or `None` without waiting if
    /// the slot is empty or still being written. Reading does not clear it.
    pub fn load(&self) -> Option<FatalInfo> {
        if self.state.load(Ordering::Acquire) != READY {
            return None;
        }
        Some(FatalInfo {
            version: self.version.load(Ordering::Relaxed),
            lock: FatalLock::decode(self.lock.load(Ordering::Relaxed))?,
            operation: FatalOperation::decode(self.operation.load(Ordering::Relaxed))?,
            platform: FatalPlatform::decode(self.platform.load(Ordering::Relaxed))?,
            result: FatalResult::decode(
                self.kind.load(Ordering::Relaxed),
                self.raw.load(Ordering::Relaxed),
            )?,
        })
    }
}

impl Default for FatalSlot {
    fn default() -> Self {
        Self::new()
    }
}

/// Process-wide termination on an unrecoverable raw mutex error.
///
/// Linux and Android use `exit_group` with status 70 by default, **not**
/// SIGABRT. Windows uses native fast fail (the debugger or system reporting
/// can participate). The host must permit process termination. No variant
/// invokes user code, releases the lock, resumes the waiter or unwinds.
#[derive(Default)]
#[non_exhaustive]
pub enum FatalPolicy {
    /// Terminate immediately without recording a diagnostic.
    #[default]
    Abort,
    /// Attempt one record, then terminate whether or not recording succeeded.
    RecordThenAbort(&'static FatalSlot),
    /// Linux/Android only: select a nonzero process exit status.
    #[cfg(any(target_os = "linux", target_os = "android"))]
    ExitGroup {
        /// Process exit status, in the range 1–255.
        status: NonZeroU8,
        /// Optional one-shot record before termination.
        record: Option<&'static FatalSlot>,
    },
}

/// A policy was already installed in this linked instance of allocx-lock.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct AlreadyInstalled;

struct Registry(AtomicPtr<FatalPolicy>);

static POLICY: Registry = Registry::new();

impl Registry {
    const fn new() -> Self {
        Self(AtomicPtr::new(null_mut()))
    }

    fn install(&self, policy: &'static FatalPolicy) -> Result<(), AlreadyInstalled> {
        self.0
            .compare_exchange(
                null_mut(),
                from_ref(policy).cast_mut(),
                Ordering::Release,
                Ordering::Relaxed,
            )
            .map(|_| ())
            .map_err(|_| AlreadyInstalled)
    }

    fn current(&self) -> &'static FatalPolicy {
        let policy = self.0.load(Ordering::Acquire);
        if policy.is_null() {
            return &FatalPolicy::Abort;
        }
        // SAFETY: Only install publishes a non-null pointer, obtained from
        // an immutable static reference. It is never replaced or reclaimed.
        unsafe { &*policy }
    }
}

impl FatalPolicy {
    pub(crate) fn try_install(&'static self) -> Result<(), AlreadyInstalled> {
        POLICY.install(self)
    }

    #[cold]
    #[inline(never)]
    pub(crate) fn terminate(info: FatalInfo) -> ! {
        let policy = POLICY.current();
        policy.record(info);
        policy.terminate_process()
    }

    fn record(&self, info: FatalInfo) {
        let record = match self {
            Self::Abort => None,
            Self::RecordThenAbort(slot) => Some(*slot),
            #[cfg(any(target_os = "linux", target_os = "android"))]
            Self::ExitGroup { record, .. } => *record,
        };
        if let Some(slot) = record {
            slot.try_record(info);
        }
    }

    #[cfg(any(target_os = "linux", target_os = "android"))]
    fn terminate_process(&self) -> ! {
        let status = match self {
            Self::ExitGroup { status, .. } => status.get(),
            _ => 70,
        };

        // SAFETY: exit_group takes only a status in the first syscall argument
        // register. If it unexpectedly returns, a synchronous illegal instruction
        // follows in the *same* block. Only that combination is noreturn.
        unsafe {
            #[cfg(target_arch = "x86_64")]
            asm!(
                "syscall",
                "ud2",
                in("rax") 231usize,
                in("rdi") usize::from(status),
                options(noreturn, nostack)
            );

            #[cfg(target_arch = "aarch64")]
            asm!(
                "svc 0",
                "udf #0",
                in("x8") 94usize,
                in("x0") usize::from(status),
                options(noreturn, nostack)
            );
        }
    }

    #[cfg(target_os = "windows")]
    fn terminate_process(&self) -> ! {
        // SAFETY: Windows 8+ x64 fast fail is int 0x29 with the reason in
        // ECX (FAST_FAIL_FATAL_APP_EXIT = 7) for both GNU and MSVC targets.
        // It is not an imported function or a recoverable SEH exception.
        unsafe {
            asm!("int 0x29", "ud2", in("ecx") 7u32, options(noreturn, nostack));
        }
    }
}

#[cfg(test)]
#[test]
fn slot_preserves_raw_bits_and_never_replaces_a_record() {
    let other = FatalLock::Lifo.failure(FatalOperation::Observe, FatalResult::Event(7));
    for (operation, result) in [
        (FatalOperation::Wait, FatalResult::Win32(u32::MAX)),
        (FatalOperation::Wait, FatalResult::Win32(0)),
        (FatalOperation::Wake, FatalResult::Futex(isize::MIN)),
        (FatalOperation::Wake, FatalResult::Futex(isize::MAX)),
        (FatalOperation::Arm, FatalResult::Event(u32::MAX)),
        (FatalOperation::MissingTail, FatalResult::Invariant),
    ] {
        let slot = FatalSlot::new();
        let info = FatalLock::Fifo.failure(operation, result);
        assert_eq!(slot.load(), None);
        slot.try_record(info);
        slot.try_record(other);
        assert_eq!(slot.load(), Some(info));
    }
}

#[cfg(test)]
#[test]
fn reentry_during_publication_does_not_wait_or_expose_partial_data() {
    static SLOT: FatalSlot = FatalSlot::new();
    let policy = FatalPolicy::RecordThenAbort(&SLOT);
    let info = FatalLock::Lifo.failure(FatalOperation::Wait, FatalResult::Futex(-14));

    // A suspended winner has already written a single field. Reenter on
    // this same thread: waiting for it to finish would deadlock.
    SLOT.state.store(WRITING, Ordering::Relaxed);
    SLOT.raw.store(42, Ordering::Relaxed);
    policy.record(info);
    assert_eq!(SLOT.load(), None);
    assert_eq!(SLOT.state.load(Ordering::Relaxed), WRITING);
    assert_eq!(SLOT.raw.load(Ordering::Relaxed), 42);
}

#[cfg(test)]
#[test]
fn competing_records_publish_one_complete_snapshot() {
    let slot = FatalSlot::new();
    let a = FatalLock::Lifo.failure(FatalOperation::Wait, FatalResult::Win32(0x8000_0052));
    let b = FatalLock::Fifo.failure(FatalOperation::Notify, FatalResult::Event(2));
    let start = Barrier::new(3);
    thread::scope(|scope| {
        scope.spawn(|| {
            start.wait();
            slot.try_record(a);
        });
        scope.spawn(|| {
            start.wait();
            slot.try_record(b);
        });
        start.wait();
        if let Some(info) = slot.load() {
            assert!(info == a || info == b);
            assert_eq!(slot.load(), Some(info));
        }
    });
    let winner = slot.load().expect("one writer must publish");
    assert!(winner == a || winner == b);
    slot.try_record(if winner == a { b } else { a });
    assert_eq!(slot.load(), Some(winner));
}

#[cfg(test)]
#[test]
fn policy_publication_is_once_only_and_a_racing_failure_never_waits() {
    static LEFT_SLOT: FatalSlot = FatalSlot::new();
    static RIGHT_SLOT: FatalSlot = FatalSlot::new();
    static LEFT: FatalPolicy = FatalPolicy::RecordThenAbort(&LEFT_SLOT);
    static RIGHT: FatalPolicy = FatalPolicy::RecordThenAbort(&RIGHT_SLOT);
    let registry = Registry::new();
    assert!(matches!(registry.current(), FatalPolicy::Abort));
    let start = Barrier::new(3);
    let info = FatalLock::Fifo.failure(FatalOperation::HeadLink, FatalResult::Invariant);
    thread::scope(|scope| {
        let left = scope.spawn(|| {
            start.wait();
            registry.install(&LEFT)
        });
        let right = scope.spawn(|| {
            start.wait();
            registry.install(&RIGHT)
        });
        start.wait();
        let observed = registry.current();
        observed.record(info);
        let (winner, slot) = match (left.join().expect("left"), right.join().expect("right")) {
            (Ok(()), Err(AlreadyInstalled)) => (&LEFT, &LEFT_SLOT),
            (Err(AlreadyInstalled), Ok(())) => (&RIGHT, &RIGHT_SLOT),
            _ => panic!("exactly one installer must win"),
        };
        assert!(eq(registry.current(), winner));
        assert!(matches!(observed, FatalPolicy::Abort) || eq(observed, winner));
        assert_eq!(slot.load(), eq(observed, winner).then_some(info));
        assert!(LEFT_SLOT.load().is_none() || RIGHT_SLOT.load().is_none());
        assert_eq!(registry.install(&FatalPolicy::Abort), Err(AlreadyInstalled));
    });
}

#[cfg(all(test, any(target_os = "linux", target_os = "android")))]
#[test]
fn explicit_exit_status_can_also_record() {
    static SLOT: FatalSlot = FatalSlot::new();
    let policy = FatalPolicy::ExitGroup {
        status: NonZeroU8::MAX,
        record: Some(&SLOT),
    };
    let info = FatalLock::Fifo.failure(FatalOperation::HeadLink, FatalResult::Invariant);
    policy.record(info);
    assert_eq!(SLOT.load(), Some(info));
}
