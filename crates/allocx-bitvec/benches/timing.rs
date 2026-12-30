use allocx_bench::{BenchConfig, Comparison, Datum, HostSystem, Output, Stage, Workload};
use allocx_bitvec::{BitVec, ReservePolicy};
use allocx_core::TryExtend;
use bit_vec::{BitBlock, BitVec as Upstream};
use std::{
    hint::black_box,
    io::{Error, Result},
    time::{Duration, Instant},
};

pub struct Timing;

type Check = Result<(Datum, Duration)>;

trait Bits: Sized {
    fn reserve(n: usize) -> Result<Self>;

    fn copy_template(&self) -> Result<Self>;

    fn push(&mut self, v: bool) -> Result<()>;

    fn get(&self, i: usize) -> bool;

    fn set(&mut self, i: usize, v: bool);

    fn all(&self) -> bool;

    fn fold(&self) -> u64;

    fn last_one(&self) -> u64;

    fn extend(&mut self, input: &[bool]) -> Result<()>;

    fn count(&self) -> u64;

    fn ones_sum(&self) -> u64;

    fn clear(&mut self);

    fn xor(&mut self, rhs: &Self);

    fn append(&mut self, rhs: &mut Self);

    fn bytes(&self, n: usize) -> Vec<u8>;
}

struct Local(BitVec<HostSystem>);

struct Ref<B: BitBlock>(Upstream<B>);

impl Bits for Local {
    fn reserve(n: usize) -> Result<Self> {
        Ok(Self(
            BitVec::try_with_capacity_bits_in(n, HostSystem).map_err(Error::other)?,
        ))
    }

    fn copy_template(&self) -> Result<Self> {
        Ok(Self(self.0.try_clone_in(HostSystem).map_err(Error::other)?))
    }

    fn push(&mut self, b: bool) -> Result<()> {
        self.0.try_push(b).map_err(|e| Error::other(e.error()))
    }

    fn get(&self, i: usize) -> bool {
        self.0.get(i).expect("validated index")
    }

    fn set(&mut self, i: usize, b: bool) {
        self.0.replace_bit(i, b).expect("validated index");
    }

    fn all(&self) -> bool {
        self.0.all()
    }

    fn fold(&self) -> u64 {
        self.0
            .iter()
            .fold(0u64, |a, b| a.rotate_left(5) ^ u64::from(b))
    }

    fn last_one(&self) -> u64 {
        self.0.ones().next_back().map_or(0, |i| i as u64 + 1)
    }

    fn extend(&mut self, input: &[bool]) -> Result<()> {
        self.0
            .try_extend(&mut input.iter().copied())
            .map_err(|e| Error::other(e.error()))
    }

    fn count(&self) -> u64 {
        self.0.count_ones() as u64
    }

    fn ones_sum(&self) -> u64 {
        self.0.ones().map(|i| i as u64 + 1).sum()
    }

    fn clear(&mut self) {
        self.0.clear();
    }

    fn xor(&mut self, rhs: &Self) {
        self.0.xor_assign(&rhs.0).expect("same sized");
    }

    fn append(&mut self, rhs: &mut Self) {
        self.0
            .try_extend_bits_from(&rhs.0, ReservePolicy::grow())
            .expect("room");
        rhs.0.clear();
    }

    fn bytes(&self, n: usize) -> Vec<u8> {
        let mut v = vec![0; n.div_ceil(8)];
        self.0.write_lsb0_bytes(&mut v).expect("canonical length");
        v
    }
}

impl<B: BitBlock> Bits for Ref<B> {
    fn reserve(n: usize) -> Result<Self> {
        Ok(Self(Upstream::with_capacity_general(n)))
    }

    fn copy_template(&self) -> Result<Self> {
        Ok(Self(self.0.clone()))
    }

    fn push(&mut self, b: bool) -> Result<()> {
        self.0.push(b);
        Ok(())
    }

    fn get(&self, i: usize) -> bool {
        self.0.get(i).expect("validated index")
    }

    fn set(&mut self, i: usize, b: bool) {
        self.0.set(i, b);
    }

    fn all(&self) -> bool {
        self.0.all()
    }

    fn fold(&self) -> u64 {
        self.0
            .iter()
            .fold(0u64, |a, b| a.rotate_left(5) ^ u64::from(b))
    }

    fn last_one(&self) -> u64 {
        self.0.iter().rposition(|b| b).map_or(0, |i| i as u64 + 1)
    }

    fn extend(&mut self, input: &[bool]) -> Result<()> {
        self.0.extend(input.iter().copied());
        Ok(())
    }

    fn count(&self) -> u64 {
        self.0.count_ones()
    }

    fn ones_sum(&self) -> u64 {
        self.0
            .iter()
            .enumerate()
            .filter_map(|(i, b)| b.then_some(i as u64 + 1))
            .sum()
    }

    fn clear(&mut self) {
        self.0.truncate(0);
    }

    fn xor(&mut self, rhs: &Self) {
        self.0.xor(&rhs.0);
    }

    fn append(&mut self, rhs: &mut Self) {
        self.0.append(&mut rhs.0);
    }

    fn bytes(&self, _: usize) -> Vec<u8> {
        let mut v = self.0.to_bytes();
        for b in &mut v {
            *b = b.reverse_bits();
        }
        v
    }
}

#[derive(Clone, Copy)]
enum Op {
    AllFirst,
    AllFull,
    Fold,
    LastOne,
    Stream,
    Growth,
    Reserved,
    Reuse,
    Lookup,
    Set,
    Count,
    Ones,
    Xor,
    Append(usize),
    Bytes,
}

#[derive(Clone, Copy)]
struct Case {
    id: &'static str,
    op: Op,
    density: u8,
    length: Option<usize>,
}

const W: usize = usize::BITS as usize;
const CASES: &[Case] = &[
    Case::new("all-first", Op::AllFirst, 100, None),
    Case::new("all-full", Op::AllFull, 100, None),
    Case::new("iter-fold", Op::Fold, 50, None),
    Case::new("ones-last", Op::LastOne, 1, None),
    Case::new("stream-reserved", Op::Stream, 50, None),
    Case::new("growth", Op::Growth, 50, None),
    Case::new("tiny-growth", Op::Growth, 50, Some(1)),
    Case::new("reserved", Op::Reserved, 50, None),
    Case::new("reuse", Op::Reuse, 50, None),
    Case::new("random-get", Op::Lookup, 50, None),
    Case::new("random-set", Op::Set, 50, None),
    Case::new("count-word", Op::Count, 50, Some(W)),
    Case::new("count-half", Op::Count, 50, None),
    Case::new("count-zero", Op::Count, 0, None),
    Case::new("count-full", Op::Count, 100, None),
    Case::new("ones-sparse", Op::Ones, 1, None),
    Case::new("ones-half", Op::Ones, 50, None),
    Case::new("xor", Op::Xor, 50, None),
    Case::new("append-aligned", Op::Append(W), 50, None),
    Case::new("append-offset1", Op::Append(1), 50, None),
    Case::new("append-offset-last", Op::Append(W - 1), 50, None),
    Case::new("lsb0-encode", Op::Bytes, 50, None),
];

impl Case {
    const fn new(id: &'static str, op: Op, density: u8, length: Option<usize>) -> Self {
        Self {
            id,
            op,
            density,
            length,
        }
    }
}

struct Trace {
    case: Case,
    values: Vec<bool>,
    index: Vec<usize>,
}

fn sig(bytes: &[u8]) -> u64 {
    bytes
        .iter()
        .fold(0u64, |sum, &b| sum.rotate_left(7) ^ u64::from(b))
}

impl Trace {
    fn new(case: Case, n: usize, seed: u64) -> Self {
        let mut x = seed | 1;
        let mut next = || {
            x ^= x << 13;
            x ^= x >> 7;
            x ^= x << 17;
            x
        };
        let mut values: Vec<_> = (0..n)
            .map(|_| next() % 100 < u64::from(case.density))
            .collect();
        if matches!(case.op, Op::AllFirst) {
            values[0] = false;
        }
        let mut index: Vec<_> = (0..n).collect();
        for i in (1..n).rev() {
            index.swap(i, (next() as usize) % (i + 1));
        }
        Self {
            case,
            values,
            index,
        }
    }

    fn units(&self) -> u64 {
        match self.case.op {
            Op::AllFirst | Op::AllFull | Op::LastOne => 1,
            _ => self.values.len() as u64,
        }
    }

    fn expected(&self) -> Datum {
        let count = self.values.iter().filter(|b| **b).count() as u64;
        let n = self.values.len();
        let digest = match self.case.op {
            Op::AllFirst | Op::AllFull => u64::from(self.values.iter().all(|&b| b)),
            Op::Fold => self
                .values
                .iter()
                .fold(0u64, |a, &b| a.rotate_left(5) ^ u64::from(b)),
            Op::LastOne => self
                .values
                .iter()
                .rposition(|&b| b)
                .map_or(0, |i| i as u64 + 1),
            Op::Ones => self
                .values
                .iter()
                .enumerate()
                .filter_map(|(i, b)| b.then_some(i as u64 + 1))
                .sum(),
            Op::Lookup => self
                .index
                .iter()
                .fold(0u64, |h, &i| h.rotate_left(1) ^ u64::from(self.values[i])),
            Op::Xor => n as u64 - count,
            Op::Bytes => {
                let mut out = vec![0; n.div_ceil(8)];
                for (i, &b) in self.values.iter().enumerate() {
                    if b {
                        out[i / 8] |= 1 << (i % 8);
                    }
                }
                sig(&out)
            }
            Op::Append(offset) => count + offset as u64,
            _ => count,
        };
        Datum {
            units_per_iter: self.units(),
            digest,
        }
    }

    fn filled<T: Bits>(&self) -> Result<T> {
        let mut t = T::reserve(self.values.len())?;
        for &v in &self.values {
            t.push(v)?;
        }
        Ok(t)
    }

    fn measure<T: Bits>(&self, reps: usize, verify_bits: bool) -> Check {
        let n = self.values.len();
        let mut elapsed = Duration::ZERO;
        let mut digest = 0u64;
        match self.case.op {
            Op::AllFirst
            | Op::AllFull
            | Op::Fold
            | Op::LastOne
            | Op::Lookup
            | Op::Count
            | Op::Ones
            | Op::Bytes => {
                let t = self.filled::<T>()?;
                let start = Instant::now();
                for _ in 0..reps {
                    let t = black_box(&t);
                    digest = black_box(match self.case.op {
                        Op::Lookup => self
                            .index
                            .iter()
                            .fold(0u64, |h, &i| h.rotate_left(1) ^ u64::from(t.get(i))),
                        Op::AllFirst | Op::AllFull => u64::from(t.all()),
                        Op::Fold => t.fold(),
                        Op::LastOne => t.last_one(),
                        Op::Count => t.count(),
                        Op::Ones => t.ones_sum(),
                        _ => sig(&t.bytes(n)),
                    });
                }
                elapsed = start.elapsed();
                if verify_bits && self.values.iter().enumerate().any(|(i, &v)| t.get(i) != v) {
                    return Err(Error::other("prepared sequence differs"));
                }
            }
            _ => {
                // Prepare identical packed templates outside the timed operation. Rebuilding
                // them by pushing each bit per repetition would dominate wall-clock time for
                // word-wise XOR and append while contributing nothing to the measured interval.
                let sequence = if matches!(self.case.op, Op::Reuse | Op::Xor | Op::Append(_)) {
                    Some(self.filled::<T>()?)
                } else {
                    None
                };
                let ones = if matches!(self.case.op, Op::Xor) {
                    let mut t = T::reserve(n)?;
                    for _ in 0..n {
                        t.push(true)?;
                    }
                    Some(t)
                } else {
                    None
                };
                for _ in 0..reps {
                    let mut t = match self.case.op {
                        Op::Growth => T::reserve(0)?,
                        Op::Reuse | Op::Xor => sequence
                            .as_ref()
                            .expect("prepared source")
                            .copy_template()?,
                        Op::Append(p) => {
                            let mut t = T::reserve(p + n)?;
                            for _ in 0..p {
                                t.push(true)?;
                            }
                            t
                        }
                        _ => T::reserve(n)?,
                    };
                    let mut rhs = if matches!(self.case.op, Op::Append(_)) {
                        Some(
                            sequence
                                .as_ref()
                                .expect("append template")
                                .copy_template()?,
                        )
                    } else {
                        None
                    };
                    if matches!(self.case.op, Op::Set) {
                        for _ in 0..n {
                            t.push(false)?;
                        }
                    }
                    if matches!(self.case.op, Op::Reuse) {
                        t.clear();
                    }
                    let start = Instant::now();
                    let t = black_box(&mut t);
                    match self.case.op {
                        Op::Stream => t.extend(&self.values)?,
                        Op::Set => {
                            for &i in &self.index {
                                t.set(i, self.values[i]);
                            }
                        }
                        Op::Xor => t.xor(ones.as_ref().expect("xor argument")),
                        Op::Append(_) => t.append(rhs.as_mut().expect("append source")),
                        _ => {
                            for &b in &self.values {
                                t.push(b)?;
                            }
                        }
                    }
                    elapsed += start.elapsed();
                    if verify_bits {
                        let pre = match self.case.op {
                            Op::Append(p) => p,
                            _ => 0,
                        };
                        let compare = (0..pre + n).all(|i| {
                            let expected =
                                i < pre || (self.values[i - pre] ^ matches!(self.case.op, Op::Xor));
                            t.get(i) == expected
                        });
                        if !compare {
                            return Err(Error::other("final sequence differs"));
                        }
                    }
                    digest = black_box(t).count();
                }
            }
        }
        Ok((
            Datum {
                units_per_iter: self.units(),
                digest,
            },
            elapsed,
        ))
    }

    fn run<T: Bits>(
        &self,
        config: &BenchConfig,
        out: &mut Output,
        work: &Workload<'_>,
    ) -> Result<()> {
        match config.inputs().stage {
            Stage::Plan => out.plan(config, work),
            Stage::Verify => {
                let (a, _) = self.measure::<T>(1, true)?;
                if a.digest != work.expected.digest
                    || a.units_per_iter != work.expected.units_per_iter
                {
                    return Err(Error::other("upstream oracle mismatch"));
                }
                out.check(work, self.measure::<Local>(1, true)?.0)
            }
            Stage::Timing => out.execute_timed(
                config,
                work,
                |n| self.measure::<T>(n, false),
                |n| self.measure::<Local>(n, false),
            ),
            _ => Err(Error::other("unsupported timing stage")),
        }
    }
}

impl Timing {
    pub fn run(cfg: &BenchConfig, out: &mut Output) -> Result<()> {
        let input = cfg.inputs();
        let nominal = match (input.size.as_str(), input.items) {
            ("smoke", None) => 131,
            ("small", None) => 4099,
            ("full", None) => 131075,
            ("custom", Some(n @ 1..=1048576)) => n,
            _ => return Err(Error::other("unsupported size")),
        };
        for &seed in &input.seeds {
            for &case in CASES {
                let n = case.length.unwrap_or(nominal);
                let trace = Trace::new(case, n, seed);
                for (suffix, backend) in [
                    ("u32", "bit-vec-0.10.1-u32"),
                    ("native", "bit-vec-0.10.1-usize"),
                ] {
                    let id = format!("bitvec.{}.{suffix}", case.id);
                    let setup = match case.op {
                        Op::AllFirst | Op::AllFull => {
                            "all query, full or first bit cleared; per logical query"
                        }
                        Op::Fold => "ordered fold of every bit, same mixing function",
                        Op::LastOne => "last set bit, reverse traversal; per logical query",
                        Op::Stream => {
                            "extend from identical bool iterator, preallocated before timing"
                        }
                        Op::Bytes => {
                            "materialize LSB0 bytes incl output allocation; upstream reverses each MSB0 byte"
                        }
                        Op::Ones => {
                            "sum set positions: local sparse iterator vs upstream boolean iterator"
                        }
                        Op::Append(_) => {
                            "prebuilt destination with room and source; append then empty source"
                        }
                        Op::Growth => "empty, no reserve; allocator growth policies may differ",
                        _ => "identical logical input; prepared storage outside timing",
                    };
                    let work = Workload {
                        id: &id,
                        lane: Stage::Timing,
                        seed,
                        items: n as u64,
                        unit: if matches!(case.op, Op::AllFirst | Op::AllFull | Op::LastOne) {
                            "query"
                        } else {
                            "input-bit"
                        },
                        setup,
                        allocator: "HostSystem vs upstream global System; upstream may realloc",
                        trace_digest: trace.index.iter().fold(seed, |s, &i| {
                            s.rotate_left(9) ^ (i as u64) ^ (u64::from(trace.values[i]) << 53)
                        }),
                        expected: trace.expected(),
                        comparison: Comparison::Paired(backend),
                    };
                    if suffix == "u32" {
                        trace.run::<Ref<u32>>(cfg, out, &work)?;
                    } else {
                        trace.run::<Ref<usize>>(cfg, out, &work)?;
                    }
                }
            }
        }
        Ok(())
    }
}
