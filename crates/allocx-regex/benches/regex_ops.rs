use allocx_bench::{
    BenchConfig, Comparison, Datum, Failure, HostSystem, Observation, Output, Stage, Workload,
    pin_current_worker,
};
use allocx_regex::{CompileLimits, Mode, Regex, Scratch, SearchError, SearchInput, Work};
use allocx_testkit::{InspectStatsExt, ModelAllocator, ModelConfig};
use regex::{CaptureLocations, Regex as Reference};
use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    ops::Range,
};

#[derive(Copy, Clone)]
enum Op {
    Compile,
    Prepare,
    Exists,
    Span,
    Capture,
    Space,
    Failure,
}

struct Case {
    id: &'static str,
    pattern: &'static str,
    body: &'static str,
    op: Op,
}

impl Case {
    const fn new(id: &'static str, pattern: &'static str, body: &'static str, op: Op) -> Self {
        Self {
            id,
            pattern,
            body,
            op,
        }
    }

    fn lane(&self) -> Stage {
        match self.op {
            Op::Space => Stage::Space,
            Op::Failure => Stage::Failure,
            _ => Stage::Timing,
        }
    }
}

fn cases() -> [Case; 14] {
    [
        Case::new(
            "regex.compile",
            "(?P<key>[a-xα-ω]{2,8})[0-9]+",
            "id85",
            Op::Compile,
        ),
        Case::new(
            "regex.prepare",
            "(?P<key>[a-xα-ω]{2,8})[0-9]+",
            "id85",
            Op::Prepare,
        ),
        Case::new("regex.short", "[a-z]+[0-9]+", "ab792", Op::Exists),
        Case::new("regex.miss", "(abc|bbc)+z", "abbc", Op::Exists),
        Case::new("regex.dense", "(a|aa|aaa|aaaa)+z", "aa", Op::Span),
        Case::new("regex.class", "[a-cg-kp-tα-ω🙂-🙃]{16}", "gα", Op::Span),
        Case::new("regex.capture", "(?P<a>α+)(🙂)?", "zαα🙂", Op::Capture),
        Case::new("regex.empty", "(x?)*?", "α", Op::Span),
        Case::new("regex.anchor-miss", "^(alpha|alps)+z", "α", Op::Span),
        Case::new("regex.literal-late", "xyz", "α", Op::Span),
        Case::new("regex.literal-miss", "xyz", "α", Op::Span),
        Case::new(
            "regex.capture-branches",
            "(?P<choice>(a)|(aa)|(aaa)|(aaaa))+z",
            "a",
            Op::Capture,
        ),
        Case::new("regex.geometry", "(?P<r>[a-dα-ω]{16})", "", Op::Space),
        Case::new("regex.budget", "a+", "aaaa", Op::Failure),
    ]
}

fn digest<'a>(ranges: impl Iterator<Item = Option<Range<usize>>> + 'a) -> u64 {
    ranges.fold(17u64, |h, r| {
        h.wrapping_mul(65537)
            .wrapping_add(r.map_or(1, |r| 3 + (r.start as u64) * 31 + (r.end as u64) * 71))
    })
}

fn datum(digest: u64) -> Datum {
    Datum {
        digest,
        units_per_iter: 1,
    }
}

struct Direct {
    program: Regex<'static, HostSystem>,
    scratch: Scratch<'static, HostSystem>,
    out: Vec<Option<Range<usize>>>,
}

impl Direct {
    fn new(c: &Case) -> Self {
        let program = Regex::try_compile_in(
            c.pattern,
            &HostSystem,
            &HostSystem,
            CompileLimits::default(),
        )
        .expect("fixture must satisfy its documented resource and syntax limits");
        let mode = match c.op {
            Op::Exists => Mode::Exists,
            Op::Span => Mode::Span,
            _ => Mode::Captures,
        };
        let out = vec![None; program.capture_count()];
        let scratch = Scratch::try_new_in(
            program
                .scratch_layout(mode)
                .expect("fixture must satisfy its documented resource and syntax limits"),
            &HostSystem,
            usize::MAX,
        )
        .expect("fixture must satisfy its documented resource and syntax limits");
        Self {
            program,
            scratch,
            out,
        }
    }

    fn once(&mut self, c: &Case, text: &str) -> u64 {
        let mut w = Work::new(usize::MAX);
        match c.op {
            Op::Compile => {
                let re = Regex::try_compile_in(
                    black_box(c.pattern),
                    &HostSystem,
                    &HostSystem,
                    Default::default(),
                )
                .expect("fixture must satisfy its documented resource and syntax limits");
                black_box(&re);
                re.stats().states() as u64
            }
            Op::Prepare => {
                let s = Scratch::try_new_in(
                    self.program
                        .scratch_layout(Mode::Captures)
                        .expect("fixture must satisfy its documented resource and syntax limits"),
                    &HostSystem,
                    usize::MAX,
                )
                .expect("fixture must satisfy its documented resource and syntax limits");
                black_box(&s);
                s.layout().requested_bytes() as u64
            }
            Op::Exists => u64::from(
                self.program
                    .try_is_match(text, &mut self.scratch, &mut w)
                    .expect("fixture must satisfy its documented resource and syntax limits"),
            ),
            Op::Span => digest(
                [self
                    .program
                    .try_find_at(SearchInput::at(text, 0), &mut self.scratch, &mut w)
                    .expect("fixture must satisfy its documented resource and syntax limits")]
                .into_iter(),
            ),
            Op::Capture => {
                self.program
                    .try_captures_at(
                        SearchInput::at(text, 0),
                        &mut self.scratch,
                        &mut w,
                        &mut self.out,
                    )
                    .expect("fixture must satisfy its documented resource and syntax limits");
                digest(self.out.iter().cloned())
            }
            Op::Space => self.program.stats().requested_bytes() as u64,
            Op::Failure => {
                let expected = self
                    .program
                    .try_find_at(SearchInput::at(text, 0), &mut self.scratch, &mut w)
                    .expect("fixture must satisfy its documented resource and syntax limits");
                let used = usize::MAX - w.remaining();
                let result = self.program.try_find_at(
                    SearchInput::at(text, 0),
                    &mut self.scratch,
                    &mut Work::new(used - 1),
                );
                assert_eq!(result, Err(SearchError::WorkLimit));
                assert!(expected.is_some());
                used as u64
            }
        }
    }
}

struct Oracle {
    re: Reference,
    loc: CaptureLocations,
}

impl Oracle {
    fn new(pattern: &str) -> Self {
        let re = Reference::new(pattern)
            .expect("fixture must satisfy its documented resource and syntax limits");
        let loc = re.capture_locations();
        Self { re, loc }
    }

    fn once(&mut self, op: Op, text: &str) -> u64 {
        match op {
            Op::Exists => u64::from(self.re.is_match(text)),
            Op::Span => digest([self.re.find(text).map(|m| m.range())].into_iter()),
            Op::Capture => {
                self.re.captures_read(&mut self.loc, text);
                digest((0..self.loc.len()).map(|i| self.loc.get(i).map(|(a, b)| a..b)))
            }
            _ => panic!("this case has no semantic timing comparator"),
        }
    }
}

// A separate fixed model counts *simultaneously live requests*, not RSS.
fn audit_domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 1 << 20,
        max_alignment: 64,
        max_metadata_records: 96,
    })
    .expect("fixed audit model")
}

struct PhasePeaks {
    compile: usize,
    lifecycle: usize,
    temporary: usize,
    program: usize,
}

fn phase_peaks(c: &Case) -> PhasePeaks {
    let domain = audit_domain();
    let re = Regex::try_compile_in(c.pattern, &domain, &domain, Default::default())
        .expect("audited fixture");
    let compile = domain.inspect_stats().peak_live_bytes().expect("tracked");
    let scratch = Scratch::try_new_in(
        re.scratch_layout(Mode::Captures).expect("fixture layout"),
        &domain,
        usize::MAX,
    )
    .expect("prepared");
    let total = domain.inspect_stats().peak_live_bytes().expect("tracked");
    black_box((&re, &scratch));
    // A second run separates simultaneous live requests by owner. Per-domain
    // peaks occur at different times and must not be added to infer the total.
    let program = audit_domain();
    let temp = audit_domain();
    let separate = Regex::try_compile_in(c.pattern, &program, &temp, Default::default())
        .expect("audited fixture");
    assert_eq!(temp.inspect_stats().live_requested_bytes(), Some(0));
    let retained = program
        .inspect_stats()
        .live_requested_bytes()
        .expect("tracked");
    assert_eq!(retained, separate.stats().requested_bytes());
    PhasePeaks {
        compile,
        lifecycle: total,
        temporary: temp.inspect_stats().peak_live_bytes().expect("tracked"),
        program: retained,
    }
}

fn sample(n: usize, mut op: impl FnMut() -> u64) -> Result<Datum> {
    let mut d = 0;
    for _ in 0..n {
        d = black_box(op());
    }
    Ok(datum(d))
}

fn run(c: &Case, seed: u64, config: &BenchConfig, out: &mut Output) -> Result<()> {
    let input = config.inputs();
    let repeats = if matches!(
        c.id,
        "regex.miss"
            | "regex.dense"
            | "regex.anchor-miss"
            | "regex.literal-late"
            | "regex.literal-miss"
    ) {
        if input.size == "small" { 256 } else { 16 }
    } else if matches!(c.id, "regex.class" | "regex.capture-branches") {
        16
    } else {
        1
    };
    let suffix = match c.id {
        "regex.literal-late" => "xyz",
        "regex.capture-branches" => "z",
        _ => "",
    };
    let text = format!(
        "{}{}{suffix}",
        ".".repeat((seed % 5) as usize),
        c.body.repeat(repeats)
    );
    let mut d = Direct::new(c);
    let mut oracle = Oracle::new(c.pattern);
    let paired = matches!(c.op, Op::Exists | Op::Span | Op::Capture);
    let expected = if paired {
        oracle.once(c.op, &text)
    } else {
        d.once(c, &text)
    };
    let work = Workload {
        id: c.id,
        lane: c.lane(),
        seed,
        items: text.len() as u64,
        unit: "operation",
        setup: "one expression; cold compile/drop or prepare/drop; search arms reuse prepared scratch",
        allocator: "explicit System; reference global System",
        trace_digest: text
            .bytes()
            .chain(c.pattern.bytes())
            .fold(0u64, |h, b| h.rotate_left(7) ^ u64::from(b)),
        expected: datum(expected),
        comparison: if paired {
            Comparison::Paired("rust-regex-1.13.2")
        } else {
            Comparison::Absolute
        },
    };
    match input.stage {
        Stage::Plan => out.plan(config, &work),
        Stage::Verify => out.check(&work, datum(d.once(c, &text))),
        Stage::Timing if c.lane() == Stage::Timing => out.execute(
            config,
            &work,
            |n| sample(n, || oracle.once(c.op, black_box(&text))),
            |n| sample(n, || d.once(c, black_box(&text))),
        ),
        Stage::Space if c.lane() == Stage::Space => {
            let s = d.program.stats();
            let peaks = phase_peaks(c);
            for (name, value) in [
                ("program_bytes", s.requested_bytes()),
                ("compile_peak_bytes", peaks.compile),
                ("compile_temp_domain_peak_bytes", peaks.temporary),
                ("program_domain_live_bytes", peaks.program),
                ("lifecycle_peak_bytes", peaks.lifecycle),
                ("states", s.states()),
                ("classes", s.classes()),
                ("ranges", s.ranges()),
                ("scratch_bytes", d.scratch.layout().requested_bytes()),
                (
                    "scratch_granted_bytes",
                    d.scratch.layout().requested_bytes(),
                ),
            ] {
                out.observation(
                    &work,
                    "candidate",
                    Observation {
                        stage: "prepared",
                        key: name,
                        index: 0,
                        value: Some(value as u128),
                        unit: if name.contains("bytes") {
                            "bytes"
                        } else {
                            "count"
                        },
                        quality: "exact",
                        reason: "",
                    },
                )?;
            }
            Ok(())
        }
        Stage::Failure if c.lane() == Stage::Failure => out.failure(
            &work,
            Failure {
                step: expected - 1,
                cause: "work_limit",
                expected: true,
                completed: 0,
                returned: 0,
                live_before: d.scratch.layout().requested_bytes() as u64,
                live_after: d.scratch.layout().requested_bytes() as u64,
                digest: expected,
            },
        ),
        _ => Ok(()),
    }
}

fn main() -> Result<()> {
    let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
        return Ok(());
    };
    let input = config.inputs();
    if input.stage == Stage::Identity {
        println!("1,allocx-regex,regex_ops,ordered,none");
        return Ok(());
    }
    if input.threads != 1 || input.cpus.len() != 1 || !input.params.is_empty() {
        return Err(Error::other("one pinned worker required"));
    }
    pin_current_worker(input.cpus[0])?;
    let mut out = Output::open(&config)?;
    for &seed in &input.seeds {
        for c in cases() {
            run(&c, seed, &config, &mut out)?;
        }
    }
    Ok(())
}
