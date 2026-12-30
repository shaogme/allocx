use allocx_bench::HostSystem;
use allocx_regex::{CompileLimits, Mode, Regex, Scratch, SearchInput, Work};
use regex::Regex as Reference;
use std::{collections::BTreeSet, ops::Range};

fn words() -> Vec<String> {
    let mut words = vec![String::new()];
    for _ in 0..3 {
        let old = words.clone();
        for s in old {
            for c in ['a', 'b', 'é'] {
                words.push(format!("{s}{c}"));
            }
        }
    }
    words.sort();
    words.dedup();
    words
}

fn patterns() -> BTreeSet<String> {
    let mut all = BTreeSet::new();
    let mut seed = 0x972f_13a5u32;
    let atoms = ["a", "b", ".", "[ab]", "é", "(a?)", "(a|ab)", "()", "(ab|a)"];
    let quant = [
        "", "?", "*", "+", "??", "*?", "+?", "{0,2}", "{1,2}?", "{2,}", "{0}",
    ];
    for _ in 0..if cfg!(miri) { 6 } else { 300 } {
        let mut next = |n: usize| {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed as usize >> 8) % n
        };
        let a = atoms[next(atoms.len())];
        let b = atoms[next(atoms.len())];
        let q = quant[next(quant.len())];
        let r = quant[next(quant.len())];
        let expr = match next(4) {
            0 => format!("{a}{q}|{b}{r}"),
            1 => format!("(?:{a}{q}){r}{b}"),
            2 => format!("^({a}{q}{b}{r})$"),
            _ => format!("({a}{q}|{b}){r}"),
        };
        all.insert(expr);
    }
    all
}

#[test]
fn pinned_rust_regex_capture_and_span_differential() {
    let texts = words();
    for p in patterns() {
        let oracle = Reference::new(&p)
            .expect("fixture must satisfy its documented resource and syntax limits");
        let re = Regex::try_compile_in(&p, &HostSystem, &HostSystem, CompileLimits::default())
            .expect("fixture must satisfy its documented resource and syntax limits");
        let mut s = Scratch::try_new_in(
            re.scratch_layout(Mode::Captures)
                .expect("fixture must satisfy its documented resource and syntax limits"),
            &HostSystem,
            usize::MAX,
        )
        .expect("fixture must satisfy its documented resource and syntax limits");
        let mut got = vec![None; re.capture_count()];
        for t in texts.iter().take(if cfg!(miri) { 3 } else { usize::MAX }) {
            for start in t.char_indices().map(|x| x.0).chain([t.len()]) {
                let expected = oracle.captures_at(t, start);
                let mut w = Work::new(usize::MAX);
                let matched = re
                    .try_captures_at(SearchInput::at(t, start), &mut s, &mut w, &mut got)
                    .expect("fixture must satisfy its documented resource and syntax limits");
                assert_eq!(matched, expected.is_some(), "{p:?} {t:?} @{start}");
                for (i, r) in got.iter().enumerate() {
                    let want = expected.as_ref().and_then(|c| c.get(i)).map(|m| m.range());
                    assert_eq!(r, &want, "{p:?} {t:?} @{start} group {i}");
                }
                assert_eq!(
                    re.try_find_at(SearchInput::at(t, start), &mut s, &mut w)
                        .expect("fixture must satisfy its documented resource and syntax limits"),
                    got[0],
                    "{p} {t} @{start}"
                );
                if start == 0 {
                    assert_eq!(
                        re.try_is_match(t, &mut s, &mut w).expect(
                            "fixture must satisfy its documented resource and syntax limits"
                        ),
                        matched
                    );
                }
            }
        }
    }
}

// Independent bounded language: source-order branches of literal '?' or '*' runs.
// Enumerates path lengths, not states from the compiler under test.
fn branch(word: &[u8], a: u8, star: bool, lazy: bool, b: u8) -> Option<usize> {
    let limit = word
        .iter()
        .take_while(|&&w| w == a)
        .count()
        .min(if star { usize::MAX } else { 1 });
    for i in 0..=limit {
        let i = if lazy { i } else { limit - i };
        if word.get(i) == Some(&b) {
            return Some(i + 1);
        }
    }
    None
}

#[test]
fn independent_exhaustive_literal_branch_oracle() {
    for &a in b"ab" {
        for &b in b"ab" {
            for star in [false, true] {
                for lazy in [false, true] {
                    let p = format!(
                        "{}{}{}{}|{}",
                        a as char,
                        if star { "*" } else { "?" },
                        if lazy { "?" } else { "" },
                        b as char,
                        a as char
                    );
                    let re =
                        Regex::try_compile_in(&p, &HostSystem, &HostSystem, Default::default())
                            .expect(
                                "fixture must satisfy its documented resource and syntax limits",
                            );
                    let mut s = Scratch::try_new_in(
                        re.scratch_layout(Mode::Span).expect(
                            "fixture must satisfy its documented resource and syntax limits",
                        ),
                        &HostSystem,
                        usize::MAX,
                    )
                    .expect("fixture must satisfy its documented resource and syntax limits");
                    for t in words() {
                        let mut expected: Option<Range<usize>> = None;
                        for (start, _) in t.char_indices() {
                            let rest = &t.as_bytes()[start..];
                            if let Some(len) = branch(rest, a, star, lazy, b)
                                .or_else(|| (rest[0] == a).then_some(1))
                            {
                                expected = Some(start..start + len);
                                break;
                            }
                        }
                        assert_eq!(
                            re.try_find_at(
                                SearchInput::at(&t, 0),
                                &mut s,
                                &mut Work::new(usize::MAX)
                            )
                            .expect(
                                "fixture must satisfy its documented resource and syntax limits"
                            ),
                            expected,
                            "{p} {t}"
                        );
                    }
                }
            }
        }
    }
}
