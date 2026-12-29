//! A slice-backed Patricia directory. The owning engine couples the control word
//! with four equally sized columns; only the engine knows their storage policy.

const BRANCH: u32 = 1 << 31;
const EMPTY: u32 = u32::MAX;

/// A non-leaf. Leaf keys and distinguishing bits keep full address width.
#[derive(Clone, Copy, Default)]
pub struct Fork {
    bit: usize,
    child: [u32; 2],
}

/// Mutable columns for one directory. All four columns must have the same
/// length and remain paired with the same control across calls. Changing them
/// externally or mixing directories is a logic error, not memory-unsafe.
pub struct Columns<'a> {
    /// Full keys, indexed by leaf slot.
    pub keys: &'a mut [usize],
    /// One branch slot per root, including a spare.
    pub forks: &'a mut [Fork],
    /// Free leaf slot stack, indexed by leaf count.
    pub leaves_free: &'a mut [u32],
    /// Free branch slot stack, indexed by branch count.
    pub forks_free: &'a mut [u32],
}

/// Compact Patricia control. Bits strictly decrease on each valid path.
/// The top bit marks a branch; the all-ones value is reserved for no root.
pub struct Directory {
    root: u32,
    len: u32,
}

impl Directory {
    /// Maximum number of addressable slots including the spare branch.
    pub const fn limit() -> usize {
        (BRANCH - 1) as usize
    }

    /// Pairs an empty directory with the supplied columns.
    pub fn initialize(columns: &mut Columns<'_>) -> Option<Self> {
        let n = columns.keys.len();
        if n > Self::limit()
            || n != columns.forks.len()
            || n != columns.leaves_free.len()
            || n != columns.forks_free.len()
        {
            return None;
        }
        for i in 0..n {
            columns.leaves_free[i] = i as u32;
            columns.forks_free[i] = i as u32;
        }
        Some(Self {
            root: EMPTY,
            len: 0,
        })
    }

    /// Number of active slots.
    pub const fn count(&self) -> usize {
        self.len as usize
    }

    /// Compares the complete key and reports branches visited.
    #[inline]
    pub fn lookup(&self, columns: &Columns<'_>, key: usize) -> (Option<usize>, u32) {
        let mut link = self.root;
        if link == EMPTY {
            return (None, 0);
        }
        let mut steps = 0;
        while link >= BRANCH {
            let fork = &columns.forks[(link ^ BRANCH) as usize];
            link = fork.child[usize::from(key & fork.bit != 0)];
            steps += 1;
        }
        let leaf = link as usize;
        ((columns.keys[leaf] == key).then_some(leaf), steps)
    }

    /// Inserts a full key, without changing existing slot numbers. A duplicate
    /// or full table leaves both the columns and control unchanged.
    pub fn insert(&mut self, c: &mut Columns<'_>, key: usize) -> Option<usize> {
        let &leaf = c.leaves_free.get(self.count())?;
        if self.root == EMPTY {
            self.root = leaf;
        } else {
            let mut link = self.root;
            while link >= BRANCH {
                let branch = c.forks[(link ^ BRANCH) as usize];
                link = branch.child[usize::from(key & branch.bit != 0)];
            }
            let bit = 1usize << (c.keys[link as usize] ^ key).checked_ilog2()?;
            let mut parent: Option<(usize, usize)> = None;
            link = self.root;
            while link >= BRANCH {
                let i = (link ^ BRANCH) as usize;
                let branch = c.forks[i];
                if branch.bit < bit {
                    break;
                }
                let side = usize::from(key & branch.bit != 0);
                parent = Some((i, side));
                link = branch.child[side];
            }
            let mut child = [link; 2];
            child[usize::from(key & bit != 0)] = leaf;
            let slot = c.forks_free[self.count() - 1];
            c.forks[slot as usize] = Fork { bit, child };
            if let Some((i, side)) = parent {
                c.forks[i].child[side] = slot | BRANCH;
            } else {
                self.root = slot | BRANCH;
            }
        }
        c.keys[leaf as usize] = key;
        self.len += 1;
        Some(leaf as usize)
    }

    /// Removes exactly this key, recycling the leaf and collapsing its parent.
    pub fn remove(&mut self, c: &mut Columns<'_>, key: usize) -> Option<usize> {
        let mut link = self.root;
        if link == EMPTY {
            return None;
        }
        let mut parent: Option<(usize, usize)> = None;
        let mut grandparent = None;
        while link >= BRANCH {
            let i = (link ^ BRANCH) as usize;
            let branch = c.forks[i];
            let side = usize::from(key & branch.bit != 0);
            grandparent = parent;
            parent = Some((i, side));
            link = branch.child[side];
        }
        if c.keys[link as usize] != key {
            return None;
        }
        self.len -= 1;
        c.leaves_free[self.count()] = link;
        if let Some((i, side)) = parent {
            let sibling = c.forks[i].child[side ^ 1];
            if let Some((g, edge)) = grandparent {
                c.forks[g].child[edge] = sibling;
            } else {
                self.root = sibling;
            }
            c.forks_free[self.count() - 1] = i as u32;
        } else {
            self.root = EMPTY;
        }
        Some(link as usize)
    }
}
