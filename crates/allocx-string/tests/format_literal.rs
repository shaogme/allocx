#[cfg(feature = "panic-api")]
use allocx_string::format as checked_format;
#[cfg(feature = "panic-api")]
use std::thread::panicking;

use core::{
    cell::Cell,
    fmt::{self, Display, Formatter},
};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx_core::{AllocError, ReserveError};
use allocx_string::{WriteFmtCause, try_format};
use allocx_testkit::{GrantFault, GrantRecorder, ModelAllocator, ModelConfig};

fn allocator() -> GrantRecorder<ModelAllocator> {
    GrantRecorder::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 2048,
            max_alignment: 16,
            max_metadata_records: 8,
        })
        .expect("model"),
    )
}

struct Writer<'a> {
    count: &'a Cell<usize>,
    write: &'a dyn Fn(&mut Formatter<'_>) -> fmt::Result,
}

impl Display for Writer<'_> {
    fn fmt(&self, f: &mut Formatter<'_>) -> fmt::Result {
        self.count.set(self.count.get() + 1);
        (self.write)(f)
    }
}

#[test]
fn temporary_and_named_arguments_write_directly_into_the_selected_domain() {
    let a = allocator();
    let word = "界";
    let width = 4;
    let eval = Cell::new(0);
    let v = try_format!(in &a; "{word}/{:0width$}", {eval.set(eval.get()+1); 31}).expect("text");
    assert_eq!(v.as_str(), "界/0031");
    let empty = try_format!(in &a; "").expect("empty");
    assert!(empty.is_empty());
    assert_eq!(eval.get(), 1);
    drop(v);
    assert_eq!(a.live(), 0);
}

#[test]
fn first_failure_and_complete_prefix_survive_callbacks_that_swallow_errors() {
    let a = allocator();
    let count = Cell::new(0);
    let e = try_format!(in &a; "{}",Writer{count:&count,write:&|f|{
        f.write_str("界")?;
        Err(fmt::Error)
    }})
    .err()
    .expect("formatter");
    assert_eq!(e.error().cause(), WriteFmtCause::Format);
    assert_eq!(e.error().original_len(), 0);
    assert_eq!(e.error().appended_bytes(), 3);
    assert_eq!(e.partial().as_str(), "界");
    drop(e);
    let e = try_format!(in &a; "{}",Writer{count:&count,write:&|f|{
        f.write_str("ok")?;
        a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
        let _=f.write_str("xxxxxxxxxxxxxxxxxxxxxxxxxxxxxxxx");
        let _=f.write_str("Y");
        Ok(())
    }})
    .err()
    .expect("latched");
    let (p, e) = e.into_parts();
    assert_eq!(p.as_str(), "ok");
    assert_eq!(e.appended_bytes(), 2);
    assert_eq!(
        e.cause(),
        WriteFmtCause::Reserve(ReserveError::Alloc(AllocError::quota_exceeded()))
    );
    assert_eq!(count.get(), 2);
    drop(p);
    assert_eq!(a.live(), 0);
}

#[test]
fn panicking_formatter_is_not_converted_into_a_recoverable_failure() {
    let a = allocator();
    let count = Cell::new(0);
    let out = catch_unwind(AssertUnwindSafe(|| {
        let _ = try_format!(in &a; "{}", Writer{count:&count,write:&|f|{ f.write_str("prefix")?; panic!("callback") }});
    }));
    assert!(out.is_err());
    assert_eq!(count.get(), 1);
    assert_eq!(a.live(), 0);
    #[cfg(feature = "panic-api")]
    {
        let out = catch_unwind(AssertUnwindSafe(|| {
            let _ = checked_format!(in &a; "{}", Writer{count:&count,write:&|_| Err(fmt::Error)});
        }));
        assert!(out.is_err());
        assert_eq!(count.get(), 2);
    }
}

#[cfg(feature = "panic-api")]
#[test]
fn reported_format_failure_keeps_byte_progress_not_text_and_never_replays() {
    let a = allocator();
    let count = Cell::new(0);
    for refuse in [false, true] {
        let err = catch_unwind(AssertUnwindSafe(|| {
            let _ = checked_format!(in &a; "{}", Writer { count: &count, write: &|f| {
                f.write_str("界SECRET")?;
                if refuse {
                    a.inject(GrantFault::Refuse(AllocError::quota_exceeded()));
                    let _ = f.write_str("long fragment that requires a larger buffer");
                    Ok(())
                } else {
                    Err(fmt::Error)
                }
            }});
        }))
        .expect_err("formatter or latched sink failure");
        let msg = err.downcast_ref::<String>().expect("formatted report");
        for part in ["format!", "original_bytes=0", "appended_bytes=9"] {
            assert!(msg.contains(part));
        }
        if refuse {
            assert!(msg.contains("format-reserve"));
            assert!(msg.contains("quota-exceeded"));
        } else {
            assert!(msg.contains("formatter-error"));
        }
        assert!(!msg.contains("SECRET"));
        assert_eq!(a.live(), 0);
    }
    assert_eq!(count.get(), 2);
}

#[cfg(feature = "panic-api")]
struct TemporaryFormatter<'a>(&'a Cell<Option<bool>>);

#[cfg(feature = "panic-api")]
impl Display for TemporaryFormatter<'_> {
    fn fmt(&self, _f: &mut Formatter<'_>) -> fmt::Result {
        Err(fmt::Error)
    }
}

#[cfg(feature = "panic-api")]
impl Drop for TemporaryFormatter<'_> {
    fn drop(&mut self) {
        self.0.set(Some(panicking()));
    }
}

#[cfg(feature = "panic-api")]
#[test]
fn a_temporary_formatter_retires_before_panic_but_a_borrowed_domain_outlives_the_expression() {
    assert_eq!(
        checked_format!(in &allocator(); "{}", "literal").as_str(),
        "literal"
    );
    let state = Cell::new(None);
    let a = allocator();
    let result = catch_unwind(AssertUnwindSafe(|| {
        let _ = checked_format!(in &a; "{}", TemporaryFormatter(&state));
    }));
    assert!(result.is_err());
    assert_eq!(state.get(), Some(false));
}
