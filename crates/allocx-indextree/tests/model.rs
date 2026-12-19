use allocx_bench::HostSystem;
use allocx_indextree::{EditError, Event, Forest, NodeId, Position};

#[derive(Clone, Default)]
struct Entry {
    parent: Option<usize>,
    children: Vec<usize>,
}

#[derive(Clone, Default)]
struct Model {
    nodes: Vec<Option<Entry>>,
    roots: Vec<usize>,
}

struct Sequence(u64);

struct Fixture {
    model: Model,
    forest: Forest<usize, HostSystem>,
    keys: Vec<NodeId>,
}

impl Sequence {
    fn below(&mut self, count: usize) -> usize {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as usize % count
    }
}

impl Model {
    fn entry(&self, id: usize) -> &Entry {
        self.nodes[id].as_ref().expect("valid fixture operation")
    }

    fn list_mut(&mut self, parent: Option<usize>) -> &mut Vec<usize> {
        match parent {
            Some(id) => {
                &mut self.nodes[id]
                    .as_mut()
                    .expect("valid fixture operation")
                    .children
            }
            None => &mut self.roots,
        }
    }

    fn parent_of_position(&self, pos: Position<usize>) -> Option<usize> {
        match pos {
            Position::FirstRoot | Position::LastRoot => None,
            Position::FirstChild(id) | Position::LastChild(id) => Some(id),
            Position::Before(anchor) | Position::After(anchor) => self.entry(anchor).parent,
        }
    }

    fn attach(&mut self, id: usize, pos: Position<usize>) {
        let parent = self.parent_of_position(pos);
        self.nodes[id]
            .as_mut()
            .expect("valid fixture operation")
            .parent = parent;
        let list = self.list_mut(parent);
        let index = match pos {
            Position::FirstRoot | Position::FirstChild(_) => 0,
            Position::LastRoot | Position::LastChild(_) => list.len(),
            Position::Before(anchor) => list
                .iter()
                .position(|&value| value == anchor)
                .expect("valid fixture operation"),
            Position::After(anchor) => {
                list.iter()
                    .position(|&value| value == anchor)
                    .expect("valid fixture operation")
                    + 1
            }
        };
        list.insert(index, id);
    }

    fn detach(&mut self, id: usize) -> usize {
        let parent = self.entry(id).parent;
        let list = self.list_mut(parent);
        let index = list
            .iter()
            .position(|&value| value == id)
            .expect("valid fixture operation");
        list.remove(index);
        index
    }

    fn move_to(&mut self, id: usize, pos: Position<usize>) -> Result<(), EditError> {
        if matches!(pos, Position::Before(anchor) | Position::After(anchor) if anchor == id) {
            return Err(EditError::SelfAnchor);
        }
        let parent = self.parent_of_position(pos);
        let mut descendants = vec![id];
        while let Some(candidate) = descendants.pop() {
            if Some(candidate) == parent {
                return Err(EditError::WouldCycle);
            }
            descendants.extend(&self.entry(candidate).children);
        }
        self.detach(id);
        self.attach(id, pos);
        Ok(())
    }

    fn remove(&mut self, id: usize) {
        let index = self.detach(id);
        let Entry { parent, children } = self.nodes[id].take().expect("valid fixture operation");
        for &child in &children {
            self.nodes[child]
                .as_mut()
                .expect("valid fixture operation")
                .parent = parent;
        }
        self.list_mut(parent).splice(index..index, children);
    }

    fn erase(&mut self, id: usize) -> usize {
        self.detach(id);
        let mut pending = vec![id];
        let mut total = 0;
        while let Some(dead) = pending.pop() {
            pending.extend(
                self.nodes[dead]
                    .take()
                    .expect("valid fixture operation")
                    .children,
            );
            total += 1;
        }
        total
    }

    fn emit(&self, id: usize, keys: &[NodeId], events: &mut Vec<Event>) {
        events.push(Event::Enter(keys[id]));
        for &child in &self.entry(id).children {
            self.emit(child, keys, events);
        }
        events.push(Event::Exit(keys[id]));
    }

    fn verify(&self, forest: &Forest<usize, HostSystem>, keys: &[NodeId]) {
        let expected = self.roots.iter().map(|&id| keys[id]).collect::<Vec<_>>();
        assert_eq!(forest.roots().collect::<Vec<_>>(), expected);
        let expected_entries: Vec<_> = self.roots.iter().map(|&i| (keys[i], i)).collect();
        let project = |(key, value): (NodeId, &usize)| (key, *value);
        assert_eq!(
            forest.root_entries().map(project).collect::<Vec<_>>(),
            expected_entries
        );
        assert!(
            forest
                .root_entries()
                .rev()
                .map(project)
                .eq(expected_entries.iter().rev().copied())
        );
        let mut entries = forest.root_entries();
        let mut oracle = expected_entries.iter().copied();
        for step in 0..expected_entries.len() {
            if step % 3 == 0 {
                assert_eq!(entries.next_back().map(project), oracle.next_back());
            } else {
                assert_eq!(entries.next().map(project), oracle.next());
            }
        }
        assert!(entries.next().is_none() && entries.next_back().is_none());
        let mut middle = forest.root_entries();
        middle.next();
        middle.next_back();
        assert_eq!(
            middle.fold(Vec::new(), |mut out, item| {
                out.push(project(item));
                out
            }),
            expected_entries
                .get(1..expected_entries.len().saturating_sub(1))
                .unwrap_or(&[])
        );
        let mut count = 0;
        for (id, node) in self.nodes.iter().enumerate() {
            let Some(entry) = node else {
                assert!(
                    forest.get(keys[id]).is_none(),
                    "removed key became live at {id}"
                );
                continue;
            };
            count += 1;
            let actual = forest.node(keys[id]).expect("valid fixture operation");
            assert_eq!(actual.value(), &id);
            assert_eq!(actual.parent(), entry.parent.map(|parent| keys[parent]));
            let expected = entry
                .children
                .iter()
                .map(|&child| keys[child])
                .collect::<Vec<_>>();
            assert_eq!(actual.children().collect::<Vec<_>>(), expected);
            let siblings = entry
                .parent
                .map_or(&self.roots, |parent| &self.entry(parent).children);
            let index = siblings
                .iter()
                .position(|&member| member == id)
                .expect("valid fixture operation");
            assert_eq!(
                actual.next_sibling(),
                siblings.get(index + 1).map(|&node| keys[node])
            );
            assert_eq!(
                actual.previous_sibling(),
                index.checked_sub(1).map(|i| keys[siblings[i]])
            );
        }
        assert_eq!(forest.len(), count);
        let mut visited = 0;
        for &root in &self.roots {
            let mut events = Vec::new();
            self.emit(root, keys, &mut events);
            let view = forest.node(keys[root]).expect("valid fixture operation");
            assert_eq!(view.events().collect::<Vec<_>>(), events);
            let preorder = events
                .into_iter()
                .filter_map(|event| match event {
                    Event::Enter(id) => Some(id),
                    Event::Exit(_) => None,
                })
                .collect::<Vec<_>>();
            visited += preorder.len();
            assert_eq!(view.preorder_including_self().collect::<Vec<_>>(), preorder);
        }
        assert_eq!(visited, count);
    }
}

fn position(kind: usize, anchor: usize) -> Position<usize> {
    match kind {
        0 => Position::FirstRoot,
        1 => Position::LastRoot,
        2 => Position::FirstChild(anchor),
        3 => Position::LastChild(anchor),
        4 => Position::Before(anchor),
        _ => Position::After(anchor),
    }
}

fn translate(pos: Position<usize>, keys: &[NodeId]) -> Position {
    match pos {
        Position::FirstRoot => Position::FirstRoot,
        Position::LastRoot => Position::LastRoot,
        Position::FirstChild(id) => Position::FirstChild(keys[id]),
        Position::LastChild(id) => Position::LastChild(keys[id]),
        Position::Before(id) => Position::Before(keys[id]),
        Position::After(id) => Position::After(keys[id]),
    }
}

fn insert(
    model: &mut Model,
    forest: &mut Forest<usize, HostSystem>,
    keys: &mut Vec<NodeId>,
    pos: Position<usize>,
) {
    let id = keys.len();
    keys.push(
        forest
            .try_insert_at(translate(pos, keys), id)
            .expect("valid fixture operation"),
    );
    model.nodes.push(Some(Entry::default()));
    model.attach(id, pos);
}

fn fixture() -> Fixture {
    let mut forest = Forest::new_in(HostSystem);
    let mut model = Model::default();
    let mut keys = Vec::new();
    for pos in [
        Position::FirstRoot,
        Position::LastChild(0),
        Position::LastChild(1),
        Position::LastRoot,
        Position::LastChild(3),
        Position::LastChild(0),
    ] {
        insert(&mut model, &mut forest, &mut keys, pos);
    }
    Fixture {
        model,
        forest,
        keys,
    }
}

#[test]
fn small_topology_exhausts_every_subject_and_placement() {
    // The randomized test covers the same transitions under Miri, at smaller bounds.
    let count = if cfg!(miri) { 4 } else { 6 };
    for id in 0..count {
        for anchor in 0..count {
            for kind in 0..6 {
                let Fixture {
                    mut model,
                    mut forest,
                    keys,
                } = fixture();
                let pos = position(kind, anchor);
                assert_eq!(
                    forest.move_subtree(keys[id], translate(pos, &keys)),
                    model.move_to(id, pos)
                );
                model.verify(&forest, &keys);
            }
        }
    }
}

#[test]
fn randomized_edits_follow_an_independent_child_vector_model() {
    let (runs, steps) = if cfg!(miri) { (2, 100) } else { (12, 700) };
    for run in 1..=runs {
        let mut sequence = Sequence(0x8b18_b7f4_1144_e697 ^ run);
        let Fixture {
            mut model,
            mut forest,
            mut keys,
        } = fixture();
        for step in 0..steps {
            let live = model
                .nodes
                .iter()
                .enumerate()
                .filter_map(|(i, n)| n.as_ref().map(|_| i))
                .collect::<Vec<_>>();
            if live.is_empty() {
                insert(&mut model, &mut forest, &mut keys, Position::LastRoot);
            } else if step % 107 == 106 {
                let previous: Vec<_> = model.roots.clone();
                for id in previous {
                    model.erase(id);
                }
                forest.clear();
            } else {
                let subject = live[sequence.below(live.len())];
                let anchor = live[sequence.below(live.len())];
                let pos = position(sequence.below(6), anchor);
                match sequence.below(13) {
                    0..=5 => insert(&mut model, &mut forest, &mut keys, pos),
                    6..=10 => assert_eq!(
                        forest.move_subtree(keys[subject], translate(pos, &keys)),
                        model.move_to(subject, pos)
                    ),
                    11 => {
                        model.remove(subject);
                        assert_eq!(forest.remove_promote_children(keys[subject]), Ok(subject));
                    }
                    _ => assert_eq!(
                        forest.erase_subtree(keys[subject]),
                        Ok(model.erase(subject))
                    ),
                }
            }
            model.verify(&forest, &keys);
        }
    }
}
