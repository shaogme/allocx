//! One trial per process. See docs/benchmarks/thread-cache-retirement.md.

#[path = "thread_cache/load.rs"]
mod load;

use core::{alloc::Layout, mem::size_of};
use std::{sync::mpsc::channel, thread, time::Instant};

use allocx_cache::{
    CacheBudget, CachePolicy, ContextError, OwnerRegistry, ThreadCache, ThreadCacheStorage,
    WorkBudget,
};
use allocx_core::{AllocRequest, Allocate, Release};
use load::{Hooks, Snapshot, Trial, Upstream};

#[cfg(feature = "managed-retire")]
use allocx_cache::ReapBudget;

const OWNERS: usize = 8;
const SLOTS: usize = 64;
const STEP: usize = 8;
const LIMITS: CacheBudget<2> = CacheBudget {
    block_bytes: 65536,
    class_bytes: [49152, 32768],
    low_bytes: 32768,
    high_bytes: 57344,
};

type Cache = ThreadCache<Upstream, 2, SLOTS>;
type Storage = ThreadCacheStorage<Upstream, 2, SLOTS>;
type Registry = OwnerRegistry<Upstream, 2, SLOTS, OWNERS>;

static STORAGE: Storage = Storage::new();
static REGISTRY: Registry = Registry::new();

fn register(cache: &Cache) -> bool {
    match cache.try_register_current_thread() {
        Ok(_) => true,
        Err(ContextError::Full) => false,
        Err(error) => panic!("registration: {error:?}"),
    }
}

fn retire(cache: &Cache) {
    let report = cache.retire_current_thread().expect("retire");
    assert!(report.complete);
}

fn snapshot(cache: &Cache) -> Snapshot {
    let state = cache.snapshot();
    assert!(!state.faulted && !state.saturated);
    assert_eq!(state.quarantined_blocks, 0);
    assert_eq!(state.quarantined_slots, 0);
    assert!(
        state
            .charged_bytes
            .is_none_or(|bytes| bytes <= LIMITS.block_bytes)
    );
    assert!(
        state
            .class_charged
            .iter()
            .zip(LIMITS.class_bytes)
            .all(|(used, limit)| *used <= limit)
    );
    Snapshot {
        retained: state.retained_bytes,
        charged: state.charged_bytes,
        credits: state.credit_bytes,
        attempts: state.budget_attempts,
        pressure_cycles: state.pressure_epoch,
        prefetched: state.refilled,
        bypassed: state.tls_fallback,
        rejected: state.rejected + state.class_rejected.iter().sum::<usize>(),
    }
}

#[cfg(feature = "managed-retire")]
fn transfer(cache: &Cache) {
    cache.handoff_current_thread().expect("handoff");
}

#[cfg(feature = "managed-retire")]
fn step(cache: &Cache) -> bool {
    let scan = cache
        .reap_retired(ReapBudget {
            slots: OWNERS,
            classes: 2,
            blocks: STEP,
        })
        .expect("reap");
    let Some(work) = scan.work else {
        return false;
    };
    let report = work.finish();
    assert!(report.blocks <= STEP);
    true
}

#[cfg(feature = "managed-retire")]
fn finish(cache: &Cache) {
    for _ in 0..=OWNERS * 2 * (SLOTS + 1) {
        if !step(cache) {
            return;
        }
    }
    panic!("no progress on detached registrations");
}

fn fill(cache: &Cache) {
    let request = AllocRequest::try_new(Layout::from_size_align(48, 16).expect("class layout"))
        .expect("request");
    let batch: Vec<_> = (0..SLOTS)
        .map(|_| cache.try_allocate(request).expect("populate"))
        .collect();
    for block in batch {
        // SAFETY: Each pointer came from this cache and the exact same request.
        unsafe { cache.release(block, request) };
    }
}

fn owner_step(cache: &Cache, action: &str) {
    match action {
        "poll" => {
            let report = cache
                .poll_current_thread(WorkBudget {
                    classes: 2,
                    blocks: STEP,
                })
                .expect("poll");
            assert_eq!(report.blocks, STEP);
        }
        "flush" => {
            assert!(cache.try_flush_current_thread().expect("flush").complete);
        }
        "budget" => retire(cache),
        #[cfg(feature = "managed-retire")]
        "managed" => transfer(cache),
        _ => panic!("idle requires budget, flush or managed"),
    }
}

fn idle(cache: &'static Cache, action: &str, limits: CacheBudget<2>) {
    // Each owner retains an equal number of small blocks. After the first half
    // responds, the other half is still above low and cannot be reclaimed by poll.
    let mut max_step = 0;
    let mut steps = 0;
    let mut low = None;
    let mut idle_bytes = 0;
    thread::scope(|scope| {
        let mut controls = Vec::new();
        let mut handles = Vec::new();
        for _ in 0..OWNERS {
            let (tx, rx) = channel();
            let (done, ack) = channel();
            let handle = scope.spawn(move || {
                assert!(register(cache));
                fill(cache);
                done.send(0).expect("ready");
                for op in rx {
                    let start = Instant::now();
                    owner_step(cache, op);
                    done.send(start.elapsed().as_nanos()).expect("served");
                }
            });
            ack.recv().expect("populated");
            controls.push((tx, ack));
            handles.push(handle);
        }
        assert!(cache.snapshot().pressure);
        assert_eq!(cache.snapshot().charged_bytes, Some(limits.high_bytes));
        cache.request_reclaim();
        for (i, (tx, ack)) in controls.iter().enumerate() {
            let active = i < OWNERS / 2;
            if i == OWNERS / 2 {
                let state = cache.snapshot();
                idle_bytes = state.charged_bytes.expect("budget enabled");
                assert!(state.pressure && idle_bytes > limits.low_bytes);
            }
            for _ in 0..if active { SLOTS / STEP } else { 1 } {
                tx.send(if active { "poll" } else { action })
                    .expect("resume");
                max_step = max_step.max(ack.recv().expect("step"));
                steps += 1;
            }
            #[cfg(feature = "managed-retire")]
            if !active && action == "managed" {
                for _ in 0..SLOTS / STEP {
                    let start = Instant::now();
                    assert!(step(cache));
                    max_step = max_step.max(start.elapsed().as_nanos());
                    steps += 1;
                }
            }
            if !cache.snapshot().pressure && low.is_none() {
                low = Some(steps);
            }
        }
        drop(controls);
        for handle in handles {
            handle.join().expect("idle owner");
        }
    });
    let state = cache.snapshot();
    assert_eq!(state.charged_bytes, Some(0));
    assert_eq!(state.retained_bytes, 0);
    assert!(!state.pressure);
    println!(
        "variant={action} high={} idle_bytes={idle_bytes} low={} steps_to_low={} steps={steps} max_step_ns={max_step}",
        limits.high_bytes,
        limits.low_bytes,
        low.expect("reached low")
    );
}

fn main() {
    let trial = Trial::read();
    let variant = trial.variant();
    if trial.idle() {
        assert!(
            matches!(variant, "budget" | "flush")
                || (cfg!(feature = "managed-retire") && variant == "managed")
        );
    }
    if variant == "system" {
        trial.system();
        return;
    }
    let policy = CachePolicy {
        credit_batch: if matches!(variant, "credit" | "batch") {
            8
        } else {
            1
        },
        refill: if variant == "batch" { 7 } else { 0 },
        flush_batch: STEP,
        #[cfg(feature = "managed-retire")]
        managed: variant == "managed",
    };
    let classes = trial.classes();
    let mut limits = LIMITS;
    if trial.idle() {
        let chunk = classes[0].storage_request().layout().size() * SLOTS;
        limits.high_bytes = OWNERS * chunk;
        limits.low_bytes = (OWNERS / 2 - 1) * chunk;
        limits.class_bytes[0] = limits.high_bytes;
    }
    let budget = (variant != "static").then_some(limits);
    let cache = STORAGE
        .try_init_in(trial.upstream(), classes, &REGISTRY, budget, policy)
        .expect("configure cache");
    let start = Instant::now();
    assert!(register(cache));
    retire(cache);
    print!(
        "fixed_bytes={} primer_ns={} ",
        size_of::<Storage>() + size_of::<Registry>(),
        start.elapsed().as_nanos()
    );
    if trial.idle() {
        idle(cache, variant, limits);
        return;
    }
    let mut api = Hooks {
        target: cache,
        capacity: OWNERS,
        enter: register,
        leave: retire,
        finish: |_| {},
        snapshot,
    };
    match variant {
        "static" | "budget" | "credit" | "batch" => {}
        "exit" => api.leave = |_| {},
        #[cfg(feature = "managed-retire")]
        "managed" => {
            api.leave = transfer;
            api.finish = finish;
        }
        _ => panic!("unknown variant: {variant}"),
    }
    trial.run(api);
}
