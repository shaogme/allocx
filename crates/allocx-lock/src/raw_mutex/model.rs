use std::{
    collections::{HashSet, VecDeque},
    eprintln,
};

const THREADS: usize = 4;
const CALLS: [u8; THREADS] = [1, 2, 1, 1];
const MAX_ROUND: u8 = 1;

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Ticket {
    slot: usize,
    generation: u8,
    round: u8,
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Phase {
    Outside,
    Ready,
    Linked,
    Detached,
    Waking,
    Completed,
    Owns,
    Notifier(Ticket),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Slot {
    phase: Phase,
    generation: u8,
    round: u8,
    next: Option<Ticket>,
}

impl Slot {
    const EMPTY: Self = Self {
        phase: Phase::Outside,
        generation: 0,
        round: 0,
        next: None,
    };

    fn ticket(self, slot: usize) -> Ticket {
        Ticket {
            slot,
            generation: self.generation,
            round: self.round,
        }
    }
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
enum Gate {
    Push(usize),
    Pop(usize),
}

#[derive(Clone, Copy, Debug, Eq, Hash, PartialEq)]
struct Protocol {
    owner: Option<usize>,
    gate: Option<Gate>,
    queue_nonempty: bool,
    head: Option<Ticket>,
    slots: [Slot; THREADS],
}

impl Protocol {
    fn start() -> Self {
        let mut slots = [Slot::EMPTY; THREADS];
        slots[0].generation = 1;
        slots[0].phase = Phase::Owns;
        Self {
            owner: Some(0),
            gate: None,
            queue_nonempty: false,
            head: None,
            slots,
        }
    }

    fn check(&self) {
        assert_eq!(self.queue_nonempty, self.head.is_some());
        let mut linked = [false; THREADS];
        let mut ticket = self.head;
        while let Some(id) = ticket {
            assert!(!linked[id.slot], "repeated slot in the published stack");
            linked[id.slot] = true;
            let node = self.slots[id.slot];
            assert_eq!(
                node.ticket(id.slot),
                id,
                "published link has wrong identity"
            );
            assert_eq!(node.phase, Phase::Linked);
            ticket = node.next;
        }

        let mut pending = [false; THREADS];
        for (i, node) in self.slots.iter().enumerate() {
            assert_eq!(self.owner == Some(i), node.phase == Phase::Owns);
            assert_eq!(linked[i], node.phase == Phase::Linked);
            if let Phase::Notifier(id) = node.phase {
                assert!(!pending[id.slot], "two notifiers for one slot");
                pending[id.slot] = true;
                assert_eq!(self.slots[id.slot].ticket(id.slot), id);
            }
        }
        for (i, node) in self.slots.iter().enumerate() {
            assert_eq!(
                pending[i],
                matches!(node.phase, Phase::Detached | Phase::Waking)
            );
        }
    }

    fn next(self, mut add: impl FnMut(Self)) {
        if let Some(gate) = self.gate {
            add(self.finish(gate));
        }
        for (i, slot) in self.slots.iter().enumerate() {
            let mut later = self;
            match slot.phase {
                Phase::Outside if slot.generation < CALLS[i] => {
                    later.slots[i].generation += 1;
                    later.slots[i].round = 0;
                    later.slots[i].phase = Phase::Ready;
                    add(later);
                }
                Phase::Ready if self.gate.is_none() => {
                    if self.owner.is_none() {
                        later.owner = Some(i);
                        later.slots[i].phase = Phase::Owns;
                        add(later);
                    }
                    if i != THREADS - 1 {
                        // The last actor only tries to take the uncontended state.
                        later = self;
                        later.gate = Some(Gate::Push(i));
                        add(later);
                    }
                }
                Phase::Owns if self.gate.is_none() => {
                    if !self.queue_nonempty {
                        later.owner = None;
                        later.slots[i].phase = Phase::Outside;
                        add(later);
                    }
                    later = self;
                    later.gate = Some(Gate::Pop(i));
                    add(later);
                }
                Phase::Notifier(id) => {
                    if self.slots[id.slot].phase == Phase::Detached {
                        later.slots[id.slot].phase = Phase::Waking;
                    } else {
                        assert_eq!(self.slots[id.slot].phase, Phase::Waking);
                        later.slots[id.slot].phase = Phase::Completed;
                        later.slots[i].phase = Phase::Outside;
                    }
                    add(later);
                }
                Phase::Completed if slot.round < MAX_ROUND => {
                    later.slots[i].round += 1;
                    later.slots[i].phase = Phase::Ready;
                    add(later);
                }
                Phase::Completed => {
                    // On the final modeled round, an awakened caller can
                    // acquire but does not enqueue again.
                    if self.gate.is_none() && self.owner.is_none() {
                        later.owner = Some(i);
                        later.slots[i].phase = Phase::Owns;
                        add(later);
                    }
                }
                _ => {}
            }
        }
    }

    fn finish(mut self, gate: Gate) -> Self {
        match gate {
            Gate::Push(i) if self.owner.is_none() => {
                self.owner = Some(i);
                self.slots[i].phase = Phase::Owns;
            }
            Gate::Push(i) => {
                self.slots[i].next = self.head;
                self.slots[i].phase = Phase::Linked;
                self.head = Some(self.slots[i].ticket(i));
            }
            Gate::Pop(i) => {
                self.owner = None;
                if let Some(id) = self.head {
                    let popped = &mut self.slots[id.slot];
                    self.head = popped.next;
                    popped.phase = Phase::Detached;
                    self.slots[i].phase = Phase::Notifier(id);
                } else {
                    self.slots[i].phase = Phase::Outside;
                }
            }
        }
        self.gate = None;
        self.queue_nonempty = self.head.is_some();
        self
    }
}

#[test]
fn explores_gated_queue_slot_generations() {
    // Addresses are just slot numbers. An identity adds a call generation
    // and enqueue round. No pointer or platform wait is involved.
    let initial = Protocol::start();
    let mut queue = VecDeque::from([initial]);
    let mut seen = HashSet::from([initial]);
    let mut coverage = [false; 4];
    let mut edges = 0usize;
    while let Some(state) = queue.pop_front() {
        state.check();
        coverage[0] |= state.owner == Some(THREADS - 1) && state.queue_nonempty;
        coverage[1] |= state
            .slots
            .iter()
            .filter(|s| matches!(s.phase, Phase::Notifier(_)))
            .count()
            > 1;
        coverage[2] |= state
            .slots
            .iter()
            .any(|s| s.phase == Phase::Linked && s.round == MAX_ROUND);
        coverage[3] |=
            state.slots[1].generation == CALLS[1] && state.slots[1].phase == Phase::Linked;

        state.next(|later| {
            edges += 1;
            if seen.insert(later) {
                queue.push_back(later);
            }
        });
    }
    assert!(coverage.into_iter().all(|visited| visited), "{coverage:?}");
    eprintln!(
        "LIFO identity model: {} states, {edges} transitions",
        seen.len()
    );
}
