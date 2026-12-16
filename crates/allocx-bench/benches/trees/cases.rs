//! Fixed, implementation-independent tree-v1 matrix.

use std::{
    io::{Error, Result},
    mem::size_of,
};

use allocx_bench::BenchConfig;

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Build {
    Ascending,
    Random,
    Reverse,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Method {
    Contains,
    Get,
    Value,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Pattern {
    Sequential,
    Random,
    Hot,
    Miss,
    RandomMiss,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Op {
    Insert,
    Remove(bool),
    Update,
    Lookup(Pattern, Method),
    Iterate,
    Interleaved,
    Nth(bool),
    Range,
    RangeMiss,
    RangeNth(bool),
    Pop(bool),
    Mutate,
    Clone,
    Clear,
}

impl Op {
    #[cfg(not(feature = "diagnostics"))]
    pub(super) fn changes(self) -> bool {
        matches!(
            self,
            Self::Insert
                | Self::Remove(_)
                | Self::Update
                | Self::Pop(_)
                | Self::Clear
                | Self::Mutate
        )
    }

    pub(super) fn empties(self) -> bool {
        matches!(self, Self::Remove(_) | Self::Pop(_) | Self::Clear)
    }

    pub(super) fn units(self, n: usize) -> (&'static str, u64) {
        match self {
            Self::Nth(_) | Self::RangeNth(_) | Self::RangeMiss => ("call", 1),
            Self::Range => ("entry", (n * 3 / 4 - n / 4 + 1) as u64),
            Self::Iterate | Self::Interleaved | Self::Clear | Self::Clone => ("entry", n as u64),
            Self::Lookup(_, _) => ("query", 4096),
            _ => ("operation", n as u64),
        }
    }

    fn name(self) -> &'static str {
        match self {
            Self::Insert => "insert",
            Self::Remove(true) => "remove-random",
            Self::Remove(false) => "remove-sequential",
            Self::Update => "update-random",
            Self::Lookup(pattern, _) => match pattern {
                Pattern::Sequential => "hit-sequential",
                Pattern::Random => "hit-random",
                Pattern::Hot => "hit-skewed-hot",
                Pattern::Miss => "miss-sequential",
                Pattern::RandomMiss => "miss-random",
            },
            Self::Iterate => "iterate",
            Self::Interleaved => "iterate-interleaved-ends",
            Self::Nth(false) => "iterate-nth",
            Self::Nth(true) => "iterate-nth-back",
            Self::Range => "range-hit",
            Self::RangeMiss => "range-miss",
            Self::RangeNth(false) => "range-nth",
            Self::RangeNth(true) => "range-nth-back",
            Self::Pop(false) => "pop-first",
            Self::Pop(true) => "pop-last",
            Self::Mutate => "get-mut",
            Self::Clone => "clone",
            Self::Clear => "clear",
        }
    }
}

pub(super) struct Case {
    id: String,
    order: Build,
    op: Op,
}

impl Case {
    pub(super) fn id(&self) -> &str {
        &self.id
    }

    pub(super) fn order(&self) -> Build {
        self.order
    }

    pub(super) fn op(&self) -> Op {
        self.op
    }

    fn new(family: &str, order: Build, op: Op) -> Self {
        let build = match order {
            Build::Random => "random",
            Build::Reverse => "reverse",
            Build::Ascending => "ascending",
        };
        let method = match op {
            Op::Lookup(_, method) if family.starts_with("layout-map") => match method {
                Method::Contains => ".contains-key",
                Method::Get => ".get",
                Method::Value => ".get-value",
            },
            _ => "",
        };
        let id = format!("tree.v1.{family}.{build}.{}{method}", op.name());
        Self { id, order, op }
    }

    pub(super) fn select(part: &str, family: &str) -> Vec<Self> {
        let mut cases = Vec::new();
        let mut add = |group: &str, build, op| cases.push(Self::new(group, build, op));
        let standard = family.starts_with("standard");
        let layout = family.starts_with("layout");
        let map = family.contains("map");
        let orders = [Build::Ascending, Build::Random];
        if cfg!(feature = "diagnostics") {
            for order in orders {
                add(family, order, Op::Insert);
            }
            if standard {
                add(family, Build::Reverse, Op::Insert);
            }
            return cases;
        }

        if part != "layout" && (!layout || family == "layout-map-k32-v32") {
            let group = if layout { "wide-map" } else { family };
            let method = if map { Method::Value } else { Method::Contains };
            for order in orders {
                add(group, order, Op::Insert);
                if standard && order == Build::Ascending {
                    continue;
                }
                for pattern in [
                    Pattern::Sequential,
                    Pattern::Random,
                    Pattern::Hot,
                    Pattern::Miss,
                ] {
                    add(group, order, Op::Lookup(pattern, method));
                }
                add(group, order, Op::Remove(false));
                add(group, order, Op::Remove(true));
            }
            if standard {
                add(group, Build::Reverse, Op::Insert);
                let api = if map { "api-map" } else { "api-set" };
                for op in [
                    Op::Iterate,
                    Op::Interleaved,
                    Op::Nth(false),
                    Op::Nth(true),
                    Op::Range,
                    Op::RangeMiss,
                    Op::RangeNth(false),
                    Op::RangeNth(true),
                    Op::Pop(false),
                    Op::Pop(true),
                ] {
                    add(api, Build::Random, op);
                }
                if map {
                    for op in [Op::Mutate, Op::Clone, Op::Clear] {
                        add(api, Build::Random, op);
                    }
                }
            }
        }
        if part != "standard" && layout {
            for op in [Op::Insert, Op::Remove(true), Op::Update] {
                add(family, Build::Random, op);
            }
            for pattern in [
                Pattern::Sequential,
                Pattern::Random,
                Pattern::Hot,
                Pattern::RandomMiss,
            ] {
                add(family, Build::Random, Op::Lookup(pattern, Method::Contains));
                if map {
                    add(family, Build::Random, Op::Lookup(pattern, Method::Get));
                    if pattern != Pattern::RandomMiss {
                        add(family, Build::Random, Op::Lookup(pattern, Method::Value));
                    }
                }
            }
        }
        cases
    }

    pub(super) fn items<K, V, A, X>(config: &BenchConfig) -> Result<usize> {
        let options = config.inputs();
        let payload = size_of::<K>() + size_of::<V>();
        let n = match options.size.as_str() {
            "smoke" => 256,
            "small" => 32_768,
            "custom" => options
                .items
                .ok_or_else(|| Error::other("custom needs --items"))?,
            "full" => {
                // Both trees store every key/value as an owned, unpacked
                // object. Subtract a common conservative inline allowance
                // rather than picking different N for different tree handles.
                if size_of::<A>().max(size_of::<X>()) > 4096 {
                    return Err(Error::other("tree handle exceeds the inline allowance"));
                }
                let target = options
                    .llc_bytes
                    .and_then(|llc| llc.checked_mul(4))
                    .and_then(|bytes| bytes.checked_add(4096))
                    .ok_or_else(|| Error::other("full requires a valid LLC size"))?;
                usize::try_from(target.div_ceil(payload as u64))
                    .map_err(|_| Error::other("workset exceeds address space"))?
                    .max(256)
            }
            _ => return Err(Error::other("unknown tree size")),
        };
        // The bound also makes all odd misses, N*3/4 and right-of-last ranges safe.
        if !(32..=(u32::MAX as usize / 4)).contains(&n) {
            return Err(Error::other("tree size must be in 32..=1073741823"));
        }
        // Conservative envelope for traces, two concurrent fixtures, a full clone,
        // and node slack. This is admission control, not an allocator guarantee.
        let budget = (n as u64) * (8 * payload as u64 + 384) + 4 * 1024 * 1024;
        if options.memory_bytes.is_some_and(|max| max < budget) || usize::try_from(budget).is_err()
        {
            return Err(Error::other(format!(
                "tree workset needs a budget of {budget} bytes"
            )));
        }
        Ok(n)
    }
}
