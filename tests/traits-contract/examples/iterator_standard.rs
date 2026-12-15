use kernel::Release;
use std::hash::BuildHasher;

pub fn collect_in<A: Release + Default, S: BuildHasher + Default>() {
    fn both<T: Copy, C: FromIterator<T> + Extend<T>>(item: T) {
        let mut out: C = [item].into_iter().collect();
        out.extend([item]);
    }

    #[cfg(feature = "vec")]
    both::<_, ax::vec::Vec<u32, A>>(1);
    #[cfg(feature = "string")]
    both::<_, ax::string::String<A>>('a');
    #[cfg(feature = "binary-heap")]
    both::<_, ax::binary_heap::BinaryHeap<u32, A>>(1);
    #[cfg(feature = "deque")]
    {
        both::<_, ax::deque::VecDeque<u32, A>>(1);
        both::<_, ax::deque::LinkedList<u32, A>>(1);
    }
    #[cfg(feature = "btree")]
    {
        both::<_, ax::btree::BTreeMap<u32, u32, A>>((1, 2));
        both::<_, ax::btree::BTreeSet<u32, A>>(1);
    }
    #[cfg(feature = "bplus")]
    {
        both::<_, ax::bplus::BPlusTreeMap<u32, u32, A>>((1, 2));
        both::<_, ax::bplus::BPlusTreeSet<u32, A>>(1);
    }
    #[cfg(feature = "hash")]
    {
        both::<_, ax::hash::HashMap<u32, u32, A, S>>((1, 2));
        both::<_, ax::hash::HashSet<u32, A, S>>(1);
    }
}

fn main() {}
