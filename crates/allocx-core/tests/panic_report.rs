#![cfg(feature = "panic-report")]

use allocx_core::{
    AllocError, BackendDomain, BuildError, BuildInError, CollectError, InsertError,
    InsertErrorKind, PushError, RefCountError, ReserveError,
    panic_report::{DescribePanic, PanicCause, PanicReport, Role, Site, Unit},
};
use core::{
    cell::Cell,
    convert::Infallible,
    fmt::{self, Write},
    iter::from_fn,
    mem::{needs_drop, size_of},
    str::from_utf8,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

const SITE: Site = Site::new("format!");

struct Buffer<const N: usize> {
    bytes: [u8; N],
    used: usize,
}

impl<const N: usize> Buffer<N> {
    fn new() -> Self {
        Self {
            bytes: [0; N],
            used: 0,
        }
    }

    fn as_str(&self) -> &str {
        from_utf8(&self.bytes[..self.used]).expect("only UTF-8 segments written")
    }

    fn render(&mut self, cause: PanicCause) -> fmt::Result {
        self.used = 0;
        write!(self, "{}", PanicReport::new(SITE, cause))
    }
}

impl<const N: usize> Write for Buffer<N> {
    fn write_str(&mut self, value: &str) -> fmt::Result {
        let remaining = self.bytes.get_mut(self.used..).ok_or(fmt::Error)?;
        let out = remaining.get_mut(..value.len()).ok_or(fmt::Error)?;
        out.copy_from_slice(value.as_bytes());
        self.used += value.len();
        Ok(())
    }
}

#[test]
fn only_bounded_static_operation_names() {
    const FULL: Site = Site::new(
        "01234567890123456789012345678901234567890123456789012345678901234567890123456789",
    );
    assert_eq!(FULL.as_str().len(), 80);
    assert_eq!(
        Site::new("Vec::extend_from_slice").as_str(),
        "Vec::extend_from_slice"
    );
    for invalid in [
        "",
        "bad name",
        "bad\n",
        "key=payload",
        "é",
        "012345678901234567890123456789012345678901234567890123456789012345678901234567890",
    ] {
        assert!(catch_unwind(|| Site::new(invalid)).is_err());
    }
}

#[test]
fn report_is_bounded_copy_and_has_no_destructor() {
    let cause = PanicCause::external(4096, u16::MAX);
    let report = PanicReport::new(SITE, cause);
    assert_eq!(report.site(), SITE);
    assert_eq!(report.cause(), cause);
    assert!(!needs_drop::<PanicReport>());
    assert!(size_of::<PanicReport>() <= 96);
    println!(
        "PanicReport={} PanicCause={} pointer-width={}",
        size_of::<PanicReport>(),
        size_of::<PanicCause>(),
        usize::BITS
    );
    let mut small = Buffer::<8>::new();
    assert_eq!(small.render(cause), Err(fmt::Error));
    let mut large = Buffer::<128>::new();
    large.render(cause).expect("fits");
    assert_eq!(
        large.as_str(),
        "allocx: format!: external domain=4096 code=65535"
    );
}

#[test]
fn all_reserve_branches_and_middle_only_categories() {
    let mut b = Buffer::<384>::new();
    b.render(ReserveError::CapacityOverflow.panic_cause())
        .expect("fits");
    assert!(b.as_str().ends_with("capacity-overflow"));
    let ceiling = ReserveError::GrantCeilingTooSmall {
        requested_bytes: 96,
        max_bytes: 80,
    };
    b.render(ceiling.panic_cause()).expect("fits");
    assert!(
        b.as_str()
            .ends_with("grant-ceiling-too-small requested_bytes=96 max_bytes=80")
    );

    let first = AllocError::backend(BackendDomain::custom(224).expect("custom domain"), -17);
    let last = AllocError::backend(BackendDomain::posix_errno(), 12);
    b.render(first.panic_cause()).expect("fits");
    assert!(b.as_str().contains("first=backend(domain=224,code=-17) final=backend(domain=224,code=-17) flags={backend} failures=1 truncated=false"));
    b.render(last.with_prior(first).panic_cause())
        .expect("fits");
    assert!(b.as_str().contains("failures=2 truncated=false"));

    let mut summary = first;
    for event in [
        AllocError::quota_exceeded(),
        AllocError::metadata_exhausted(),
        AllocError::corrupt_state(),
        AllocError::would_block(),
        AllocError::exhausted(),
        AllocError::unsupported_layout(),
        last,
    ] {
        summary = event.with_prior(summary);
    }
    b.render(summary.panic_cause()).expect("fits");
    assert!(
        b.as_str()
            .contains("first=backend(domain=224,code=-17) final=backend(domain=1,code=12)")
    );
    assert!(b.as_str().contains("flags={exhausted,unsupported-layout,quota-exceeded,metadata-exhausted,would-block,corrupt-state,backend} failures=8 truncated=true"));
    for _ in 0..16 {
        summary = summary.with_prior(summary);
    }
    b.render(summary.panic_cause()).expect("fits");
    assert!(b.as_str().contains("failures=65535 truncated=true"));
}

#[test]
fn roles_units_format_progress_and_reference_counts_remain_distinct() {
    let mut b = Buffer::<384>::new();
    for (cause, text) in [
        (
            PanicCause::bounds(9, 2, Unit::Elements),
            "index-out-of-bounds index=9 len=2 unit=elements",
        ),
        (
            PanicCause::bounds(3, 2, Unit::Bytes),
            "index=3 len=2 unit=bytes",
        ),
        (
            PanicCause::bounds(10, 8, Unit::Bits),
            "index=10 len=8 unit=bits",
        ),
        (
            PanicCause::not_char_boundary(1),
            "not-char-boundary byte_index=1",
        ),
        (PanicCause::invalid_bounds(), "invalid-bounds"),
        (PanicCause::inconsistent_order(), "inconsistent-order"),
        (PanicCause::missing(Role::Key), "missing-key"),
        (PanicCause::missing(Role::Source), "missing-source"),
        (PanicCause::missing(Role::Target), "missing-target"),
        (PanicCause::missing(Role::Parent), "missing-parent"),
        (PanicCause::missing(Role::Anchor), "missing-anchor"),
        (PanicCause::missing(Role::Subject), "missing-subject"),
        (
            RefCountError::StrongCountOverflow.panic_cause(),
            "strong-count-overflow",
        ),
        (
            RefCountError::WeakCountOverflow.panic_cause(),
            "weak-count-overflow",
        ),
        (
            PanicCause::format(0, 3, None),
            "formatter-error original_bytes=0 appended_bytes=3",
        ),
    ] {
        b.render(cause).expect("fits");
        assert!(b.as_str().ends_with(text), "{}", b.as_str());
    }
    b.render(PanicCause::format(
        9,
        2,
        Some(AllocError::quota_exceeded().into()),
    ))
    .expect("fits");
    assert!(
        b.as_str()
            .contains("format-reserve allocation first=quota-exceeded")
    );
    assert!(b.as_str().ends_with("original_bytes=9 appended_bytes=2"));
}

#[test]
fn borrowed_nondebug_inputs_and_unconsumed_tail_are_not_formatted_or_read() {
    struct Payload<'a>(&'a str);

    let local = String::from("never print this");
    let value = Payload(local.as_str());
    let reject = ReserveError::CapacityOverflow;
    let cause = reject.panic_cause();
    let err = BuildError::new(reject, &value, &value);
    assert_eq!(err.panic_cause(), cause);
    assert_eq!(BuildInError::new(reject, &value).panic_cause(), cause);
    assert_eq!(PushError::new(reject, &value).panic_cause(), cause);
    assert_eq!(
        InsertError::new(InsertErrorKind::Reserve(reject), &value).panic_cause(),
        cause
    );
    assert_eq!(
        InsertError::new(InsertErrorKind::OutOfBounds { index: 4, len: 1 }, &value).panic_cause(),
        PanicCause::bounds(4, 1, Unit::Elements)
    );
    let tail = from_fn(|| -> Option<()> { panic!("tail must not advance") });
    assert_eq!(
        CollectError::new(reject, &value, &value, tail).panic_cause(),
        cause
    );
    assert_eq!(err.into_parts().value.0, local);
    assert_eq!(PanicReport::or_raise(Ok::<_, Infallible>(42), SITE), 42);
}

struct Fragile<'a> {
    projected: &'a Cell<usize>,
    dropped: &'a Cell<usize>,
}

impl DescribePanic for Fragile<'_> {
    fn panic_cause(&self) -> PanicCause {
        self.projected.set(self.projected.get() + 1);
        PanicCause::external(1, 1)
    }
}

impl Drop for Fragile<'_> {
    fn drop(&mut self) {
        self.dropped.set(self.dropped.get() + 1);
        panic!("user destructor");
    }
}

#[test]
fn user_destructor_can_panic_before_library_panic_begins() {
    let projected = Cell::new(0);
    let dropped = Cell::new(0);
    let caught = catch_unwind(AssertUnwindSafe(|| {
        PanicReport::or_raise::<(), _>(
            Err(Fragile {
                projected: &projected,
                dropped: &dropped,
            }),
            SITE,
        );
    }))
    .expect_err("original destructor panic");
    assert_eq!(caught.downcast_ref::<&str>(), Some(&"user destructor"));
    assert_eq!((projected.get(), dropped.get()), (1, 1));
}
