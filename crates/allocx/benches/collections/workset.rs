#[path = "workset/profile.rs"]
mod profile;
#[path = "workset/types.rs"]
mod types;

use std::{fs, path::Path};

use crate::{
    common::Harness,
    options::{BenchOptions, BenchmarkPart, MAX_BENCH_ITEMS, TreeImplementation, WorkingSetMode},
};

pub(crate) use self::types::{CostlyKey, WideKey, WideValue};

use self::{
    profile::WorkloadProfiler,
    types::{WorkloadFamily, WorkloadProfile},
};

const CALIBRATION_ITEMS: usize = 1_024;
const MAX_ADJUSTMENTS: usize = 6;
const MAX_SMALL_SEARCH_STEPS: usize = usize::BITS as usize;
const FULL_WORKING_SET_MULTIPLIER: usize = 4;

pub(crate) struct WorkloadPlan {
    implementation: TreeImplementation,
    custom_items: bool,
    mode: WorkingSetMode,
    llc_bytes: usize,
    target_bytes: usize,
    seed: u64,
    profiles: Vec<WorkloadProfile>,
}

impl WorkloadPlan {
    pub(crate) fn build(
        harness: &Harness,
        options: &BenchOptions,
        implementation: TreeImplementation,
    ) -> Result<Self, String> {
        let llc_bytes = harness.last_level_cache_bytes();
        if llc_bytes == 0 {
            return Err(
                "unable to detect LLC; pass --llc-bytes with the pinned benchmark CPU".into(),
            );
        }
        if !harness.has_single_cpu_affinity() {
            return Err(
                "tree workset planning requires a single-CPU affinity; pin with taskset".into(),
            );
        }
        let target_bytes = match options.working_set() {
            WorkingSetMode::Small => llc_bytes / 2,
            WorkingSetMode::Full => llc_bytes
                .checked_mul(FULL_WORKING_SET_MULTIPLIER)
                .ok_or_else(|| "4x LLC target overflows this platform".to_owned())?,
        };
        if target_bytes == 0 {
            return Err("LLC is too small to define a working-set target".into());
        }

        if let Some(path) = options.frozen_plan() {
            let mut plan = Self::read_plan(path)?;
            plan.check_request(
                options.working_set(),
                llc_bytes,
                harness.seed(),
                implementation,
            )?;
            let sizes = plan
                .profiles
                .iter()
                .map(|profile| (profile.family(), profile.items()))
                .collect::<Vec<_>>();
            let measured_profiles = WorkloadProfiler::measure_all(harness, &sizes, implementation)?;
            if measured_profiles != plan.profiles {
                return Err("frozen workload profile does not match measured tree sizes".into());
            }
            plan.implementation = implementation;
            plan.profiles = measured_profiles;
            plan.validate_limits()?;
            return Ok(plan);
        }

        let uses_fixed_items_plan = options.items_plan().is_some();
        let fixed_profiles = if let Some(path) = options.items_plan() {
            let loaded = Self::read_plan(path)?;
            loaded.check_request(
                options.working_set(),
                llc_bytes,
                harness.seed(),
                implementation,
            )?;
            Some((loaded.profiles, loaded.custom_items))
        } else {
            None
        };

        let explicit_items = options.items();
        let mut custom_items = explicit_items.is_some();
        let mut profiles = if let Some((fixed, fixed_custom_items)) = fixed_profiles {
            custom_items = fixed_custom_items;
            let sizes: Vec<_> = fixed
                .into_iter()
                .map(|profile| (profile.family(), profile.items()))
                .collect();
            WorkloadProfiler::measure_all(harness, &sizes, implementation)?
        } else if let Some(items) = explicit_items {
            Self::validate_item_count(items)?;
            WorkloadProfiler::measure_all(
                harness,
                &WorkloadFamily::ALL.map(|family| (family, items)),
                implementation,
            )?
        } else {
            let calibration = WorkloadProfiler::measure_all(
                harness,
                &WorkloadFamily::ALL.map(|family| (family, CALIBRATION_ITEMS)),
                implementation,
            )?;
            let sizes = Self::initial_sizes(options.working_set(), target_bytes, &calibration)?;
            WorkloadProfiler::measure_all(harness, &sizes, implementation)?
        };

        if explicit_items.is_none() && !uses_fixed_items_plan {
            profiles = Self::adjust_to_target(
                harness,
                options.working_set(),
                target_bytes,
                profiles,
                implementation,
            )?;
        }
        let plan = Self {
            implementation,
            custom_items,
            mode: options.working_set(),
            llc_bytes,
            target_bytes,
            seed: harness.seed(),
            profiles,
        };
        plan.validate_limits()?;
        if let Some(path) = options.write_plan() {
            plan.write_plan(path)?;
        }
        Ok(plan)
    }

    fn items(&self, family: WorkloadFamily) -> usize {
        self.profiles
            .iter()
            .find(|profile| profile.family() == family)
            .map(|profile| profile.items())
            .unwrap_or(0)
    }

    pub(crate) fn standard_items(&self) -> usize {
        self.items(WorkloadFamily::StandardMap)
    }

    pub(crate) fn costly_ord_items(&self) -> usize {
        self.items(WorkloadFamily::CostlyOrdMap)
    }

    pub(crate) fn layout_map_items(&self, key_bytes: usize, value_bytes: usize) -> usize {
        let family = match (key_bytes, value_bytes) {
            (4, 4) => WorkloadFamily::LayoutMap4By4,
            (4, 32) => WorkloadFamily::LayoutMap4By32,
            (32, 4) => WorkloadFamily::LayoutMap32By4,
            (32, 32) => WorkloadFamily::LayoutMap32By32,
            _ => return 0,
        };
        self.items(family)
    }

    pub(crate) fn layout_set_items(&self, key_bytes: usize) -> usize {
        match key_bytes {
            4 => self.items(WorkloadFamily::LayoutSet4),
            32 => self.items(WorkloadFamily::LayoutSet32),
            _ => 0,
        }
    }

    pub(crate) fn is_gate_eligible(&self, part: BenchmarkPart) -> bool {
        self.mode == WorkingSetMode::Full && part == BenchmarkPart::All && !self.custom_items
    }

    pub(crate) fn print_metadata(&self, part: BenchmarkPart) {
        println!("meta,tree,{}", self.implementation.name());
        println!("meta,working_set,{}", self.mode.name());
        println!(
            "meta,gate,{}",
            if self.mode == WorkingSetMode::Small {
                "not-applicable"
            } else if self.is_gate_eligible(part) {
                "eligible-only-after-all-workloads"
            } else if self.custom_items {
                "exploratory-custom-items-run"
            } else {
                "exploratory-partial-run"
            }
        );
        println!("meta,custom_items,{}", self.custom_items);
        println!("meta,llc_bytes,{}", self.llc_bytes);
        println!("meta,target_bytes,{}", self.target_bytes);
        for profile in &self.profiles {
            println!(
                "workset-profile,{},{},{},{},{},{},{},{}",
                profile.family().name(),
                profile.items(),
                profile.standard_tree_bytes(),
                profile.allocx_tree_bytes(),
                profile.input_buffer_bytes(),
                profile.effective_working_set_bytes(),
                self.llc_bytes,
                self.target_bytes
            );
        }
    }

    fn initial_sizes(
        mode: WorkingSetMode,
        target_bytes: usize,
        calibration: &[WorkloadProfile],
    ) -> Result<Vec<(WorkloadFamily, usize)>, String> {
        match mode {
            WorkingSetMode::Small => {
                let max_calibration_bytes = calibration
                    .iter()
                    .map(WorkloadProfile::effective_working_set_bytes)
                    .max()
                    .unwrap_or(0);
                let items = target_bytes
                    .saturating_mul(CALIBRATION_ITEMS)
                    .checked_div(max_calibration_bytes.max(1))
                    .unwrap_or(1)
                    .clamp(1, MAX_BENCH_ITEMS);
                Ok(WorkloadFamily::ALL.map(|family| (family, items)).into())
            }
            WorkingSetMode::Full => {
                let mut sizes: Vec<_> = WorkloadFamily::ALL
                    .iter()
                    .map(|family| {
                        let profile = calibration
                            .iter()
                            .find(|profile| profile.family() == *family)
                            .ok_or_else(|| {
                                format!("missing calibration profile for {}", family.name())
                            })?;
                        let bytes_per_item = profile
                            .tree_minimum_bytes()
                            .checked_div(profile.items())
                            .unwrap_or(1)
                            .max(1);
                        let items = target_bytes
                            .div_ceil(bytes_per_item)
                            .clamp(1, MAX_BENCH_ITEMS);
                        Ok((*family, items))
                    })
                    .collect::<Result<_, String>>()?;
                let standard_items = sizes
                    .iter()
                    .filter(|(family, _)| {
                        matches!(
                            family,
                            WorkloadFamily::StandardMap | WorkloadFamily::StandardSet
                        )
                    })
                    .map(|(_, items)| *items)
                    .max()
                    .unwrap_or(1);
                for (family, items) in &mut sizes {
                    if matches!(
                        family,
                        WorkloadFamily::StandardMap | WorkloadFamily::StandardSet
                    ) {
                        *items = standard_items;
                    }
                }
                Ok(sizes)
            }
        }
    }

    fn adjust_to_target(
        harness: &Harness,
        mode: WorkingSetMode,
        target_bytes: usize,
        profiles: Vec<WorkloadProfile>,
        implementation: TreeImplementation,
    ) -> Result<Vec<WorkloadProfile>, String> {
        if mode == WorkingSetMode::Small {
            return Self::adjust_small_to_target(harness, target_bytes, profiles, implementation);
        }
        Self::adjust_full_to_target(harness, target_bytes, profiles, implementation)
    }

    fn adjust_full_to_target(
        harness: &Harness,
        target_bytes: usize,
        mut profiles: Vec<WorkloadProfile>,
        implementation: TreeImplementation,
    ) -> Result<Vec<WorkloadProfile>, String> {
        for _ in 0..MAX_ADJUSTMENTS {
            let mut sizes = Vec::with_capacity(profiles.len());
            let mut all_pass = true;
            for profile in &profiles {
                let minimum = profile.tree_minimum_bytes();
                if minimum >= target_bytes {
                    sizes.push((profile.family(), profile.items()));
                    continue;
                }
                all_pass = false;
                let scaled = profile
                    .items()
                    .saturating_mul(target_bytes)
                    .checked_div(minimum.max(1))
                    .unwrap_or(MAX_BENCH_ITEMS)
                    .saturating_mul(105)
                    .checked_div(100)
                    .unwrap_or(MAX_BENCH_ITEMS)
                    .max(profile.items().saturating_add(1));
                sizes.push((profile.family(), scaled.min(MAX_BENCH_ITEMS)));
            }
            let standard_items = sizes
                .iter()
                .filter(|(family, _)| {
                    matches!(
                        family,
                        WorkloadFamily::StandardMap | WorkloadFamily::StandardSet
                    )
                })
                .map(|(_, items)| *items)
                .max()
                .unwrap_or(1);
            for (family, items) in &mut sizes {
                if matches!(
                    family,
                    WorkloadFamily::StandardMap | WorkloadFamily::StandardSet
                ) {
                    *items = standard_items;
                }
            }
            if all_pass {
                return Ok(profiles);
            }
            WorkloadProfiler::validate_sizes(&sizes)?;
            profiles = WorkloadProfiler::measure_all(harness, &sizes, implementation)?;
        }
        Err(format!(
            "workset sizing did not converge within {MAX_ADJUSTMENTS} profile adjustments"
        ))
    }

    fn adjust_small_to_target(
        harness: &Harness,
        target_bytes: usize,
        mut profiles: Vec<WorkloadProfile>,
        implementation: TreeImplementation,
    ) -> Result<Vec<WorkloadProfile>, String> {
        let mut current_items = profiles.first().map(|profile| profile.items()).unwrap_or(1);
        let mut lower = 0;
        let mut upper = None;
        let mut best_profiles = None;
        for _ in 0..MAX_SMALL_SEARCH_STEPS {
            let measured_bytes = profiles
                .iter()
                .map(WorkloadProfile::effective_working_set_bytes)
                .max()
                .unwrap_or(0);
            if measured_bytes <= target_bytes {
                lower = current_items;
                best_profiles = Some(profiles);
                if lower == MAX_BENCH_ITEMS {
                    return best_profiles.ok_or_else(|| "small workset has no safe size".into());
                }
                if let Some(upper_items) = upper {
                    if upper_items - lower <= 1 {
                        return best_profiles
                            .ok_or_else(|| "small workset has no safe size".into());
                    }
                    current_items = lower + (upper_items - lower) / 2;
                } else {
                    current_items = lower.saturating_mul(2).min(MAX_BENCH_ITEMS);
                    if current_items == lower {
                        return best_profiles
                            .ok_or_else(|| "small workset has no safe size".into());
                    }
                }
            } else {
                upper = Some(current_items);
                if lower == 0 {
                    if current_items <= 1 {
                        return Err(format!(
                            "small working-set limit is {target_bytes} bytes; even one item exceeds it"
                        ));
                    }
                    current_items = current_items
                        .saturating_mul(target_bytes)
                        .checked_div(measured_bytes)
                        .unwrap_or(1)
                        .saturating_mul(95)
                        .checked_div(100)
                        .unwrap_or(1)
                        .max(1)
                        .min(current_items - 1);
                } else {
                    if current_items - lower <= 1 {
                        return best_profiles
                            .ok_or_else(|| "small workset has no safe size".into());
                    }
                    current_items = lower + (current_items - lower) / 2;
                }
            }
            let sizes = WorkloadFamily::ALL.map(|family| (family, current_items));
            profiles = WorkloadProfiler::measure_all(harness, &sizes, implementation)?;
        }
        best_profiles.ok_or_else(|| "small workset sizing did not converge".into())
    }

    fn validate_limits(&self) -> Result<(), String> {
        WorkloadProfiler::validate_sizes(
            &self
                .profiles
                .iter()
                .map(|profile| (profile.family(), profile.items()))
                .collect::<Vec<_>>(),
        )?;
        if self.mode == WorkingSetMode::Small
            && self
                .profiles
                .iter()
                .any(|profile| profile.items() != self.profiles[0].items())
        {
            return Err("small working-set plan must use one common item count".into());
        }
        let standard_map_items = self.items(WorkloadFamily::StandardMap);
        let standard_set_items = self.items(WorkloadFamily::StandardSet);
        if standard_map_items != standard_set_items {
            return Err("standard Map and Set must use the same item count".into());
        }
        match self.mode {
            WorkingSetMode::Small => {
                let failures: Vec<_> = self
                    .profiles
                    .iter()
                    .filter(|profile| profile.effective_working_set_bytes() > self.target_bytes)
                    .collect();
                if !failures.is_empty() {
                    return Err(format!(
                        "small working-set limit is {} bytes (50% LLC); {} exceeds it after measuring both trees and estimating input buffers",
                        self.target_bytes,
                        failures
                            .iter()
                            .map(|profile| format!(
                                "{}={} bytes",
                                profile.family().name(),
                                profile.effective_working_set_bytes()
                            ))
                            .collect::<Vec<_>>()
                            .join(", ")
                    ));
                }
            }
            WorkingSetMode::Full => {
                let failures: Vec<_> = self
                    .profiles
                    .iter()
                    .filter(|profile| profile.tree_minimum_bytes() < self.target_bytes)
                    .collect();
                if !failures.is_empty() {
                    return Err(format!(
                        "full working-set requirement is {} bytes per std and {} tree (4x LLC); {} failed preflight",
                        self.target_bytes,
                        self.implementation.name(),
                        failures
                            .iter()
                            .map(|profile| format!(
                                "{} at {} items: std={} bytes, allocx={} bytes",
                                profile.family().name(),
                                profile.items(),
                                profile.standard_tree_bytes(),
                                profile.allocx_tree_bytes()
                            ))
                            .collect::<Vec<_>>()
                            .join("; ")
                    ));
                }
            }
        }
        Ok(())
    }

    fn validate_item_count(items: usize) -> Result<(), String> {
        if items == 0 || items > MAX_BENCH_ITEMS {
            return Err(format!("items must be between 1 and {MAX_BENCH_ITEMS}"));
        }
        Ok(())
    }

    fn check_request(
        &self,
        mode: WorkingSetMode,
        llc_bytes: usize,
        seed: u64,
        implementation: TreeImplementation,
    ) -> Result<(), String> {
        let expected_target = match mode {
            WorkingSetMode::Small => llc_bytes / 2,
            WorkingSetMode::Full => llc_bytes
                .checked_mul(FULL_WORKING_SET_MULTIPLIER)
                .ok_or_else(|| "4x LLC target overflows this platform".to_owned())?,
        };
        if self.mode != mode
            || self.llc_bytes != llc_bytes
            || self.target_bytes != expected_target
            || self.seed != seed
            || self.implementation != implementation
        {
            return Err("workload plan tree, mode, LLC, or seed does not match this run".into());
        }
        Ok(())
    }

    fn write_plan(&self, path: &Path) -> Result<(), String> {
        let mut content = format!(
            "allocx-tree-workset-v2\ntree={}\ncustom_items={}\nmode={}\nllc_bytes={}\ntarget_bytes={}\nseed={:#x}\n",
            self.implementation.name(),
            self.custom_items,
            self.mode.name(),
            self.llc_bytes,
            self.target_bytes,
            self.seed
        );
        for profile in &self.profiles {
            content.push_str(&format!(
                "family={},items={},std_tree_bytes={},allocx_tree_bytes={},input_buffer_bytes={}\n",
                profile.family().name(),
                profile.items(),
                profile.standard_tree_bytes(),
                profile.allocx_tree_bytes(),
                profile.input_buffer_bytes()
            ));
        }
        fs::write(path, content)
            .map_err(|error| format!("could not write plan {}: {error}", path.display()))
    }

    fn read_plan(path: &Path) -> Result<Self, String> {
        let content = fs::read_to_string(path)
            .map_err(|error| format!("could not read plan {}: {error}", path.display()))?;
        let mut lines = content.lines();
        if lines.next() != Some("allocx-tree-workset-v2") {
            return Err(format!(
                "unsupported workload plan format: {}",
                path.display()
            ));
        }
        let mut implementation = None;
        let mut custom_items = None;
        let mut mode = None;
        let mut llc_bytes = None;
        let mut target_bytes = None;
        let mut seed = None;
        let mut profiles = Vec::new();
        for line in lines {
            if let Some(value) = line.strip_prefix("tree=") {
                if implementation.is_some() {
                    return Err(format!(
                        "duplicate tree in workload plan {}",
                        path.display()
                    ));
                }
                implementation = Some(match value {
                    "btree" => TreeImplementation::Btree,
                    "bplus" => TreeImplementation::Bplus,
                    _ => return Err(format!("invalid tree in {}", path.display())),
                });
            } else if let Some(value) = line.strip_prefix("custom_items=") {
                if custom_items.is_some() {
                    return Err(format!(
                        "duplicate custom_items in workload plan {}",
                        path.display()
                    ));
                }
                custom_items = Some(match value {
                    "true" => true,
                    "false" => false,
                    _ => return Err(format!("invalid custom_items in {}", path.display())),
                });
            } else if let Some(value) = line.strip_prefix("mode=") {
                if mode.is_some() {
                    return Err(format!(
                        "duplicate mode in workload plan {}",
                        path.display()
                    ));
                }
                mode = Some(match value {
                    "small" => WorkingSetMode::Small,
                    "full" => WorkingSetMode::Full,
                    _ => return Err(format!("invalid working-set mode in {}", path.display())),
                });
            } else if let Some(value) = line.strip_prefix("llc_bytes=") {
                if llc_bytes.is_some() {
                    return Err(format!("duplicate LLC in workload plan {}", path.display()));
                }
                llc_bytes = Some(parse_plan_usize(value, path)?);
            } else if let Some(value) = line.strip_prefix("target_bytes=") {
                if target_bytes.is_some() {
                    return Err(format!(
                        "duplicate target in workload plan {}",
                        path.display()
                    ));
                }
                target_bytes = Some(parse_plan_usize(value, path)?);
            } else if let Some(value) = line.strip_prefix("seed=") {
                if seed.is_some() {
                    return Err(format!(
                        "duplicate seed in workload plan {}",
                        path.display()
                    ));
                }
                seed = Some(parse_plan_u64(value, path)?);
            } else if let Some(value) = line.strip_prefix("family=") {
                profiles.push(parse_profile(value, path)?);
            } else if !line.is_empty() {
                return Err(format!(
                    "invalid workload plan row in {}: {line}",
                    path.display()
                ));
            }
        }
        let plan = Self {
            implementation: implementation
                .ok_or_else(|| format!("plan lacks tree: {}", path.display()))?,
            custom_items: custom_items
                .ok_or_else(|| format!("plan lacks custom_items: {}", path.display()))?,
            mode: mode.ok_or_else(|| format!("plan lacks mode: {}", path.display()))?,
            llc_bytes: llc_bytes.ok_or_else(|| format!("plan lacks LLC: {}", path.display()))?,
            target_bytes: target_bytes
                .ok_or_else(|| format!("plan lacks target: {}", path.display()))?,
            seed: seed.ok_or_else(|| format!("plan lacks seed: {}", path.display()))?,
            profiles,
        };
        plan.validate_limits()?;
        Ok(plan)
    }
}

fn parse_profile(value: &str, path: &Path) -> Result<WorkloadProfile, String> {
    let mut fields = value.split(',');
    let family = parse_family(fields.next().unwrap_or_default())
        .ok_or_else(|| format!("invalid family in workload plan {}", path.display()))?;
    let items = parse_plan_field(fields.next(), "items", path)?;
    let standard_tree_bytes = parse_plan_field(fields.next(), "std_tree_bytes", path)?;
    let allocx_tree_bytes = parse_plan_field(fields.next(), "allocx_tree_bytes", path)?;
    let input_buffer_bytes = parse_plan_field(fields.next(), "input_buffer_bytes", path)?;
    if fields.next().is_some() {
        return Err(format!(
            "too many fields in workload plan {}",
            path.display()
        ));
    }
    Ok(WorkloadProfile::from_record(
        family,
        items,
        standard_tree_bytes,
        allocx_tree_bytes,
        input_buffer_bytes,
    ))
}

fn parse_plan_field(value: Option<&str>, name: &str, path: &Path) -> Result<usize, String> {
    let field = value.ok_or_else(|| format!("plan lacks {name}: {}", path.display()))?;
    let (key, raw) = field
        .split_once('=')
        .ok_or_else(|| format!("invalid {name} in workload plan {}", path.display()))?;
    if key != name {
        return Err(format!(
            "expected {name} in workload plan {}",
            path.display()
        ));
    }
    parse_plan_usize(raw, path)
}

fn parse_plan_usize(value: &str, path: &Path) -> Result<usize, String> {
    value.parse::<usize>().map_err(|_| {
        format!(
            "invalid integer in workload plan {}: {value}",
            path.display()
        )
    })
}

fn parse_plan_u64(value: &str, path: &Path) -> Result<u64, String> {
    let raw = value.strip_prefix("0x").unwrap_or(value);
    u64::from_str_radix(raw, if value.starts_with("0x") { 16 } else { 10 })
        .map_err(|_| format!("invalid seed in workload plan {}: {value}", path.display()))
}

fn parse_family(value: &str) -> Option<WorkloadFamily> {
    WorkloadFamily::ALL
        .into_iter()
        .find(|family| family.name() == value)
}
