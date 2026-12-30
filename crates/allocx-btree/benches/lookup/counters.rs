//! One thread, one event, one lookup trace. A separate FD per reading
//! avoids scaling multiplexed or partially scheduled counters.

use std::io::Result;

use allocx_bench::Datum;

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_env = "gnu", target_env = "musl")
))]
use allocx_bench::{PerfCounter, PerfEvent};

pub(super) enum Reading {
    #[cfg(all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        any(target_env = "gnu", target_env = "musl")
    ))]
    Count(u64, Datum),
    Unsupported(String),
}

#[derive(Clone, Copy)]
pub(super) enum Event {
    Cycles,
    Instructions,
    L1Misses,
    LlcMisses,
    BranchMisses,
}

impl Event {
    pub(super) const fn all() -> [Self; 5] {
        [
            Self::Cycles,
            Self::Instructions,
            Self::L1Misses,
            Self::LlcMisses,
            Self::BranchMisses,
        ]
    }

    pub(super) fn name(self) -> &'static str {
        match self {
            Self::Cycles => "cycles",
            Self::Instructions => "instructions",
            Self::L1Misses => "l1d-load-misses",
            Self::LlcMisses => "llc-load-misses",
            Self::BranchMisses => "branch-misses",
        }
    }

    #[cfg(not(all(
        target_os = "linux",
        not(target_vendor = "unikraft"),
        not(target_family = "wasm"),
        target_arch = "x86_64",
        target_pointer_width = "64",
        target_endian = "little",
        target_abi = "",
        any(target_env = "gnu", target_env = "musl")
    )))]
    pub(super) fn measure(self, _run: impl FnOnce() -> Result<Datum>) -> Result<Reading> {
        Ok(Reading::Unsupported(
            "perf_event_open backend requires Linux GNU/musl x86_64 LP64".into(),
        ))
    }
}

#[cfg(all(
    target_os = "linux",
    not(target_vendor = "unikraft"),
    not(target_family = "wasm"),
    target_arch = "x86_64",
    target_pointer_width = "64",
    target_endian = "little",
    target_abi = "",
    any(target_env = "gnu", target_env = "musl")
))]
impl Event {
    fn counter(self) -> PerfEvent {
        match self {
            Self::Cycles => PerfEvent::Cycles,
            Self::Instructions => PerfEvent::Instructions,
            Self::L1Misses => PerfEvent::L1Misses,
            Self::LlcMisses => PerfEvent::LlcMisses,
            Self::BranchMisses => PerfEvent::BranchMisses,
        }
    }

    pub(super) fn measure(self, run: impl FnOnce() -> Result<Datum>) -> Result<Reading> {
        let mut counter = match PerfCounter::open(self.counter()) {
            Ok(counter) => counter,
            Err(error) => {
                let reason = match error.raw_os_error() {
                    Some(1 | 13) => "permission denied",
                    Some(16) => "PMU busy",
                    Some(2 | 19 | 22 | 38 | 95) => "event unavailable",
                    // Resource exhaustion (e.g. EMFILE) is a failed run.
                    _ => return Err(error),
                };
                return Ok(Reading::Unsupported(format!(
                    "perf_event_open: {reason}: {error}"
                )));
            }
        };
        counter.set_enabled(true)?;
        let observed = run();
        counter.set_enabled(false)?;
        let datum = observed?;
        let [count, enabled, running] = counter.read_sample()?;
        if enabled == 0 || enabled != running {
            return Ok(Reading::Unsupported(format!(
                "partial PMU coverage: enabled={enabled}, running={running}"
            )));
        }
        Ok(Reading::Count(count, datum))
    }
}
