use core::{
    cell::Cell,
    error::Error,
    fmt::{self, Display, Formatter, Write},
    num::NonZeroUsize,
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_core::{
    AllocError, ReserveError,
    typed::{GrantPolicy, Growth, ReservePolicy},
};
use allocx_string::{String, WriteFmtCause};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};

fn model() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 1024,
        max_alignment: 8,
        max_metadata_records: 8,
    })
    .expect("test model")
}

struct Nested;

impl Display for Nested {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        write!(f, "<{:04}/{:.2}>", 7, 1.125)?;
        f.write_char('🦀')
    }
}

#[test]
fn empty_literal_and_nested_formatting_append_complete_utf8() {
    let model = model();
    let mut text = String::new_in(&model);
    assert_eq!(text.try_write_fmt(format_args!("")), Ok(()));
    assert_eq!(text.usable_capacity(), 0);
    assert_eq!(text.try_write_fmt(format_args!("你")), Ok(()));
    assert_eq!(
        text.try_write_fmt(format_args!(" {Nested} {Nested}")),
        Ok(())
    );
    assert_eq!(text.as_str(), "你 <0007/1.12>🦀 <0007/1.12>🦀");
    drop(text);
    assert_eq!(model.inspect_stats().live_blocks(), Some(0));
}

struct Reject(&'static str);

impl Display for Reject {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str(self.0)?;
        Err(fmt::Error)
    }
}

#[test]
fn format_error_reports_only_new_bytes_and_allows_explicit_rollback() {
    let mut text = String::try_from_str_in("🦀", model()).expect("prefix");
    for fragment in ["", "你好"] {
        let error = text
            .try_write_fmt_with(format_args!("{}", Reject(fragment)), ReservePolicy::known())
            .expect_err("rejected");
        assert_eq!(error.cause(), WriteFmtCause::Format);
        assert!(error.source().is_none());
        assert_eq!(error.original_len(), 4);
        assert_eq!(error.appended_bytes(), fragment.len());
        assert_eq!(&text[4..], fragment);
        let capacity = text.usable_capacity();
        text.truncate(error.original_len())
            .expect("original boundary");
        assert_eq!(text.as_str(), "🦀");
        assert_eq!(text.usable_capacity(), capacity);
    }
}

#[test]
fn first_fragment_can_fail_without_changing_the_original_string() {
    let allocator = FaultInjectingAllocator::new(model(), NonZeroUsize::new(1));
    let mut text = String::new_in(&allocator);
    let error = text.try_write_fmt(format_args!("🦀")).expect_err("storage");
    assert_eq!(
        error.cause(),
        WriteFmtCause::Reserve(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert!(error.source().is_some());
    assert_eq!(error.original_len(), 0);
    assert_eq!(error.appended_bytes(), 0);
    assert!(text.is_empty());
    assert_eq!(text.try_write_fmt(format_args!("🦀")), Ok(()));
    assert_eq!(text.as_str(), "🦀");
}

#[derive(Default)]
struct IgnoreFailure {
    calls: Cell<usize>,
    rejected: Cell<[bool; 4]>,
}

impl Display for IgnoreFailure {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.calls.set(self.calls.get() + 1);
        f.write_str("你")?;
        // A smaller fragment would still fit, and a new allocation would now
        // succeed. Neither path may append after the first failed fragment.
        self.rejected.set([
            f.write_char('🙂').is_err(),
            f.write_str("!").is_err(),
            f.write_str("").is_err(),
            f.write_str("retry").is_err(),
        ]);
        Ok(())
    }
}

#[test]
fn swallowed_failure_stops_even_smaller_fragments_and_does_not_replay() {
    let allocator = FaultInjectingAllocator::new(model(), NonZeroUsize::new(2));
    let mut text = String::try_with_capacity_in(7, &allocator).expect("initial allocation");
    text.try_push_str("abc").expect("prefix");
    let callback = IgnoreFailure::default();
    let error = text
        .try_write_fmt(format_args!("{callback}"))
        .expect_err("storage");
    assert_eq!(callback.calls.get(), 1);
    assert_eq!(callback.rejected.get(), [true; 4]);
    assert_eq!(
        error.cause(),
        WriteFmtCause::Reserve(ReserveError::Alloc(AllocError::exhausted()))
    );
    assert_eq!(error.original_len(), 3);
    assert_eq!(error.appended_bytes(), 3);
    assert_eq!(text.as_str(), "abc你");
    assert_eq!(allocator.requests_seen(), 2);
    text.try_write_fmt(format_args!("🙂")).expect("fresh call");
    assert_eq!(text.as_str(), "abc你🙂");
    assert_eq!(allocator.requests_seen(), 3);
    drop(text);
    assert_eq!(
        allocator.into_inner().inspect_stats().live_blocks(),
        Some(0)
    );
}

struct PanicAfterPrefix(fn() -> !);

impl Display for PanicAfterPrefix {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_char('€')?;
        (self.0)()
    }
}

#[test]
fn callback_unwind_preserves_committed_fragments() {
    let mut text = String::try_from_str_in("start", model()).expect("prefix");
    let outcome = catch_unwind(AssertUnwindSafe(|| {
        let callback = PanicAfterPrefix(|| panic!("formatter panic"));
        let _ = text.try_write_fmt_with(format_args!("{callback}"), ReservePolicy::grow());
    }));
    assert!(outcome.is_err());
    assert_eq!(text.as_str(), "start€");
    text.try_push('!').expect("still usable");
    assert_eq!(text.as_str(), "start€!");
}

#[test]
fn bounded_formatter_latches_the_first_geometric_refusal_even_on_callback_ok() {
    let allocator = FaultInjectingAllocator::new(model(), None);
    let mut text = String::try_with_capacity_in(7, &allocator).expect("complete format");
    text.try_push_str("abc").expect("complete format");
    let callback = IgnoreFailure::default();
    let policy = ReservePolicy::new(Growth::Doubling, GrantPolicy::Bounded { max_bytes: 10 });
    let e = text
        .try_write_fmt_with(format_args!("{callback}"), policy)
        .expect_err("operation must be refused");
    assert_eq!(
        e.cause(),
        WriteFmtCause::Reserve(ReserveError::GrantCeilingTooSmall {
            requested_bytes: 14,
            max_bytes: 10
        })
    );
    assert_eq!((e.original_len(), e.appended_bytes()), (3, 3));
    assert_eq!(text.as_str(), "abc你");
    assert_eq!(callback.calls.get(), 1);
    assert_eq!(callback.rejected.get(), [true; 4]);
    assert_eq!(allocator.requests_seen(), 1);
    text.try_write_fmt_with(format_args!("🦀"), ReservePolicy::exact())
        .expect("complete format");
    assert_eq!(text.as_str(), "abc你🦀");
    assert_eq!((text.requested_bytes(), text.granted_bytes()), (10, 10));
}
