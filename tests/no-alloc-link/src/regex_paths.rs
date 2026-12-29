use allocx::{
    core::Release,
    regex::{CompileLimits, Mode, PrepareLimits, Regex, Scratch, SearchError, SearchInput, Work},
};

pub fn exercise<A: Release>(domain: &A) -> bool {
    let limit = PrepareLimits::with_max_bytes(4096);
    let compile = CompileLimits::default().require_scratch(Mode::Captures, limit.max_bytes());
    let Ok(program) = Regex::try_compile_in("(?<part>ab|a)+", domain, domain, compile) else {
        return false;
    };
    let Ok(layout) = program.scratch_layout(Mode::Captures) else {
        return false;
    };
    let Ok(mut scratch) = Scratch::try_new_in(layout, domain, limit) else {
        return false;
    };
    let Ok(mut cursor) = program.find_cursor(SearchInput::at("zab", 0)) else {
        return false;
    };
    let mut out = [None, None];
    let mut work = Work::new(0);
    cursor.next_into(&mut scratch, &mut work, &mut out) == Err(SearchError::WorkLimit)
        && cursor.next_start() == Some(0)
        && out == [None, None]
        && work.try_replenish(1024)
        && cursor.next_into(&mut scratch, &mut work, &mut out) == Ok(Some(1..3))
        && out == [Some(1..3), Some(1..3)]
        && program.try_captures_at(
            SearchInput::at("none", 0),
            &mut scratch,
            &mut work,
            &mut out,
        ) == Ok(false)
        && out == [None, None]
}
