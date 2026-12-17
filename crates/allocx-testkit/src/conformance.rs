use std::{alloc::Layout, ptr::NonNull, vec::Vec};

use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, LiveBlock, Release,
};

/// Creates fresh allocator instances and declares their stable layout support.
pub trait AllocatorFactory {
    /// The allocator created for each conformance run.
    type Allocator: Allocate + Release;

    /// Creates a new allocator in a clean state.
    fn create(&mut self) -> Result<Self::Allocator, AllocError>;

    /// Reports stable size and alignment support, independent of current capacity.
    fn supports(&self, layout: Layout) -> bool;
}

/// Reproducible bounds and seed for a conformance run.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct ConformanceOptions {
    /// Seed for the versioned SplitMix64 operation sequence.
    pub seed: u64,
    /// Number of generated allocation or release operations.
    pub steps: usize,
    /// Maximum simultaneous live allocations.
    pub max_live_blocks: usize,
    /// Maximum generated request size in bytes.
    pub max_request_size: usize,
    /// Maximum generated power-of-two alignment.
    pub max_alignment: usize,
}

/// A non-payload diagnostic for a failed or skipped conformance case.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CaseFailure {
    /// Stable case name.
    pub case: String,
    /// Zero-based operation number, or zero for setup checks.
    pub step: usize,
    /// Request associated with the failure, when one exists.
    pub request: Option<AllocRequest>,
    /// Detail without payload data or raw addresses.
    pub detail: String,
}

/// The result of a deterministic allocator conformance run.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct ConformanceReport {
    /// Exact options used to reproduce this run.
    pub options: ConformanceOptions,
    /// Number of checks evaluated, excluding checks skipped after backend errors.
    pub cases_run: usize,
    /// Number of checks passed.
    pub cases_passed: usize,
    /// Number of checks skipped because a runtime backend error prevented evaluation.
    pub cases_skipped: usize,
    /// Contract failures with request and operation context.
    pub failures: Vec<CaseFailure>,
    /// Backend-error diagnostics for skipped checks.
    pub skipped_cases: Vec<CaseFailure>,
}

struct LiveAllocation {
    live: LiveBlock,
    pattern: u8,
}

#[derive(Clone, Copy)]
struct SplitMix64 {
    state: u64,
}

impl SplitMix64 {
    fn next(&mut self) -> u64 {
        self.state = self.state.wrapping_add(0x9e3779b97f4a7c15);
        let mut value = self.state;
        value = (value ^ (value >> 30)).wrapping_mul(0xbf58476d1ce4e5b9);
        value = (value ^ (value >> 27)).wrapping_mul(0x94d049bb133111eb);
        value ^ (value >> 31)
    }
}

struct RunState {
    live: Vec<LiveAllocation>,
    report: ConformanceReport,
    random: SplitMix64,
    step: usize,
}

struct CaseCheck<'a> {
    case: &'static str,
    step: usize,
    request: Option<AllocRequest>,
    detail: &'a str,
    passed: bool,
    skipped: bool,
}

/// Runs bounded, deterministic checks for the required `Allocate` and `Release` contracts.
///
/// Sequence generation is SplitMix64 v1: each step adds `0x9e3779b97f4a7c15`, then applies the
/// xor-shift/multiply pairs `0xbf58476d1ce4e5b9` and `0x94d049bb133111eb`. The seed and all options
/// in the report reproduce the same operation sequence.
pub struct ConformanceRunner<F> {
    factory: F,
    options: ConformanceOptions,
}

impl<F: AllocatorFactory> ConformanceRunner<F> {
    /// Creates a runner. Options are validated by `run` before the fixture is created.
    pub const fn new(factory: F, options: ConformanceOptions) -> Self {
        Self { factory, options }
    }

    /// Runs request validation, boundary layouts, handle movement, and a seeded operation trace.
    pub fn run(&mut self) -> ConformanceReport {
        let mut report = ConformanceReport {
            options: self.options,
            cases_run: 0,
            cases_passed: 0,
            cases_skipped: 0,
            failures: Vec::new(),
            skipped_cases: Vec::new(),
        };
        if !self.valid_options() {
            self.record(
                &mut report,
                CaseCheck {
                    case: "options",
                    step: 0,
                    request: None,
                    detail: "steps and request bounds must be non-zero; alignment must be a power of two; maximum size and alignment must form a valid Layout",
                    passed: false,
                    skipped: false,
                },
            );
            return report;
        }
        let allocator = match self.factory.create() {
            Ok(allocator) => allocator,
            Err(error) => {
                self.record(
                    &mut report,
                    CaseCheck {
                        case: "factory.create",
                        step: 0,
                        request: None,
                        detail: &format!("fixture creation failed: {error}"),
                        passed: false,
                        skipped: error.kind() == AllocErrorKind::Backend,
                    },
                );
                return report;
            }
        };
        let mut live = Vec::new();
        if live
            .try_reserve_exact(self.options.max_live_blocks)
            .is_err()
        {
            self.record(
                &mut report,
                CaseCheck {
                    case: "runner.metadata",
                    step: 0,
                    request: None,
                    detail: "could not reserve bounded live-block metadata",
                    passed: false,
                    skipped: false,
                },
            );
            return report;
        }
        let mut state = RunState {
            live,
            report,
            random: SplitMix64 {
                state: self.options.seed,
            },
            step: 0,
        };
        self.check_zero_request(&mut state);
        self.run_boundaries(&allocator, &mut state);
        self.check_live(&mut state);

        // Moving the handle while blocks remain live is part of the allocation contract.
        let moved_allocator = allocator;
        self.check_live(&mut state);
        for step in 0..self.options.steps {
            state.step = step;
            if !state.live.is_empty() && state.random.next() & 1 == 0 {
                let selected = state.random.next() as usize % state.live.len();
                self.release_and_remove(&moved_allocator, &mut state, selected);
            } else if state.live.len() < self.options.max_live_blocks {
                self.run_generated_allocation(&moved_allocator, &mut state);
            }
            self.check_live(&mut state);
        }
        while let Some(block) = state.live.pop() {
            // SAFETY: Every entry belongs to this domain and exact request, with no live aliases
            // or concurrent access (C5, C6, C10).
            unsafe { moved_allocator.release(block.live) };
        }
        state.report
    }

    fn valid_options(&self) -> bool {
        self.options.steps > 0
            && self.options.max_live_blocks > 0
            && self.options.max_request_size > 0
            && self.options.max_alignment > 0
            && self.options.max_alignment.is_power_of_two()
            && Layout::from_size_align(self.options.max_request_size, self.options.max_alignment)
                .is_ok()
    }

    fn check_zero_request(&self, state: &mut RunState) {
        let layout = Layout::from_size_align(0, 1);
        let passed = match layout {
            Ok(layout) => matches!(
                AllocRequest::try_new(layout),
                Err(AllocRequestError::ZeroSize)
            ),
            Err(_) => false,
        };
        self.record(
            &mut state.report,
            CaseCheck {
                case: "request.zero_size",
                step: 0,
                request: None,
                detail: "zero-sized layouts must be rejected before allocator entry",
                passed,
                skipped: false,
            },
        );
    }

    fn run_boundaries(&self, allocator: &F::Allocator, state: &mut RunState) {
        let alignments = [1usize, 2, 8, 64, self.options.max_alignment];
        let sizes = [1usize, 2, 8, 64, self.options.max_request_size];
        for size in sizes {
            for align in alignments {
                let size = size.min(self.options.max_request_size);
                let Ok(layout) = Layout::from_size_align(size, align) else {
                    continue;
                };
                let Ok(request) = AllocRequest::try_new(layout) else {
                    continue;
                };
                if state.live.len() >= self.options.max_live_blocks
                    && let Some(block) = state.live.pop()
                {
                    // SAFETY: The block belongs to this domain and remains uniquely owned (C5, C6).
                    unsafe { allocator.release(block.live) };
                }
                self.try_and_track(allocator, state, request, "boundary.allocate");
            }
        }
    }

    fn run_generated_allocation(&self, allocator: &F::Allocator, state: &mut RunState) {
        let size = (state.random.next() as usize % self.options.max_request_size) + 1;
        let align_bits = self.options.max_alignment.trailing_zeros() + 1;
        let align = 1usize << ((state.random.next() as u32) % align_bits);
        let Ok(layout) = Layout::from_size_align(size, align) else {
            self.record(
                &mut state.report,
                CaseCheck {
                    case: "sequence.layout",
                    step: state.step,
                    request: None,
                    detail: "generated size and alignment did not form a valid Layout",
                    passed: false,
                    skipped: false,
                },
            );
            return;
        };
        let Ok(request) = AllocRequest::try_new(layout) else {
            self.record(
                &mut state.report,
                CaseCheck {
                    case: "sequence.request",
                    step: state.step,
                    request: None,
                    detail: "generated non-zero request was rejected",
                    passed: false,
                    skipped: false,
                },
            );
            return;
        };
        self.try_and_track(allocator, state, request, "sequence.allocate");
    }

    fn try_and_track(
        &self,
        allocator: &F::Allocator,
        state: &mut RunState,
        request: AllocRequest,
        case: &'static str,
    ) {
        match allocator.try_allocate(request.exact()) {
            Ok(live) => {
                let ptr = live.pointer();
                let aligned = (ptr.as_ptr() as usize).is_multiple_of(request.layout().align());
                // SAFETY: `Allocate` guarantees this exact non-null writable range (C2, C11); the
                // runner initializes it before reading any byte (C7).
                unsafe {
                    ptr.as_ptr().write_bytes(0xA5, request.layout().size());
                }
                // SAFETY: The entire request was initialized in the returned range above (C2, C7, C11).
                let contents_match = Self::range_matches(ptr, request.layout().size(), 0xA5);
                let record = LiveAllocation {
                    live,
                    pattern: 0xA5,
                };
                let no_overlap = self.does_not_overlap(&state.live, &record);
                let passed = record.live.granted_len() == request.layout().size()
                    && record.live.request() == request
                    && aligned
                    && contents_match
                    && no_overlap
                    && self.factory.supports(*request.layout());
                self.record(
                    &mut state.report,
                    CaseCheck {
                        case,
                        step: state.step,
                        request: Some(request),
                        detail: "allocation must match declared support, alignment, writable range, and disjointness",
                        passed,
                        skipped: false,
                    },
                );
                state.live.push(record);
            }
            Err(error) => {
                let supported = self.factory.supports(*request.layout());
                let skipped = supported && error.kind() == AllocErrorKind::Backend;
                let expected = if supported {
                    matches!(
                        error.kind(),
                        AllocErrorKind::Exhausted
                            | AllocErrorKind::MetadataExhausted
                            | AllocErrorKind::QuotaExceeded
                            | AllocErrorKind::WouldBlock
                    )
                } else {
                    error.kind() == AllocErrorKind::UnsupportedLayout
                };
                let detail = if skipped {
                    format!(
                        "backend error {error:?}; allocation check skipped as a runtime failure"
                    )
                } else {
                    format!("allocator returned {error:?} for the declared support range")
                };
                self.record(
                    &mut state.report,
                    CaseCheck {
                        case,
                        step: state.step,
                        request: Some(request),
                        detail: &detail,
                        passed: expected,
                        skipped,
                    },
                );
            }
        }
    }

    fn does_not_overlap(&self, live: &[LiveAllocation], candidate: &LiveAllocation) -> bool {
        let candidate_start = candidate.live.pointer().as_ptr() as usize;
        let Some(candidate_end) =
            candidate_start.checked_add(candidate.live.request().layout().size())
        else {
            return false;
        };
        live.iter().all(|block| {
            let start = block.live.pointer().as_ptr() as usize;
            let Some(end) = start.checked_add(block.live.request().layout().size()) else {
                return false;
            };
            candidate_start >= end || start >= candidate_end
        })
    }

    fn check_live(&self, state: &mut RunState) {
        let mut all_valid = true;
        for block in &state.live {
            all_valid &= Self::range_matches(
                block.live.pointer(),
                block.live.request().layout().size(),
                block.pattern,
            );
        }
        self.record(
            &mut state.report,
            CaseCheck {
                case: "live_blocks.remain_valid",
                step: state.step,
                request: None,
                detail: "every live block must retain all initialized request bytes",
                passed: all_valid,
                skipped: false,
            },
        );
    }

    fn release_and_remove(&self, allocator: &F::Allocator, state: &mut RunState, selected: usize) {
        let Some(block) = state.live.get(selected) else {
            self.record(
                &mut state.report,
                CaseCheck {
                    case: "release.selected_block",
                    step: state.step,
                    request: None,
                    detail: "selected live-block metadata must exist",
                    passed: false,
                    skipped: false,
                },
            );
            return;
        };
        let request = block.live.request();
        let base = block.live.pointer();
        let removed = state.live.swap_remove(selected);
        let passed = removed.live.pointer() == base && removed.live.request() == request;
        // SAFETY: The selected record came from this domain and is uniquely owned with no active
        // reference or concurrent access (C5, C6, C10).
        unsafe { allocator.release(removed.live) };
        self.record(
            &mut state.report,
            CaseCheck {
                case: "release.exact_request",
                step: state.step,
                request: Some(request),
                detail: "a block must be released using its original request",
                passed,
                skipped: false,
            },
        );
    }

    fn record(&self, report: &mut ConformanceReport, check: CaseCheck<'_>) {
        if check.skipped {
            report.cases_skipped = report.cases_skipped.saturating_add(1);
            report.skipped_cases.push(CaseFailure {
                case: check.case.to_owned(),
                step: check.step,
                request: check.request,
                detail: check.detail.to_owned(),
            });
            return;
        }
        report.cases_run = report.cases_run.saturating_add(1);
        if check.passed {
            report.cases_passed = report.cases_passed.saturating_add(1);
        } else {
            report.failures.push(CaseFailure {
                case: check.case.to_owned(),
                step: check.step,
                request: check.request,
                detail: check.detail.to_owned(),
            });
        }
    }

    fn range_matches(ptr: NonNull<u8>, len: usize, pattern: u8) -> bool {
        for offset in 0..len {
            // SAFETY: The caller supplies a live allocation and its complete initialized range (C2, C5, C7, C11).
            let byte = unsafe { ptr.as_ptr().add(offset).read() };
            if byte != pattern {
                return false;
            }
        }
        true
    }
}

#[cfg(test)]
mod tests {
    use super::{ConformanceOptions, ConformanceRunner};
    use crate::{ModelConfig, ModelFactory};

    #[test]
    fn model_allocator_passes_repeatable_required_contract_cases() {
        let config = ModelConfig {
            region_bytes: 1024,
            max_alignment: 64,
            max_metadata_records: 16,
        };
        let options = ConformanceOptions {
            seed: 0xA110_CAFE,
            steps: 96,
            max_live_blocks: 8,
            max_request_size: 48,
            max_alignment: 64,
        };
        let mut first = ConformanceRunner::new(ModelFactory::new(config), options);
        let mut second = ConformanceRunner::new(ModelFactory::new(config), options);
        let first_report = first.run();
        let second_report = second.run();
        assert_eq!(first_report, second_report);
        assert_eq!(first_report.cases_run, first_report.cases_passed);
        assert!(first_report.failures.is_empty());
    }

    #[test]
    fn invalid_options_are_reported_before_factory_creation() {
        let options = ConformanceOptions {
            seed: 7,
            steps: 0,
            max_live_blocks: 4,
            max_request_size: 16,
            max_alignment: 8,
        };
        let mut runner = ConformanceRunner::new(
            ModelFactory::new(ModelConfig {
                region_bytes: 128,
                max_alignment: 8,
                max_metadata_records: 4,
            }),
            options,
        );
        let report = runner.run();
        assert_eq!(report.cases_run, 1);
        assert_eq!(report.failures.len(), 1);
    }
}
