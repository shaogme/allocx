#![cfg(all(
    feature = "panic-api",
    feature = "vec",
    feature = "string",
    feature = "deque",
    feature = "binary-heap",
))]

use core::{cell::Cell, ptr::NonNull};
use std::panic::{AssertUnwindSafe, catch_unwind};

use allocx::{
    binary_heap::BinaryHeap,
    core::{AllocError, AllocRequest, Allocate, Release, TryFromIterIn},
    deque::{LinkedList, VecDeque},
    string::String,
    vec::Vec,
};
use allocx_testkit::{ModelAllocator, ModelConfig};

#[cfg(feature = "hash")]
use allocx::hash::{Backend, HashMap, HashSet, Swiss};
#[cfg(feature = "hash")]
use std::hash::{BuildHasher, DefaultHasher};

#[cfg(feature = "hash-tpht")]
use allocx::hash::TphtChained;

thread_local! {
    static ALLOCATORS: Cell<usize> = const { Cell::new(0) };
}

struct Local(ModelAllocator);

impl Default for Local {
    fn default() -> Self {
        ALLOCATORS.set(ALLOCATORS.get() + 1);
        Self(
            ModelAllocator::new(ModelConfig {
                region_bytes: 32768,
                max_alignment: 64,
                max_metadata_records: 8,
            })
            .expect("domain"),
        )
    }
}

// SAFETY: The wrapped model returns a distinct block of the requested layout.
unsafe impl Allocate for Local {
    fn try_allocate(&self, request: AllocRequest) -> Result<NonNull<u8>, AllocError> {
        self.0.try_allocate(request)
    }
}

// SAFETY: Each allocation and its original request go to the same model.
unsafe impl Release for Local {
    unsafe fn release(&self, pointer: NonNull<u8>, request: AllocRequest) {
        // SAFETY: The original pointer and exact request are forwarded unchanged.
        unsafe { self.0.release(pointer, request) };
    }
}

#[test]
fn standard_collection_constructs_one_allocator_extension_reuses_it() {
    ALLOCATORS.set(0);
    let mut vector: Vec<_, Local> = [1, 2].into_iter().collect();
    let mut text: String<Local> = "é".chars().collect();
    let mut ring: VecDeque<_, Local> = [1, 2].into_iter().collect();
    let mut list: LinkedList<_, Local> = [1, 2].into_iter().collect();
    let mut heap: BinaryHeap<_, Local> = [1, 2].into_iter().collect();
    assert_eq!(ALLOCATORS.get(), 5);
    vector.extend([3]);
    text.extend(['林', '🐢']);
    ring.extend([3]);
    list.extend([3]);
    heap.extend([3]);
    assert_eq!(ALLOCATORS.get(), 5);
    assert_eq!(vector.as_slice(), [1, 2, 3]);
    assert_eq!(text.as_str(), "é林🐢");
    assert!(ring.into_iter().eq([1, 2, 3]));
    assert!(list.into_iter().eq([1, 2, 3]));
    assert_eq!(heap.into_sorted_vec().as_slice(), [1, 2, 3]);

    let Ok(other) = Vec::<_, Local>::try_from_iter([1, 2, 3]) else {
        panic!("default vector")
    };
    let Ok(other_text) = String::<Local>::try_from_iter("é林🐢".chars()) else {
        panic!("default string")
    };
    assert_eq!(vector.as_slice(), other.as_slice());
    assert_eq!(text.as_str(), other_text.as_str());
    assert_eq!(ALLOCATORS.get(), 7);
}

struct Item<'a>(&'a Cell<u32>);

impl Drop for Item<'_> {
    fn drop(&mut self) {
        self.0.set(self.0.get() + 1);
    }
}

#[test]
fn panic_collection_drops_the_prefix_rejected_item_and_owned_tail_once() {
    let counts = [const { Cell::new(0) }; 12];
    let input = counts.each_ref().map(Item);
    assert!(
        catch_unwind(AssertUnwindSafe(|| input
            .into_iter()
            .collect::<LinkedList<_, Local>>()))
        .is_err()
    );
    assert_eq!(counts.map(Cell::into_inner), [1; 12]);
}

#[cfg(feature = "hash")]
thread_local! {
    static BUILDERS: Cell<usize> = const { Cell::new(0) };
}

#[cfg(feature = "hash")]
struct State;

#[cfg(feature = "hash")]
impl Default for State {
    fn default() -> Self {
        BUILDERS.set(BUILDERS.get() + 1);
        Self
    }
}

#[cfg(feature = "hash")]
impl BuildHasher for State {
    type Hasher = DefaultHasher;

    fn build_hasher(&self) -> Self::Hasher {
        DefaultHasher::new()
    }
}

#[cfg(feature = "hash")]
fn hash_standard<B: Backend<u64>>() {
    ALLOCATORS.set(0);
    BUILDERS.set(0);
    let mut map: HashMap<u64, _, Local, State, B> = [(7, 1), (7, 2)].into_iter().collect();
    let mut set: HashSet<u64, Local, State, B> = [7, 7].into_iter().collect();
    assert_eq!(map.get(&7), Some(&2));
    assert_eq!(set.len(), 1);
    map.extend([(7, 3), (8, 1)]);
    set.extend([7, 8]);
    assert_eq!(map.get(&7), Some(&3));
    assert_eq!(set.len(), 2);
    assert_eq!(ALLOCATORS.get(), 2);
    assert_eq!(BUILDERS.get(), 2);
}

#[cfg(feature = "hash")]
#[test]
fn hash_collection_constructs_each_default_once() {
    hash_standard::<Swiss>();
    #[cfg(feature = "hash-tpht")]
    hash_standard::<TphtChained>();
}
