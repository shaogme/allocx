use core::{
    array::from_fn, hint::black_box, mem::size_of_val, ptr::NonNull, sync::atomic::AtomicPtr,
};
use std::{
    sync::{
        Barrier,
        mpsc::{Receiver, SyncSender, sync_channel},
    },
    thread,
    time::Instant,
};

use super::pool::{BATCH, Driver, Engine};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Pattern {
    Uniform,
    Hot,
    Skew,
    Rotate,
    Half,
    Ring,
    Concentrated,
    Resize,
    Cold,
    Growth,
}

#[derive(Clone, Copy)]
pub(crate) struct Trace {
    pub(crate) engine: Engine,
    pub(crate) shards: usize,
    pub(crate) workers: usize,
    pub(crate) pattern: Pattern,
    pub(crate) cycles: usize,
    pub(crate) pin: bool,
}

// Move whole, uniquely owned slots between two workers of the same fixture.
// AtomicPtr transports the original provenance without a blanket Send wrapper.
struct Packet {
    sent: Instant,
    blocks: [AtomicPtr<u8>; BATCH],
}

struct Link {
    destination: SyncSender<Packet>,
    source: Receiver<Packet>,
}

struct Samples {
    started: Instant,
    stopped: Instant,
    allocation: Vec<u64>,
    release: Vec<u64>,
    resize: Vec<u64>,
    packet: Vec<u64>,
    remote: Vec<u64>,
}

impl Samples {
    fn empty(cycles: usize) -> Self {
        let now = Instant::now();
        Self {
            started: now,
            stopped: now,
            allocation: Vec::with_capacity(cycles),
            release: Vec::with_capacity(cycles),
            resize: Vec::with_capacity(cycles),
            packet: Vec::with_capacity(cycles),
            remote: Vec::with_capacity(cycles),
        }
    }

    fn append(&mut self, next: &mut Self) {
        self.started = self.started.min(next.started);
        self.stopped = self.stopped.max(next.stopped);
        self.allocation.append(&mut next.allocation);
        self.release.append(&mut next.release);
        self.resize.append(&mut next.resize);
        self.packet.append(&mut next.packet);
        self.remote.append(&mut next.remote);
    }

    fn elapsed_ns(&self) -> u64 {
        self.stopped.duration_since(self.started).as_nanos() as u64
    }

    fn print_percentiles(values: &mut [u64]) {
        if values.is_empty() {
            print!(",,,");
        } else {
            values.sort_unstable();
            for pct in [50, 95, 99] {
                let index = (pct * values.len()).div_ceil(100) - 1;
                print!(",{}", values[index]);
            }
        }
    }
}

impl Link {
    fn ring(workers: usize) -> Vec<Self> {
        let (mut destinations, sources): (Vec<_>, Vec<_>) =
            (0..workers).map(|_| sync_channel(1)).unzip();
        destinations.rotate_left(1);
        destinations
            .into_iter()
            .zip(sources)
            .map(|(destination, source)| Self {
                destination,
                source,
            })
            .collect()
    }

    fn trade(&self, blocks: &mut [AtomicPtr<u8>; BATCH], count: usize) -> Instant {
        let mut packet = from_fn(|_| AtomicPtr::default());
        packet[..count].swap_with_slice(&mut blocks[..count]);
        self.destination
            .send(Packet {
                sent: Instant::now(),
                blocks: packet,
            })
            .expect("live destination");
        let mut incoming = self.source.recv().expect("live source");
        blocks[..count].swap_with_slice(&mut incoming.blocks[..count]);
        incoming.sent
    }
}

impl Trace {
    #[cfg(target_os = "linux")]
    fn pin_worker(id: usize) -> bool {
        unsafe extern "C" {
            fn sched_setaffinity(pid: i32, size: usize, mask: *const u8) -> i32;
        }
        // Pin the current thread only. Native-endian words match cpu_set_t.
        let width = usize::BITS as usize;
        let mut mask = [0usize; 128 / size_of::<usize>()];
        mask[id / width] = 1 << (id % width);
        // SAFETY: The initialized mask covers the entire supplied byte count.
        unsafe { sched_setaffinity(0, size_of_val(&mask), mask.as_ptr().cast()) == 0 }
    }

    #[cfg(not(target_os = "linux"))]
    fn pin_worker(_: usize) -> bool {
        false
    }

    fn home(self, id: usize, cycle: usize) -> usize {
        match self.pattern {
            Pattern::Hot | Pattern::Concentrated => 0,
            Pattern::Skew if !(cycle + id).is_multiple_of(10) => 0,
            Pattern::Skew => 1 + ((cycle / 10 + id) % (self.shards - 1)),
            Pattern::Rotate => (cycle / 64) % self.shards,
            _ => id % self.shards,
        }
    }

    fn remote(self) -> usize {
        match self.pattern {
            Pattern::Ring | Pattern::Concentrated => BATCH,
            Pattern::Half => BATCH / 2,
            _ => 0,
        }
    }

    // Bring each used bank to the simultaneous local live target. Thread
    // creation, measurement buffers and warmup are all outside the timer.
    fn warm(self, pool: &dyn Driver) {
        let mut live = Vec::new();
        for id in 0..self.workers {
            for request in self.engine.requests() {
                let p = pool.grab(self.home(id, 0), request).expect("warmup");
                live.push((p, request));
            }
        }
        for (p, request) in live {
            // SAFETY: This consumes every successful warmup grab exactly once.
            unsafe { pool.give(p, request) };
        }
    }

    fn worker(self, id: usize, pool: Option<&dyn Driver>, link: Link, start: &Barrier) -> Samples {
        let bound = !self.pin || Self::pin_worker(id);
        let mut stats = Samples::empty(self.cycles);
        let requests = self.engine.requests();
        let count = self.remote();
        start.wait();
        assert!(bound, "could not pin worker {id}");
        stats.started = Instant::now();
        for cycle in 0..self.cycles {
            let home = self.home(id, cycle);
            let sample = (cycle + id) % BATCH;
            let mut blocks = from_fn(|i| {
                let now = (sample == i).then(Instant::now);
                let p = match pool {
                    Some(a) => a.grab(home, requests[i]).expect("unexpected refusal"),
                    None => black_box(NonNull::dangling()),
                };
                if let Some(t) = now {
                    stats.allocation.push(t.elapsed().as_nanos() as u64);
                }
                AtomicPtr::new(p.as_ptr())
            });

            if self.pattern == Pattern::Resize {
                let driver = pool.expect("resize requires allocator");
                let first = NonNull::new(*blocks[0].get_mut()).expect("pointer");
                // SAFETY: First is our exclusive 16 B block. Grow maps just
                // the initialized byte; later release uses its NEW request.
                unsafe { first.as_ptr().write(117) };
                let t = Instant::now();
                // SAFETY: Same root and unique, exact old and new requests.
                let p = unsafe { driver.grow(home, first, requests[0], requests[6]) };
                stats.resize.push(t.elapsed().as_nanos() as u64);
                // SAFETY: Successful grow preserved the mapped prefix.
                assert_eq!(unsafe { p.as_ptr().read() }, 117);
                *blocks[0].get_mut() = p.as_ptr();
            }

            let sent = (count != 0).then(|| link.trade(&mut blocks, count));
            for (i, slot) in blocks.into_iter().enumerate() {
                let p = NonNull::new(slot.into_inner()).expect("live pointer");
                let request = if self.pattern == Pattern::Resize && i == 0 {
                    requests[6]
                } else {
                    requests[i]
                };
                let now = (sample == i).then(Instant::now);
                if let Some(a) = pool {
                    // SAFETY: The array is consumed. Any traded slot was
                    // moved from the same root and request position.
                    unsafe { a.give(p, request) };
                } else {
                    black_box(p);
                }
                if let Some(t) = now {
                    let ns = t.elapsed().as_nanos() as u64;
                    stats.release.push(ns);
                    if i < count {
                        stats.remote.push(ns);
                    }
                }
                if i + 1 == count {
                    stats
                        .packet
                        .push(sent.expect("transfer").elapsed().as_nanos() as u64);
                }
            }
        }
        stats.stopped = Instant::now();
        stats
    }

    pub(crate) fn run(self, pool: Option<&dyn Driver>) {
        let mut held = Vec::new();
        let request = self.engine.requests()[0];
        if self.pattern == Pattern::Growth {
            // Fill exactly the first 4 KiB page of each 24/16 shard.
            assert_eq!(self.engine, Engine::Slab24);
            let a = pool.expect("growth allocator");
            for i in 0..self.shards {
                for _ in 0..127 {
                    held.push(a.grab(i, request).expect("prime"));
                }
            }
            assert!(
                a.snapshot()
                    .iter()
                    .all(|s| s.live == 127 && s.retained == 4096)
            );
        } else if self.pattern != Pattern::Cold
            && let Some(driver) = pool
        {
            self.warm(driver);
        }
        let barrier = Barrier::new(self.workers);
        let mut times = thread::scope(|scope| {
            let mut tasks = Vec::new();
            for (id, link) in Link::ring(self.workers).into_iter().enumerate() {
                let start = &barrier;
                tasks.push(scope.spawn(move || self.worker(id, pool, link, start)));
            }
            tasks
                .into_iter()
                .map(|t| t.join().expect("worker"))
                .collect::<Vec<_>>()
        });
        let slow = times
            .iter()
            .map(Samples::elapsed_ns)
            .max()
            .expect("workers");
        let mut stats = times.pop().expect("positive worker count");
        for t in &mut times {
            stats.append(t);
        }
        print!(
            ",{},{},{},{}",
            self.cycles,
            self.workers * self.cycles * BATCH,
            stats.elapsed_ns(),
            slow
        );
        Samples::print_percentiles(&mut stats.allocation);
        Samples::print_percentiles(&mut stats.release);
        Samples::print_percentiles(&mut stats.resize);
        Samples::print_percentiles(&mut stats.remote);
        Samples::print_percentiles(&mut stats.packet);
        println!();
        if let Some(driver) = pool {
            if self.pattern == Pattern::Growth {
                assert!(driver.snapshot().iter().all(|s| s.retained == 8192));
            }
            for p in held {
                // SAFETY: Timed workers never owned the priming allocations.
                unsafe { driver.give(p, request) };
            }
            assert!(driver.snapshot().iter().all(|s| s.live == 0));
        }
    }
}
