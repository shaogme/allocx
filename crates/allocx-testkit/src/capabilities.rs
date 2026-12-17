use std::{alloc::Layout, ptr::NonNull, vec::Vec};

use allocx_core::{
    AllocError, AllocErrorKind, AllocRequest, AllocRequestError, Allocate, InPlaceResize, Inspect,
    MemoryStats, Release, ResizeRange, Trim, TrimError, TrimReport,
};

use crate::{
    InspectStatsExt,
    conformance::{AllocatorFactory, CaseFailure},
};

/// Results for reusable conformance checks of optional allocator capabilities.
#[derive(Clone, Debug, Eq, PartialEq)]
pub struct CapabilityReport {
    /// Number of capability checks that ran.
    pub cases_run: usize,
    /// Number of capability checks that passed.
    pub cases_passed: usize,
    /// Number of checks skipped because layouts, resources, or backend errors prevented evaluation.
    pub cases_skipped: usize,
    /// Diagnostics for skipped checks, including unsupported layouts and runtime errors.
    pub skipped_cases: Vec<CaseFailure>,
    /// Exact trim result, including completed partial progress when trimming fails.
    pub trim_result: Option<Result<TrimReport, TrimError>>,
    /// Contract failures without payload data or raw pointer addresses.
    pub failures: Vec<CaseFailure>,
}

struct ResizeCaseSpec {
    name: &'static str,
    old_size: usize,
    old_align: usize,
    new_size: usize,
    new_align: usize,
}

struct InPlaceResizeOutcome {
    passed: bool,
    skipped: bool,
    detail: String,
    release_request: AllocRequest,
}

struct ResizeOutcome {
    passed: bool,
    skipped: bool,
    detail: String,
    release_ptr: NonNull<u8>,
    release_request: AllocRequest,
}

struct CaseCheck<'a> {
    name: &'static str,
    request: Option<AllocRequest>,
    detail: &'a str,
    passed: bool,
    skipped: bool,
}

/// Runs reusable checks for allocator release, resize, and optional capabilities.
pub struct CapabilityConformanceRunner<F> {
    factory: F,
}

impl<F: AllocatorFactory> CapabilityConformanceRunner<F> {
    /// Creates a capability runner around a fresh-state allocator fixture.
    pub const fn new(factory: F) -> Self {
        Self { factory }
    }

    /// Checks unified release resize growth, shrink, alignment changes, and failure retention.
    pub fn run_resize(&mut self) -> CapabilityReport
    where
        F::Allocator: Release,
    {
        let mut report = Self::empty_report();
        let cases = [
            ResizeCaseSpec {
                name: "resize.grow",
                old_size: 8,
                old_align: 8,
                new_size: 32,
                new_align: 8,
            },
            ResizeCaseSpec {
                name: "resize.shrink",
                old_size: 32,
                old_align: 8,
                new_size: 8,
                new_align: 8,
            },
            ResizeCaseSpec {
                name: "resize.alignment",
                old_size: 8,
                old_align: 8,
                new_size: 32,
                new_align: 64,
            },
        ];
        for case in cases {
            self.run_resize_case(&mut report, case);
        }
        report
    }

    /// Checks address-preserving resize and initialized-prefix retention.
    pub fn run_in_place_resize(&mut self) -> CapabilityReport
    where
        F::Allocator: InPlaceResize,
    {
        let mut report = Self::empty_report();
        let old = Self::make_request(8, 8);
        let new = Self::make_request(32, 8);
        let (Some(old), Some(new)) = (old, new) else {
            self.record(
                &mut report,
                CaseCheck {
                    name: "in_place_resize.layouts",
                    request: None,
                    detail: "fixed non-zero capability layouts must be valid",
                    passed: false,
                    skipped: false,
                },
            );
            return report;
        };
        if !self.factory.supports(*old.layout()) {
            self.record(
                &mut report,
                CaseCheck {
                    name: "in_place_resize.support",
                    request: Some(old),
                    detail: "fixture does not support the source layout",
                    passed: false,
                    skipped: true,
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
                        name: "in_place_resize.fixture",
                        request: Some(old),
                        detail: &format!("fixture creation failed: {error}"),
                        passed: false,
                        skipped: Self::is_backend_error(error),
                    },
                );
                return report;
            }
        };
        let mut ptr = match allocator.try_allocate(old.exact()) {
            Ok(ptr) => ptr,
            Err(error) => {
                let skippable_failure = Self::is_skippable_allocation_failure(error);
                self.record(
                    &mut report,
                    CaseCheck {
                        name: "in_place_resize.allocate",
                        request: Some(old),
                        detail: &format!("source allocation returned {error:?}"),
                        passed: false,
                        skipped: skippable_failure,
                    },
                );
                return report;
            }
        };
        self.initialize(ptr.pointer(), old, 0x69);
        // SAFETY: The fixture returned this exact live allocation and the runner has unique ownership (C5, C8).
        let result = unsafe { allocator.try_resize_in_place(&mut ptr, new.exact()) };
        let new_supported = self.factory.supports(*new.layout());
        let mut outcome = match result {
            Ok(()) => {
                let prefix_ok = self.prefix_matches(ptr.pointer(), old.layout().size(), 0x69);
                InPlaceResizeOutcome {
                    passed: new_supported && prefix_ok,
                    skipped: false,
                    detail:
                        "successful in-place resize must retain the address and initialized prefix"
                            .to_owned(),
                    release_request: new,
                }
            }
            Err(error) => {
                let prefix_ok = self.prefix_matches(ptr.pointer(), old.layout().size(), 0x69);
                let expected = if new_supported {
                    Self::is_resource_failure(error) || Self::is_backend_error(error)
                } else {
                    error.kind() == AllocErrorKind::UnsupportedLayout
                };
                let skipped = new_supported && Self::is_backend_error(error) && prefix_ok;
                InPlaceResizeOutcome {
                    passed: expected && prefix_ok,
                    skipped,
                    detail: if skipped {
                        format!(
                            "backend error {error:?}; in-place resize case skipped after checking the old allocation"
                        )
                    } else if Self::is_backend_error(error) {
                        format!("unexpected backend error {error:?} for an unsupported layout")
                    } else {
                        "failed in-place resize must preserve the old allocation and contents"
                            .to_owned()
                    },
                    release_request: old,
                }
            }
        };
        outcome.passed &= ptr.request() == outcome.release_request;
        // SAFETY: Success preserves the same address under `new`; failure preserves the original owner under `old` (C5, C6, C8, C11).
        unsafe { allocator.release(ptr) };
        self.record(
            &mut report,
            CaseCheck {
                name: "in_place_resize.contract",
                request: Some(old),
                detail: &outcome.detail,
                passed: outcome.passed,
                skipped: outcome.skipped,
            },
        );
        report
    }

    /// Checks zero-target trim and preservation of live bytes.
    pub fn run_trim(&mut self) -> CapabilityReport
    where
        F::Allocator: Trim,
    {
        let mut report = Self::empty_report();
        let Some(request) = Self::make_request(16, 8) else {
            self.record(
                &mut report,
                CaseCheck {
                    name: "trim.layout",
                    request: None,
                    detail: "fixed non-zero trim layout must be valid",
                    passed: false,
                    skipped: false,
                },
            );
            return report;
        };
        if !self.factory.supports(*request.layout()) {
            self.record(
                &mut report,
                CaseCheck {
                    name: "trim.support",
                    request: Some(request),
                    detail: "fixture does not support the live-block layout",
                    passed: false,
                    skipped: true,
                },
            );
            return report;
        }
        let mut allocator = match self.factory.create() {
            Ok(allocator) => allocator,
            Err(error) => {
                self.record(
                    &mut report,
                    CaseCheck {
                        name: "trim.fixture",
                        request: Some(request),
                        detail: &format!("fixture creation failed: {error}"),
                        passed: false,
                        skipped: Self::is_backend_error(error),
                    },
                );
                return report;
            }
        };
        let ptr = match allocator.try_allocate(request.exact()) {
            Ok(ptr) => ptr,
            Err(error) => {
                self.record(
                    &mut report,
                    CaseCheck {
                        name: "trim.allocate",
                        request: Some(request),
                        detail: &format!("live-block allocation returned {error:?}"),
                        passed: false,
                        skipped: Self::is_skippable_allocation_failure(error),
                    },
                );
                return report;
            }
        };
        self.initialize(ptr.pointer(), request, 0xB4);
        let zero_result = allocator.try_trim(0);
        let zero_ok = matches!(zero_result, Ok(value) if value.bytes_released() == 0 && value.blocks_released() == 0);
        self.record(
            &mut report,
            CaseCheck {
                name: "trim.zero_target",
                request: Some(request),
                detail: "zero-target trim must perform no work",
                passed: zero_ok,
                skipped: false,
            },
        );
        let trim_result = allocator.try_trim(request.layout().size());
        report.trim_result = Some(trim_result);
        let live_ok = self.prefix_matches(ptr.pointer(), request.layout().size(), 0xB4);
        // SAFETY: The live block remains the exact allocation returned by this allocator and no references are active (C5, C6, C9, C10).
        unsafe { allocator.release(ptr) };
        self.record(
            &mut report,
            CaseCheck {
                name: "trim.live_block",
                request: Some(request),
                detail: "trim must preserve live bytes and report completed work",
                passed: live_ok,
                skipped: false,
            },
        );
        report
    }

    /// Checks exact live-byte and live-block statistics before and after one allocation.
    pub fn run_inspect(&mut self) -> CapabilityReport
    where
        F::Allocator: Inspect,
    {
        let mut report = Self::empty_report();
        let Some(request) = Self::make_request(8, 8) else {
            self.record(
                &mut report,
                CaseCheck {
                    name: "inspect.layout",
                    request: None,
                    detail: "fixed non-zero inspect layout must be valid",
                    passed: false,
                    skipped: false,
                },
            );
            return report;
        };
        if !self.factory.supports(*request.layout()) {
            self.record(
                &mut report,
                CaseCheck {
                    name: "inspect.support",
                    request: Some(request),
                    detail: "fixture does not support the statistics request layout",
                    passed: false,
                    skipped: true,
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
                        name: "inspect.fixture",
                        request: Some(request),
                        detail: &format!("fixture creation failed: {error}"),
                        passed: false,
                        skipped: Self::is_backend_error(error),
                    },
                );
                return report;
            }
        };
        let before = allocator.inspect_stats();
        let ptr = match allocator.try_allocate(request.exact()) {
            Ok(ptr) => ptr,
            Err(error) => {
                self.record(
                    &mut report,
                    CaseCheck {
                        name: "inspect.allocate",
                        request: Some(request),
                        detail: &format!("statistics allocation returned {error:?}"),
                        passed: false,
                        skipped: Self::is_skippable_allocation_failure(error),
                    },
                );
                return report;
            }
        };
        let live = allocator.inspect_stats();
        let before_exact = Self::stats_match(before, 0, 0);
        let live_exact = Self::stats_match(live, request.layout().size(), 1);
        // SAFETY: The pointer is the unique live allocation returned for this request (C2, C5, C7, C11).
        unsafe { allocator.release(ptr) };
        let after = allocator.inspect_stats();
        let after_exact = Self::stats_match(after, 0, 0);
        self.record(
            &mut report,
            CaseCheck {
                name: "inspect.live_counts",
                request: Some(request),
                detail: "reported live bytes and blocks must match exact allocator state",
                passed: before_exact && live_exact && after_exact,
                skipped: false,
            },
        );
        report
    }

    fn run_resize_case(&mut self, report: &mut CapabilityReport, spec: ResizeCaseSpec)
    where
        F::Allocator: Release,
    {
        let (Some(old), Some(new)) = (
            Self::make_request(spec.old_size, spec.old_align),
            Self::make_request(spec.new_size, spec.new_align),
        ) else {
            self.record(
                report,
                CaseCheck {
                    name: spec.name,
                    request: None,
                    detail: "fixed resize layouts must be valid non-zero requests",
                    passed: false,
                    skipped: false,
                },
            );
            return;
        };
        if !self.factory.supports(*old.layout()) {
            self.record(
                report,
                CaseCheck {
                    name: spec.name,
                    request: Some(old),
                    detail: "fixture does not support the source layout",
                    passed: false,
                    skipped: true,
                },
            );
            return;
        }
        let allocator = match self.factory.create() {
            Ok(allocator) => allocator,
            Err(error) => {
                self.record(
                    report,
                    CaseCheck {
                        name: spec.name,
                        request: Some(old),
                        detail: &format!("fixture creation failed: {error}"),
                        passed: false,
                        skipped: Self::is_backend_error(error),
                    },
                );
                return;
            }
        };
        let mut ptr = match allocator.try_allocate(old.exact()) {
            Ok(ptr) => ptr,
            Err(error) => {
                self.record(
                    report,
                    CaseCheck {
                        name: spec.name,
                        request: Some(old),
                        detail: &format!("source allocation returned {error:?}"),
                        passed: false,
                        skipped: Self::is_skippable_allocation_failure(error),
                    },
                );
                return;
            }
        };
        self.initialize(ptr.pointer(), old, 0x7B);
        // SAFETY: The old pointer is uniquely owned in this factory's domain with its exact request (C5, C8).
        let prefix_size = old.layout().size().min(new.layout().size());
        let ranges = [ResizeRange {
            source_offset: 0,
            destination_offset: 0,
            len: prefix_size,
        }];
        let result = unsafe { allocator.try_resize(&mut ptr, new.exact(), &ranges) };
        let new_supported = self.factory.supports(*new.layout());
        let mut outcome = match result {
            Ok(()) => {
                let resized = ptr.pointer();
                let aligned = (resized.as_ptr() as usize).is_multiple_of(new.layout().align());
                let prefix_ok = self.prefix_matches(resized, prefix_size, 0x7B);
                ResizeOutcome {
                    passed: new_supported && aligned && prefix_ok,
                    skipped: false,
                    detail: "successful resize must satisfy new alignment and preserve the initialized prefix".to_owned(),
                    release_ptr: resized,
                    release_request: new,
                }
            }
            Err(error) => {
                let prefix_ok = self.prefix_matches(ptr.pointer(), old.layout().size(), 0x7B);
                let expected = if new_supported {
                    Self::is_resource_failure(error) || Self::is_backend_error(error)
                } else {
                    error.kind() == AllocErrorKind::UnsupportedLayout
                };
                let skipped = new_supported && Self::is_backend_error(error) && prefix_ok;
                ResizeOutcome {
                    passed: expected && prefix_ok,
                    skipped,
                    detail: if skipped {
                        format!(
                            "backend error {error:?}; resize case skipped after checking the old allocation"
                        )
                    } else if Self::is_backend_error(error) {
                        format!("unexpected backend error {error:?} for an unsupported layout")
                    } else {
                        "failed resize must retain the exact old allocation and initialized prefix"
                            .to_owned()
                    },
                    release_ptr: ptr.pointer(),
                    release_request: old,
                }
            }
        };
        outcome.passed &=
            ptr.request() == outcome.release_request && ptr.pointer() == outcome.release_ptr;
        // SAFETY: Resize success returns the new owner; failure preserves the old owner (C5, C6, C8, C11).
        unsafe { allocator.release(ptr) };
        self.record(
            report,
            CaseCheck {
                name: spec.name,
                request: Some(new),
                detail: &outcome.detail,
                passed: outcome.passed,
                skipped: outcome.skipped,
            },
        );
    }

    fn make_request(size: usize, align: usize) -> Option<AllocRequest> {
        let layout = Layout::from_size_align(size, align).ok()?;
        match AllocRequest::try_new(layout) {
            Ok(request) => Some(request),
            Err(AllocRequestError::ZeroSize) => None,
            Err(_) => None,
        }
    }

    fn initialize(&self, ptr: NonNull<u8>, request: AllocRequest, pattern: u8) {
        // SAFETY: The allocator returned this exact non-zero writable range, uniquely owned by the runner (C2, C5, C7, C11).
        unsafe { ptr.as_ptr().write_bytes(pattern, request.layout().size()) };
    }

    fn prefix_matches(&self, ptr: NonNull<u8>, len: usize, pattern: u8) -> bool {
        for offset in 0..len {
            // SAFETY: The caller verifies this live allocation's initialized prefix is at least `len` bytes (C2, C7, C11).
            let byte = unsafe { ptr.as_ptr().add(offset).read() };
            if byte != pattern {
                return false;
            }
        }
        true
    }

    fn stats_match(stats: MemoryStats, live_bytes: usize, live_blocks: usize) -> bool {
        stats
            .live_requested_bytes()
            .is_none_or(|value| value == live_bytes)
            && stats.live_blocks().is_none_or(|value| value == live_blocks)
            && stats
                .peak_live_bytes()
                .is_none_or(|value| value >= live_bytes)
    }

    fn is_resource_failure(error: AllocError) -> bool {
        matches!(
            error.kind(),
            AllocErrorKind::Exhausted
                | AllocErrorKind::MetadataExhausted
                | AllocErrorKind::QuotaExceeded
                | AllocErrorKind::WouldBlock
        )
    }

    fn is_backend_error(error: AllocError) -> bool {
        error.kind() == AllocErrorKind::Backend
    }

    fn is_skippable_allocation_failure(error: AllocError) -> bool {
        Self::is_resource_failure(error) || Self::is_backend_error(error)
    }

    fn empty_report() -> CapabilityReport {
        CapabilityReport {
            cases_run: 0,
            cases_passed: 0,
            cases_skipped: 0,
            skipped_cases: Vec::new(),
            trim_result: None,
            failures: Vec::new(),
        }
    }

    fn record(&self, report: &mut CapabilityReport, check: CaseCheck<'_>) {
        if check.skipped {
            report.cases_skipped = report.cases_skipped.saturating_add(1);
            report.skipped_cases.push(CaseFailure {
                case: check.name.to_owned(),
                step: 0,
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
                case: check.name.to_owned(),
                step: 0,
                request: check.request,
                detail: check.detail.to_owned(),
            });
        }
    }
}

#[cfg(test)]
mod tests {
    use std::{
        alloc::{Layout, alloc, dealloc},
        ptr::NonNull,
    };

    use allocx_core::{AllocError, AllocGoal, Allocate, LiveBlock, Release, TrimReport};

    use crate::{AllocatorFactory, CapabilityConformanceRunner, ModelConfig, ModelFactory};

    struct ReleaseOnlyFactory;

    struct ReleaseOnlyAllocator;

    impl AllocatorFactory for ReleaseOnlyFactory {
        type Allocator = ReleaseOnlyAllocator;

        fn create(&mut self) -> Result<Self::Allocator, AllocError> {
            Ok(ReleaseOnlyAllocator)
        }

        fn supports(&self, layout: Layout) -> bool {
            layout.size() <= 4096 && layout.align() <= 4096
        }
    }

    // SAFETY: Each successful request gets a distinct system allocation with its exact layout.
    unsafe impl Allocate for ReleaseOnlyAllocator {
        fn try_allocate(&self, goal: AllocGoal) -> Result<LiveBlock, AllocError> {
            let request = goal.request();
            // SAFETY: The request contains a valid non-zero layout; its matching Release impl deallocates it.
            let ptr =
                NonNull::new(unsafe { alloc(*request.layout()) }).ok_or(AllocError::exhausted())?;
            // SAFETY: One fresh allocation with exactly the requested layout.
            Ok(unsafe { LiveBlock::issue(ptr, goal, request.layout().size()) })
        }
    }

    // SAFETY: Every live block is returned by this allocator and released with its exact Layout.
    unsafe impl Release for ReleaseOnlyAllocator {
        unsafe fn release(&self, current: LiveBlock) {
            let pointer = current.pointer();
            let request = current.request();
            // SAFETY: The caller supplies the exact uniquely-owned request returned above.
            unsafe { dealloc(pointer.as_ptr(), *request.layout()) };
        }
    }

    #[test]
    fn model_passes_optional_capability_conformance() {
        let factory = ModelFactory::new(ModelConfig {
            region_bytes: 1024,
            max_alignment: 64,
            max_metadata_records: 8,
        });
        let mut runner = CapabilityConformanceRunner::new(factory);
        let resize = runner.run_resize();
        let in_place = runner.run_in_place_resize();
        let trim = runner.run_trim();
        let inspect = runner.run_inspect();

        assert_eq!(trim.trim_result, Some(Ok(TrimReport::default())));
        for report in [resize, in_place, trim, inspect] {
            assert_eq!(report.cases_run, report.cases_passed);
            assert!(report.failures.is_empty());
            assert_eq!(report.cases_skipped, 0);
        }
    }

    #[test]
    fn resize_runner_accepts_declared_unsupported_alignment_errors() {
        let factory = ModelFactory::new(ModelConfig {
            region_bytes: 256,
            max_alignment: 8,
            max_metadata_records: 4,
        });
        let mut runner = CapabilityConformanceRunner::new(factory);
        let report = runner.run_resize();
        assert_eq!(report.cases_run, 3);
        assert_eq!(report.cases_passed, 3);
        assert!(report.failures.is_empty());
    }

    #[test]
    fn release_only_fixture_uses_the_default_resize_path() {
        let mut runner = CapabilityConformanceRunner::new(ReleaseOnlyFactory);
        let report = runner.run_resize();

        assert_eq!(report.cases_run, 3);
        assert_eq!(report.cases_passed, 3);
        assert_eq!(report.cases_skipped, 0);
        assert!(report.failures.is_empty());
    }
}
