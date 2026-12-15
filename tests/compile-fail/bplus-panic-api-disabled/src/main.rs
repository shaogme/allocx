use allocx_bplus::{BPlusTreeMap, BPlusTreeSet, Entry};
use allocx_core::Release;

fn unavailable<A: Release + Default + Clone>(map: &mut BPlusTreeMap<i32, i32, A>) {
    map.append(&mut BPlusTreeMap::new_in(A::default()));
    let _ = map.split_off(&1);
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

fn unavailable_set<A: Release + Default + Clone>(set: &mut BPlusTreeSet<i32, A>) {
    set.append(&mut BPlusTreeSet::new_in(A::default()));
    let _ = set.split_off(&1);
    set.extend([1]);
    let _: BPlusTreeSet<i32, A> = [1].into_iter().collect();
}

fn main() {}
