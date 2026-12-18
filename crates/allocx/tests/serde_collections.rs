#![cfg(all(
    feature = "serde",
    feature = "btree",
    feature = "hash",
    feature = "binary-heap",
    feature = "deque",
    feature = "string"
))]

use core::{
    cmp::Ordering,
    fmt::{self, Formatter},
    hash::{BuildHasherDefault, Hash, Hasher},
};
use std::{
    collections::hash_map::DefaultHasher,
    num::NonZeroUsize,
    panic::{AssertUnwindSafe, catch_unwind},
};

use allocx::{
    binary_heap::BinaryHeapDeserializeSeed,
    btree::{
        BPlus, BTreeMap, BTreeMapDeserializeSeed, BTreeSetDeserializeSeed, Backend as TreeBackend,
        Classic,
    },
    core::Release,
    deque::{LinkedListDeserializeSeed, VecDequeDeserializeSeed},
    hash::{Backend as HashBackend, HashMapDeserializeSeed, HashSetDeserializeSeed, Swiss},
    string::{String as Text, StringDeserializeSeed},
};
use allocx_testkit::{FaultInjectingAllocator, GrantRecorder, ModelAllocator, ModelConfig};
use serde::{
    Deserialize, Deserializer, Serialize, Serializer,
    de::{
        DeserializeSeed, Error as DeError, MapAccess, SeqAccess, Visitor,
        value::{
            Error, MapAccessDeserializer, MapDeserializer, SeqAccessDeserializer, SeqDeserializer,
        },
    },
    forward_to_deserialize_any,
    ser::Error as SerError,
};
use serde_json::{Deserializer as Json, to_string};
use serde_test::{Token, assert_ser_tokens};

#[cfg(feature = "hash-tpht")]
use allocx::hash::TphtChained;

type Builder = BuildHasherDefault<DefaultHasher>;

fn model() -> GrantRecorder<ModelAllocator, 64> {
    GrantRecorder::new(
        ModelAllocator::new(ModelConfig {
            region_bytes: 1 << 16,
            max_alignment: 64,
            max_metadata_records: 64,
        })
        .expect("model"),
    )
}

fn tree_check<B: TreeBackend>() {
    let a = model();
    let input = [(3u32, 9u32), (1, 5), (3, 7)];
    let m = BTreeMapDeserializeSeed::<u32, u32, _, B>::new(&a)
        .deserialize(MapDeserializer::<_, Error>::new(input.into_iter()))
        .expect("restore map");
    assert_ser_tokens(
        &m,
        &[
            Token::Map { len: Some(2) },
            Token::U32(1),
            Token::U32(5),
            Token::U32(3),
            Token::U32(7),
            Token::MapEnd,
        ],
    );
    let s = BTreeSetDeserializeSeed::<u32, _, B>::new(&a)
        .deserialize(SeqDeserializer::<_, Error>::new([3u32, 1, 3].into_iter()))
        .expect("restore set");
    assert_ser_tokens(
        &s,
        &[
            Token::Seq { len: Some(2) },
            Token::U32(1),
            Token::U32(3),
            Token::SeqEnd,
        ],
    );
    let wire = to_string(&m).expect("encode");
    let other = BTreeMapDeserializeSeed::<u32, u32, _, Classic>::new(&a)
        .deserialize(&mut Json::from_str(&wire))
        .expect("cross backend");
    assert_eq!(m, other);
    drop(m);
    drop(s);
    drop(other);
    assert_eq!(a.live(), 0);
    assert_eq!(a.mismatches(), 0);
}

#[test]
fn ordered_leaf_engines_have_one_typed_wire_shape() {
    tree_check::<BPlus>();
    tree_check::<Classic>();
}

fn hash_check<B: HashBackend<u32>>() {
    let a = model();
    let m = HashMapDeserializeSeed::<u32, u32, _, _, B>::with_hasher_in(Builder::default(), &a)
        .deserialize(MapDeserializer::<_, Error>::new(
            [(8u32, 1u32), (3, 7), (8, 9)].into_iter(),
        ))
        .expect("hash map");
    assert_eq!(m.get(&8), Some(&9));
    let text = to_string(&m).expect("encode");
    let other =
        HashMapDeserializeSeed::<u32, u32, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
            .deserialize(&mut Json::from_str(&text))
            .expect("cross map");
    assert_eq!(m.len(), other.len());
    for (k, v) in &m {
        assert_eq!(other.get(k), Some(v));
    }
    let s = HashSetDeserializeSeed::<u32, _, _, B>::with_hasher_in(Builder::default(), &a)
        .deserialize(SeqDeserializer::<_, Error>::new([3u32, 8, 3].into_iter()))
        .expect("hash set");
    let wire = to_string(&s).expect("set wire");
    let ordered = BTreeSetDeserializeSeed::<u32, _, Classic>::new(&a)
        .deserialize(&mut Json::from_str(&wire))
        .expect("logical set");
    assert_eq!(ordered.iter().copied().collect::<Vec<_>>(), [3, 8]);
    drop(m);
    drop(other);
    drop(s);
    drop(ordered);
    assert_eq!(a.live(), 0);
}

#[test]
fn hash_codec_preserves_membership_not_slot_order() {
    hash_check::<Swiss>();
    #[cfg(feature = "hash-tpht")]
    hash_check::<TphtChained>();
}

#[test]
fn logical_sequence_order_ring_wrap_and_heap_multiset() {
    let a = model();
    let seq = || SeqDeserializer::<_, Error>::new([3u32, 3, 4, 1].into_iter());
    let mut d = VecDequeDeserializeSeed::<u32, _>::new(&a)
        .deserialize(seq())
        .expect("deque");
    let capacity = d.usable_capacity();
    d.clear();
    for n in 0..capacity {
        d.try_push_back(n as u32).expect("fill");
    }
    for n in 0..capacity / 2 {
        d.pop_front();
        d.try_push_back(n as u32).expect("wrap");
    }
    assert_eq!(d.iter().next(), Some(&((capacity / 2) as u32)));
    let mut native = d.iter().copied();
    let wire = to_string(&d).expect("ring");
    let list = LinkedListDeserializeSeed::<u32, _>::new(&a)
        .deserialize(&mut Json::from_str(&wire))
        .expect("list");
    assert!(list.iter().all(|x| Some(*x) == native.next()));
    assert_eq!(native.next(), None);
    assert_eq!(to_string(&list).expect("list wire"), wire);
    let h = BinaryHeapDeserializeSeed::<u32, _>::new(&a)
        .deserialize(seq())
        .expect("heap");
    let wire = to_string(&h).expect("heap wire");
    let mut out = BinaryHeapDeserializeSeed::<u32, _>::new(&a)
        .deserialize(&mut Json::from_str(&wire))
        .expect("heap read");
    assert_eq!(
        [out.pop(), out.pop(), out.pop(), out.pop()],
        [Some(4), Some(3), Some(3), Some(1)]
    );
}

#[derive(Debug)]
struct Ten(u32);

impl PartialEq for Ten {
    fn eq(&self, rhs: &Self) -> bool {
        self.cmp(rhs) == Ordering::Equal
    }
}

impl Eq for Ten {}

impl PartialOrd for Ten {
    fn partial_cmp(&self, r: &Self) -> Option<Ordering> {
        Some(self.cmp(r))
    }
}

impl Ord for Ten {
    fn cmp(&self, r: &Self) -> Ordering {
        (self.0 / 10).cmp(&(r.0 / 10))
    }
}

impl Hash for Ten {
    fn hash<H: Hasher>(&self, h: &mut H) {
        (self.0 / 10).hash(h)
    }
}

impl<'de> Deserialize<'de> for Ten {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        u32::deserialize(d).map(Self)
    }
}

#[test]
fn equivalent_inputs_retain_the_first_key_or_set_representative() {
    let a = model();
    let pairs = || MapDeserializer::<_, Error>::new([(11u32, 7u8), (19, 8)].into_iter());
    let ordered = BTreeMapDeserializeSeed::<Ten, u8, _, BPlus>::new(&a)
        .deserialize(pairs())
        .expect("ordered");
    let hashed =
        HashMapDeserializeSeed::<Ten, u8, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
            .deserialize(pairs())
            .expect("hashed");
    for (key, value) in ordered.iter().chain(hashed.iter()) {
        assert_eq!((key.0, *value), (11, 8));
    }
    let keys = || SeqDeserializer::<_, Error>::new([11u32, 19].into_iter());
    let tree = BTreeSetDeserializeSeed::<Ten, _, Classic>::new(&a)
        .deserialize(keys())
        .expect("tree set");
    let hash = HashSetDeserializeSeed::<Ten, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
        .deserialize(keys())
        .expect("hash set");
    assert_eq!(tree.iter().next().expect("present").0, 11);
    assert_eq!(hash.iter().next().expect("present").0, 11);
}

struct Hint<I> {
    inner: I,
    hint: Option<usize>,
}

impl<'de, I: SeqAccess<'de>> SeqAccess<'de> for Hint<I> {
    type Error = I::Error;

    fn next_element_seed<T: DeserializeSeed<'de>>(
        &mut self,
        s: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_element_seed(s)
    }

    fn size_hint(&self) -> Option<usize> {
        self.hint
    }
}

impl<'de, I: MapAccess<'de>> MapAccess<'de> for Hint<I> {
    type Error = I::Error;

    fn next_key_seed<T: DeserializeSeed<'de>>(
        &mut self,
        s: T,
    ) -> Result<Option<T::Value>, Self::Error> {
        self.inner.next_key_seed(s)
    }

    fn next_value_seed<T: DeserializeSeed<'de>>(&mut self, s: T) -> Result<T::Value, Self::Error> {
        self.inner.next_value_seed(s)
    }

    fn size_hint(&self) -> Option<usize> {
        self.hint
    }
}

#[test]
fn hints_are_not_trusted_as_sizes_or_admission_limits() {
    let a = model();
    for hint in [None, Some(0), Some(usize::MAX)] {
        let pairs = Hint {
            inner: MapDeserializer::<_, Error>::new([].into_iter().map(|(): ()| (0u8, 0u8))),
            hint,
        };
        let empty = BTreeMapDeserializeSeed::<u8, u8, _, BPlus>::new(&a)
            .deserialize(MapAccessDeserializer::new(pairs))
            .expect("empty");
        assert!(empty.is_empty());
        assert_eq!(a.live(), 0);
        let keys = Hint {
            inner: SeqDeserializer::<_, Error>::new([5u8, 5, 5].into_iter()),
            hint,
        };
        let same =
            HashSetDeserializeSeed::<u8, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
                .deserialize(SeqAccessDeserializer::new(keys))
                .expect("three");
        assert_eq!(same.len(), 1);
        drop(same);
        assert_eq!(a.live(), 0);
    }
}

#[test]
fn decoder_or_storage_errors_clean_up_and_stop() {
    let a = model();
    let result = BTreeMapDeserializeSeed::<u32, u8, _, Classic>::new(&a)
        .deserialize(&mut Json::from_str(r#"{"1":2,"1":3,"2":false}"#));
    let e = result.expect_err("value failure");
    assert!(e.to_string().contains("boolean"));
    assert_eq!(a.live(), 0);
    // Fault 1 is first allocation; 2/3 refuse the new block or its migration index.
    for n in 1..=3 {
        let f = FaultInjectingAllocator::new(&a, NonZeroUsize::new(n));
        let result =
            HashMapDeserializeSeed::<u32, u8, _, _, Swiss>::with_hasher_in(Builder::default(), &f)
                .deserialize(MapDeserializer::<_, Error>::new(
                    (0..50u32).map(|x| (x, 0u8)),
                ));
        assert!(result.is_err());
        drop(result);
        assert_eq!(a.live(), 0);
        assert_eq!(a.mismatches(), 0);
    }
}

struct Broken;

impl Serialize for Broken {
    fn serialize<S: Serializer>(&self, _: S) -> Result<S::Ok, S::Error> {
        Err(S::Error::custom("bad value"))
    }
}

#[test]
fn serializer_errors_leave_the_source_owned_and_unchanged() {
    let a = model();
    let mut m = BTreeMap::new_in(&a);
    assert!(m.try_insert(1, Broken).is_ok());
    assert_eq!(to_string(&m).expect_err("bad").to_string(), "bad value");
    assert_eq!(m.len(), 1);
    let mut keys = BTreeMap::new_in(&a);
    keys.try_insert((1, 2), true).expect("pair key");
    assert!(to_string(&keys).is_err());
    assert_eq!(keys.get(&(1, 2)), Some(&true));
}

struct Explodes(u8);

impl<'de> Deserialize<'de> for Explodes {
    fn deserialize<D: Deserializer<'de>>(d: D) -> Result<Self, D::Error> {
        u8::deserialize(d).map(Self)
    }
}

impl PartialEq for Explodes {
    fn eq(&self, o: &Self) -> bool {
        self.0 == o.0
    }
}

impl Eq for Explodes {}

impl Hash for Explodes {
    fn hash<H: Hasher>(&self, h: &mut H) {
        assert_ne!(self.0, 9, "user hash");
        self.0.hash(h)
    }
}

impl PartialOrd for Explodes {
    fn partial_cmp(&self, o: &Self) -> Option<Ordering> {
        Some(self.cmp(o))
    }
}

impl Ord for Explodes {
    fn cmp(&self, o: &Self) -> Ordering {
        assert!(self.0 != 9 && o.0 != 9, "user cmp");
        self.0.cmp(&o.0)
    }
}

#[test]
fn user_callbacks_unwind_without_leaving_any_container_blocks() {
    let a = model();
    let input = || SeqDeserializer::<_, Error>::new([1u8, 2, 9].into_iter());
    assert!(
        catch_unwind(AssertUnwindSafe(|| HashSetDeserializeSeed::<
            Explodes,
            _,
            _,
            Swiss,
        >::with_hasher_in(
            Builder::default(), &a
        )
        .deserialize(input())))
        .is_err()
    );
    assert_eq!(a.live(), 0);
    assert!(
        catch_unwind(AssertUnwindSafe(|| BTreeSetDeserializeSeed::<
            Explodes,
            _,
            BPlus,
        >::new(&a)
        .deserialize(input())))
        .is_err()
    );
    assert_eq!(a.live(), 0);
}

#[cfg(feature = "quota")]
#[test]
fn budgeted_seed_refusal_unwinds_first_charge_and_growth_reservation() {
    use allocx::{
        core::Rebuild,
        quota::{Book, BudgetLimits},
    };
    let a = model();
    for limits in [
        BudgetLimits::unlimited().with_metadata(0),
        BudgetLimits::unlimited().with_transient(0),
    ] {
        let book = Book::<1>::new(limits);
        let port = book.bind::<Rebuild>().expect("bound");
        let r = HashMapDeserializeSeed::<u32, u8, _, _, Swiss, _>::with_budget_in(
            Builder::default(),
            &a,
            port,
        )
        .deserialize(MapDeserializer::<_, Error>::new(
            (0u32..40).map(|k| (k, 1u8)),
        ));
        assert!(r.is_err());
        drop(r);
        assert_eq!(a.live(), 0);
        assert_eq!(book.snapshot().metadata().charged, 0);
        assert_eq!(book.snapshot().transient().charged, 0);
        assert!(!book.snapshot().corrupt());
    }
}

// An outer seed does not inject an allocator into its elements. An application
// visitor can explicitly reuse a borrowed domain for each nested logical value.
struct Nested<'a, A>(&'a A);

impl<'de, 'a, A: Release> Visitor<'de> for Nested<'a, A> {
    type Value = BTreeMap<u32, Text<&'a A>, &'a A>;

    fn expecting(&self, f: &mut Formatter<'_>) -> fmt::Result {
        f.write_str("integer to text map")
    }

    fn visit_map<M: MapAccess<'de>>(self, mut map: M) -> Result<Self::Value, M::Error> {
        let mut dest = BTreeMap::new_in(self.0);
        while let Some(k) = map.next_key()? {
            let value = map.next_value_seed(StringDeserializeSeed::new(self.0))?;
            dest.try_insert(k, value)
                .map_err(|e| M::Error::custom(e.error()))?;
        }
        Ok(dest)
    }
}

#[test]
fn nested_allocator_aware_values_use_their_own_seed() {
    let a = model();
    let mut d = Json::from_str(r#"{"2":"界","3":"xy"}"#);
    let m = (&mut d).deserialize_map(Nested(&a)).expect("nested");
    assert_eq!(m.get(&2).expect("key").as_str(), "界");
    drop(m);
    assert_eq!(a.live(), 0);
}

/// A schema-delimited, untagged byte payload. Every pair of bytes is one
/// key/value; there is no self-describing dispatch or intermediate value tree.
struct BareBytes<'a>(&'a [u8]);

impl<'de> Deserializer<'de> for BareBytes<'de> {
    type Error = Error;

    fn deserialize_any<V: Visitor<'de>>(self, _: V) -> Result<V::Value, Error> {
        Err(<Error as DeError>::custom("wire has no type tags"))
    }

    fn deserialize_map<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        let (pairs, tail) = self.0.as_chunks::<2>();
        if !tail.is_empty() {
            return Err(<Error as DeError>::custom("incomplete wire pair"));
        }
        v.visit_map(MapDeserializer::new(
            pairs.iter().map(|&[key, value]| (key, value)),
        ))
    }

    fn deserialize_seq<V: Visitor<'de>>(self, v: V) -> Result<V::Value, Error> {
        v.visit_seq(SeqDeserializer::new(self.0.iter().copied()))
    }

    forward_to_deserialize_any! {
        bool i8 i16 i32 i64 i128 u8 u16 u32 u64 u128 f32 f64 char str string bytes byte_buf option
        unit unit_struct newtype_struct tuple tuple_struct struct enum identifier ignored_any
    }
}

#[test]
fn a_typed_non_self_describing_byte_format_reads_maps_and_sequences() {
    let a = model();
    let input = &[3, 9, 1, 5, 3, 7];
    let tree = BTreeMapDeserializeSeed::<u8, u8, _, BPlus>::new(&a)
        .deserialize(BareBytes(input))
        .expect("map");
    assert_eq!(tree.get(&3), Some(&7));
    let hash =
        HashMapDeserializeSeed::<u8, u8, _, _, Swiss>::with_hasher_in(Builder::default(), &a)
            .deserialize(BareBytes(input))
            .expect("hash map");
    assert_eq!(hash.get(&1), Some(&5));
    let ring = VecDequeDeserializeSeed::<u8, _>::new(&a)
        .deserialize(BareBytes(input))
        .expect("seq");
    assert!(ring.iter().copied().eq(input.iter().copied()));
    let rejected =
        BTreeMapDeserializeSeed::<u8, u8, _, Classic>::new(&a).deserialize(BareBytes(&[1]));
    assert_eq!(
        rejected.expect_err("truncated pair").to_string(),
        "incomplete wire pair"
    );
}
