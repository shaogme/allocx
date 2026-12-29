# allocx-regex

A bounded UTF-8 regular expression compiler and ordered Thompson/Pike matcher for explicitly supplied allocx allocation domains. No global allocator, host regex backend, mandatory SIMD or recursion on user syntax. The engine is written independently; Typol 0.1.4 is a Boolean oracle and Rust regex 1.13.2 is a span/capture oracle **only in development**.

```rust
use allocx_core::Release;
use allocx_regex::{CompileLimits, Mode, PrepareLimits, Regex, Scratch, SearchInput, Work};

fn example<A: Release>(a: &A) {
    let admission = CompileLimits::default().require_scratch(Mode::Captures, 65_536);
    let re = Regex::try_compile_in("(?<id>[a-z]+?)[0-9]+", a, a, admission).unwrap();
    let layout = re.scratch_layout(Mode::Captures).unwrap();
    let mut scratch = Scratch::try_new_in(layout, a, PrepareLimits::with_max_bytes(65_536)).unwrap();
    let mut out = [None, None];
    assert_eq!(re.try_captures_at(SearchInput::at("🙂ab42!", 0), &mut scratch,
                                 &mut Work::new(65536), &mut out), Ok(true));
    assert_eq!(out, [Some(4..8), Some(4..6)]);
}
```

A compile-time reader admission is optional. It checks the inclusive byte limit, not the future availability of any allocator. `PrepareLimits::default()` caps each reader at 64 MiB; pass an explicit limit to choose another ceiling. Prepare errors distinguish an unrepresentable layout, a policy refusal and an allocator failure.

Choose Exists if only a predicate is needed; Span adds one start register; Captures prepares registers for all groups. A workspace can serve another program when its mode, state count, consumer count, split count and row width each suffice. Capture errors leave all output slots untouched. The caller can inspect capture_index, capture_count, stats and requested scratch bytes before admitting work. Syntax spans, offsets and starting positions are byte offsets; the start must be a scalar boundary. The fused iterator emits adjacent terminal empty matches and stops after its first error. For retriable enumeration bind a `FindCursor` using `re.find_cursor(SearchInput::at(text, start))`: `step` returns a span, `next_into` writes captures. On error neither advances; replenish work explicitly and retry from the uncommitted start, not the middle of a VM step. Earlier charges are not refunded.

Migration: replace `try_find_at(text, n, scratch, work)` with `try_find_at(SearchInput::at(text, n), scratch, work)`. The `try_is_match`, `try_find` and `try_captures` forms start at zero; all three `*_at` variants use the original text and absolute offsets. An unescaped standalone `}` is now a syntax error; escape it for a literal.

Do not infer changes to the allocator's residency or CPU time from a logical byte or operation limit. For full grammar, failure, priority and complexity contracts see [status](../../docs/status/allocx-regex.md) and [resource proof](../../docs/safety/regex.md).
