use ax::{
    btree::{BPlus, BTreeMapDeserializeSeed},
    string::String as Text,
};
use kernel::Release;
use serde::{Deserializer, de::DeserializeSeed};

pub fn missing_inner<'de, A: Release, D: Deserializer<'de>>(a: &A, d: D) {
    // Selecting an outer allocator cannot manufacture the inner field's allocation domain.
    let _ = BTreeMapDeserializeSeed::<u32, Text<&A>, _, BPlus>::new(a).deserialize(d);
}

fn main() {}
