use core::{
    array,
    sync::atomic::{AtomicBool, AtomicUsize, Ordering},
};

pub(super) struct ThreadCacheCounters<const C: usize> {
    cached_blocks: [AtomicUsize; C],
    cached_saturated: [AtomicBool; C],
    #[cfg(feature = "remote-free")]
    remote_enqueued: [AtomicUsize; C],
    #[cfg(feature = "remote-free")]
    remote_enqueued_saturated: [AtomicBool; C],
    #[cfg(feature = "remote-free")]
    remote_drained: [AtomicUsize; C],
    #[cfg(feature = "remote-free")]
    remote_drained_saturated: [AtomicBool; C],
    #[cfg(feature = "remote-free")]
    remote_fallback: [AtomicUsize; C],
    #[cfg(feature = "remote-free")]
    remote_fallback_saturated: [AtomicBool; C],
    #[cfg(feature = "remote-free")]
    remote_queued: [AtomicUsize; C],
    #[cfg(feature = "remote-free")]
    remote_queued_saturated: [AtomicBool; C],
    hits: AtomicUsize,
    misses: AtomicUsize,
    tls_fallbacks: AtomicUsize,
    #[cfg(feature = "remote-free")]
    owner_close_waits: AtomicUsize,
    hits_saturated: AtomicBool,
    misses_saturated: AtomicBool,
    tls_fallbacks_saturated: AtomicBool,
    #[cfg(feature = "remote-free")]
    owner_close_waits_saturated: AtomicBool,
}

impl<const C: usize> ThreadCacheCounters<C> {
    pub(super) fn new() -> Self {
        Self {
            cached_blocks: array::from_fn(|_| AtomicUsize::new(0)),
            cached_saturated: array::from_fn(|_| AtomicBool::new(false)),
            #[cfg(feature = "remote-free")]
            remote_enqueued: array::from_fn(|_| AtomicUsize::new(0)),
            #[cfg(feature = "remote-free")]
            remote_enqueued_saturated: array::from_fn(|_| AtomicBool::new(false)),
            #[cfg(feature = "remote-free")]
            remote_drained: array::from_fn(|_| AtomicUsize::new(0)),
            #[cfg(feature = "remote-free")]
            remote_drained_saturated: array::from_fn(|_| AtomicBool::new(false)),
            #[cfg(feature = "remote-free")]
            remote_fallback: array::from_fn(|_| AtomicUsize::new(0)),
            #[cfg(feature = "remote-free")]
            remote_fallback_saturated: array::from_fn(|_| AtomicBool::new(false)),
            #[cfg(feature = "remote-free")]
            remote_queued: array::from_fn(|_| AtomicUsize::new(0)),
            #[cfg(feature = "remote-free")]
            remote_queued_saturated: array::from_fn(|_| AtomicBool::new(false)),
            hits: AtomicUsize::new(0),
            misses: AtomicUsize::new(0),
            tls_fallbacks: AtomicUsize::new(0),
            #[cfg(feature = "remote-free")]
            owner_close_waits: AtomicUsize::new(0),
            hits_saturated: AtomicBool::new(false),
            misses_saturated: AtomicBool::new(false),
            tls_fallbacks_saturated: AtomicBool::new(false),
            #[cfg(feature = "remote-free")]
            owner_close_waits_saturated: AtomicBool::new(false),
        }
    }

    fn increment(counter: &AtomicUsize, saturated: &AtomicBool) {
        let mut current = counter.load(Ordering::Relaxed);
        loop {
            if current == usize::MAX {
                saturated.store(true, Ordering::Relaxed);
                return;
            }
            match counter.compare_exchange_weak(
                current,
                current + 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    fn decrement(counter: &AtomicUsize, saturated: &AtomicBool) {
        if saturated.load(Ordering::Relaxed) {
            return;
        }
        let mut current = counter.load(Ordering::Relaxed);
        while current > 0 {
            match counter.compare_exchange_weak(
                current,
                current - 1,
                Ordering::Relaxed,
                Ordering::Relaxed,
            ) {
                Ok(_) => return,
                Err(actual) => current = actual,
            }
        }
    }

    pub(super) fn add_cached(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.cached_blocks.get(class_index),
            self.cached_saturated.get(class_index),
        ) {
            Self::increment(counter, saturated);
        }
    }

    pub(super) fn remove_cached(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.cached_blocks.get(class_index),
            self.cached_saturated.get(class_index),
        ) {
            Self::decrement(counter, saturated);
        }
    }

    pub(super) fn cached_stat(&self, class_index: usize) -> Option<(usize, bool)> {
        let counter = self.cached_blocks.get(class_index)?;
        let saturated = self.cached_saturated.get(class_index)?;
        Some((
            counter.load(Ordering::Relaxed),
            saturated.load(Ordering::Relaxed),
        ))
    }

    pub(super) fn record_hit(&self) {
        Self::increment(&self.hits, &self.hits_saturated);
    }

    pub(super) fn record_miss(&self) {
        Self::increment(&self.misses, &self.misses_saturated);
    }

    pub(super) fn record_tls_fallback(&self) {
        Self::increment(&self.tls_fallbacks, &self.tls_fallbacks_saturated);
    }

    pub(super) fn hits_stat(&self) -> (usize, bool) {
        (
            self.hits.load(Ordering::Relaxed),
            self.hits_saturated.load(Ordering::Relaxed),
        )
    }

    #[cfg(test)]
    pub(super) fn saturate_hits(&self) {
        self.hits.store(usize::MAX, Ordering::Relaxed);
        self.record_hit();
    }

    pub(super) fn misses_stat(&self) -> (usize, bool) {
        (
            self.misses.load(Ordering::Relaxed),
            self.misses_saturated.load(Ordering::Relaxed),
        )
    }

    pub(super) fn tls_fallback_stat(&self) -> (usize, bool) {
        (
            self.tls_fallbacks.load(Ordering::Relaxed),
            self.tls_fallbacks_saturated.load(Ordering::Relaxed),
        )
    }

    pub(super) fn is_saturated(&self) -> bool {
        self.hits_saturated.load(Ordering::Relaxed)
            || self.misses_saturated.load(Ordering::Relaxed)
            || self.tls_fallbacks_saturated.load(Ordering::Relaxed)
            || self
                .cached_saturated
                .iter()
                .any(|saturated| saturated.load(Ordering::Relaxed))
            || {
                #[cfg(feature = "remote-free")]
                {
                    self.owner_close_waits_saturated.load(Ordering::Relaxed)
                        || self
                            .remote_enqueued_saturated
                            .iter()
                            .any(|saturated| saturated.load(Ordering::Relaxed))
                        || self
                            .remote_drained_saturated
                            .iter()
                            .any(|saturated| saturated.load(Ordering::Relaxed))
                        || self
                            .remote_fallback_saturated
                            .iter()
                            .any(|saturated| saturated.load(Ordering::Relaxed))
                        || self
                            .remote_queued_saturated
                            .iter()
                            .any(|saturated| saturated.load(Ordering::Relaxed))
                }
                #[cfg(not(feature = "remote-free"))]
                {
                    false
                }
            }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn record_remote_enqueue(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.remote_enqueued.get(class_index),
            self.remote_enqueued_saturated.get(class_index),
        ) {
            Self::increment(counter, saturated);
        }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn record_remote_drain(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.remote_drained.get(class_index),
            self.remote_drained_saturated.get(class_index),
        ) {
            Self::increment(counter, saturated);
        }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn record_remote_fallback(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.remote_fallback.get(class_index),
            self.remote_fallback_saturated.get(class_index),
        ) {
            Self::increment(counter, saturated);
        }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn add_remote_queued(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.remote_queued.get(class_index),
            self.remote_queued_saturated.get(class_index),
        ) {
            Self::increment(counter, saturated);
        }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn remove_remote_queued(&self, class_index: usize) {
        if let (Some(counter), Some(saturated)) = (
            self.remote_queued.get(class_index),
            self.remote_queued_saturated.get(class_index),
        ) {
            Self::decrement(counter, saturated);
        }
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn remote_enqueued_stat(&self, class_index: usize) -> Option<(usize, bool)> {
        Self::stat(
            &self.remote_enqueued,
            &self.remote_enqueued_saturated,
            class_index,
        )
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn remote_drained_stat(&self, class_index: usize) -> Option<(usize, bool)> {
        Self::stat(
            &self.remote_drained,
            &self.remote_drained_saturated,
            class_index,
        )
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn remote_fallback_stat(&self, class_index: usize) -> Option<(usize, bool)> {
        Self::stat(
            &self.remote_fallback,
            &self.remote_fallback_saturated,
            class_index,
        )
    }

    #[cfg(feature = "remote-free")]
    fn stat(
        counters: &[AtomicUsize; C],
        saturated: &[AtomicBool; C],
        class_index: usize,
    ) -> Option<(usize, bool)> {
        Some((
            counters.get(class_index)?.load(Ordering::Relaxed),
            saturated.get(class_index)?.load(Ordering::Relaxed),
        ))
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn remote_queued_count(&self, class_index: usize) -> Option<usize> {
        Some(self.remote_queued.get(class_index)?.load(Ordering::Relaxed))
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn record_owner_close_wait(&self) {
        Self::increment(&self.owner_close_waits, &self.owner_close_waits_saturated);
    }

    #[cfg(feature = "remote-free")]
    pub(super) fn owner_close_waits_stat(&self) -> (usize, bool) {
        (
            self.owner_close_waits.load(Ordering::Relaxed),
            self.owner_close_waits_saturated.load(Ordering::Relaxed),
        )
    }
}

#[cfg(test)]
#[test]
fn saturated_thread_cache_counters_are_reported_and_aggregated() {
    let hits = ThreadCacheCounters::<1>::new();
    hits.hits.store(usize::MAX, Ordering::Relaxed);
    hits.record_hit();
    assert_eq!(hits.hits_stat(), (usize::MAX, true));
    assert!(hits.is_saturated());

    let cached = ThreadCacheCounters::<1>::new();
    cached.cached_blocks[0].store(usize::MAX, Ordering::Relaxed);
    cached.add_cached(0);
    assert_eq!(cached.cached_stat(0), Some((usize::MAX, true)));
    assert!(cached.is_saturated());

    #[cfg(feature = "remote-free")]
    {
        let remote = ThreadCacheCounters::<1>::new();
        remote.remote_enqueued[0].store(usize::MAX, Ordering::Relaxed);
        remote.record_remote_enqueue(0);
        assert_eq!(remote.remote_enqueued_stat(0), Some((usize::MAX, true)));
        assert!(remote.is_saturated());

        let close_waits = ThreadCacheCounters::<1>::new();
        close_waits
            .owner_close_waits
            .store(usize::MAX, Ordering::Relaxed);
        close_waits.record_owner_close_wait();
        assert_eq!(close_waits.owner_close_waits_stat(), (usize::MAX, true));
        assert!(close_waits.is_saturated());
    }
}
