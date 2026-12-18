use kernel::Release;
use serde::Deserialize;
fn require_decode<'de, T: Deserialize<'de>>() {}
fn implicit<'de, A: Release + Default>() {
    require_decode::<'de, ax::btree::BTreeMap<u32, u32, A>>();
}
fn main() {}
