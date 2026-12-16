//! Linux VM traces and isolated transitions; see vm/README.md.

#[path = "vm/fixture.rs"]
mod fixture;
#[path = "vm/profile.rs"]
mod profile;
#[path = "vm/search.rs"]
mod search;
#[cfg(not(feature = "diagnostics"))]
#[path = "vm/transitions.rs"]
mod transitions;

use std::io::Result;

use allocx_bench::{BenchConfig, Output};
use fixture::{Host, Input};
use profile::Profile;
use search::Index;

#[cfg(not(feature = "diagnostics"))]
use transitions::Step;

fn suite(config: &BenchConfig, out: &mut Output, input: &Input) -> Result<()> {
    Index::sample(config, out, input)?;
    #[cfg(not(feature = "diagnostics"))]
    Step::sample(config, out, input)?;
    Profile::sample(config, out, input)
}

fn main() -> Result<()> {
    let identity = if cfg!(feature = "diagnostics") {
        "1,allocx-vm,vm_reclaim,diagnostics,diagnostics"
    } else {
        "1,allocx-vm,vm_reclaim,native,none"
    };
    Host::run(identity, suite)
}
