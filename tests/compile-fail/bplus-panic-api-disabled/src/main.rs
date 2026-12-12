use allocx_bplus::{BPlusTreeMap, BPlusTreeSet, Entry};
use allocx_core::Release;

fn unavailable<A: Release + Default>(map: &mut BPlusTreeMap<i32, i32, A>) {
    map.extend([(1, 1)]);
    let _ = map[&1];
    if let Ok(Entry::Vacant(entry)) = map.try_entry(2) {
        let _ = entry.insert(2);
    }
    if let Ok(entry) = map.try_entry(3) {
        let _ = entry.or_insert(3);
    }
    if let Ok(entry) = map.try_entry(4) {
        let _ = entry.or_insert_with(|| 4);
    }
    if let Ok(entry) = map.try_entry(5) {
        let _ = entry.or_default();
    }
    let _: BPlusTreeMap<i32, i32, A> = [(1, 1)].into_iter().collect();
}

fn unavailable_set<A: Release + Default>(set: &mut BPlusTreeSet<i32, A>) {
    set.extend([1]);
    let _: BPlusTreeSet<i32, A> = [1].into_iter().collect();
}

fn main() {}
