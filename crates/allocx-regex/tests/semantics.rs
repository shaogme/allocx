use allocx_bench::HostSystem;
use allocx_regex::{
    CompileError, CompileLimits, Fault, Limit, Mode, Regex, Scratch, SearchError, SearchInput, Work,
};
use std::ops::Range;

fn captures(p: &str, t: &str, start: usize) -> Vec<Option<Range<usize>>> {
    let re = Regex::try_compile_in(p, &HostSystem, &HostSystem, CompileLimits::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let mut s = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures)
            .expect("fixture must satisfy its documented resource and syntax limits"),
        &HostSystem,
        usize::MAX,
    )
    .expect("fixture must satisfy its documented resource and syntax limits");
    let mut out = vec![None; re.capture_count()];
    let mut work = Work::new(usize::MAX);
    let yes = re
        .try_captures_at(SearchInput::at(t, start), &mut s, &mut work, &mut out)
        .expect("fixture must satisfy its documented resource and syntax limits");
    assert_eq!(yes, out[0].is_some());
    assert_eq!(
        out[0],
        re.try_find_at(SearchInput::at(t, start), &mut s, &mut work)
            .expect("fixture must satisfy its documented resource and syntax limits")
    );
    if start == 0 {
        assert_eq!(
            yes,
            re.try_is_match(t, &mut s, &mut work)
                .expect("fixture must satisfy its documented resource and syntax limits")
        );
    }
    out
}

#[test]
fn documented_priorities() {
    for ((p, t), want) in [
        (("a|aa", "aa"), 0..1),
        (("aa|a", "aa"), 0..2),
        (("aa|a", "a!"), 0..1),
        (("a+?", "aaa"), 0..1),
        (("a+", "aaa"), 0..3),
        (("🙂", "甲🙂b"), 3..7),
        (("^$", ""), 0..0),
        ((".", "\n\r"), 1..2),
        (("a*", "z"), 0..0),
    ] {
        assert_eq!(captures(p, t, 0)[0], Some(want), "{p:?} {t:?}");
    }
    assert_eq!(captures("^(a)?()$", "", 0), [Some(0..0), None, Some(0..0)]);
    assert_eq!(captures("^b", "ab", 1), [None]);
    assert_eq!(captures("(a?)*", "", 0), [Some(0..0), Some(0..0)]);
    assert_eq!(captures("a$", "a\n", 0), [None]);
}

#[test]
fn classes_and_names() {
    for ((p, t), found) in [
        ((r"\s", "\u{b}"), true),
        ((r"\d", "９"), false),
        ((r"\W", "界"), true),
        (("[\u{d7ff}-\u{e000}]", "\u{e000}"), true),
        ((r"[^\D]", "7"), true),
        ((r"[\D_]", "7"), false),
        ((r"[\W\w]", "🙂"), true),
    ] {
        assert_eq!(captures(p, t, 0)[0].is_some(), found, "{p} {t}");
    }
    let re = Regex::try_compile_in(
        "(?P<a>a)(?:b)(?P<c>c)",
        &HostSystem,
        &HostSystem,
        Default::default(),
    )
    .expect("fixture must satisfy its documented resource and syntax limits");
    assert_eq!(re.capture_count(), 3);
    assert_eq!(re.capture_index("c"), Some(2));
    assert_eq!(re.capture_index("b"), None);
    for (p, f) in [
        ("x|", Fault::EmptyBranch),
        ("|x", Fault::EmptyBranch),
        ("(a", Fault::UnclosedGroup),
        ("a)", Fault::UnmatchedGroup),
        ("a{3,2}", Fault::BadRepeat),
        ("^*", Fault::QuantifiedAssertion),
        ("[z-a]", Fault::InvalidRange),
        ("(?P<a>x)(?P<a>y)", Fault::DuplicateName),
    ] {
        assert!(
            matches!(Regex::try_compile_in(p,&HostSystem,&HostSystem,Default::default()),Err(CompileError::Syntax(e,_)) if e==f),
            "{p}"
        );
    }
    for p in [r"\p{L}", r"(x)\1", r"(?=x)", "[a&&b]", "[a--b]"] {
        assert!(
            matches!(
                Regex::try_compile_in(p, &HostSystem, &HostSystem, Default::default()),
                Err(CompileError::Unsupported(_))
            ),
            "{p}"
        );
    }
}

#[test]
fn iterator_progress_and_reusable_errors() {
    let re = Regex::try_compile_in("a*", &HostSystem, &HostSystem, Default::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    let mut s = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures)
            .expect("fixture must satisfy its documented resource and syntax limits"),
        &HostSystem,
        usize::MAX,
    )
    .expect("fixture must satisfy its documented resource and syntax limits");
    let mut work = Work::new(usize::MAX);
    assert_eq!(
        re.try_find_iter("a🙂", &mut s, &mut work)
            .collect::<Result<Vec<_>, _>>()
            .expect("fixture must satisfy its documented resource and syntax limits"),
        [0..1, 1..1, 5..5]
    );
    let mut zero = Work::new(0);
    let mut it = re.try_find_iter("abc", &mut s, &mut zero);
    assert_eq!(it.next(), Some(Err(SearchError::WorkLimit)));
    assert_eq!(it.next(), None);
    for i in [1, 5, usize::MAX] {
        assert_eq!(
            re.try_find_at(SearchInput::at("🙂", i), &mut s, &mut work),
            Err(SearchError::InvalidStart)
        );
    }
}

#[test]
fn structural_limits_do_not_depend_on_usable_space() {
    let t = Regex::try_compile_in("[α-ω]{16}", &HostSystem, &HostSystem, Default::default())
        .expect("fixture must satisfy its documented resource and syntax limits");
    assert_eq!(
        (
            (t.stats().classes(), t.stats().ranges()),
            t.stats().states()
        ),
        ((1, 1), 17)
    );
    for ((p, limit), threshold) in [
        (("abc", Limit::PatternBytes), 3),
        (("((x))", Limit::Depth), 2),
        (("ab", Limit::Nodes), 3),
        (("a{4}", Limit::States), 5),
        (("[a-cx]", Limit::Ranges), 2),
        (("x{4}", Limit::Repeat), 4),
        (("(x)(y)", Limit::Groups), 2),
        (("(?P<abc>x)", Limit::NameBytes), 3),
    ] {
        for n in [threshold - 1, threshold, threshold + 1] {
            let res = Regex::try_compile_in(
                p,
                &HostSystem,
                &HostSystem,
                CompileLimits::default().with(limit, n),
            );
            assert_eq!(res.is_ok(), n >= threshold, "{limit:?} {n}");
        }
    }
}
