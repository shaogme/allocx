use allocx_index::{Heads, Links, Queues};

#[test]
fn invalid_columns_are_untouched() {
    let mut links = Links {
        class: &mut [42],
        next: &mut [43; 2],
        prev: &mut [44],
    };
    assert!(Heads::<3>::initialize(&mut links).is_none());
    assert_eq!(links.class, &[42]);
    assert_eq!(links.next, &[43, 43]);
    assert_eq!(links.prev, &[44]);
    let mut links = Links {
        class: &mut [77],
        next: &mut [88],
        prev: &mut [99],
    };
    assert!(Heads::<256>::initialize(&mut links).is_none());
    assert_eq!(links.class, &[77]);
    assert_eq!(links.next, &[88]);
    assert_eq!(links.prev, &[99]);
}

#[test]
fn matches_fixed_queues_after_arbitrary_detach_and_reuse() {
    const N: usize = 17;
    const K: usize = 3;
    let mut original = Queues::<N, K>::empty();
    let mut links = Links {
        next: &mut [0; N],
        prev: &mut [0; N],
        class: &mut [0; N],
    };
    let mut heads = Heads::<K>::initialize(&mut links).expect("valid columns");
    let mut rng = 7919_u32;
    for _ in 0..4096 {
        rng = rng.wrapping_mul(1664525).wrapping_add(1013904223);
        let slot = (rng as usize >> 4) % (N + 2);
        let class = rng as usize % (K + 1);
        if rng & 16 == 0 {
            original.push(class, slot);
            heads.push(&mut links, class, slot);
        } else {
            original.detach(slot);
            heads.detach(&mut links, slot);
        }
        let mut seen = [false; N];
        for k in 0..=K {
            assert_eq!(heads.front(k), original.front(k));
            let mut cursor = heads.front(k);
            let mut previous = u32::MAX;
            while let Some(i) = cursor {
                assert!(!seen[i]);
                seen[i] = true;
                assert_eq!(links.class[i] as usize, k);
                assert_eq!(links.prev[i], previous);
                previous = i as u32;
                let next = links.next[i];
                cursor = (next != u32::MAX).then_some(next as usize);
            }
        }
        for (slot, &present) in seen.iter().enumerate() {
            assert_eq!(heads.contains(&links, slot), original.contains(slot));
            assert_eq!(present, original.contains(slot));
        }
    }
}

#[test]
fn moves_between_empty_and_populated_queues_preserve_links() {
    let mut links = Links {
        next: &mut [0; 4],
        prev: &mut [0; 4],
        class: &mut [0; 4],
    };
    let mut heads = Heads::<3>::initialize(&mut links).expect("valid columns");
    let end = u32::MAX;
    for slot in 0..4 {
        heads.push(&mut links, 0, slot);
    }

    // Move the head of a longer source into an empty queue.
    heads.push(&mut links, 1, 3);
    assert_eq!(heads.front(0), Some(2));
    assert_eq!(heads.front(1), Some(3));
    assert_eq!(links.next, &[end, 0, 1, end]);
    assert_eq!(links.prev, &[1, 2, end, end]);
    assert_eq!(links.class, &[0, 0, 0, 1]);

    // Move a singleton source into another empty queue.
    heads.push(&mut links, 2, 3);
    assert_eq!(heads.front(1), None);
    assert_eq!(heads.front(2), Some(3));
    assert_eq!(links.next, &[end, 0, 1, end]);
    assert_eq!(links.prev, &[1, 2, end, end]);
    assert_eq!(links.class, &[0, 0, 0, 2]);

    // Move a middle member into a populated queue, then append a source head
    // to the front of that same destination. Both old orders must survive.
    heads.push(&mut links, 2, 1);
    heads.push(&mut links, 2, 2);
    assert_eq!(heads.front(0), Some(0));
    assert_eq!(heads.front(2), Some(2));
    assert_eq!(links.next, &[end, 3, 1, end]);
    assert_eq!(links.prev, &[end, 2, end, 1]);
    assert_eq!(links.class, &[0, 2, 2, 2]);
}
