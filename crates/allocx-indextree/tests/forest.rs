use std::{
    cell::{Cell, RefCell},
    hash::Hash,
    panic::{AssertUnwindSafe, catch_unwind},
    rc::Rc,
    thread,
};

use allocx_bench::HostSystem;
use allocx_core::{AllocatorAware, NewIn, TryReserve, TryWithCapacityIn};
use allocx_indextree::{
    EditError,
    Event::{Enter, Exit},
    Forest, InsertErrorKind, NodeId, NodeRole,
    Position::{After, Before, FirstChild, FirstRoot, LastChild, LastRoot},
};

#[derive(Debug)]
struct Tracked<'a> {
    id: u8,
    dropped: &'a RefCell<Vec<u8>>,
    panic_at: &'a Cell<Option<u8>>,
}

impl Drop for Tracked<'_> {
    fn drop(&mut self) {
        self.dropped.borrow_mut().push(self.id);
        if self.panic_at.get() == Some(self.id) {
            self.panic_at.set(None);
            panic!("test destructor for {}", self.id);
        }
    }
}

#[test]
fn keys_neither_own_tag_nor_claim_cross_instance_identity() {
    fn assert_key<T: Copy + Send + Sync + Eq + Hash>() {}
    assert_key::<NodeId<Rc<()>>>();
    type Table = Forest<i32, HostSystem, Rc<()>>;
    let mut one = <Table as NewIn>::new_in(HostSystem);
    let mut two = <Table as TryWithCapacityIn>::try_with_capacity_in(4, HostSystem)
        .expect("valid fixture operation");
    TryReserve::try_reserve(&mut one, 4).expect("valid fixture operation");
    let _: &HostSystem = AllocatorAware::allocator(&one);
    let first = one
        .try_insert_at(FirstRoot, 1)
        .expect("valid fixture operation");
    let second = two
        .try_insert_at(FirstRoot, 2)
        .expect("valid fixture operation");
    assert_eq!(first, second);
    assert_eq!(one.get(second), Some(&1));
    assert_eq!(two.get(first), Some(&2));
    two.clear();
    let next = two
        .try_insert_at(FirstRoot, 3)
        .expect("valid fixture operation");
    assert_ne!(next, second);
    assert_eq!(two.get(second), None);
    *two.get_mut(next).expect("valid fixture operation") = 31;
    assert_eq!(
        two.node(next).expect("valid fixture operation").value(),
        &31
    );
    assert!(two.node(second).is_none());
}

#[test]
fn ordered_roots_children_and_events_are_bounded_and_fused() {
    let mut forest = Forest::new_in(HostSystem);
    assert_eq!(forest.roots().next(), None);
    let tail = forest
        .try_insert_at(LastRoot, 99)
        .expect("valid fixture operation");
    let root = forest
        .try_insert_at(FirstRoot, 0)
        .expect("valid fixture operation");
    let a = forest
        .try_insert_at(LastChild(root), 1)
        .expect("valid fixture operation");
    let b = forest
        .try_insert_at(After(a), 2)
        .expect("valid fixture operation");
    let inner = forest
        .try_insert_at(FirstChild(b), 3)
        .expect("valid fixture operation");
    let c = forest
        .try_insert_at(Before(b), 4)
        .expect("valid fixture operation");

    let mut roots = forest.roots();
    assert_eq!(roots.next_back(), Some(tail));
    assert_eq!(roots.next(), Some(root));
    assert_eq!(roots.next_back(), None);
    assert_eq!(roots.next(), None);

    let view = forest.node(root).expect("valid fixture operation");
    let mut kids = view.children();
    assert_eq!(kids.next(), Some(a));
    assert_eq!(kids.next_back(), Some(b));
    assert_eq!(kids.next_back(), Some(c));
    assert_eq!(kids.next(), None);
    assert_eq!(kids.next_back(), None);
    assert_eq!(
        view.preorder_including_self().collect::<Vec<_>>(),
        [root, a, c, b, inner]
    );
    assert_eq!(
        forest
            .node(b)
            .expect("valid fixture operation")
            .preorder_including_self()
            .collect::<Vec<_>>(),
        [b, inner]
    );
    assert_eq!(
        forest
            .node(inner)
            .expect("valid fixture operation")
            .ancestors_including_self()
            .collect::<Vec<_>>(),
        [inner, b, root]
    );

    assert_eq!(
        view.events().collect::<Vec<_>>(),
        [
            Enter(root),
            Enter(a),
            Exit(a),
            Enter(c),
            Exit(c),
            Enter(b),
            Enter(inner),
            Exit(inner),
            Exit(b),
            Exit(root)
        ]
    );
    let mut isolated = forest.node(tail).expect("valid fixture operation").events();
    assert_eq!(isolated.next(), Some(Enter(tail)));
    assert_eq!(isolated.next(), Some(Exit(tail)));
    assert_eq!(isolated.next(), None);
    assert_eq!(isolated.next(), None);
}

#[test]
fn all_directions_apply_to_roots_and_existing_siblings() {
    let mut forest = Forest::new_in(HostSystem);
    let a = forest
        .try_insert_at(LastRoot, 'a')
        .expect("valid fixture operation");
    let b = forest
        .try_insert_at(LastRoot, 'b')
        .expect("valid fixture operation");
    let c = forest
        .try_insert_at(LastRoot, 'c')
        .expect("valid fixture operation");
    forest
        .move_subtree(b, Before(c))
        .expect("valid fixture operation");
    forest
        .move_subtree(b, After(a))
        .expect("valid fixture operation");
    assert_eq!(forest.roots().collect::<Vec<_>>(), [a, b, c]);
    forest
        .move_subtree(c, Before(a))
        .expect("valid fixture operation");
    assert_eq!(forest.roots().collect::<Vec<_>>(), [c, a, b]);
    forest
        .move_subtree(c, FirstRoot)
        .expect("valid fixture operation");
    forest
        .move_subtree(b, LastRoot)
        .expect("valid fixture operation");
    assert_eq!(forest.roots().collect::<Vec<_>>(), [c, a, b]);

    let child = forest
        .try_insert_at(FirstChild(c), 'x')
        .expect("valid fixture operation");
    let leaf = forest
        .try_insert_at(FirstChild(child), 'y')
        .expect("valid fixture operation");
    forest
        .move_subtree(c, After(leaf))
        .expect_err("the operation must reject this fixture");
    forest
        .move_subtree(c, Before(leaf))
        .expect_err("the operation must reject this fixture");
    assert_eq!(
        forest.move_subtree(child, LastChild(child)),
        Err(EditError::WouldCycle)
    );
    assert_eq!(
        forest.move_subtree(child, After(child)),
        Err(EditError::SelfAnchor)
    );
    assert_eq!(forest.roots().collect::<Vec<_>>(), [c, a, b]);
    forest
        .move_subtree(child, LastChild(a))
        .expect("valid fixture operation");
    assert_eq!(
        forest
            .node(child)
            .expect("valid fixture operation")
            .parent(),
        Some(a)
    );
    assert_eq!(
        forest.node(leaf).expect("valid fixture operation").parent(),
        Some(child)
    );
    assert_eq!(forest.get(leaf), Some(&'y'));
    forest
        .make_root_last(child)
        .expect("valid fixture operation");
    assert_eq!(forest.roots().collect::<Vec<_>>(), [c, a, b, child]);
    assert_eq!(
        forest
            .node(child)
            .expect("valid fixture operation")
            .parent(),
        None
    );
    forest
        .move_subtree(child, FirstChild(c))
        .expect("valid fixture operation");
    assert_eq!(
        forest
            .node(child)
            .expect("valid fixture operation")
            .parent(),
        Some(c)
    );
}

#[test]
fn invalid_roles_are_distinct_and_removal_promotes_only_direct_children() {
    let mut forest = Forest::new_in(HostSystem);
    let root = forest
        .try_insert_at(LastRoot, 'r')
        .expect("valid fixture operation");
    let x = forest
        .try_insert_at(FirstChild(root), 'x')
        .expect("valid fixture operation");
    let y = forest
        .try_insert_at(After(x), 'y')
        .expect("valid fixture operation");
    let z = forest
        .try_insert_at(After(y), 'z')
        .expect("valid fixture operation");
    let u = forest
        .try_insert_at(FirstChild(y), 'u')
        .expect("valid fixture operation");
    let v = forest
        .try_insert_at(After(u), 'v')
        .expect("valid fixture operation");
    let w = forest
        .try_insert_at(FirstChild(v), 'w')
        .expect("valid fixture operation");

    assert_eq!(forest.remove_promote_children(y), Ok('y'));
    assert_eq!(
        forest
            .node(root)
            .expect("valid fixture operation")
            .children()
            .collect::<Vec<_>>(),
        [x, u, v, z]
    );
    assert_eq!(
        forest.node(v).expect("valid fixture operation").parent(),
        Some(root)
    );
    assert_eq!(
        forest.node(w).expect("valid fixture operation").parent(),
        Some(v)
    );
    assert_eq!(
        forest.node(z).expect("valid fixture operation").parent(),
        Some(root)
    );
    assert!(forest.node(y).is_none());

    for (result, expected) in [
        (forest.move_subtree(y, FirstChild(y)), NodeRole::Subject),
        (forest.move_subtree(u, FirstChild(y)), NodeRole::Parent),
        (forest.move_subtree(u, Before(y)), NodeRole::Anchor),
    ] {
        match result {
            Err(EditError::Missing(error)) => assert_eq!(error.role(), expected),
            other => panic!("expected a missing key, got {other:?}"),
        }
    }
    let rejected = forest
        .try_insert_at(After(y), 'e')
        .expect_err("the operation must reject this fixture");
    assert!(
        matches!(rejected.kind(), InsertErrorKind::Missing(err) if err.role() == NodeRole::Anchor)
    );
    assert_eq!(rejected.into_value(), 'e');
    let left = forest
        .try_insert_at(FirstRoot, 'l')
        .expect("valid fixture operation");
    let right = forest
        .try_insert_at(LastRoot, 'q')
        .expect("valid fixture operation");
    assert_eq!(forest.remove_promote_children(root), Ok('r'));
    assert_eq!(
        forest.roots().collect::<Vec<_>>(),
        [left, x, u, v, z, right]
    );
    assert_eq!(
        forest
            .node(z)
            .expect("valid fixture operation")
            .next_sibling(),
        Some(right)
    );
    assert_eq!(
        forest
            .node(right)
            .expect("valid fixture operation")
            .previous_sibling(),
        Some(z)
    );
    assert_eq!(
        forest.node(x).expect("valid fixture operation").parent(),
        None
    );
    assert_eq!(
        forest.node(w).expect("valid fixture operation").parent(),
        Some(v)
    );
    assert_eq!(forest.erase_subtree(v), Ok(2));
    assert_eq!(forest.roots().collect::<Vec<_>>(), [left, x, u, z, right]);
}

#[test]
fn erase_and_clear_commit_each_unwinding_destructor_before_calling_it() {
    let dropped = RefCell::new(Vec::new());
    let panic_at = Cell::new(None);
    let make = |id| Tracked {
        id,
        dropped: &dropped,
        panic_at: &panic_at,
    };
    let mut forest = Forest::new_in(HostSystem);
    let root = forest
        .try_insert_at(LastRoot, make(0))
        .expect("valid fixture operation");
    let left = forest
        .try_insert_at(LastChild(root), make(1))
        .expect("valid fixture operation");
    let first = forest
        .try_insert_at(LastChild(left), make(2))
        .expect("valid fixture operation");
    let second = forest
        .try_insert_at(LastChild(left), make(3))
        .expect("valid fixture operation");
    let right = forest
        .try_insert_at(LastChild(root), make(4))
        .expect("valid fixture operation");
    let next_root = forest
        .try_insert_at(LastRoot, make(5))
        .expect("valid fixture operation");

    panic_at.set(Some(3));
    assert!(catch_unwind(AssertUnwindSafe(|| forest.erase_subtree(left))).is_err());
    assert_eq!(*dropped.borrow(), [2, 3]);
    assert!(forest.get(first).is_none() && forest.get(second).is_none());
    assert_eq!(
        forest
            .node(left)
            .expect("valid fixture operation")
            .children()
            .count(),
        0
    );
    assert_eq!(
        forest
            .node(root)
            .expect("valid fixture operation")
            .children()
            .collect::<Vec<_>>(),
        [left, right]
    );
    forest
        .make_root_last(left)
        .expect("valid fixture operation");
    panic_at.set(Some(0));
    assert!(catch_unwind(AssertUnwindSafe(|| forest.clear())).is_err());
    assert_eq!(*dropped.borrow(), [2, 3, 4, 0]);
    assert_eq!(forest.roots().collect::<Vec<_>>(), [next_root, left]);
    assert!(
        forest
            .root_entries()
            .map(|(key, _)| key)
            .eq([next_root, left])
    );
    assert_eq!(forest.len(), 2);
    assert_eq!(
        forest.get(next_root).expect("valid fixture operation").id,
        5
    );
    forest.clear();
    assert_eq!(*dropped.borrow(), [2, 3, 4, 0, 5, 1]);
    assert!(forest.is_empty());
    drop(forest);
    assert_eq!(dropped.borrow().len(), 6);
}

#[test]
fn a_deep_chain_does_not_consume_stack_per_node() {
    const DEPTH: usize = if cfg!(miri) { 256 } else { 30_000 };
    thread::Builder::new()
        .stack_size(64 * 1024)
        .spawn(|| {
            let mut forest = Forest::try_with_capacity_in(DEPTH + 1, HostSystem)
                .expect("valid fixture operation");
            let root = forest
                .try_insert_at(LastRoot, 0)
                .expect("valid fixture operation");
            let tail_root = forest
                .try_insert_at(LastRoot, 1)
                .expect("valid fixture operation");
            let last = (1..DEPTH).fold(root, |parent, value| {
                forest
                    .try_insert_at(LastChild(parent), value)
                    .expect("valid fixture operation")
            });
            assert_eq!(
                forest.move_subtree(root, FirstChild(last)),
                Err(EditError::WouldCycle)
            );
            assert_eq!(
                forest
                    .node(root)
                    .expect("valid fixture operation")
                    .preorder_including_self()
                    .count(),
                DEPTH
            );
            assert_eq!(
                forest
                    .node(root)
                    .expect("valid fixture operation")
                    .events()
                    .count(),
                2 * DEPTH
            );
            assert_eq!(forest.erase_subtree(root), Ok(DEPTH));
            assert!(forest.get(last).is_none());
            assert_eq!(forest.roots().collect::<Vec<_>>(), [tail_root]);
        })
        .expect("valid fixture operation")
        .join()
        .expect("valid fixture operation");
}

#[test]
fn entries_follow_links_not_physical_hints_and_keep_the_remaining_bound() {
    let mut tree = Forest::new_in(HostSystem);
    let ids: Vec<_> = (0..8)
        .map(|v| {
            tree.try_insert_at(LastRoot, v)
                .expect("valid fixture operation")
        })
        .collect();
    tree.move_subtree(ids[3], Before(ids[1]))
        .expect("valid fixture operation");
    tree.move_subtree(ids[4], LastChild(ids[6]))
        .expect("valid fixture operation");
    tree.erase_subtree(ids[2]).expect("valid fixture operation");
    let reused = tree
        .try_insert_at(After(ids[1]), 20)
        .expect("valid fixture operation");
    assert_ne!(ids[2], reused);
    assert_eq!(
        tree.root_entries().map(|(_, v)| *v).collect::<Vec<_>>(),
        [0, 3, 1, 20, 5, 6, 7]
    );
    let mut entries = tree.root_entries();
    assert_eq!(entries.next_back(), Some((ids[7], &7)));
    assert_eq!(entries.next(), Some((ids[0], &0)));
    assert_eq!(
        entries.fold(Vec::new(), |mut v, kv| {
            v.push(kv);
            v
        }),
        [
            (ids[3], &3),
            (ids[1], &1),
            (reused, &20),
            (ids[5], &5),
            (ids[6], &6)
        ]
    );
    tree.clear();
    let mut empty = tree.root_entries();
    assert_eq!(empty.next_back(), None);
    assert_eq!(empty.next(), None);
    let one = tree
        .try_insert_at(LastRoot, 99)
        .expect("valid fixture operation");
    assert_eq!(tree.root_entries().next(), Some((one, &99)));
}

#[test]
fn fused_root_values_keep_alignment_and_never_infer_a_root_from_its_slot() {
    #[derive(Debug)]
    #[repr(align(64))]
    struct Payload([u64; 32]);

    let mut tree = Forest::new_in(HostSystem);
    let mut roots = Vec::new();
    for i in 0..40 {
        let p = if i % 4 == 3 {
            LastChild(roots[0])
        } else {
            LastRoot
        };
        let id = tree
            .try_insert_at(p, Payload([i; 32]))
            .expect("fixture capacity");
        if i % 4 != 3 {
            roots.push(id);
        }
    }
    let a = roots[4];
    let b = roots[23];
    tree.move_subtree(b, Before(a)).expect("fixture roots");
    roots.retain(|&id| id != b);
    roots.insert(4, b);
    let expected: Vec<_> = roots
        .iter()
        .map(|&id| (id, tree.get(id).expect("fixture root").0[31]))
        .collect();
    assert!(
        tree.root_entries()
            .map(|(id, p)| (id, p.0[31]))
            .eq(expected.iter().copied())
    );
    let actual = tree.root_entries().fold(Vec::new(), |mut out, (id, p)| {
        out.push((id, p.0[31]));
        out
    });
    assert_eq!(actual, expected);
    let mut zst = Forest::new_in(HostSystem);
    let ids: Vec<_> = (0..7)
        .map(|_| zst.try_insert_at(LastRoot, ()).expect("fixture capacity"))
        .collect();
    assert_eq!(
        zst.root_entries().fold(Vec::new(), |mut out, (id, ())| {
            out.push(id);
            out
        }),
        ids
    );
}
