use allocx_btree::{Classic, BTreeMap as OrderedBTreeMap, BTreeSet as OrderedBTreeSet, Entry};

type BTreeMap<K, V, A> = OrderedBTreeMap<K, V, A, Classic>;
type BTreeSet<K, A> = OrderedBTreeSet<K, A, Classic>;
use allocx_core::Release;

fn unavailable<A: Release + Default + Clone>(map: &mut BTreeMap<i32, i32, A>) {
    map.append(&mut BTreeMap::with_backend_in(A::default()));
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
    let _: BTreeMap<i32, i32, A> = [(1, 1)].into_iter().collect();
}

fn unavailable_set<A: Release + Default + Clone>(set: &mut BTreeSet<i32, A>) {
    set.append(&mut BTreeSet::with_backend_in(A::default()));
    let _ = set.split_off(&1);
    set.extend([1]);
    let _: BTreeSet<i32, A> = [1].into_iter().collect();
}

fn main() {}
