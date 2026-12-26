use allocx_bench::HostSystem;
use allocx_slotmap::{DefaultTag, MapKey, MissingKey, SlotKey, SlotMap, SlotPairMut};
use core::cell::Cell;
use std::panic::{AssertUnwindSafe, catch_unwind};

#[derive(Copy, Clone)]
#[repr(transparent)]
struct Id(SlotKey);

thread_local! {
    static REJECT: Cell<bool> = const { Cell::new(false) };
    static DECODED: Cell<usize> = const { Cell::new(0) };
}

impl MapKey for Id {
    type Tag = DefaultTag;

    fn from_slot(raw: SlotKey) -> Self {
        assert!(!REJECT.get(), "user key encoder");
        Self(raw)
    }

    fn into_slot(self) -> SlotKey {
        DECODED.set(DECODED.get() + 1);
        self.0
    }
}

#[test]
fn exact_mixed_ends_and_nth_over_all_sparse_patterns() {
    let span: usize = if cfg!(miri) { 4 } else { 8 };
    for mask in 0..1usize << span {
        let mut table = SlotMap::new_in(HostSystem);
        let keys: Vec<_> = (0..span)
            .map(|i| table.try_insert(i).expect("insert"))
            .collect();
        let mut wanted = Vec::new();
        for (i, &k) in keys.iter().enumerate() {
            if mask & (1 << i) == 0 {
                table.remove(k);
            } else {
                wanted.push(i);
            }
        }
        let mut iter = (&table).into_iter();
        let mut expected = wanted.iter();
        for i in 0..span + 2 {
            assert_eq!((expected.len(), Some(expected.len())), iter.size_hint());
            assert_eq!(expected.len(), iter.len());
            let (got, want) = match i % 3 {
                0 => (iter.next(), expected.next()),
                1 => (iter.next_back(), expected.next_back()),
                _ => (iter.nth(1), expected.nth(1)),
            };
            assert_eq!(got.map(|(k, v)| (k.slot_index(), v)), want.map(|v| (*v, v)));
        }
        assert_eq!(iter.count(), 0);
        let mut mutable = (&mut table).into_iter();
        let mut expected = wanted.iter();
        while expected.len() > 0 {
            assert_eq!((expected.len(), Some(expected.len())), mutable.size_hint());
            let ((k, v), want) = if expected.len().is_multiple_of(2) {
                (mutable.next_back().expect("entry"), expected.next_back())
            } else {
                (mutable.next().expect("entry"), expected.next())
            };
            assert_eq!(Some(&*v), want);
            assert_eq!(k.slot_index(), *v);
            *v += 10;
        }
        assert!(mutable.next_back().is_none());
        let reverse = table.iter().rfold(Vec::new(), |mut out, (_, v)| {
            out.push(*v - 10);
            out
        });
        assert_eq!(reverse, wanted.iter().rev().copied().collect::<Vec<_>>());
    }
}

#[test]
fn external_key_code_is_not_an_aliasing_proof_and_unwind_preserves_counts() {
    let mut table = SlotMap::<_, _, Id>::with_key_in(HostSystem);
    let a = table.try_insert(10).expect("insert");
    let b = table.try_insert(11).expect("insert");
    DECODED.set(0);
    assert!(matches!(
        table.get_pair_mut(Id(a.0), a),
        Ok(SlotPairMut::One(_))
    ));
    assert_eq!(DECODED.get(), 2);
    table.remove(a);
    let c = table.try_insert(12).expect("reuse");
    assert_eq!(a.0.slot_index(), c.0.slot_index());
    assert_eq!(table.get_pair_mut(c, a).err(), Some(MissingKey::Second));
    assert_eq!(table.get_pair_mut(a, b).err(), Some(MissingKey::First));
    REJECT.set(true);
    assert!(catch_unwind(AssertUnwindSafe(|| table.try_insert(13))).is_err());
    assert_eq!(table.len(), 3);
    let mut it = table.iter();
    assert!(catch_unwind(AssertUnwindSafe(|| it.next())).is_err());
    assert_eq!(it.len(), 2);
    let mut it = table.iter_mut();
    assert!(
        catch_unwind(AssertUnwindSafe(|| {
            let _ = it.next_back();
        }))
        .is_err()
    );
    assert_eq!(it.count(), 2);
    assert_eq!(table.values().copied().sum::<i32>(), 36);
    for v in table.values_mut() {
        *v += 1;
    }
    REJECT.set(false);
    assert_eq!(table.keys().len(), 3);
    assert_eq!(table.get(b), Some(&12));
}

#[test]
fn reserved_only_keeps_the_rejected_owner_and_reuses_holes_before_tail() {
    let mut table = SlotMap::<String, _>::try_with_capacity_in(2, HostSystem).expect("reserve");
    let a = table.try_insert_reserved(String::from("a")).expect("tail");
    let b = table.try_insert_reserved(String::from("b")).expect("tail");
    let input = String::from("unchanged");
    let ptr = input.as_ptr();
    let returned = table.try_insert_reserved(input).expect_err("full");
    assert_eq!(returned.as_ptr(), ptr);
    assert_eq!(table.remove(a).as_deref(), Some("a"));
    let c = table.try_insert_reserved(returned).expect("hole");
    assert_eq!(c.slot_index(), a.slot_index());
    assert_ne!(a, c);
    assert!(table.contains_key(b));
}

#[test]
fn retain_unwind_commits_only_earlier_removals() {
    let mut table = SlotMap::new_in(HostSystem);
    let keys: Vec<_> = (0..6)
        .map(|i| table.try_insert(i).expect("insert"))
        .collect();
    let mut seen = Vec::new();
    let caught = catch_unwind(AssertUnwindSafe(|| {
        table.retain(|k, v| {
            seen.push(k);
            *v += 10;
            assert_ne!(seen.len(), 3, "predicate panic");
            seen.len() == 2
        })
    }));
    assert!(caught.is_err());
    assert!(!table.contains_key(seen[0]));
    assert_eq!(table.len(), 5);
    for (i, &k) in keys.iter().enumerate().filter(|(_, k)| **k != seen[0]) {
        assert_eq!(
            table.get(k),
            Some(&(i + if seen.contains(&k) { 10 } else { 0 }))
        );
    }
    table.retain(|_, _| false);
    assert!(table.is_empty());
    assert_eq!(table.keys().len(), 0);
}

#[test]
fn two_distinct_application_keys_can_normalize_to_one_raw_slot() {
    #[derive(Clone, Copy)]
    struct Alias(SlotKey, bool);
    impl MapKey for Alias {
        type Tag = DefaultTag;

        fn from_slot(raw: SlotKey) -> Self {
            Self(raw, false)
        }

        fn into_slot(self) -> SlotKey {
            self.0
        }
    }
    let mut map = SlotMap::<_, _, Alias>::with_key_in(HostSystem);
    let issued = map.try_insert(7u8).expect("insert");
    let disguised = Alias(issued.0, true);
    assert_ne!(issued.1, disguised.1);
    match map
        .get_pair_mut(issued, disguised)
        .expect("same opaque key")
    {
        SlotPairMut::One(value) => *value += 1,
        SlotPairMut::Two(_, _) => panic!("duplicate mutable access"),
    }
    assert_eq!(map.get(disguised), Some(&8));
}

#[test]
fn retain_removes_before_a_rejected_values_destructor_can_unwind() {
    struct Payload<'a> {
        number: usize,
        drops: &'a [Cell<u8>; 4],
        armed: &'a Cell<bool>,
    }
    impl Drop for Payload<'_> {
        fn drop(&mut self) {
            self.drops[self.number].set(self.drops[self.number].get() + 1);
            if self.number == 1 && self.armed.replace(false) {
                panic!("drop once");
            }
        }
    }
    let drops = [const { Cell::new(0) }; 4];
    let armed = Cell::new(true);
    let mut map = SlotMap::new_in(HostSystem);
    let mut keys = Vec::new();
    for number in 0..4 {
        let value = Payload {
            number,
            drops: &drops,
            armed: &armed,
        };
        keys.push(map.try_insert(value).ok().expect("room"));
    }
    assert!(catch_unwind(AssertUnwindSafe(|| map.retain(|_, _| false))).is_err());
    assert_eq!(map.len(), 2);
    for (n, &key) in keys.iter().enumerate() {
        assert_eq!(map.contains_key(key), n >= 2);
    }
    map.clear();
    drop(map);
    assert_eq!(drops.map(Cell::into_inner), [1; 4]);
}

#[cfg(feature = "serde")]
#[test]
fn snapshots_never_need_the_custom_key_codec() {
    use allocx_slotmap::SlotMapValuesSeed;
    use serde::de::DeserializeSeed;
    use serde_json::{Deserializer, to_string};

    let mut source = SlotMap::<u32, _, Id>::with_key_in(HostSystem);
    let original = source.try_insert(31).expect("room");
    REJECT.set(true);
    let wire = to_string(&source.values_snapshot_v1()).expect("values need no key encoder");
    REJECT.set(false);
    assert_eq!(wire, "[1,[31]]");
    let rebuilt = SlotMapValuesSeed::<u32, _, Id>::with_key_in(HostSystem)
        .with_max_values(1)
        .deserialize(&mut Deserializer::from_str(&wire))
        .expect("new table");
    let fresh = rebuilt.keys().next().expect("issued a new role key");
    assert_eq!(
        (rebuilt.get(fresh), source.get(original)),
        (Some(&31), Some(&31))
    );
}

#[test]
fn forward_and_reverse_folds_preserve_callback_order_on_partial_sparse_cursors() {
    let span: usize = if cfg!(miri) { 129 } else { 4097 };
    let mut table = SlotMap::new_in(HostSystem);
    for i in 0..span {
        table.try_insert(i).expect("room");
    }
    let wanted: Vec<_> = (0..span)
        .filter(|i| i % 83 == 0 || *i == span - 4)
        .collect();
    table.retain(|_, i| i.is_multiple_of(83) || *i == span - 4);
    let mut cursor = table.iter();
    assert_eq!(cursor.next().map(|item| *item.1), wanted.first().copied());
    let forward = cursor.fold(Vec::new(), |mut seen, (key, value)| {
        assert_eq!(key.slot_index(), *value);
        seen.push(*value);
        seen
    });
    assert_eq!(forward, wanted[1..]);
    let mut cursor = table.iter_mut();
    assert_eq!(
        cursor.next_back().map(|item| *item.1),
        wanted.last().copied()
    );
    let reverse = cursor.rfold(Vec::new(), |mut seen, (key, value)| {
        assert_eq!(key.slot_index(), *value);
        seen.push(*value);
        *value += 1;
        seen
    });
    assert_eq!(
        reverse,
        wanted[..wanted.len() - 1]
            .iter()
            .rev()
            .copied()
            .collect::<Vec<_>>()
    );
    assert_eq!(table.values().next_back().copied(), wanted.last().copied());
}
