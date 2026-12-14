// Evaluated inside the private node module of each generated lab crate.
const _: () = {
    use core::mem::offset_of;

    #[repr(align(64))]
    struct AlignedKey {
        _k: u64,
    }

    #[repr(align(128))]
    struct AlignedValue {
        _v: [u8; 64],
    }

    #[repr(align(128))]
    struct AlignedZst;

    const fn verify<K, V>() {
        let header = match Layout::from_size_align(2, 2) {
            Ok(layout) => layout,
            Err(_) => panic!(),
        };
        let pointers = Layout::new::<[MaybeUninit<NonNull<()>>; MAX_CHILDREN]>();
        let Ok((prefix, key)) = header.extend(Layout::new::<[MaybeUninit<K>; MAX_KEYS]>()) else {
            panic!()
        };
        let Ok((prefix, value)) = prefix.extend(Layout::new::<[MaybeUninit<V>; MAX_KEYS]>()) else {
            panic!()
        };
        let leaf = prefix.pad_to_align();
        let Ok((full, child)) = prefix.extend(pointers) else {
            panic!()
        };
        let internal = full.pad_to_align();
        assert!(leaf.size() == size_of::<Leaf<K, V>>());
        assert!(leaf.align() == align_of::<Leaf<K, V>>());
        assert!(internal.size() == size_of::<Internal<K, V>>());
        assert!(internal.align() == align_of::<Internal<K, V>>());
        assert!(key == offset_of!(Leaf<K, V>, keys));
        assert!(key == offset_of!(Internal<K, V>, keys));
        assert!(value == offset_of!(Leaf<K, V>, values));
        assert!(value == offset_of!(Internal<K, V>, values));
        assert!(child == offset_of!(Internal<K, V>, children));
    }

    assert!(MIN_DEGREE >= 2 && MAX_KEYS <= u8::MAX as usize);
    assert!(MAX_CHILDREN == MAX_KEYS + 1 && MAX_KEYS == 2 * MIN_DEGREE - 1);
    assert!(MAX_RESERVATIONS == MAX_HEIGHT + 2);
    let mut power = 1_u128;
    let mut height = 0;
    while power * 2 * MIN_DEGREE as u128 <= usize::MAX as u128 + 1 {
        power *= MIN_DEGREE as u128;
        height += 1;
    }
    assert!(height == MAX_HEIGHT);
    verify::<u32, ()>();
    verify::<u64, u64>();
    verify::<u64, [u8; 256]>();
    verify::<AlignedKey, AlignedValue>();
    verify::<AlignedKey, u8>();
    verify::<AlignedZst, AlignedZst>();
    verify::<(), ()>();
};
