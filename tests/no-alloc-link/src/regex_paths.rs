use allocx::{
    core::Release,
    regex::{CompileLimits, Mode, Regex, Scratch, SearchInput, Work},
};

pub fn exercise<A: Release>(domain: &A) -> bool {
    let Ok(program) =
        Regex::try_compile_in("(?P<part>ab|a)+", domain, domain, CompileLimits::default())
    else {
        return false;
    };
    let Ok(layout) = program.scratch_layout(Mode::Captures) else {
        return false;
    };
    let Ok(mut scratch) = Scratch::try_new_in(layout, domain, 4096) else {
        return false;
    };
    let mut out = [None, None];
    program.try_captures_at(
        SearchInput::at("zab", 0),
        &mut scratch,
        &mut Work::new(1024),
        &mut out,
    ) == Ok(true)
        && out == [Some(1..3), Some(1..3)]
}
