use crate::{
    limits::{CompileError, Limit},
    program::Inst,
    search_plan::SearchPlan,
    storage::Meter,
    syntax::{Kind, Tree},
};
use allocx_core::Release;
use allocx_vec::Vec;

fn narrow(n: usize) -> Result<u32, CompileError> {
    u32::try_from(n).map_err(|_| CompileError::Size)
}

fn split(greedy: bool, body: usize, end: usize) -> Result<Inst, CompileError> {
    let (body, end) = (narrow(body)?, narrow(end)?);
    if greedy {
        Ok(Inst::Split(body, end))
    } else {
        Ok(Inst::Split(end, body))
    }
}

struct TaskStack<'a, S: Release + ?Sized> {
    inline: [(usize, usize); 8],
    n: usize,
    more: Vec<(usize, usize), &'a S>,
}

impl<'a, S: Release + ?Sized> TaskStack<'a, S> {
    fn new(temp: &'a S) -> Self {
        Self {
            inline: [(0, 0); 8],
            n: 0,
            more: Vec::new_in(temp),
        }
    }

    #[inline]
    fn push(&mut self, m: &mut Meter, task: (usize, usize)) -> Result<(), CompileError> {
        if self.n < self.inline.len() {
            m.tick(1)?;
            self.inline[self.n] = task;
            self.n += 1;
            Ok(())
        } else {
            m.push(&mut self.more, task)
        }
    }

    #[inline]
    fn pop(&mut self) -> Option<(usize, usize)> {
        if let Some(task) = self.more.pop() {
            Some(task)
        } else {
            self.n = self.n.checked_sub(1)?;
            Some(self.inline[self.n])
        }
    }
}

pub(crate) struct Emitter;

impl Emitter {
    pub(crate) fn emit<'a, A: Release + ?Sized, S: Release + ?Sized>(
        tree: &Tree<'_, S>,
        root: usize,
        allocator: &'a A,
        temp: &S,
        m: &mut Meter,
    ) -> Result<(Vec<Inst, &'a A>, SearchPlan), CompileError> {
        let count = tree
            .size(root)
            .checked_add(1)
            .ok_or(CompileError::Limit(Limit::States))?;
        m.limits().check(Limit::States, count)?;
        narrow(count)?;
        m.tick(count)?;
        let mut code = Meter::array(count, allocator)?;
        for _ in 0..count {
            code.try_push_reserved(Inst::Match)
                .map_err(|_| CompileError::Size)?;
        }
        let mut tasks = TaskStack::new(temp);
        if count > 1 {
            tasks.push(m, (root, 0))?;
        }
        while let Some((id, pc)) = tasks.pop() {
            m.tick(1)?;
            let size = tree.size(id);
            if size == 0 {
                continue;
            }
            let end = pc + size;
            match tree.kind(id) {
                Kind::Leaf(op) => code[pc] = op,
                Kind::Empty => return Err(CompileError::Size),
                Kind::Cat(a, b) => {
                    tasks.push(m, (b, pc + tree.size(a)))?;
                    tasks.push(m, (a, pc))?;
                }
                Kind::Group(a, i) => {
                    code[pc] = Inst::Save(narrow(i.checked_mul(2).ok_or(CompileError::Size)?)?);
                    code[end - 1] = Inst::Save(narrow(
                        i.checked_mul(2)
                            .and_then(|n| n.checked_add(1))
                            .ok_or(CompileError::Size)?,
                    )?);
                    tasks.push(m, (a, pc + 1))?;
                }
                Kind::Alt(a, b) => {
                    let first_size = tree.size(a);
                    if first_size == 0 {
                        code[pc] = split(false, pc + 1, end)?;
                        tasks.push(m, (b, pc + 1))?;
                    } else if tree.size(b) == 0 {
                        code[pc] = split(true, pc + 1, end)?;
                        tasks.push(m, (a, pc + 1))?;
                    } else {
                        let second = pc + 2 + first_size;
                        code[pc] = Inst::Branch(narrow(pc + 1)?, narrow(second)?);
                        code[second - 1] = Inst::Jump(narrow(end)?);
                        tasks.push(m, (b, second))?;
                        tasks.push(m, (a, pc + 1))?;
                    }
                }
                Kind::Repeat(a, min, max, g) => {
                    let size = tree.size(a);
                    let mut at = pc;
                    if let Kind::Leaf(op @ (Inst::Any | Inst::Char(_) | Inst::Class(_, _))) =
                        tree.kind(a)
                    {
                        let copies = max.unwrap_or_else(|| min.max(1));
                        // These writes replace one metered task push and one metered
                        // visit for each copy. Debit both kinds of work before emitting.
                        m.tick(copies)?;
                        m.tick(copies)?;
                        if max.is_some() {
                            for j in 0..copies {
                                if j >= min {
                                    code[at] = split(g, at + 1, end)?;
                                    at += 1;
                                }
                                code[at] = op;
                                at += 1;
                            }
                        } else {
                            if min == 0 {
                                code[at] = split(g, at + 1, end)?;
                                at += 1;
                            }
                            code[at..at + copies].fill(op);
                            at += copies;
                            code[at] = split(g, at - 1, end)?;
                        }
                        continue;
                    }
                    if let Some(n) = max {
                        for j in 0..n {
                            if j >= min {
                                code[at] = split(g, at + 1, end)?;
                                at += 1;
                            }
                            tasks.push(m, (a, at))?;
                            at += size;
                        }
                    } else {
                        // A separate entry split preserves priority even if the child is nullable.
                        if min == 0 {
                            code[at] = split(g, at + 1, end)?;
                            at += 1;
                        }
                        for _ in 0..min.max(1) {
                            tasks.push(m, (a, at))?;
                            at += size;
                        }
                        code[at] = split(g, at - size, end)?;
                    }
                }
            }
        }
        // Every unconditional jump leaves an alternative to its right. Resolving suffix
        // targets first bounds threading to one pass; never look through assertions or saves.
        m.tick(count)?;
        m.tick(count)?;
        if !matches!(code.last(), Some(Inst::Match)) {
            return Err(CompileError::Size);
        }
        let mut consumers = 0;
        let mut splits = 0;
        let mut tail_fallthrough_only = true;
        let last = count - 1;
        for pc in (0..last).rev() {
            let target = |n: u32| match code.get(n as usize) {
                Some(Inst::Jump(next)) => Ok(*next),
                Some(_) => Ok(n),
                None => Err(CompileError::Size),
            };
            // The only terminal instruction is the checked final Match. Every
            // instruction in this loop has an in-bounds implicit successor, and
            // an unfilled Match placeholder in the body is an internal error.
            match code[pc] {
                Inst::Jump(n) if (n as usize) > pc => {
                    let next = target(n)?;
                    tail_fallthrough_only &= next as usize != last;
                    code[pc] = Inst::Jump(next);
                }
                Inst::Jump(_) | Inst::Match => return Err(CompileError::Size),
                op @ (Inst::Split(a, b) | Inst::Branch(a, b)) => {
                    let (a, b) = (target(a)?, target(b)?);
                    tail_fallthrough_only &= a as usize != last && b as usize != last;
                    splits += 1;
                    code[pc] = if matches!(op, Inst::Branch(_, _)) {
                        Inst::Branch(a, b)
                    } else {
                        Inst::Split(a, b)
                    };
                }
                Inst::Class(a, b) if a > b || b as usize > tree.ranges().len() => {
                    return Err(CompileError::Size);
                }
                Inst::Save(r) if r < 2 || (r / 2) as usize > tree.groups() => {
                    return Err(CompileError::Size);
                }
                Inst::Char(_) | Inst::Any | Inst::Class(_, _) => consumers += 1,
                Inst::Save(_) | Inst::Start | Inst::End => {}
            }
        }
        let plan = SearchPlan::analyze(&code, consumers, splits, tail_fallthrough_only, m)?;
        Ok((code, plan))
    }
}
