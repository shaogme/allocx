//! Pointer-free indexes for engine-private descriptors. Slot numbers are valid only
//! while their key remains registered and never confer authority over an address.
#![no_std]
#![forbid(unsafe_code)]

mod chains;
mod compact;

pub use chains::{Heads, Links};
pub use compact::{Columns, Directory, Fork};

#[derive(Clone, Copy)]
enum Node {
    Leaf(usize),
    Branch(usize),
}

#[derive(Clone, Copy)]
struct Branch {
    bit: usize,
    child: [Node; 2],
}

/// Binary Patricia trie with at most N leaves. A path visits each address bit at
/// most once. The extra branch slot avoids generic const arithmetic for N-1.
pub struct Radix<const N: usize> {
    root: Option<Node>,
    keys: [usize; N],
    forks: [Branch; N],
    leaves_free: [usize; N],
    forks_free: [usize; N],
    len: usize,
}

impl<const N: usize> Radix<N> {
    /// Constructs an empty index; capacity zero is supported.
    pub fn empty() -> Self {
        let mut index = Self {
            root: None,
            keys: [0; N],
            forks: [Branch {
                bit: 0,
                child: [Node::Leaf(0); 2],
            }; N],
            leaves_free: [0; N],
            forks_free: [0; N],
            len: 0,
        };
        for i in 0..N {
            index.leaves_free[i] = i;
            index.forks_free[i] = i;
        }
        index
    }

    /// Number of keys in this index.
    pub const fn count(&self) -> usize {
        self.len
    }

    fn descend(&self, mut node: Node, key: usize) -> (usize, u32) {
        let mut steps = 0;
        loop {
            match node {
                Node::Leaf(i) => return (i, steps),
                Node::Branch(i) => {
                    let branch = self.forks[i];
                    node = branch.child[usize::from(key & branch.bit != 0)];
                    steps += 1;
                }
            }
        }
    }

    /// Looks up a full key, not just its compressed prefix.
    pub fn find(&self, key: usize) -> Option<usize> {
        self.lookup(key).0
    }

    /// Returns the lookup result and actual number of binary branches visited.
    pub fn lookup(&self, key: usize) -> (Option<usize>, u32) {
        let Some(root) = self.root else {
            return (None, 0);
        };
        let (i, steps) = self.descend(root, key);
        ((self.keys[i] == key).then_some(i), steps)
    }

    /// Assigns a slot, returning None on duplicate key or exhausted capacity.
    /// No live slot changes number when a branch is split or collapsed.
    pub fn insert(&mut self, key: usize) -> Option<usize> {
        let &leaf = self.leaves_free.get(self.len)?;
        let new = Node::Leaf(leaf);
        if let Some(root) = self.root {
            let (other, _) = self.descend(root, key);
            let different = self.keys[other] ^ key;
            if different == 0 {
                return None;
            }
            let bit = 1usize << different.ilog2();
            let mut current = root;
            let mut parent: Option<(usize, usize)> = None;
            while let Node::Branch(i) = current {
                let branch = self.forks[i];
                if branch.bit < bit {
                    break;
                }
                let side = usize::from(key & branch.bit != 0);
                parent = Some((i, side));
                current = branch.child[side];
            }
            let mut child = [current; 2];
            child[usize::from(key & bit != 0)] = new;
            let i = self.forks_free[self.len - 1];
            self.forks[i] = Branch { bit, child };
            if let Some((p, side)) = parent {
                self.forks[p].child[side] = Node::Branch(i);
            } else {
                self.root = Some(Node::Branch(i));
            }
        } else {
            self.root = Some(new);
        }
        self.keys[leaf] = key;
        self.len += 1;
        Some(leaf)
    }

    /// Unpublishes the full key and recycles its leaf and redundant parent.
    pub fn remove(&mut self, key: usize) -> Option<usize> {
        let mut current = self.root?;
        let mut parent: Option<(usize, usize)> = None;
        let mut grandparent = None;
        let leaf = loop {
            match current {
                Node::Leaf(i) => break i,
                Node::Branch(i) => {
                    let branch = self.forks[i];
                    let side = usize::from(key & branch.bit != 0);
                    grandparent = parent;
                    parent = Some((i, side));
                    current = branch.child[side];
                }
            }
        };
        if self.keys[leaf] != key {
            return None;
        }
        self.len -= 1;
        self.leaves_free[self.len] = leaf;
        if let Some((p, side)) = parent {
            let sibling = self.forks[p].child[side ^ 1];
            if let Some((g, edge)) = grandparent {
                self.forks[g].child[edge] = sibling;
            } else {
                self.root = Some(sibling);
            }
            self.forks_free[self.len - 1] = p;
        } else {
            self.root = None;
        }
        Some(leaf)
    }
}

/// K disjoint doubly linked queues over N stable slot numbers. No links point
/// into the possibly movable engine or into a client's data.
pub struct Queues<const N: usize, const K: usize> {
    head: [usize; K],
    next: [usize; N],
    prev: [usize; N],
    class: [usize; N],
}

impl<const N: usize, const K: usize> Queues<N, K> {
    /// Builds empty queues with all slots detached.
    pub const fn empty() -> Self {
        Self {
            head: [N; K],
            next: [N; N],
            prev: [N; N],
            class: [K; N],
        }
    }

    /// Returns the most recently attached slot in one queue.
    pub fn front(&self, class: usize) -> Option<usize> {
        self.head.get(class).copied().filter(|&slot| slot < N)
    }

    /// Tests whether this slot is linked.
    pub fn contains(&self, slot: usize) -> bool {
        self.class.get(slot).is_some_and(|&k| k < K)
    }

    /// Detaches a slot, leaving all other links in order.
    pub fn detach(&mut self, slot: usize) {
        if !self.contains(slot) {
            return;
        }
        let prev = self.prev[slot];
        let next = self.next[slot];
        if prev == N {
            self.head[self.class[slot]] = next;
        } else {
            self.next[prev] = next;
        }
        if next != N {
            self.prev[next] = prev;
        }
        self.class[slot] = K;
    }

    /// Moves a slot to the front, ignoring out-of-range indices.
    pub fn push(&mut self, class: usize, slot: usize) {
        if slot >= N || class >= K {
            return;
        }
        self.detach(slot);
        let old = self.head[class];
        if old != N {
            self.prev[old] = slot;
        }
        self.next[slot] = old;
        self.prev[slot] = N;
        self.class[slot] = class;
        self.head[class] = slot;
    }
}

#[cfg(test)]
#[test]
fn sparse_and_recycled_slots_match_a_small_model() {
    let mut trie = Radix::<8>::empty();
    let mut columns = Columns {
        keys: &mut [0; 8],
        forks: &mut [Fork::default(); 8],
        leaves_free: &mut [0; 8],
        forks_free: &mut [0; 8],
    };
    let mut compact = Directory::initialize(&mut columns).expect("equal columns");
    let mut model = [None; 16];
    let mut seed = 7_u32;
    for _ in 0..4096 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let key = (seed >> 28) as usize;
        let sparse = key.rotate_right(2);
        if seed & 4 == 0 {
            let removed = trie.remove(sparse);
            assert_eq!(compact.remove(&mut columns, sparse), removed);
            assert_eq!(removed, model[key].take());
        } else {
            let result = trie.insert(sparse);
            assert_eq!(compact.insert(&mut columns, sparse), result);
            if model[key].is_some() || trie.count() == 8 && result.is_none() {
                assert_eq!(result, None);
            } else {
                assert!(result.is_some() && !model.contains(&result));
                model[key] = result;
            }
        }
        assert_eq!(compact.count(), trie.count());
        for (n, &expected) in model.iter().enumerate() {
            let (actual, branches) = trie.lookup(n.rotate_right(2));
            assert_eq!(
                compact.lookup(&columns, n.rotate_right(2)),
                (actual, branches)
            );
            assert_eq!(actual, expected);
            assert!(branches <= 4);
        }
    }
}
