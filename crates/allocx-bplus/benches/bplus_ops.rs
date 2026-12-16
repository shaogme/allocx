//! Repository-only benchmark for the B+ tree. See the shared tree-v1 protocol.

#[path = "../../allocx-bench/benches/trees.rs"]
mod trees;

#[cfg(feature = "diagnostics")]
use allocx_bplus::BPlusTreeStructure as Shape;

use std::io::Result;

use allocx_bplus::{BPlusTreeMap as Map, BPlusTreeSet as Set, InsertOutcome, SetInsertOutcome};

fn main() -> Result<()> {
    trees::Suite::run(env!("CARGO_PKG_NAME"), "bplus_ops")
}
