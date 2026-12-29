use allocx_bench::HostSystem;
use allocx_regex::{CompileError, CompileLimits, Fault, Limit, Regex};
use std::ops::Range;

fn compile(p: &str, limits: CompileLimits) -> Result<Regex<'static, HostSystem>, CompileError> {
    Regex::try_compile_in(p, &HostSystem, &HostSystem, limits)
}

fn assert_syntax(p: &str, fault: Fault, span: Range<usize>) {
    assert!(
        matches!(compile(p,CompileLimits::default()),Err(CompileError::Syntax(f,s)) if f == fault && s == span),
        "{p}"
    );
}

#[test]
fn decimal_syntax_is_checked_before_numeric_limits() {
    // Exact and range spellings agree at the inclusive limit, but a trailing
    // comma (unbounded) is not an alias for exact. A reversed range is bad
    // syntax even when its lower bound also exceeds this user's cap.
    let limit = CompileLimits::default().with(Limit::Repeat, 3);
    for (p, states) in [("x{003}", 4), ("x{03,0003}", 4), ("x{003,}", 5)] {
        assert_eq!(
            compile(p, limit)
                .expect("legal counted form")
                .stats()
                .states(),
            states
        );
    }
    assert!(matches!(
        compile("x{0004}", limit),
        Err(CompileError::Limit(Limit::Repeat))
    ));
    assert!(matches!(
        compile("x{0004,03}", limit),
        Err(CompileError::Syntax(Fault::BadRepeat, _))
    ));
    let huge = "9".repeat(30);
    for p in [
        "a{5000000000}".to_owned(),
        format!("a{{{huge}}}"),
        format!("a{{0{huge},{huge}}}"),
    ] {
        assert!(matches!(
            compile(&p, Default::default()),
            Err(CompileError::Limit(Limit::Repeat))
        ));
    }
    for p in [
        format!("a{{{huge},x"),
        format!("a{{{huge},2}}"),
        format!("a{{1{huge},{huge}}}"),
    ] {
        assert!(matches!(
            compile(&p, Default::default()),
            Err(CompileError::Syntax(Fault::BadRepeat, _))
        ));
    }
    assert_eq!(
        compile("a{000,000}", Default::default())
            .expect("zero repeat")
            .stats()
            .states(),
        1
    );
}

#[test]
fn live_states_are_counted_after_multiplication_by_zero() {
    let dead = "(?<gone>((([ab]{4096}){4096}){4096}){4096}){0}";
    let re =
        compile(dead, CompileLimits::default().with(Limit::States, 1)).expect("dead subprogram");
    assert_eq!(re.stats().states(), 1);
    assert_eq!((re.stats().classes(), re.stats().ranges()), (0, 0));
    assert_eq!(re.stats().source_classes(), 1);
    assert_eq!(re.capture_index("gone"), Some(1));
    assert_eq!(re.capture_count(), 5);
    assert_eq!(re.stats().requested_bytes(), 12 + 8 + 4);
    assert!(matches!(
        compile(&dead[..dead.len() - 3], Default::default()),
        Err(CompileError::Limit(Limit::States))
    ));
    assert!(matches!(
        compile("(?<a>x)(?<a>y){0}", Default::default()),
        Err(CompileError::Syntax(Fault::DuplicateName, _))
    ));
    assert!(matches!(
        compile("(?:[z-a]){0}", Default::default()),
        Err(CompileError::Syntax(Fault::InvalidRange, _))
    ));
    assert_eq!(
        compile("", CompileLimits::default().with(Limit::States, 1))
            .expect("one Match")
            .stats()
            .states(),
        1
    );
    assert!(matches!(
        compile("", CompileLimits::default().with(Limit::States, 0)),
        Err(CompileError::Limit(Limit::States))
    ));
}

#[test]
fn compact_names_are_sorted_but_keep_source_group_numbers() {
    let re = compile("(?P<zz>a)()(?<a>b)(?<Z>c)", Default::default()).expect("named captures");
    assert_eq!(
        re.capture_names().collect::<Vec<_>>(),
        vec![None, Some("zz"), None, Some("a"), Some("Z")]
    );
    assert_eq!(re.group_name(44), None);
    assert_eq!(re.capture_index("Z"), Some(4));
    assert_eq!(re.capture_index("z"), None);
    assert_syntax("(?<z>x)(?<z>y)", Fault::DuplicateName, 10..11);
}

#[test]
fn error_spans_cover_the_offending_lexical_unit() {
    for (p, span) in [
        ("[é&&x]", 3..5),
        ("[~~]", 1..3),
        ("[é--x]", 3..5),
        ("[x[a]", 2..3),
        (r"[é\p]", 3..5),
        ("(?<=a)", 0..4),
        ("(?<!a)", 0..4),
    ] {
        assert!(
            matches!(compile(p,Default::default()),Err(CompileError::Unsupported(s)) if s==span),
            "{p}"
        );
    }
    assert_syntax("(é|)", Fault::EmptyBranch, 3..4);
    assert_syntax("é|", Fault::EmptyBranch, 2..3);
    assert_syntax("x}", Fault::BadRepeat, 1..2);
    assert_syntax(r"\xQ", Fault::BadEscape, 0..3);
    assert_syntax(r"\u{d800}", Fault::BadEscape, 0..8);
    assert_syntax(r"\u{110000}", Fault::BadEscape, 0..10);
}

#[test]
fn common_class_payloads_reused_and_only_live_storage_published() {
    let re = compile(r"\d(?:[a-z]\s){0}[0-9]\d", Default::default())
        .expect("dead and equivalent classes");
    // Rollback invalidates all cache handles, including the earlier safe one. Physical
    // reuse is bounded, never a semantic promise across an invalidation or eviction.
    assert!(re.stats().ranges() <= 2);
    assert_eq!(re.stats().source_classes(), 5);
    let re = compile(
        r"\d[0-9]\d",
        CompileLimits::default().with(Limit::Ranges, 1),
    )
    .expect("one physical range");
    assert_eq!((re.stats().classes(), re.stats().ranges()), (1, 1));
    let mut p = String::from("[");
    let n = if cfg!(miri) { 48 } else { 4000 };
    for c in (0..n).rev() {
        p.push(char::from_u32(0x1000 + c).expect("fixture uses scalar values"));
    }
    p.push(']');
    let re = compile(
        &p,
        CompileLimits::default().with(Limit::CompileWork, n as usize * 80),
    )
    .expect("bounded worst-case sort");
    assert_eq!(re.stats().ranges(), 1);
}

#[test]
fn scalar_escapes_and_empty_class_are_not_byte_or_epsilon_matches() {
    use allocx_regex::{Mode, Scratch, Work};
    for ((pattern, text), want) in [
        ((r"^\xFF$", "ÿ"), true),
        ((r"^[\x7f-\u{e000}]$", "\u{e000}"), true),
        ((r"^[\x7f-\u{e000}]$", "\u{d7ff}"), true),
        ((r"^\u{1F642}$", "🙂"), true),
        ((r"[^\D\d]", ""), false),
        ((r"[^\D\d]", "x"), false),
        (("", ""), true),
        ((r"^[^\d\d\D]$", "5"), false),
    ] {
        let re = compile(pattern, Default::default()).expect("scalar pattern");
        let mut s = Scratch::try_new_in(
            re.scratch_layout(Mode::Exists).expect("layout"),
            &HostSystem,
            usize::MAX,
        )
        .expect("scratch");
        assert_eq!(
            re.try_is_match(text, &mut s, &mut Work::new(usize::MAX))
                .expect("match"),
            want,
            "{pattern:?} {text:?}"
        );
    }
    let re = compile(r"[^\D\d]{0}[^\D\d]{3}", Default::default()).expect("live empty class");
    assert_eq!(re.stats().source_classes(), 2);
    assert_eq!((re.stats().classes(), re.stats().ranges()), (1, 0));
    assert_eq!(re.stats().states(), 4);
}
