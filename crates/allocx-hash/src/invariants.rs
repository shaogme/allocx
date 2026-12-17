use std::{vec, vec::Vec};

use crate::{
    backend::{Geometry, Probe, Query, Search, Swiss},
    swiss::Groups,
};

#[cfg(feature = "tpht-chained")]
use crate::{backend::TphtChained, tpht::Chains};

fn swiss_audit(ctrl: &[u8], expected: &[Option<u64>], deleted: usize) {
    assert_eq!(ctrl.iter().filter(|&&b| b == 128).count(), deleted);
    let groups = ctrl.len() / 16;
    for (i, &hash) in expected.iter().enumerate() {
        assert_eq!(hash.is_some(), ctrl[i] < 128);
        if let Some(hash) = hash {
            assert_eq!(ctrl[i], (hash >> 57) as u8);
            for step in 0..groups {
                let group = ((hash as usize).wrapping_add(step * (step + 1) / 2)) % groups;
                if group == i / 16 {
                    break;
                }
                assert!(!ctrl[16 * group..16 * group + 16].contains(&255));
            }
        }
    }
}

#[test]
fn swiss_tombstones_across_wraparound_and_reuse() {
    let g = Geometry::for_capacity::<u64, Swiss>(56).expect("geometry");
    let mut ctrl = vec![0; g.slots()];
    let mut slots = vec![None; g.slots()];
    let mut deleted = 0;
    Groups::reset(&mut ctrl);
    let xs: Vec<_> = (0..56u64).map(|i| 3 + (i << 57)).collect();
    for &x in &xs {
        let Search::Vacant(slot) = Groups::find(&ctrl, x, Query::new(|_| false, None)) else {
            panic!("occupied")
        };
        Groups::place(&mut ctrl, slot, x, &mut deleted);
        slots[slot] = Some(x);
        swiss_audit(&ctrl, &slots, deleted);
    }
    for &x in xs.iter().take(18) {
        let Search::Occupied(hit) =
            Groups::find(&ctrl, x, Query::new(|i| slots[i] == Some(x), None))
        else {
            panic!("lost key")
        };
        Groups::erase(&mut ctrl, hit.slot, &mut deleted);
        slots[hit.slot] = None;
        swiss_audit(&ctrl, &slots, deleted);
    }
    assert_eq!(deleted, 18);
    for &x in &xs[18..] {
        assert!(matches!(
            Groups::find(&ctrl, x, Query::new(|i| slots[i] == Some(x), None)),
            Search::Occupied(_)
        ));
    }
    for &x in &xs[..18] {
        let Search::Vacant(slot) =
            Groups::find(&ctrl, x, Query::new(|i| slots[i] == Some(x), None))
        else {
            panic!("stale key")
        };
        assert!(Groups::reuses(&ctrl, slot));
        Groups::place(&mut ctrl, slot, x, &mut deleted);
        slots[slot] = Some(x);
        swiss_audit(&ctrl, &slots, deleted);
    }
    assert_eq!(deleted, 0);
}

#[cfg(feature = "tpht-chained")]
fn decode(edge: usize, code: u8, slots: usize) -> usize {
    assert!(code < 254);
    let salt = if code < 127 {
        0x9e37_79b9_7f4a_7c15
    } else {
        0xd1b5_4a32_d192_ed03
    };
    let mut r = edge as u64 ^ salt;
    r = (r ^ (r >> 30)).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    r = (r ^ (r >> 27)).wrapping_mul(0x94d0_49bb_1331_11eb);
    r ^= r >> 31;
    (r as usize % (slots / 127)) * 127 + usize::from(code % 127)
}

#[cfg(feature = "tpht-chained")]
fn chain_audit(meta: &[u8], g: Geometry, slots: &[Option<u64>], spills: usize) {
    let m = g.slots();
    let h = g.heads();
    let mut seen = vec![false; m];
    for q in 0..h {
        let mut edge = m + q;
        while meta[edge] != 254 {
            let i = decode(edge, meta[edge], m);
            assert!(!seen[i], "cycle or multiple incoming edges");
            seen[i] = true;
            assert_eq!(slots[i].expect("payload") as usize % h, q);
            edge = i;
        }
    }
    let mut overflow = 0;
    for (i, payload) in slots.iter().enumerate() {
        let live = meta[m + h + i / 8] & (1 << (i % 8)) != 0;
        assert_eq!(live, payload.is_some());
        if live && meta[i] == 255 {
            let q = payload.expect("overflow payload") as usize % h;
            assert_ne!(meta[m + h + m.div_ceil(8) + q / 8] & (1 << (q % 8)), 0);
            overflow += 1;
            assert!(!seen[i]);
        } else {
            assert_eq!(live, seen[i]);
        }
    }
    assert_eq!(overflow, spills);
}

#[cfg(feature = "tpht-chained")]
#[test]
fn verify_every_tiny_link_and_owner_before_and_after_repairs() {
    let g = Geometry::for_capacity::<u64, TphtChained>(247).expect("geometry");
    let mut meta = vec![0; g.meta_len().expect("metadata")];
    let mut slots = vec![None; g.slots()];
    let mut spills = 0;
    Chains::reset(&mut meta, g);
    let suffix = [
        10u64, 15, 15, 17, 21, 22, 23, 23, 23, 31, 47, 48, 53, 53, 53, 53, 53,
    ];
    let keys: Vec<_> = (0..230u64)
        .map(|i| 2 * i)
        .chain(
            suffix
                .iter()
                .enumerate()
                .map(|(i, &q)| q + ((i as u64 + 230) << 6)),
        )
        .collect();
    for &x in &keys {
        let Search::Vacant(edge) = Chains::find(
            &meta,
            g,
            x,
            spills != 0,
            Query::new(|i| slots[i] == Some(x), None),
        ) else {
            panic!("duplicate")
        };
        let slot = Chains::place(&mut meta, g, x, edge, &mut spills);
        assert_eq!(slots[slot].replace(x), None);
        chain_audit(&meta, g, &slots, spills);
    }
    assert_eq!(spills, 5);
    for j in 0..keys.len() {
        let key = keys[(j * 11) % keys.len()];
        let Search::Occupied(hit) = Chains::find(
            &meta,
            g,
            key,
            true,
            Query::new(|i| slots[i] == Some(key), None),
        ) else {
            panic!("missing")
        };
        let tail = Chains::erase(&mut meta, g, hit, &mut spills);
        assert_eq!(slots[hit.slot].take(), Some(key));
        if tail != hit.slot {
            slots[hit.slot] = slots[tail].take();
        }
        chain_audit(&meta, g, &slots, spills);
    }
    assert_eq!(spills, 0);
    assert!(slots.iter().all(Option::is_none));
}

#[test]
fn swiss_probes_pass_tombstones_and_check_the_whole_final_group() {
    let mut bytes = [0xff; 48];
    // Exercise all alignments; probing starts at the second group, wraps
    // past a tombstone and finds a matching tag *after* an earlier EMPTY.
    for offset in 0..16 {
        let ctrl = &mut bytes[offset..offset + 32];
        Groups::reset(ctrl);
        let mut deleted = 0;
        for i in 16..32 {
            Groups::place(ctrl, i, 1, &mut deleted);
        }
        assert_eq!(Groups::fresh_vacancy(ctrl, 1), 0);
        Groups::place(ctrl, 15, 1, &mut deleted);
        Groups::erase(ctrl, 22, &mut deleted);
        let mut seen = Vec::new();
        let hit = Groups::lookup(
            ctrl,
            1,
            Query::new(
                |slot| {
                    seen.push(slot);
                    slot == 15
                },
                None,
            ),
        )
        .expect("last slot");
        assert_eq!(hit.slot, 15);
        assert_eq!(seen, (16..22).chain(23..32).chain([15]).collect::<Vec<_>>());
        let absent = Groups::lookup(ctrl, 1, Query::new(|_| false, None));
        assert!(absent.is_none());
        assert!(matches!(
            Groups::find(ctrl, 1, Query::new(|_| false, None)),
            Search::Vacant(22)
        ));
    }
}

#[test]
fn swiss_masks_preserve_candidate_order_and_probe_counters() {
    let mut bytes = [0; 80];
    let offsets = if cfg!(miri) { 1 } else { 16 };
    let tags = if cfg!(miri) { 3 } else { 128 };
    for offset in 0..offsets {
        let ctrl = &mut bytes[offset..offset + 64];
        for tag in 0..tags {
            // Home 3, then groups 0, 2, 1. A tombstone in the first
            // group must not preempt a matching key after the first EMPTY.
            let hash = (u64::from(tag) << 57) | 3;
            ctrl.fill(tag ^ 1);
            for i in [48, 49, 63, 0, 3, 15, 32, 47, 19, 31] {
                ctrl[i] = tag;
            }
            ctrl[51] = 0x80;
            ctrl[16] = 0xff;
            let order: Vec<_> = [3, 0, 2, 1]
                .into_iter()
                .flat_map(|g| g * 16..g * 16 + 16)
                .filter(|&i| ctrl[i] == tag)
                .collect();
            for limit in [Some(63), Some(15), Some(31), None] {
                let mut work = Probe::default();
                let mut seen = Vec::new();
                let outcome = Groups::lookup(
                    ctrl,
                    hash,
                    Query::new(
                        |i| {
                            seen.push(i);
                            Some(i) == limit
                        },
                        Some(&mut work),
                    ),
                );
                let count = limit.map_or(order.len(), |last| {
                    order.iter().position(|&i| i == last).expect("hit") + 1
                });
                assert_eq!(seen, order[..count]);
                assert_eq!(work.comparisons, count);
                assert_eq!(
                    work.groups,
                    match limit {
                        Some(63) => 1,
                        Some(15) => 2,
                        _ => 4,
                    }
                );
                assert_eq!(outcome.map(|hit| hit.slot), limit);
                seen.clear();
                let result = Groups::find(
                    ctrl,
                    hash,
                    Query::new(
                        |i| {
                            seen.push(i);
                            Some(i) == limit
                        },
                        None,
                    ),
                );
                assert_eq!(seen, order[..count]);
                match result {
                    Search::Occupied(hit) => assert_eq!(Some(hit.slot), limit),
                    Search::Vacant(i) => {
                        assert_eq!(limit, None);
                        assert_eq!(i, 51);
                    }
                }
            }
        }
    }
}

#[test]
#[cfg(all(
    target_os = "linux",
    target_pointer_width = "64",
    any(target_arch = "x86_64", target_arch = "aarch64"),
    not(miri)
))]
fn swiss_final_group_borders_an_inaccessible_page() {
    use std::{ptr::null_mut, slice::from_raw_parts_mut};

    unsafe extern "C" {
        fn getpagesize() -> i32;
        fn mmap(addr: *mut u8, len: usize, prot: i32, flags: i32, fd: i32, offset: i64) -> *mut u8;
        fn mprotect(addr: *mut u8, len: usize, prot: i32) -> i32;
        fn munmap(addr: *mut u8, len: usize) -> i32;
    }

    // SAFETY: Linux LP64, anonymous nonfixed private mapping.
    let page = unsafe { getpagesize() } as usize;
    assert!(page >= 4096 && page.is_power_of_two());
    let size = page.checked_mul(2).expect("mapping");
    // SAFETY: Two pages initially inaccessible.
    let base = unsafe { mmap(null_mut(), size, 0, 0x22, -1, 0) };
    assert_ne!(base.addr(), usize::MAX);
    assert!(!base.is_null());
    // SAFETY: Only enable the first page. The last group abuts PROT_NONE.
    assert_eq!(unsafe { mprotect(base, page, 3) }, 0);
    // SAFETY: Last 32 initialized bytes of the exclusively held mapping.
    let ctrl = unsafe { from_raw_parts_mut(base.add(page - 32), 32) };
    Groups::reset(ctrl);
    ctrl[31] = 0;
    assert_eq!(
        Groups::lookup(ctrl, 1, Query::new(|i| i == 31, None))
            .expect("last")
            .slot,
        31
    );
    assert!(matches!(
        Groups::find(ctrl, 1, Query::new(|_| false, None)),
        Search::Vacant(16)
    ));
    assert_eq!(Groups::fresh_vacancy(ctrl, 1), 16);
    // SAFETY: Last use of the only mapping; no remaining borrows.
    assert_eq!(unsafe { munmap(base, size) }, 0);
}
