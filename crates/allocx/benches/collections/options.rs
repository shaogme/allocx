use std::{env, path::PathBuf};

const MIN_SAMPLES: usize = 10;
const INITIAL_SAMPLES: usize = 30;
pub(crate) const MAX_BENCH_ITEMS: usize = (u32::MAX as usize - 8_192) / 2;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum WorkingSetMode {
    Small,
    Full,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BenchmarkPart {
    Standard,
    Layout,
    All,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum TreeImplementation {
    Btree,
    Bplus,
}

impl TreeImplementation {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Btree => "btree",
            Self::Bplus => "bplus",
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(crate) enum BenchmarkSuite {
    Vec,
    String,
    Deque,
    LinkedList,
    BinaryHeap,
    Rc,
    Arc,
    Btree,
    Bplus,
    BplusLayoutProfile,
    BplusLayoutCounters,
    Box,
    Cow,
    Profile,
}

pub(crate) struct BenchOptions {
    max_samples: usize,
    cache_items: usize,
    items: Option<usize>,
    last_level_cache_bytes: Option<usize>,
    working_set: WorkingSetMode,
    part: BenchmarkPart,
    seed: u64,
    counter_case: Option<String>,
    items_plan: Option<PathBuf>,
    frozen_plan: Option<PathBuf>,
    write_plan: Option<PathBuf>,
    plan_only: bool,
    suites: Vec<BenchmarkSuite>,
    show_help: bool,
}

impl BenchmarkSuite {
    fn all() -> Vec<Self> {
        vec![
            Self::Vec,
            Self::String,
            Self::Deque,
            Self::LinkedList,
            Self::BinaryHeap,
            Self::Rc,
            Self::Arc,
            Self::Btree,
            Self::Bplus,
            Self::Box,
            Self::Cow,
            Self::Profile,
        ]
    }

    fn parse(value: &str) -> Option<Self> {
        match value {
            "vec" => Some(Self::Vec),
            "string" => Some(Self::String),
            "deque" => Some(Self::Deque),
            "linked-list" => Some(Self::LinkedList),
            "binary-heap" => Some(Self::BinaryHeap),
            "rc" => Some(Self::Rc),
            "arc" => Some(Self::Arc),
            "btree" => Some(Self::Btree),
            "bplus" => Some(Self::Bplus),
            "bplus-layout-profile" => Some(Self::BplusLayoutProfile),
            "bplus-layout-counters" => Some(Self::BplusLayoutCounters),
            "box" => Some(Self::Box),
            "cow" => Some(Self::Cow),
            "profile" => Some(Self::Profile),
            _ => None,
        }
    }

    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Vec => "vec",
            Self::String => "string",
            Self::Deque => "deque",
            Self::LinkedList => "linked-list",
            Self::BinaryHeap => "binary-heap",
            Self::Rc => "rc",
            Self::Arc => "arc",
            Self::Btree => "btree",
            Self::Bplus => "bplus",
            Self::BplusLayoutProfile => "bplus-layout-profile",
            Self::BplusLayoutCounters => "bplus-layout-counters",
            Self::Box => "box",
            Self::Cow => "cow",
            Self::Profile => "profile",
        }
    }
}

impl WorkingSetMode {
    pub(crate) fn name(self) -> &'static str {
        match self {
            Self::Small => "small",
            Self::Full => "full",
        }
    }
}

impl BenchOptions {
    pub(crate) fn parse(args: impl Iterator<Item = String>) -> Result<Self, String> {
        let mut max_samples =
            env_usize("ALLOCX_BENCH_MAX_SAMPLES", MIN_SAMPLES).clamp(MIN_SAMPLES, 60);
        let mut samples_were_set = false;
        let mut items = None;
        let mut llc_bytes = None;
        let mut working_set = WorkingSetMode::Small;
        let mut part = BenchmarkPart::All;
        let mut seed = 0x4a6f_7921_2026_1209;
        let mut counter_case = None;
        let mut items_plan = None;
        let mut frozen_plan = None;
        let mut write_plan = None;
        let mut plan_only = false;
        let mut suites = None;
        let mut show_help = false;
        let mut args = args.peekable();
        while let Some(argument) = args.next() {
            if argument == "--bench" {
                continue;
            }
            if argument == "--help" || argument == "-h" {
                show_help = true;
                continue;
            }
            if argument == "--plan-only" {
                plan_only = true;
                continue;
            }
            let (flag, inline_value) = argument
                .split_once('=')
                .map(|(flag, value)| (flag, Some(value.to_owned())))
                .unwrap_or((&argument, None));
            let value = match inline_value {
                Some(value) => value,
                None => args
                    .next()
                    .ok_or_else(|| format!("missing value for {flag}"))?,
            };
            match flag {
                "--suites" | "--suite" => {
                    if value == "all" {
                        if suites.is_some() {
                            return Err("--suites all cannot be combined with other suites".into());
                        }
                        suites = Some(BenchmarkSuite::all());
                    } else {
                        let selected = suites.get_or_insert_with(Vec::new);
                        for name in value.split(',') {
                            let suite = BenchmarkSuite::parse(name)
                                .ok_or_else(|| format!("unknown benchmark suite: {name}"))?;
                            if !selected.contains(&suite) {
                                selected.push(suite);
                            }
                        }
                    }
                }
                "--samples" => {
                    max_samples = parse_bounded(&value, "samples", MIN_SAMPLES, 60)?;
                    samples_were_set = true;
                }
                "--working-set" => {
                    working_set = match value.as_str() {
                        "small" => WorkingSetMode::Small,
                        "full" => WorkingSetMode::Full,
                        _ => return Err("working-set must be small or full".into()),
                    }
                }
                "--part" => {
                    part = match value.as_str() {
                        "standard" => BenchmarkPart::Standard,
                        "layout" => BenchmarkPart::Layout,
                        "all" => BenchmarkPart::All,
                        _ => return Err("part must be standard, layout, or all".into()),
                    }
                }
                "--items" => items = Some(parse_bounded(&value, "items", 1, MAX_BENCH_ITEMS)?),
                "--llc-bytes" => {
                    llc_bytes = Some(parse_bounded(&value, "llc-bytes", 1, usize::MAX)?)
                }
                "--seed" => seed = parse_seed(&value)?,
                "--counter-case" => counter_case = Some(value),
                "--items-plan" => items_plan = Some(PathBuf::from(value)),
                "--frozen-plan" => frozen_plan = Some(PathBuf::from(value)),
                "--write-plan" => write_plan = Some(PathBuf::from(value)),
                "--cache-items" | "--large-items" => {
                    return Err(format!(
                        "{flag} was removed; use --items for fixed sizes and --working-set for B+ benchmarks"
                    ));
                }
                _ => return Err(format!("unknown option: {flag}")),
            }
        }
        let selected = suites.unwrap_or_else(BenchmarkSuite::all);
        if selected.is_empty() {
            return Err("at least one benchmark suite must be selected".into());
        }
        if working_set == WorkingSetMode::Full && !samples_were_set {
            max_samples = INITIAL_SAMPLES;
        }
        let selected_tree_count = [BenchmarkSuite::Btree, BenchmarkSuite::Bplus]
            .into_iter()
            .filter(|suite| selected.contains(suite))
            .count();
        if (plan_only || write_plan.is_some() || items_plan.is_some() || frozen_plan.is_some())
            && selected_tree_count != 1
        {
            return Err(
                "workload plan options require exactly one of the btree or bplus suites".into(),
            );
        }
        if plan_only && frozen_plan.is_some() {
            return Err("--plan-only cannot be combined with --frozen-plan".into());
        }
        if items.is_some() && (items_plan.is_some() || frozen_plan.is_some()) {
            return Err("--items cannot be combined with a workload plan file".into());
        }
        if items_plan.is_some() && frozen_plan.is_some() {
            return Err("--items-plan cannot be combined with --frozen-plan".into());
        }
        Ok(Self {
            max_samples,
            cache_items: items.unwrap_or(8_192),
            items,
            last_level_cache_bytes: llc_bytes,
            working_set,
            part,
            seed,
            counter_case,
            items_plan,
            frozen_plan,
            write_plan,
            plan_only,
            suites: selected,
            show_help,
        })
    }

    pub(crate) fn max_samples(&self) -> usize {
        self.max_samples
    }

    pub(crate) fn cache_items(&self) -> usize {
        self.cache_items
    }

    pub(crate) fn items(&self) -> Option<usize> {
        self.items
    }

    pub(crate) fn last_level_cache_bytes(&self) -> Option<usize> {
        self.last_level_cache_bytes
    }

    pub(crate) fn working_set(&self) -> WorkingSetMode {
        self.working_set
    }

    pub(crate) fn part(&self) -> BenchmarkPart {
        self.part
    }

    pub(crate) fn seed(&self) -> u64 {
        self.seed
    }

    pub(crate) fn counter_case(&self) -> Option<&str> {
        self.counter_case.as_deref()
    }

    pub(crate) fn items_plan(&self) -> Option<&PathBuf> {
        self.items_plan.as_ref()
    }

    pub(crate) fn frozen_plan(&self) -> Option<&PathBuf> {
        self.frozen_plan.as_ref()
    }

    pub(crate) fn write_plan(&self) -> Option<&PathBuf> {
        self.write_plan.as_ref()
    }

    pub(crate) fn plan_only(&self) -> bool {
        self.plan_only
    }

    pub(crate) fn suites(&self) -> &[BenchmarkSuite] {
        &self.suites
    }

    pub(crate) fn show_help(&self) -> bool {
        self.show_help
    }

    pub(crate) fn print_help() {
        println!(
            "Usage: collections [--suites <all|list>] [--samples 10..60] [--working-set small|full] [--part standard|layout|all] [--llc-bytes N] [--items N] [--seed N] [--counter-case CASE]\n\
             Suites: vec,string,deque,linked-list,binary-heap,rc,arc,btree,bplus,bplus-layout-profile,bplus-layout-counters,box,cow,profile.\n\
             B-tree and B+ runs use the same 139 workloads; full mode defaults to 30 samples per process and validates each tree against 4x LLC.\n\
             Example: cargo bench -p allocx --bench collections --features benchmark-collections -- --suites btree --working-set small"
        );
    }
}

fn parse_bounded(value: &str, name: &str, minimum: usize, maximum: usize) -> Result<usize, String> {
    let parsed = value
        .parse::<usize>()
        .map_err(|_| format!("{name} must be a positive integer"))?;
    if !(minimum..=maximum).contains(&parsed) {
        return Err(format!("{name} must be between {minimum} and {maximum}"));
    }
    Ok(parsed)
}

fn parse_seed(value: &str) -> Result<u64, String> {
    if let Some(hexadecimal) = value.strip_prefix("0x") {
        u64::from_str_radix(hexadecimal, 16).map_err(|_| "seed must be an integer".to_owned())
    } else {
        value
            .parse::<u64>()
            .map_err(|_| "seed must be an integer".to_owned())
    }
}

fn env_usize(name: &str, default: usize) -> usize {
    env::var(name)
        .ok()
        .and_then(|value| value.parse().ok())
        .unwrap_or(default)
}
