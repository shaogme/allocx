# allocx-regex

A bounded UTF-8 regular expression compiler and ordered Thompson/Pike matcher for explicitly supplied allocx allocation domains. No global allocator, host regex backend, mandatory SIMD or recursion on user syntax. The engine is written independently; Typol 0.1.4 is a Boolean oracle and Rust regex 1.13.2 is a span/capture oracle **only in development**.

```rust
use allocx_core::Release;
use allocx_regex::{CompileLimits, Mode, Regex, Scratch, SearchInput, Work};

fn example<A: Release>(a: &A) {
    let re = Regex::try_compile_in("(?P<id>[a-z]+?)[0-9]+", a, a, CompileLimits::default()).unwrap();
    let layout = re.scratch_layout(Mode::Captures).unwrap();
    let mut scratch = Scratch::try_new_in(layout, a, 65536).unwrap();
    let mut out = [None, None];
    assert_eq!(re.try_captures_at(SearchInput::at("🙂ab42!", 0), &mut scratch,
                                 &mut Work::new(65536), &mut out), Ok(true));
    assert_eq!(out, [Some(4..8), Some(4..6)]);
}
```

Choose Exists if only a predicate is needed; Span adds one start register; Captures prepares registers for all groups. A larger workspace may serve a smaller compatible program. Capture errors leave all output slots untouched. The caller can inspect capture_index, capture_count, stats and requested scratch bytes before admitting work. Syntax spans, offsets and starting positions are byte offsets; the start must be a scalar boundary. The iterator emits adjacent terminal empty matches and charges one shared work budget.

Do not infer changes to the allocator's residency or CPU time from a logical byte or operation limit. For full grammar, failure, priority and complexity contracts see [status](../../docs/status/allocx-regex.md) and [resource proof](../../docs/safety/regex.md).
