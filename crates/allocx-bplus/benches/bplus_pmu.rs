//! Separate non-timing lane for the tree-v1 lookups.
//! See README.md for the counter window and unsupported-event policy.

mod adapter;
mod lookup;

use std::io::Result;

use allocx_bench::TreeSuite;

use lookup::Pmu;

fn main() -> Result<()> {
    TreeSuite::run::<Pmu>(
        "allocx-bplus",
        "bplus_pmu",
        !cfg!(any(feature = "diagnostics", feature = "panic-api")),
    )
}
