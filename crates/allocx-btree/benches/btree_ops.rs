//! Repository-only benchmark for the classic B-tree. See the shared tree-v1 protocol.

#[path = "../../allocx-bench/benches/trees.rs"]
mod trees;

#[cfg(feature = "diagnostics")]
use allocx_btree::BTreeStructure as Shape;

use std::io::Result;

use allocx_btree::{BTreeMap as Map, BTreeSet as Set, InsertOutcome, SetInsertOutcome};

fn main() -> Result<()> {
    trees::Suite::run(env!("CARGO_PKG_NAME"), "btree_ops")
}
