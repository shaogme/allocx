use allocx_bench::HostSystem;
use allocx_regex::{Mode, PrepareLimits, Regex, Scratch, SearchError, SearchInput, Work};
use core::mem::size_of;
use regex::Regex as Reference;

fn compile(pattern: &str) -> Regex<'static, HostSystem> {
    Regex::try_compile_in(pattern, &HostSystem, &HostSystem, Default::default())
        .expect("test pattern is bounded and valid")
}

#[test]
fn equally_long_programs_need_different_frontiers_and_fallbacks() {
    let split = compile("a|b");
    let plain = compile(&"x".repeat(split.stats().states() - 1));
    assert_eq!(plain.stats().states(), split.stats().states());
    let a = plain.scratch_layout(Mode::Captures).expect("layout");
    let b = split.scratch_layout(Mode::Captures).expect("layout");
    assert_eq!(a.pending_bytes(), 0);
    assert_eq!(b.pending_bytes(), size_of::<usize>());
    assert!(a.frontier_bytes() > b.frontier_bytes());
    for layout in [a, b] {
        assert_eq!(
            layout.requested_bytes(),
            layout.visited_bytes()
                + layout.pending_bytes()
                + layout.frontier_bytes()
                + layout.register_bytes()
        );
    }
    for (re, layout) in [(&split, a), (&plain, b)] {
        let mut scratch =
            Scratch::try_new_in(layout, &HostSystem, PrepareLimits::default()).expect("prepare");
        let mut w = Work::new(999);
        let mut out = [Some(77..89)];
        assert_eq!(
            re.try_captures("ab", &mut scratch, &mut w, &mut out),
            Err(SearchError::ScratchTooSmall)
        );
        assert_eq!(out, [Some(77..89)]);
        assert_eq!(w.remaining(), 999);
    }
}

#[test]
fn anchored_and_selective_injection_never_discards_older_threads_or_nullable_winners() {
    for ((p, t), (start, want)) in [
        (("^b|b", "ab"), (1, Some(1..2))),
        (("(?:^a|^b)", "ab"), (1, None)),
        (("(?:^ab|^a)", "ab"), (0, Some(0..2))),
        (("(?:^ab|^a)", "ax"), (0, Some(0..1))),
        (("^|a", "αa"), (0, Some(0..0))),
        (("(?:a?|🙂)", "🙂"), (0, Some(0..0))),
        (("🍀|🙂", "ë🪴🙂🍀"), (0, Some(6..10))),
        (("🙂a|🙂", "🙂🙂a"), (4, Some(4..9))),
        (("a*b|az", "aaaaz"), (0, Some(3..5))),
        (("a|$", "β"), (0, Some(2..2))),
    ] {
        let re = compile(p);
        let mut s = Scratch::try_new_in(
            re.scratch_layout(Mode::Span).expect("layout"),
            &HostSystem,
            PrepareLimits::default(),
        )
        .expect("prepare");
        assert_eq!(
            re.try_find_at(
                SearchInput::at(t, start),
                &mut s,
                &mut Work::new(usize::MAX)
            )
            .expect("search"),
            want,
            "{p} @ {t}"
        );
    }
}

#[test]
fn budgeted_long_filters_preserve_original_text_offsets_and_output_atomicity() {
    for ((p, tail), want) in [
        (("(a?)+z", "az"), true),
        (("(a?)+z", "a"), false),
        (("a|z", "a"), true),
    ] {
        let re = compile(p);
        let text = "界".repeat(128) + tail;
        let mut s = Scratch::try_new_in(
            re.scratch_layout(Mode::Captures).expect("layout"),
            &HostSystem,
            PrepareLimits::default(),
        )
        .expect("prepare");
        let marker = Some(998..999);
        let mut out = vec![marker.clone(); re.capture_count() + 1];
        assert_eq!(
            re.try_captures(&text, &mut s, &mut Work::new(5), &mut out),
            Err(SearchError::WorkLimit)
        );
        assert!(out.iter().all(|slot| *slot == marker));
        assert_eq!(
            re.try_captures(&text, &mut s, &mut Work::new(usize::MAX), &mut out),
            Ok(want)
        );
        assert_eq!(out.last(), Some(&marker));
        assert_eq!(out[0], want.then_some(384..384 + tail.len()));
    }
}

#[test]
fn exhausting_an_absolute_seed_does_not_examine_the_remaining_haystack() {
    let re = compile("^(ab|ax)z");
    let text = "x".repeat(8192);
    let mut scratch = Scratch::try_new_in(
        re.scratch_layout(Mode::Span).expect("layout"),
        &HostSystem,
        PrepareLimits::default(),
    )
    .expect("prepare");
    for start in [0, 1] {
        assert_eq!(
            re.try_find_at(
                SearchInput::at(&text, start),
                &mut scratch,
                &mut Work::new(2)
            ),
            Ok(None)
        );
    }
}

#[test]
fn prefilter_completion_checks_capacity_and_commits_output_only_after_payment() {
    let re = compile("(a?)z");
    let text = "x".repeat(300);
    let mut scratch = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures).expect("layout"),
        &HostSystem,
        PrepareLimits::default(),
    )
    .expect("prepare");
    let mut exists = Scratch::try_new_in(
        re.scratch_layout(Mode::Exists).expect("layout"),
        &HostSystem,
        PrepareLimits::default(),
    )
    .expect("prepare");
    let mut w = Work::new(0);
    let sentinel = Some(98..99);
    let mut out = [sentinel.clone(), sentinel.clone(), sentinel.clone()];
    assert_eq!(
        re.try_captures_at(SearchInput::at("é", 1), &mut exists, &mut w, &mut out),
        Err(SearchError::InvalidStart)
    );
    assert_eq!(
        re.try_captures(&text, &mut exists, &mut w, &mut out),
        Err(SearchError::ScratchTooSmall)
    );
    assert_eq!(
        re.try_captures(&text, &mut scratch, &mut w, &mut out[..1]),
        Err(SearchError::OutputTooSmall)
    );
    // The input proves a miss, but the capture prefix itself still costs work.
    assert_eq!(
        re.try_captures(&text, &mut scratch, &mut Work::new(301), &mut out),
        Err(SearchError::WorkLimit)
    );
    assert_eq!(out, [sentinel.clone(), sentinel.clone(), sentinel.clone()]);
    assert_eq!(
        re.try_captures(&text, &mut scratch, &mut Work::new(302), &mut out),
        Ok(false)
    );
    assert_eq!(out, [None, None, sentinel]);

    // No general hard refusal at low balances: a paid minimal match remains valid.
    let empty = compile("");
    assert_eq!(
        empty.try_find("", &mut scratch, &mut Work::new(2)),
        Err(SearchError::WorkLimit)
    );
    assert_eq!(
        empty.try_find("", &mut scratch, &mut Work::new(3)),
        Ok(Some(0..0))
    );
}

#[test]
fn alternation_fallback_may_already_have_been_visited_by_an_older_repetition() {
    // The a+ body can reach the right alternative again from an older
    // frontier seed, before another seed reaches the outer alternation.
    for (pattern, text) in [
        ("((?:x|a+))*b", "aaab"),
        ("((?:x|a+))*?b", "xaaab"),
        ("(x|(?:a+)*b)+c", "aaabxc"),
        ("((?:x|a+))*b|a", "aax"),
    ] {
        let re = compile(pattern);
        let oracle = Reference::new(pattern).expect("reference pattern");
        let mut scratch = Scratch::try_new_in(
            re.scratch_layout(Mode::Captures).expect("layout"),
            &HostSystem,
            PrepareLimits::default(),
        )
        .expect("prepare");
        let marker = Some(998..999);
        let mut out = vec![marker.clone(); re.capture_count() + 1];
        for start in 0..=text.len() {
            out.fill(marker.clone());
            let expected = oracle.captures_at(text, start);
            for budget in 0..512 {
                let result = re.try_captures_at(
                    SearchInput::at(text, start),
                    &mut scratch,
                    &mut Work::new(budget),
                    &mut out,
                );
                if let Ok(found) = result {
                    assert_eq!(found, expected.is_some());
                    break;
                }
                assert_eq!(result, Err(SearchError::WorkLimit));
                assert!(out.iter().all(|item| *item == marker));
            }
            // Force completion as well; WorkLimit above must leave reusable scratch.
            assert_eq!(
                re.try_captures_at(
                    SearchInput::at(text, start),
                    &mut scratch,
                    &mut Work::new(usize::MAX),
                    &mut out,
                ),
                Ok(expected.is_some())
            );
            for (i, item) in out[..re.capture_count()].iter().enumerate() {
                let wanted = expected.as_ref().and_then(|c| c.get(i)).map(|m| m.range());
                assert_eq!(*item, wanted, "{pattern:?} {text:?} @{start} group={i}");
            }
            assert_eq!(out.last(), Some(&marker));
        }
    }
}
