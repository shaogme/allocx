use allocx_bench::HostSystem;
use allocx_regex::{
    CompileError, CompileLimits, Mode, PrepareLimits, Regex, Scratch, SearchError, SearchInput,
    Work,
};
use allocx_testkit::GrantRecorder;

#[test]
fn per_reader_admission_is_optional_mode_specific_and_inclusive() {
    let d = GrantRecorder::<_, 64>::new(HostSystem);
    let source = "((a+)|(b+)){2,5}";
    let base =
        Regex::try_compile_in(source, &d, &d, CompileLimits::default()).expect("compile baseline");
    let exists = base
        .scratch_layout(Mode::Exists)
        .expect("exists geometry")
        .requested_bytes();
    let captures = base
        .scratch_layout(Mode::Captures)
        .expect("captures geometry")
        .requested_bytes();
    assert!(exists < captures);
    drop(base);
    for n in [captures - 1, captures, captures + 1] {
        let candidate = Regex::try_compile_in(
            source,
            &d,
            &d,
            CompileLimits::default().require_scratch(Mode::Captures, n),
        );
        if n < captures {
            assert!(
                matches!(candidate, Err(CompileError::ScratchLimit { mode: Mode::Captures, requested_bytes, max_bytes }) if requested_bytes == captures && max_bytes == n)
            );
        } else {
            assert!(candidate.is_ok());
        }
        drop(candidate);
        assert_eq!((d.live(), d.mismatches()), (0, 0));
    }
    assert!(
        Regex::try_compile_in(
            source,
            &d,
            &d,
            CompileLimits::default().require_scratch(Mode::Exists, exists)
        )
        .is_ok()
    );
    assert_eq!(PrepareLimits::default().max_bytes(), 64 << 20);
    assert_eq!((d.live(), d.mismatches()), (0, 0));
}

#[test]
fn cursor_retries_from_the_uncommitted_start_without_refunding_work() {
    let re = Regex::try_compile_in(
        "(?<x>a*)",
        &HostSystem,
        &HostSystem,
        CompileLimits::default(),
    )
    .expect("compile");
    let mut s = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures).expect("geometry"),
        &HostSystem,
        PrepareLimits::default(),
    )
    .expect("scratch");
    let mut c = re.find_cursor(SearchInput::at("a🙂", 0)).expect("cursor");
    let mut w = Work::new(1);
    let mut out = [Some(20..23), Some(30..35), Some(1..7)];
    assert_eq!(
        c.next_into(&mut s, &mut w, &mut out),
        Err(SearchError::WorkLimit)
    );
    assert_eq!(out, [Some(20..23), Some(30..35), Some(1..7)]);
    assert_eq!(c.next_start(), Some(0));
    assert_eq!(w.remaining(), 0);
    assert!(w.try_replenish(30_000));
    assert_eq!(c.next_into(&mut s, &mut w, &mut out), Ok(Some(0..1)));
    assert_eq!(out, [Some(0..1), Some(0..1), Some(1..7)]);
    assert_eq!(c.step(&mut s, &mut w), Ok(Some(1..1)));
    assert_eq!(c.next_into(&mut s, &mut w, &mut out), Ok(Some(5..5)));
    assert_eq!(out, [Some(5..5), Some(5..5), Some(1..7)]);
    assert_eq!(c.next_start(), None);
    let last = w.remaining();
    assert_eq!(c.next_into(&mut s, &mut w, &mut out), Ok(None));
    assert_eq!(w.remaining(), last);
    assert!(!w.try_replenish(usize::MAX));
    assert_eq!(w.remaining(), last);
}

#[test]
fn zero_start_entry_points_share_semantics_and_misses_only_clear_the_prefix() {
    let re = Regex::try_compile_in("^(x)$", &HostSystem, &HostSystem, CompileLimits::default())
        .expect("compile");
    let mut s = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures).expect("geometry"),
        &HostSystem,
        PrepareLimits::default(),
    )
    .expect("scratch");
    let mut w = Work::new(4000);
    assert!(matches!(
        re.find_cursor(SearchInput::at("🙂", 2)),
        Err(SearchError::InvalidStart)
    ));
    assert_eq!(
        re.try_is_match_at(SearchInput::at("yx", 1), &mut s, &mut w),
        Ok(false)
    );
    assert_eq!(re.try_find("x", &mut s, &mut w), Ok(Some(0..1)));
    let mut out = [None, None, Some(8..10)];
    assert_eq!(re.try_captures("x", &mut s, &mut w, &mut out), Ok(true));
    let mut c = re.find_cursor(SearchInput::at("y", 0)).expect("cursor");
    assert_eq!(
        c.next_into(&mut s, &mut w, &mut out[..1]),
        Err(SearchError::OutputTooSmall)
    );
    assert_eq!(c.next_start(), Some(0));
    assert_eq!(c.next_into(&mut s, &mut w, &mut out), Ok(None));
    assert_eq!(out, [None, None, Some(8..10)]);
    assert_eq!(c.next_start(), None);
}

#[test]
fn errors_identify_the_stage_without_echoing_the_pattern() {
    use allocx_regex::{CompileError, Fault, Limit, PrepareError};
    use core::error::Error;
    let e = CompileError::Syntax(Fault::DuplicateName, 7..10);
    assert!(e.to_string().contains("duplicate capture name"));
    assert!(e.to_string().contains("7..10"));
    assert!(
        CompileError::Limit(Limit::States)
            .to_string()
            .contains("States")
    );
    assert!(PrepareError::Limit.to_string().contains("per-reader"));
    assert!(SearchError::InvalidStart.to_string().contains("UTF-8"));
    assert!(e.source().is_none());
}
