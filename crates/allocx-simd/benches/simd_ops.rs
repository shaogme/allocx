//! Compare whole-slice operations with explicit plans, never assumed ISA names.

use std::{
    env,
    hint::black_box,
    io::{Error, Result},
    process::ExitCode,
};

use allocx_bench::{BenchConfig, Comparison, Datum, Output, Stage, Workload, pin_current_worker};
use allocx_simd::{Block16, Engine, HostProbe, InitError, Needles3, Operation, Policy, Selection};

const VARIANT: &str = if cfg!(feature = "runtime-dispatch") {
    "runtime"
} else {
    "baseline"
};

fn trace(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0, |hash: u64, b| hash.rotate_left(7) ^ u64::from(*b))
}

fn pos(i: Option<usize>) -> u64 {
    i.map_or(0, |x| x as u64 + 1)
}

fn path(s: Selection) -> String {
    format!(
        "{:?}/{:?}/w{}/T{:?}/tail{}/{:?}/{:?}/skipped={:?}",
        s.backend, s.unit, s.width, s.threshold, s.tail, s.mode, s.reason, s.skipped
    )
}

struct Case<'a> {
    id: &'a str,
    items: usize,
    input: u64,
    setup: String,
    control: &'static str,
    digest: u64,
    calls: u64,
}

struct Suite<'a> {
    cfg: &'a BenchConfig,
    out: &'a mut Output,
    seed: u64,
    base: Engine,
    candidate: Engine,
}

fn timed(mut f: impl FnMut() -> u64, iterations: usize, units_per_iter: u64) -> Result<Datum> {
    let mut digest = 0;
    for _ in 0..iterations {
        digest = black_box(f());
    }
    Ok(Datum {
        digest,
        units_per_iter,
    })
}

impl Suite<'_> {
    fn compare(
        &mut self,
        case: Case<'_>,
        mut reference: impl FnMut() -> u64,
        mut candidate: impl FnMut() -> u64,
    ) -> Result<()> {
        let calls = case.calls;
        let expected = Datum {
            digest: case.digest,
            units_per_iter: calls,
        };
        let setup = format!(
            "dispatch-v2; {}; n={}; {}; A/X={}",
            VARIANT, case.items, case.control, case.setup
        );
        let w = Workload {
            id: case.id,
            lane: Stage::Timing,
            seed: self.seed,
            items: case.items as u64,
            unit: "call",
            setup: &setup,
            allocator: "none",
            trace_digest: case.input,
            expected,
            comparison: Comparison::Paired(case.control),
        };
        match self.cfg.inputs().stage {
            Stage::Plan => self.out.plan(self.cfg, &w),
            Stage::Verify => {
                if reference() != expected.digest {
                    return Err(Error::other("control/reference mismatch"));
                }
                self.out.check(
                    &w,
                    Datum {
                        digest: candidate(),
                        units_per_iter: calls,
                    },
                )
            }
            Stage::Timing => self.out.execute(
                self.cfg,
                &w,
                |n| timed(&mut reference, n, calls),
                |n| timed(&mut candidate, n, calls),
            ),
            _ => Ok(()),
        }
    }

    fn spec<'a>(&self, id: &'a str, op: Operation, a: &[u8], digest: u64) -> Case<'a> {
        let items = a.len();
        Case {
            id,
            items,
            input: trace(a),
            control: "auto",
            digest,
            calls: 1,
            setup: format!(
                "op={op:?}; hot; offset=0; {} vs {}",
                path(self.base.explain(op, items)),
                path(self.candidate.explain(op, items))
            ),
        }
    }

    fn bytes(&self, n: usize) -> Vec<u8> {
        // Values in 0..=250; 255 is inserted explicitly and never accidental.
        let mut state = self.seed;
        (0..n)
            .map(|_| {
                state = state.wrapping_mul(6364136223846793005).wrapping_add(1);
                ((state >> 32) % 251) as u8
            })
            .collect()
    }

    fn fixed(&mut self) -> Result<()> {
        let a: [u8; 16] = self.bytes(16).try_into().expect("fixed input");
        let keys = [a[3], a[9], 255];
        let reference = || {
            let mut mask = 0;
            for (k, key) in black_box(keys).iter().enumerate() {
                for (i, v) in black_box(&a).iter().enumerate() {
                    mask |= u64::from(v == key) << (16 * k + i);
                }
            }
            mask
        };
        let candidate = || {
            let masks = Block16::match3(black_box(&a), Needles3(black_box(keys))).0;
            u64::from(masks[0].bits())
                | (u64::from(masks[1].bits()) << 16)
                | (u64::from(masks[2].bits()) << 32)
        };
        let case = Case {
            id: "fixed.match3",
            items: 16,
            input: trace(&a),
            setup: format!("three Rust masks vs fixed {:?}", Block16::backend()),
            control: "rust",
            digest: reference(),
            calls: 1,
        };
        self.compare(case, reference, candidate)?;
        for (id, limit) in [("fixed.match1", 1), ("fixed.match2", 2)] {
            let scalar = || {
                let mut mask = 0;
                for (k, key) in black_box(keys)[..limit].iter().enumerate() {
                    for (i, v) in black_box(&a).iter().enumerate() {
                        mask |= u64::from(v == key) << (16 * k + i);
                    }
                }
                mask
            };
            let compiled = || {
                if limit == 1 {
                    u64::from(Block16::match1(black_box(&a), black_box(keys[0])).bits())
                } else {
                    let [one, two] = Block16::match2(black_box(&a), black_box([keys[0], keys[1]]));
                    u64::from(one.bits()) | (u64::from(two.bits()) << 16)
                }
            };
            let input = Case {
                id,
                items: 16,
                input: trace(&a),
                setup: format!(
                    "Rust vs fixed {:?}; masks={limit}; width=16; offset=0; hot",
                    Block16::backend()
                ),
                control: "rust",
                digest: scalar(),
                calls: 1,
            };
            self.compare(input, scalar, compiled)?;
        }
        Ok(())
    }

    fn find(&mut self, id: &str, a: &[u8]) -> Result<()> {
        let (base, x) = (self.base, self.candidate);
        let case = self.spec(
            id,
            Operation::FindByte,
            a,
            pos(a.iter().position(|v| *v == 255)),
        );
        self.compare(
            case,
            || pos(base.find_byte(black_box(a), 255)),
            || pos(x.find_byte(black_box(a), 255)),
        )
    }

    fn scan(&mut self, n: usize) -> Result<()> {
        for len in [
            15, 16, 17, 31, 32, 33, 63, 64, 65, 127, 128, 129, 255, 256, 257, 1024, 4096, 65536,
        ] {
            self.find(&format!("find.none.{len}"), &self.bytes(len))?;
        }
        let (base, x) = (self.base, self.candidate);
        let mut a = self.bytes(n);
        self.find("find.none", &a)?;
        a[n - 1] = 255;
        self.find("find.last", &a)?;
        a[n - 1] = 0;
        a[n / 2] = 255;
        self.find("find.middle", &a)?;
        a[n / 2] = 0;
        a[0] = 255;
        self.find("find.first", &a)?;
        for (id, stride) in [
            ("count.sparse", 127),
            ("count.dense", 2),
            ("count.none", 0),
            ("count.full", 1),
        ] {
            let mut a = self.bytes(n);
            if stride != 0 {
                for v in a.iter_mut().step_by(stride) {
                    *v = 255;
                }
            }
            let total = a.iter().filter(|v| **v == 255).count() as u64;
            let mut case = self.spec(id, Operation::CountByte, &a, total);
            case.setup.push_str(&format!("; hits={total}"));
            self.compare(
                case,
                || base.count_byte(black_box(&a), 255) as u64,
                || x.count_byte(black_box(&a), 255) as u64,
            )?;
        }
        let mut words: Vec<_> = a.iter().map(|v| u32::from(*v)).collect();
        for (id, at) in [
            ("word.none", None),
            ("word.first", Some(0)),
            ("word.middle", Some(n / 2)),
            ("find.word", Some(n - 1)),
        ] {
            if let Some(i) = at {
                words[i] = 0x8000_0000;
            }
            let mut case = self.spec(id, Operation::FindU32, &a, pos(at));
            case.input = words
                .iter()
                .fold(0u64, |v, b| v.rotate_left(7) ^ u64::from(*b));
            self.compare(
                case,
                || pos(base.find_u32(black_box(&words), 0x8000_0000)),
                || pos(x.find_u32(black_box(&words), 0x8000_0000)),
            )?;
            if let Some(i) = at {
                words[i] = u32::from(a[i]);
            }
        }
        Ok(())
    }

    fn equal(&mut self, n: usize) -> Result<()> {
        let (base, x) = (self.base, self.candidate);
        let a = self.bytes(n);
        for (id, at) in [
            ("equal.same", None),
            ("equal.first", Some(0)),
            ("equal.last", Some(n - 1)),
            ("equal.middle", Some(n / 2)),
            ("equal.slice", None),
            ("equal.slice.first", Some(0)),
            ("equal.slice.middle", Some(n / 2)),
            ("equal.slice.last", Some(n - 1)),
        ] {
            let mut b = a.clone();
            if let Some(i) = at {
                b[i] ^= 1;
            }
            let mut case = self.spec(id, Operation::BytesEqual, &a, u64::from(a == b));
            case.input ^= trace(&b).rotate_left(1);
            let wide = || u64::from(x.bytes_equal(black_box(&a), black_box(&b)));
            if id.starts_with("equal.slice") {
                case.control = "rust-slice";
                case.setup = format!(
                    "slice equality vs {}",
                    path(x.explain(Operation::BytesEqual, n))
                );
                self.compare(
                    case,
                    || u64::from(black_box(a.as_slice()) == black_box(b.as_slice())),
                    wide,
                )?;
            } else {
                self.compare(
                    case,
                    || u64::from(base.bytes_equal(black_box(&a), black_box(&b))),
                    wide,
                )?;
            }
        }
        Ok(())
    }

    fn transform(&mut self, n: usize) -> Result<()> {
        let source = self.bytes(n);
        let mut a = vec![0xc0; n];
        let mut b = a.clone();
        for engine in [self.base, self.candidate] {
            let mut check = a.clone();
            engine.xor_into(&mut check, &source).expect("equal");
            if check.iter().zip(&source).any(|(d, s)| *d != (0xc0 ^ s)) {
                return Err(Error::other("incorrect XOR"));
            }
            engine.xor_into(&mut check, &source).expect("equal");
            if check != a {
                return Err(Error::other("incorrect restoration"));
            }
        }
        let pair = |engine: Engine, dst: &mut [u8]| {
            engine
                .xor_into(black_box(dst), black_box(&source))
                .expect("equal");
            let mid = black_box(&*dst)[0];
            engine
                .xor_into(black_box(dst), black_box(&source))
                .expect("equal");
            (u64::from(mid) << 8) | u64::from(black_box(dst)[n - 1])
        };
        let (base, x) = (self.base, self.candidate);
        let mut case = self.spec(
            "xor.restore",
            Operation::XorInto,
            &source,
            (u64::from(0xc0 ^ source[0]) << 8) | 0xc0,
        );
        case.calls = 2;
        self.compare(case, || pair(base, &mut a), || pair(x, &mut b))?;
        let narrow = x.restrict(Policy::NoAvx512);
        let mut xor = self.spec(
            "xor.narrow",
            Operation::XorInto,
            &source,
            (u64::from(0xc0 ^ source[0]) << 8) | 0xc0,
        );
        xor.calls = 2;
        xor.control = "no-avx512";
        xor.setup = format!(
            "hot; offset=0; {} vs {}",
            path(narrow.explain(Operation::XorInto, n)),
            path(x.explain(Operation::XorInto, n))
        );
        self.compare(xor, || pair(narrow, &mut a), || pair(x, &mut b))?;
        if a.iter().chain(&b).any(|v| *v != 0xc0) {
            return Err(Error::other("XOR final state"));
        }
        Ok(())
    }

    fn rotate(&mut self, n: usize) -> Result<()> {
        // Each side advances through its own ring. All blocks are identical
        // so calibration and reversed pairs need not share an iteration count.
        let src_off = (self.seed as usize & 15) + 1;
        let dst_off = 32 - src_off;
        let budget = if self.cfg.inputs().size == "smoke" {
            n * 8
        } else {
            16 << 20
        };
        let blocks = (budget / n).max(1);
        let span = blocks * n;
        let source = self.bytes(n);
        let mut input = vec![0; src_off + span];
        for chunk in input[src_off..].chunks_exact_mut(n) {
            chunk.copy_from_slice(&source);
        }
        let mut a = vec![0xc0; dst_off + span];
        let mut b = a.clone();
        let (base, x) = (self.base, self.candidate);
        for engine in [base, x] {
            let d = &mut a[dst_off..dst_off + n];
            let s = &input[src_off..src_off + n];
            engine.xor_into(d, s).expect("valid");
            if d.iter().zip(s).any(|(&v, &k)| v != (0xc0 ^ k)) {
                return Err(Error::other("rotated XOR"));
            }
            engine.xor_into(d, s).expect("restore");
        }
        let mut i = 0;
        let mut j = 0;
        let rotate = |e: Engine, dst: &mut [u8], index: &mut usize| {
            let d = &mut dst[dst_off + *index..dst_off + *index + n];
            let s = &input[src_off + *index..src_off + *index + n];
            *index = if *index + n == span { 0 } else { *index + n };
            e.xor_into(black_box(d), black_box(s)).expect("xor");
            let mid = black_box(&*d)[0];
            e.xor_into(black_box(d), black_box(s)).expect("restore");
            (u64::from(mid) << 8) | u64::from(black_box(d)[n - 1])
        };
        let mut case = self.spec(
            "xor.rotate",
            Operation::XorInto,
            &source,
            (u64::from(0xc0 ^ source[0]) << 8) | 0xc0,
        );
        case.calls = 2;
        case.setup = format!(
            "rotation={span}B per buffer; src_off={src_off}; dst_off={dst_off}; {} vs {}",
            path(base.explain(Operation::XorInto, n)),
            path(x.explain(Operation::XorInto, n))
        );
        self.compare(
            case,
            || rotate(base, &mut a, &mut i),
            || rotate(x, &mut b, &mut j),
        )?;
        if a.iter().chain(&b).any(|v| *v != 0xc0) {
            return Err(Error::other("rotated final state"));
        }
        Ok(())
    }

    fn same_leaf(&mut self) -> Result<()> {
        let base = self.base;
        for n in [15, 17, 31, 63, 4096] {
            let a = self.bytes(n);
            let op = Operation::FindByte;
            let leaf = base.explain(op, n);
            let bound = base
                .bind_find(leaf.backend)
                .map_err(|_| Error::other("ineligible baseline"))?;
            let cached = || pos(base.find_byte(black_box(&a), 255));
            let id = format!("find.bound.auto.{n}");
            let mut case = self.spec(&id, op, &a, 0);
            case.control = "bound";
            case.setup = format!(
                "same leaf; hot; offset=0; {} vs {}",
                path(bound.explain(n)),
                path(leaf)
            );
            self.compare(case, || pos(bound.run(black_box(&a), 255)), cached)?;
            let id = format!("find.cached.current.{n}");
            let mut case = self.spec(&id, op, &a, 0);
            case.control = "cached";
            case.setup = format!(
                "same leaf; hot; offset=0; cached vs current; {}",
                path(leaf)
            );
            self.compare(case, cached, || {
                pos(Engine::current().find_byte(black_box(&a), 255))
            })?;
        }
        Ok(())
    }

    fn dispatch(&mut self, n: usize) -> Result<()> {
        let (base, x) = (self.base, self.candidate);
        let mut a = self.bytes(n);
        a[n - 1] = 255;
        let op = Operation::CountByte;
        let narrow = path(base.explain(op, n));
        let wide = path(x.explain(op, n));
        let bound = x
            .bind_count(x.explain(op, n).backend)
            .map_err(|_| Error::other("ineligible count"))?;
        let mut case = self.spec("count.portable", op, &a, 1);
        case.control = "rust";
        case.setup = format!("iterator vs {narrow}");
        let cached = || base.count_byte(black_box(&a), 255) as u64;
        self.compare(
            case,
            || black_box(&a).iter().filter(|v| **v == 255).count() as u64,
            cached,
        )?;
        let mut case = self.spec("count.current", op, &a, 1);
        case.control = "cached";
        case.setup = format!("{narrow} vs acquire+{narrow}");
        self.compare(case, cached, || {
            Engine::current().count_byte(black_box(&a), 255) as u64
        })?;
        let mut case = self.spec("count.bound", op, &a, 1);
        case.control = "selected";
        case.setup = format!("{wide} vs {}", path(bound.explain(n)));
        self.compare(
            case,
            || x.count_byte(black_box(&a), 255) as u64,
            || bound.run(black_box(&a), 255) as u64,
        )?;
        let short = n.min(16);
        let mixed = |e: Engine| {
            let high = e.count_byte(black_box(&a), 255);
            let low = e.count_byte(black_box(&a[..short]), 255);
            high as u64 + ((low as u64) << 32)
        };
        let mut case = self.spec("count.mixed", op, &a, 1 + (u64::from(n == short) << 32));
        case.setup.push_str(&format!(
            "; plus {short}: {} vs {}",
            path(base.explain(op, short)),
            path(x.explain(op, short))
        ));
        case.calls = 2;
        self.compare(case, || mixed(base), || mixed(x))
    }
}

fn run() -> Result<()> {
    let Some(cfg) = BenchConfig::parse(env::args_os().skip(1))? else {
        println!(
            "Run scripts/bench.py run -p allocx-simd --bench simd_ops --variant runtime --part scan --out <new-directory>"
        );
        return Ok(());
    };
    let args = cfg.inputs();
    if args.stage == Stage::Identity {
        println!("1,allocx-simd,simd_ops,{VARIANT},dispatch-v2");
        return Ok(());
    }
    let n = match (args.size.as_str(), args.items) {
        ("smoke", None) => 129,
        ("small", None) => 4096,
        ("custom", Some(n @ 1..=67_108_864)) => n,
        _ => return Err(Error::other("invalid SIMD size (custom: 1..=67108864)")),
    };
    if args.threads != 1
        || args.cpus.len() != 1
        || args.memory_bytes.is_some_and(|b| {
            b < (4 << 20)
                + n as u64 * 8
                + if args.part == "rotate" && args.size != "smoke" {
                    48 << 20
                } else {
                    0
                }
        })
    {
        return Err(Error::other("expected a single CPU and sufficient memory"));
    }
    pin_current_worker(args.cpus[0])?;
    // SAFETY: The driver runs a single thread pinned to a stable CPU. For the
    // runtime variant the host must permit truthful CPUID and enabled XGETBV.
    let base = match unsafe { Engine::initialize_on_qualified_host(HostProbe::LocalCpuid) } {
        Ok(engine) => engine,
        Err(InitError::Unavailable | InitError::BuildOnly(_)) => Engine::for_build(),
        Err(e) => return Err(Error::other(format!("cannot qualify runtime: {e:?}"))),
    };
    let mut out = Output::open(&cfg)?;
    for &seed in &args.seeds {
        let mut suite = Suite {
            cfg: &cfg,
            out: &mut out,
            seed,
            base,
            candidate: base.with_candidates(),
        };
        match args.part.as_str() {
            "fixed" => suite.fixed()?,
            "scan" => suite.scan(n)?,
            "compare" => suite.equal(n)?,
            "transform" => suite.transform(n)?,
            "dispatch" => suite.dispatch(n)?,
            "same-leaf" => suite.same_leaf()?,
            "rotate" => suite.rotate(n)?,
            _ => return Err(Error::other("unknown SIMD part")),
        }
    }
    out.finish()
}

fn main() -> ExitCode {
    match run() {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
