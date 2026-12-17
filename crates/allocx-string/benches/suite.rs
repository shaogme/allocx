//! A seed determines the same scalar stream for the copy-only and native
//! binaries. Timing builds and drops a fresh string per trajectory. Space
//! replays the same successful operations; neither arm meters timed calls.

use std::{
    env,
    fmt::Write,
    hint::black_box,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_core::Release;
use allocx_string::String as Text;

use super::storage::{Capacity, Meter};

pub(super) struct Run<'a> {
    config: &'a BenchConfig,
    seed: u64,
    items: usize,
    text: String,
    ascii: String,
    native: bool,
}

impl Run<'_> {
    pub(super) fn ensure(valid: bool, message: &'static str) -> Result<()> {
        if valid {
            Ok(())
        } else {
            Err(Error::other(message))
        }
    }

    // Short timed tag only. Verification compares every byte to the independent model.
    pub(super) fn tag(bytes: &[u8]) -> u64 {
        let n = bytes.len();
        (n as u64)
            ^ (u64::from(bytes[0]) << 24)
            ^ (u64::from(bytes[n / 2]) << 32)
            ^ (u64::from(bytes[n - 1]) << 40)
    }

    pub(super) fn config(&self) -> &BenchConfig {
        self.config
    }

    pub(super) fn stage(&self) -> Stage {
        self.config.inputs().stage
    }

    pub(super) fn seed(&self) -> u64 {
        self.seed
    }

    pub(super) fn items(&self) -> u64 {
        self.items as u64
    }

    pub(super) fn text(&self) -> &str {
        &self.text
    }

    pub(super) fn trace(&self, id: &str, input: &[u8]) -> u64 {
        id.bytes()
            .chain(input.iter().copied())
            .fold(self.seed, |h, byte| {
                (h ^ u64::from(byte)).wrapping_mul(0x100000001b3)
            })
    }

    fn generate(config: &BenchConfig, items: usize, seed: u64, native: bool) -> Run<'_> {
        let mut state = seed;
        let mut text = String::new();
        let mut ascii = String::new();
        // Guarantee all four encoded widths, including interior continuation bytes.
        for i in 0..items {
            state = state
                .wrapping_mul(6364136223846793005)
                .wrapping_add(1442695040888963407);
            let letter = char::from(b'a' + ((state >> 32) % 26) as u8);
            ascii.push(letter);
            let alphabet = if state >> 63 == 0 {
                [letter, 'λ', '南', '🌍']
            } else {
                [letter, 'é', '東', '🦀']
            };
            text.push(alphabet[i % 4]);
        }
        Run {
            config,
            seed,
            items,
            text,
            ascii,
            native,
        }
    }
}

trait Writer: AsRef<str> {
    fn capacity(&self) -> usize;

    fn reserve(&mut self, bytes: usize);

    fn scalar(&mut self, c: char);

    fn append(&mut self, chunk: &str);

    fn format(&mut self, c: char);
}

impl Writer for String {
    fn capacity(&self) -> usize {
        self.capacity()
    }

    fn reserve(&mut self, bytes: usize) {
        self.try_reserve(bytes).expect("std reserve");
    }

    fn scalar(&mut self, c: char) {
        self.push(c);
    }

    fn append(&mut self, chunk: &str) {
        self.push_str(chunk);
    }

    fn format(&mut self, c: char) {
        write!(self, "<{c}>").expect("std format");
    }
}

impl<A: Release> Writer for Text<A> {
    fn capacity(&self) -> usize {
        self.usable_capacity()
    }

    fn reserve(&mut self, bytes: usize) {
        self.try_reserve(bytes).expect("reserve");
    }

    fn scalar(&mut self, c: char) {
        self.try_push(c).expect("push");
    }

    fn append(&mut self, chunk: &str) {
        self.try_push_str(chunk).expect("append");
    }

    fn format(&mut self, c: char) {
        self.try_write_fmt(format_args!("<{c}>")).expect("format");
    }
}

#[derive(Clone, Copy)]
enum Growth {
    Ascii,
    Push,
    Reserve,
    Append,
    Format,
}

impl Growth {
    fn model(self, input: &str) -> String {
        match self {
            Self::Append => input.repeat(8),
            Self::Format => input.chars().flat_map(|c| ['<', c, '>']).collect(),
            Self::Ascii | Self::Push | Self::Reserve => input.to_owned(),
        }
    }

    fn describe(self) -> &'static str {
        match self {
            Self::Ascii => "ASCII decode + push each scalar from empty",
            Self::Push => "mixed UTF-8 decode + push each scalar from empty",
            Self::Reserve => "reserve input byte length then decode + push each scalar",
            Self::Append => "append entire slice eight times from empty",
            Self::Format => "reserve output bytes then format each scalar as <c> (success only)",
        }
    }

    fn build<W: Writer>(
        self,
        input: &str,
        mut text: W,
        mut observe: impl FnMut(usize, usize),
        bytes: usize,
    ) -> W {
        if matches!(self, Self::Reserve | Self::Format) {
            text.reserve(bytes);
            observe(0, text.capacity());
        }
        if matches!(self, Self::Append) {
            for _ in 0..8 {
                text.append(input);
                observe(text.as_ref().len(), text.capacity());
            }
        } else {
            for c in input.chars() {
                if matches!(self, Self::Format) {
                    text.format(c);
                } else {
                    text.scalar(c);
                }
                observe(text.as_ref().len(), text.capacity());
            }
        }
        text
    }
}

struct Build<'a> {
    op: Growth,
    input: &'a str,
    model: String,
}

impl Build<'_> {
    fn datum(bytes: &[u8]) -> Datum {
        Datum {
            digest: Run::tag(bytes),
            units_per_iter: bytes.len() as u64,
        }
    }

    fn samples<W: Writer>(&self, count: usize, fresh: impl Fn() -> W) -> Result<Datum> {
        let mut last = None;
        for _ in 0..count {
            let result = black_box(self.op.build(
                black_box(self.input),
                fresh(),
                |_, _| {},
                self.model.len(),
            ));
            last = Some(black_box(Self::datum(result.as_ref().as_bytes())));
        }
        last.ok_or_else(|| Error::other("empty growth batch"))
    }

    fn replay<A: Default + Release>(
        &self,
        run: &Run<'_>,
        out: &mut Output,
        work: &Workload<'_>,
    ) -> Result<Datum> {
        let n = self.model.len();
        let meter = Meter::<A>::new(run.native, usize::MAX);
        let mut x = Capacity::default();
        let mut a = Capacity::default();
        let actual = self.op.build(
            self.input,
            Text::new_in(&meter),
            |len, cap| x.observe(len, cap),
            n,
        );
        let reference = self
            .op
            .build(self.input, String::new(), |len, cap| a.observe(len, cap), n);
        Run::ensure(
            actual.as_str() == self.model && reference == self.model,
            "space replay content",
        )?;
        meter.check(&x, actual.requested_bytes())?;
        if matches!(self.op, Growth::Reserve | Growth::Format) {
            Run::ensure(
                x.reserved_for(n) && a.reserved_for(n),
                "reserved capacity did not cover output",
            )?;
        }
        let datum = Self::datum(actual.as_bytes());
        drop((actual, reference));
        meter.released(0)?;
        if run.stage() == Stage::Space {
            x.report(out, work, "candidate", run.native)?;
            a.report(out, work, "reference", run.native)?;
            meter.report(out, work)?;
        }
        Ok(datum)
    }

    fn execute<A: Default + Release>(
        &self,
        run: &Run<'_>,
        out: &mut Output,
        id: &str,
    ) -> Result<()> {
        let (allocator, reference) = if run.native {
            ("System prefix realloc override", "std-native-realloc")
        } else {
            ("System default helper", "std-allocate-copy-release")
        };
        let setup = format!(
            "{}; items=input scalars; includes construction/drop; capacity index=post-step bytes",
            self.op.describe()
        );
        for lane in [Stage::Timing, Stage::Space] {
            let work = Workload {
                id,
                lane,
                seed: run.seed(),
                items: run.items(),
                unit: "output-byte",
                setup: &setup,
                allocator,
                trace_digest: run.trace(id, self.input.as_bytes()),
                comparison: Comparison::Paired(reference),
                expected: Self::datum(self.model.as_bytes()),
            };
            match run.stage() {
                Stage::Plan => out.plan(run.config(), &work)?,
                Stage::Verify if lane == Stage::Timing => {
                    let x = self.op.build(
                        self.input,
                        Text::new_in(A::default()),
                        |_, _| {},
                        self.model.len(),
                    );
                    let a = self
                        .op
                        .build(self.input, String::new(), |_, _| {}, self.model.len());
                    Run::ensure(
                        x.as_str() == self.model && a == self.model,
                        "unmetered content",
                    )?;
                    out.check(&work, Self::datum(x.as_bytes()))?;
                }
                Stage::Verify => {
                    let checked = self.replay::<A>(run, out, &work)?;
                    out.check(&work, checked)?;
                }
                Stage::Timing if lane == Stage::Timing => out.execute(
                    run.config(),
                    &work,
                    |n| self.samples(n, String::new),
                    |n| self.samples(n, || Text::new_in(A::default())),
                )?,
                Stage::Space if lane == Stage::Space => {
                    self.replay::<A>(run, out, &work)?;
                }
                _ => {}
            }
        }
        Ok(())
    }
}

impl Run<'_> {
    pub(super) fn launch<A: Release + Default>(
        target: &str,
        variant: &str,
        extra: impl Fn(&Run<'_>, &mut Output) -> Result<()>,
    ) -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!(
                "Use python3 scripts/bench.py run -p allocx-string --bench {target} --variant {variant} --out <new-directory>"
            );
            return Ok(());
        };
        let args = config.inputs();
        Run::ensure(
            !cfg!(any(feature = "panic-api", feature = "serde")),
            "requires --no-default-features",
        )?;
        if args.stage == Stage::Identity {
            println!("1,allocx-string,{target},{variant},none");
            return Ok(());
        }
        Run::ensure(
            args.threads == 1 && args.cpus.len() == 1 && args.part == "all",
            "expected one CPU and --part all",
        )?;
        let items = match (args.size.as_str(), args.items) {
            ("smoke", None) => 257,
            ("small", None) => 4096,
            ("custom", Some(n @ 64..=65536)) => n,
            _ => {
                return Err(Error::other(
                    "use smoke, small, or --items 64..65536; full not defined",
                ));
            }
        };
        pin_current_worker(args.cpus[0])?;
        let mut out = Output::open(&config)?;
        for &seed in &args.seeds {
            let run = Run::generate(&config, items, seed, variant == "realloc");
            for (id, op) in [
                ("string.ascii.push.v1", Growth::Ascii),
                ("string.utf8.push.v1", Growth::Push),
                ("string.utf8.reserve.v1", Growth::Reserve),
                ("string.utf8.append.v1", Growth::Append),
                ("string.utf8.format.v1", Growth::Format),
            ] {
                let input = if matches!(op, Growth::Ascii) {
                    run.ascii.as_str()
                } else {
                    run.text()
                };
                Build {
                    op,
                    input,
                    model: op.model(input),
                }
                .execute::<A>(&run, &mut out, id)?;
            }
            extra(&run, &mut out)?;
        }
        out.finish()
    }
}
