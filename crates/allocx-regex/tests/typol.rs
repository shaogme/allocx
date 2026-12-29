use allocx_bench::HostSystem;
use allocx_regex::{Mode, Regex, Scratch, Work};
use typol_core::RegexExecutionBudget;
use typol_regex::{RegexCompiler, RegexLimits, RegexScratch, opeo::ErrSlot};

#[test]
fn published_typol_boolean_oracle() {
    let l = RegexLimits::default();
    let budget = ErrSlot::new()
        .call(|out| RegexExecutionBudget::new(64 << 20, 64 << 20, 64 << 20, out))
        .expect("fixture must satisfy its documented resource and syntax limits");
    for pattern in [
        "",
        "^$",
        "(ab|c)d",
        "^a.*b$",
        "[^a-c]+",
        "[ab]{1,3}",
        r"\s\w",
        r"\D",
        "(a?)*",
        "🙂+",
        "[^α-ω]",
    ] {
        let reference = ErrSlot::new()
            .call(|out| RegexCompiler::compile(pattern, &l, &budget, out))
            .expect("fixture must satisfy its documented resource and syntax limits");
        let mut rs = ErrSlot::new()
            .call(|out| RegexScratch::new(&reference, &l, &budget, out))
            .expect("fixture must satisfy its documented resource and syntax limits");
        let regex = Regex::try_compile_in(pattern, &HostSystem, &HostSystem, Default::default())
            .expect("fixture must satisfy its documented resource and syntax limits");
        let mut scratch = Scratch::try_new_in(
            regex
                .scratch_layout(Mode::Exists)
                .expect("fixture must satisfy its documented resource and syntax limits"),
            &HostSystem,
            usize::MAX,
        )
        .expect("fixture must satisfy its documented resource and syntax limits");
        for input in [
            "", "a", "abc", "xabdy", "cd", "\r\n", " a", "9", "β", "🙂🙂", "🟢α",
        ] {
            let expected = ErrSlot::new()
                .call(|out| reference.is_match(input, &mut rs, &budget, out))
                .expect("fixture must satisfy its documented resource and syntax limits");
            let found = regex
                .try_is_match(input, &mut scratch, &mut Work::new(usize::MAX))
                .expect("fixture must satisfy its documented resource and syntax limits");
            assert_eq!(found, expected, "{pattern} {input:?}");
        }
    }
}
