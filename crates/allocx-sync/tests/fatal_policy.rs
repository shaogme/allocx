#![cfg(feature = "parking-mutex")]

use allocx_lock::{FifoRawMutex, RawMutex, try_install_fatal_policy as install_raw};
use allocx_sync::{
    AlreadyInstalled, FairMutex, FatalPolicy, FatalSlot, Mutex, try_install_fatal_policy,
};
use core::mem::size_of;
use std::thread;

#[test]
fn both_wrappers_share_the_raw_registry_without_per_lock_storage() {
    static SLOT: FatalSlot = FatalSlot::new();
    static POLICY: FatalPolicy = FatalPolicy::RecordThenAbort(&SLOT);
    static LIFO: Mutex<u8> = Mutex::new(0);
    static FIFO: FairMutex<u8> = FairMutex::new(0);

    assert_eq!(size_of::<FatalSlot>(), 32);
    assert_eq!(size_of::<RawMutex>(), 2 * size_of::<usize>());
    assert_eq!(size_of::<FifoRawMutex>(), 3 * size_of::<usize>());
    assert_eq!(try_install_fatal_policy(&POLICY), Ok(()));
    assert_eq!(install_raw(&FatalPolicy::Abort), Err(AlreadyInstalled));
    {
        let _lifo = LIFO.lock();
        let _fifo = FIFO.lock();
        thread::spawn(|| {
            assert!(LIFO.try_lock().is_none());
            assert!(FIFO.try_lock().is_none());
        })
        .join()
        .expect("contender returns without parking");
    }
    assert!(SLOT.load().is_none());
}
