//! Shared geometry and controller adapter. The OS mapping never outlives its metadata.

use core::{alloc::Layout, fmt::Debug, mem::MaybeUninit, panic::Location};
use std::{
    env,
    io::{Error, Result},
};

use allocx_bench::{BenchConfig, Observation, Output, Stage, Workload, pin_current_worker};
use allocx_core::AllocRequest;
use allocx_source::{Extent, ExtentSource};
use allocx_vm::{PageState, VmMode, VmOptions, VmPlan, VmSource};

pub(super) struct Input {
    pub(super) pages: usize,
    pub(super) page: usize,
    pub(super) seed: u64,
}

pub(super) struct Host;

impl Host {
    pub(super) fn run(
        identity: &str,
        suite: fn(&BenchConfig, &mut Output, &Input) -> Result<()>,
    ) -> Result<()> {
        let Some(config) = BenchConfig::parse(env::args_os().skip(1))? else {
            println!("Use scripts/bench.py run -p allocx-vm; see benches/vm/README.md");
            return Ok(());
        };
        let args = config.inputs();
        if args.stage == Stage::Identity {
            println!("{identity}");
            return Ok(());
        }
        if args.part != "all"
            || args.threads != 1
            || args.cpus.len() != 1
            || !args.params.is_empty()
        {
            return Err(Error::other(
                "VM requires part all, one CPU and no parameters",
            ));
        }
        let pages = match (args.size.as_str(), args.items) {
            ("smoke", None) => 128,
            ("small", None) => 1024,
            ("custom", Some(n @ 64..=8192)) => n,
            _ => return Err(Error::other("VM requires smoke, small or 64..=8192 pages")),
        };
        pin_current_worker(args.cpus[0])?;
        let page = VmPlan::try_new(1, VmMode::Flat, VmOptions::default())
            .map_err(Error::other)?
            .page_size();
        if args
            .memory_bytes
            .is_some_and(|limit| limit < (2 * (pages + 15) * page) as u64)
        {
            return Err(Error::other("not enough bytes for two VM reservations"));
        }
        let mut out = Output::open(&config)?;
        for &seed in &args.seeds {
            suite(&config, &mut out, &Input { pages, page, seed })?;
        }
        out.finish()
    }

    #[track_caller]
    pub(super) fn check<T: Debug + PartialEq>(observed: T, expected: T) -> Result<()> {
        if observed == expected {
            Ok(())
        } else {
            Err(Error::other(format!(
                "{}: expected {expected:?}, got {observed:?}",
                Location::caller()
            )))
        }
    }

    pub(super) fn request(bytes: usize, align: usize) -> AllocRequest {
        AllocRequest::try_new(Layout::from_size_align(bytes, align).expect("page layout"))
            .expect("nonempty layout")
    }

    // All callers keep leases local to their originating source. Nothing derived
    // from a lease is used after passing the original extent here.
    pub(super) fn release(source: &mut VmSource<'_>, lease: Extent) {
        // SAFETY: The unique, unchanged, live lease is returned exactly once.
        unsafe { source.release_extent(lease) }
    }

    pub(super) fn touch(lease: &Extent, page: usize, value: u8) {
        for offset in (0..lease.len()).step_by(page) {
            // SAFETY: Each offset is in this active lease and there are no derived views.
            unsafe { lease.base().as_ptr().add(offset).write_volatile(value) };
        }
    }

    pub(super) fn check_touch(lease: &Extent, page: usize, value: u8) -> usize {
        let mut bytes = 0;
        for offset in (0..lease.len()).step_by(page) {
            // SAFETY: touch initialized each byte in this still-live lease.
            let observed = unsafe { lease.base().as_ptr().add(offset).read_volatile() };
            assert_eq!(observed, value);
            bytes += 1;
        }
        bytes
    }
}

pub(super) struct Table {
    plan: VmPlan,
    flat: Vec<PageState>,
    indexed: Vec<MaybeUninit<u8>>,
}

impl Table {
    pub(super) fn new(plan: VmPlan) -> Self {
        let flat = plan.page_layout().mode() == VmMode::Flat;
        let layout = plan.metadata_layout();
        Self {
            plan,
            flat: vec![PageState::ReservedFree; if flat { plan.page_count() } else { 0 }],
            indexed: vec![
                MaybeUninit::uninit();
                if flat {
                    0
                } else {
                    layout.size() + layout.align() - 1
                }
            ],
        }
    }

    pub(super) fn open(&mut self) -> VmSource<'_> {
        if self.flat.is_empty() {
            let layout = self.plan.metadata_layout();
            let start = self.indexed.as_ptr().align_offset(layout.align());
            VmSource::try_indexed_in(self.plan, &mut self.indexed[start..start + layout.size()])
        } else {
            VmSource::try_with_options(
                self.plan.reserved_len(),
                &mut self.flat,
                self.plan.options(),
            )
        }
        .expect("reserve native mapping")
    }
}

pub(super) struct Metrics<'a> {
    out: &'a mut Output,
    work: &'a Workload<'a>,
    name: &'a str,
}

impl<'a> Metrics<'a> {
    pub(super) fn new(out: &'a mut Output, work: &'a Workload<'a>, name: &'a str) -> Self {
        Self { out, work, name }
    }

    pub(super) fn unavailable(
        &mut self,
        stage: &str,
        key: &str,
        unit: &str,
        reason: &str,
    ) -> Result<()> {
        self.out.observation(
            self.work,
            self.name,
            Observation {
                stage,
                key,
                index: 0,
                value: None,
                unit,
                quality: "exact",
                reason,
            },
        )
    }

    pub(super) fn write(&mut self, stage: &str, key: &str, value: usize, unit: &str) -> Result<()> {
        self.out.observation(
            self.work,
            self.name,
            Observation {
                stage,
                key,
                index: 0,
                value: Some(value as u128),
                unit,
                quality: "exact",
                reason: "",
            },
        )
    }
}
