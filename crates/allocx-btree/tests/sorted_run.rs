use allocx_btree::{BPlus, BTreeMap, Backend, Classic, RunEditError};
use allocx_testkit::{FaultInjectingAllocator, InspectStatsExt, ModelAllocator, ModelConfig};
use std::{
    cell::Cell,
    cmp::Ordering,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
};

fn domain() -> ModelAllocator {
    ModelAllocator::new(ModelConfig {
        region_bytes: 32768,
        max_alignment: 128,
        max_metadata_records: 80,
    })
    .expect("domain")
}

fn shapes<B: Backend>() {
    for (r, add) in [
        (0..0, 0),
        (0..0, 3),
        (0..2, 0),
        (2..6, 2),
        (6..8, 3),
        (0..8, 0),
        (8..8, 2),
        (8..9, 1),
    ] {
        let a = domain();
        let mut m = BTreeMap::<_, _, _, B>::with_backend_in(&a);
        for i in 0..8_i16 {
            m.try_insert(i * 8, 100 + i).expect("populate");
        }
        let values: Vec<_> = (0..add).map(|i| (r.start as i16 * 8 - 4 + i, i)).collect();
        let mut slots: Vec<_> = values.iter().copied().map(Some).collect();
        let mut expected: Vec<_> = m.iter().map(|(&k, &v)| (k, v)).collect();
        if r.end <= 8 {
            expected.splice(r.clone(), values);
            m.try_replace_sorted_run(r, &mut slots).expect("edit");
            assert!(slots.iter().all(Option::is_none));
        } else {
            assert_eq!(
                m.try_replace_sorted_run(r, &mut slots),
                Err(RunEditError::InvalidRanks)
            );
            assert!(slots.iter().all(Option::is_some));
        }
        assert!(m.iter().map(|(&k, &v)| (k, v)).eq(expected));
    }
    let mut m = BTreeMap::<_, _, _, B>::with_backend_in(domain());
    for k in [0, 2, 4] {
        m.try_insert(k, k).expect("build");
    }
    for mut slots in [
        vec![None],
        vec![Some((3, 9)), Some((2, 9))],
        vec![Some((0, 9))],
        vec![Some((4, 9))],
    ] {
        let before = slots.clone();
        assert!(m.try_replace_sorted_run(1..2, &mut slots).is_err());
        assert_eq!(slots, before);
        assert!(m.keys().copied().eq([0, 2, 4]));
    }
}

fn refusal<B: Backend>() {
    let n = if cfg!(miri) { 34 } else { 170 };
    // Count allocation attempts on the same sorted baseline before injecting.
    let setup = FaultInjectingAllocator::new(domain(), None);
    let make = |a| {
        let mut m = BTreeMap::<i32, i32, _, B>::with_backend_in(a);
        for i in 0..n {
            m.try_insert(i * 2, i).expect("build");
        }
        m
    };
    let first = make(&setup);
    let base = setup.requests_seen();
    drop(first);
    for offset in 1.. {
        let a = domain();
        let fail = FaultInjectingAllocator::new(&a, NonZeroUsize::new(base + offset));
        let mut m = BTreeMap::<_, _, _, B>::with_backend_in(&fail);
        for i in 0..n {
            m.try_insert(i * 2, i).expect("build");
        }
        let live = a.inspect_stats().live_blocks();
        let mut slots = [Some((5, 44)), Some((7, 55))];
        if m.try_replace_sorted_run(3..n as usize - 3, &mut slots)
            .is_ok()
        {
            assert!(offset > 2);
            assert!(
                m.keys()
                    .copied()
                    .eq([0, 2, 4, 5, 7, 2 * (n - 3), 2 * (n - 2), 2 * (n - 1)])
            );
            break;
        }
        assert_eq!(slots, [Some((5, 44)), Some((7, 55))]);
        assert_eq!(a.inspect_stats().live_blocks(), live);
        assert!(
            m.iter()
                .enumerate()
                .all(|(i, (&k, &v))| k == 2 * i as i32 && v == i as i32)
        );
        drop(m);
        assert_eq!(a.inspect_stats().live_blocks(), Some(0));
    }
}

#[test]
fn plus() {
    shapes::<BPlus>();
    refusal::<BPlus>();
}

#[test]
fn classic() {
    shapes::<Classic>();
    refusal::<Classic>();
}

#[derive(Debug)]
struct PanicDrop<'a>(&'a Cell<bool>, u8);

impl Drop for PanicDrop<'_> {
    fn drop(&mut self) {
        if self.1 == 7 && self.0.replace(false) {
            panic!("retired value");
        }
    }
}

#[test]
fn postcommit_drop_panic_keeps_new_map() {
    let armed = Cell::new(false);
    let a = domain();
    let mut m = BTreeMap::new_in(&a);
    for k in 0..12 {
        m.try_insert(k, PanicDrop(&armed, k)).expect("populate");
    }
    armed.set(true);
    let mut inputs = [Some((6, PanicDrop(&armed, 42)))];
    assert!(
        catch_unwind(AssertUnwindSafe(
            || m.try_replace_sorted_run(3..10, &mut inputs)
        ))
        .is_err()
    );
    assert!(inputs[0].is_none());
    assert!(m.keys().copied().eq([0, 1, 2, 6, 10, 11]));
    assert_eq!(m.get(&6).expect("committed").1, 42);
    drop(m);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[derive(Debug)]
struct Unstable<'a>(i32, &'a Cell<bool>);

impl PartialEq for Unstable<'_> {
    fn eq(&self, r: &Self) -> bool {
        self.0 == r.0
    }
}

impl Eq for Unstable<'_> {}

impl Ord for Unstable<'_> {
    fn cmp(&self, r: &Self) -> Ordering {
        if self.1.get() {
            r.0.cmp(&self.0)
        } else {
            self.0.cmp(&r.0)
        }
    }
}

impl PartialOrd for Unstable<'_> {
    fn partial_cmp(&self, r: &Self) -> Option<Ordering> {
        Some(self.cmp(r))
    }
}

fn hostile<B: Backend>() {
    let a = domain();
    let reverse = Cell::new(false);
    let mut t = BTreeMap::<_, _, _, B>::with_backend_in(&a);
    for k in 0..55 {
        t.try_insert(Unstable(k, &reverse), k).expect("insert");
    }
    reverse.set(true);
    let mut input = [Some((Unstable(35, &reverse), 777))];
    assert_eq!(
        t.try_replace_sorted_run(20..40, &mut input),
        Err(RunEditError::KeyOrder)
    );
    assert_eq!(input[0].as_ref().expect("preserved").1, 777);
    assert!(
        t.iter()
            .enumerate()
            .all(|(i, (k, v))| k.0 == i as i32 && *v == k.0)
    );
    // A full replacement has no comparisons to either seam. Raw ownership
    // is determined by physical lengths even if the original keys are now reversed.
    t.try_replace_sorted_run(0..55, &mut input)
        .expect("physical rebuild");
    assert_eq!(t.iter().next().expect("replacement").1, &777);
    drop(t);
    assert_eq!(a.inspect_stats().live_blocks(), Some(0));
}

#[test]
fn unstable_order_does_not_establish_physical_slot_bounds() {
    hostile::<BPlus>();
    hostile::<Classic>();
}
