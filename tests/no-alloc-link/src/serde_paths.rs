//! Actual nonempty decoder monomorphizations; no global allocator or owned wire tree.
use allocx::{
    binary_heap::BinaryHeapDeserializeSeed,
    btree::{BPlus, BTreeMapDeserializeSeed, BTreeSetDeserializeSeed},
    core::Release,
    deque::{LinkedListDeserializeSeed, VecDequeDeserializeSeed},
    hash::{HashMapDeserializeSeed, HashSetDeserializeSeed, Swiss},
    try_format, try_vec,
};
use serde::de::{
    DeserializeSeed,
    value::{Error, MapDeserializer, SeqDeserializer},
};

use super::Builder;

#[inline(never)]
pub(super) fn exercise<A: Release>(a: &A) -> bool {
    let seq = || SeqDeserializer::<_, Error>::new([5u32].into_iter());
    let map = || MapDeserializer::<_, Error>::new([(1u32, 7u32)].into_iter());
    try_vec!(in a; 7u8).is_ok_and(|v| v.as_slice() == [7])
        && try_format!(in a; "{}", 7).is_ok_and(|s| s.as_str() == "7")
        && BTreeMapDeserializeSeed::<u32, u32, _, BPlus>::new(a)
            .deserialize(map())
            .is_ok_and(|m| m.get(&1) == Some(&7))
        && BTreeSetDeserializeSeed::<u32, _, BPlus>::new(a)
            .deserialize(seq())
            .is_ok_and(|s| s.contains(&5))
        && HashMapDeserializeSeed::<u32, u32, _, _, Swiss>::with_hasher_in(Builder::default(), a)
            .deserialize(map())
            .is_ok_and(|m| m.get(&1) == Some(&7))
        && HashSetDeserializeSeed::<u32, _, _, Swiss>::with_hasher_in(Builder::default(), a)
            .deserialize(seq())
            .is_ok_and(|s| s.contains(&5))
        && VecDequeDeserializeSeed::<u32, _>::new(a)
            .deserialize(seq())
            .is_ok_and(|s| s.iter().next() == Some(&5))
        && LinkedListDeserializeSeed::<u32, _>::new(a)
            .deserialize(seq())
            .is_ok_and(|s| s.iter().next() == Some(&5))
        && BinaryHeapDeserializeSeed::<u32, _>::new(a)
            .deserialize(seq())
            .is_ok_and(|s| s.peek() == Some(&5))
}
