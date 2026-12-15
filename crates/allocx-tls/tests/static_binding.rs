use std::{
    ptr,
    sync::{
        Arc, Barrier,
        atomic::{AtomicUsize, Ordering},
    },
    thread,
};

use allocx_tls::{StaticBinding, StaticBindingKey, TlsError};

struct Probe(AtomicUsize);

impl StaticBinding for Probe {
    fn on_exit(&'static self) {
        self.0.fetch_add(1, Ordering::SeqCst);
    }
}

#[test]
fn contexts_are_isolated_and_only_the_last_attached_object_is_notified() {
    static KEY: StaticBindingKey<Probe> = StaticBindingKey::new();
    static HERE: Probe = Probe(AtomicUsize::new(0));
    static REPLACED: Probe = Probe(AtomicUsize::new(0));
    static REMOTE: Probe = Probe(AtomicUsize::new(0));

    assert_eq!(KEY.bind(&HERE), Ok(()));
    let worker = thread::spawn(|| {
        assert!(matches!(KEY.current(), Ok(None)));
        assert_eq!(KEY.bind(&REPLACED), Ok(()));
        assert_eq!(KEY.bind(&REMOTE), Err(TlsError::Reentrant));
        assert_eq!(KEY.begin_detach(&HERE), Err(TlsError::NotInitialized));
        assert_eq!(KEY.end_detach(), Err(TlsError::NotInitialized));
        assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &REPLACED)));
        assert_eq!(KEY.begin_detach(&REPLACED), Ok(()));
        assert!(matches!(KEY.current(), Err(TlsError::Reentrant)));
        assert_eq!(KEY.bind(&REMOTE), Err(TlsError::Reentrant));
        assert_eq!(KEY.begin_detach(&REPLACED), Err(TlsError::Reentrant));
        assert_eq!(KEY.end_detach(), Ok(()));
        assert!(matches!(KEY.current(), Ok(None)));
        assert_eq!(KEY.bind(&REMOTE), Ok(()));
    });
    assert!(worker.join().is_ok());
    assert_eq!(REPLACED.0.load(Ordering::SeqCst), 0);
    assert_eq!(REMOTE.0.load(Ordering::SeqCst), 1);
    assert_eq!(HERE.0.load(Ordering::SeqCst), 0);
    assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &HERE)));
    assert_eq!(KEY.begin_detach(&HERE), Ok(()));
    assert_eq!(KEY.end_detach(), Ok(()));
}

#[test]
fn an_uncleared_detach_marker_is_not_an_object() {
    static KEY: StaticBindingKey<Probe> = StaticBindingKey::new();
    static OBJECT: Probe = Probe(AtomicUsize::new(0));
    let worker = thread::spawn(|| {
        assert_eq!(KEY.bind(&OBJECT), Ok(()));
        assert_eq!(KEY.begin_detach(&OBJECT), Ok(()));
    });
    assert!(worker.join().is_ok());
    assert_eq!(OBJECT.0.load(Ordering::SeqCst), 0);
}

#[test]
fn a_zero_sized_object_has_no_binding_identity() {
    struct Zst;
    impl StaticBinding for Zst {
        fn on_exit(&'static self) {}
    }
    static KEY: StaticBindingKey<Zst> = StaticBindingKey::new();
    assert_eq!(KEY.bind(&Zst), Err(TlsError::ZeroSizedBinding));
    assert!(matches!(KEY.current(), Ok(None)));
}

#[cfg(any(target_os = "linux", target_os = "android"))]
#[test]
fn pthread_exit_guard_blocks_reentrancy_even_through_end_detach() {
    struct Guarded(AtomicUsize);

    static KEY: StaticBindingKey<Guarded> = StaticBindingKey::new();
    static OBJECT: Guarded = Guarded(AtomicUsize::new(0));

    impl StaticBinding for Guarded {
        fn binding_key(&'static self) -> Option<&'static StaticBindingKey<Self>> {
            Some(&KEY)
        }

        fn on_exit(&'static self) {
            let protected = matches!(KEY.current(), Err(TlsError::Reentrant))
                && KEY.end_detach() == Err(TlsError::NotInitialized)
                && KEY.begin_detach(self) == Err(TlsError::Reentrant)
                && KEY.bind(self) == Err(TlsError::Reentrant);
            self.0
                .fetch_add(if protected { 1 } else { 2 }, Ordering::SeqCst);
        }
    }

    let worker = thread::spawn(|| KEY.bind(&OBJECT));
    assert!(matches!(worker.join(), Ok(Ok(()))));
    assert_eq!(OBJECT.0.load(Ordering::SeqCst), 1);
}

#[test]
fn racing_first_bind_notifies_exactly_the_successful_contexts() {
    static KEY: StaticBindingKey<Probe> = StaticBindingKey::new();
    static OBJECT: Probe = Probe(AtomicUsize::new(0));
    let start = Arc::new(Barrier::new(4));
    let workers = [(); 4].map(|_| {
        let start = Arc::clone(&start);
        thread::spawn(move || {
            start.wait();
            let result = KEY.bind(&OBJECT);
            if result.is_ok() {
                assert!(matches!(KEY.current(), Ok(Some(t)) if ptr::eq(t, &OBJECT)));
            }
            result
        })
    });
    let mut registered = 0;
    for worker in workers {
        let outcome = worker.join();
        assert!(matches!(outcome, Ok(Ok(()) | Err(TlsError::Reentrant))));
        registered += usize::from(matches!(outcome, Ok(Ok(()))));
    }
    assert!(registered > 0);
    assert_eq!(OBJECT.0.load(Ordering::SeqCst), registered);
}
