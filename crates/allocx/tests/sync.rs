#![cfg(all(
    feature = "blocking-mutex",
    target_has_atomic = "ptr",
    target_has_atomic = "32",
    any(
        all(
            target_os = "linux",
            any(target_arch = "x86_64", target_arch = "aarch64")
        ),
        all(target_os = "android", target_arch = "aarch64"),
        all(target_os = "windows", target_arch = "x86_64")
    )
))]

use allocx::sync::{FairMutex, Mutex};

#[test]
fn blocking_mutex_facade_exposes_lifo_and_fifo_options() {
    let mutex = Mutex::new(1);
    *mutex.lock() += 1;
    assert_eq!(*mutex.lock(), 2);

    let fair_mutex = FairMutex::new(3);
    *fair_mutex.lock() += 1;
    assert_eq!(*fair_mutex.lock(), 4);
}
