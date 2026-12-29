use crate::{
    limits::CompileError,
    limits::Limit,
    program::Inst,
    storage::Meter,
    syntax::{Kind, Tree},
};
use allocx_core::Release;
use allocx_vec::Vec;

fn split(greedy: bool, body: usize, end: usize) -> Inst {
    if greedy {
        Inst::Split(body, end)
    } else {
        Inst::Split(end, body)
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
    ) -> Result<Vec<Inst, &'a A>, CompileError> {
        let count = tree.size(root).checked_add(1).ok_or(CompileError::Size)?;
        m.limits().check(Limit::States, count)?;
        m.tick(count)?;
        let mut code = Meter::array(count, allocator)?;
        for _ in 0..count {
            code.try_push_reserved(Inst::Match)
                .map_err(|_| CompileError::Size)?;
        }
        let mut tasks = Vec::new_in(temp);
        m.push(&mut tasks, (root, 0))?;
        while let Some((id, pc)) = tasks.pop() {
            m.tick(1)?;
            let end = pc + tree.size(id);
            match tree.kind(id) {
                Kind::Leaf(op) => code[pc] = op,
                Kind::Empty => code[pc] = Inst::Jump(end),
                Kind::Cat(a, b) => {
                    m.push(&mut tasks, (b, pc + tree.size(a)))?;
                    m.push(&mut tasks, (a, pc))?;
                }
                Kind::Group(a, i) => {
                    code[pc] = Inst::Save(i * 2);
                    code[end - 1] = Inst::Save(i * 2 + 1);
                    m.push(&mut tasks, (a, pc + 1))?;
                }
                Kind::Alt(a, b) => {
                    let second = pc + 2 + tree.size(a);
                    code[pc] = Inst::Split(pc + 1, second);
                    code[second - 1] = Inst::Jump(end);
                    m.push(&mut tasks, (b, second))?;
                    m.push(&mut tasks, (a, pc + 1))?;
                }
                Kind::Repeat(a, min, max, g) => {
                    let size = tree.size(a);
                    let mut at = pc;
                    if let Some(n) = max {
                        if n == 0 {
                            code[pc] = Inst::Jump(end);
                        }
                        for j in 0..n {
                            if j >= min {
                                code[at] = split(g, at + 1, end);
                                at += 1;
                            }
                            m.push(&mut tasks, (a, at))?;
                            at += size;
                        }
                    } else {
                        // A separate entry split preserves priority even if the child is nullable.
                        if min == 0 {
                            code[at] = split(g, at + 1, end);
                            at += 1;
                        }
                        for _ in 0..min.max(1) {
                            m.push(&mut tasks, (a, at))?;
                            at += size;
                        }
                        code[at] = split(g, at - size, end);
                    }
                }
            }
        }
        for (pc, &op) in code.iter().enumerate() {
            m.tick(1)?;
            let valid = match op {
                Inst::Split(a, b) => a < count && b < count,
                Inst::Jump(n) => n < count,
                Inst::Class(a, b) => a <= b && b <= tree.ranges().len(),
                Inst::Save(r) => r / 2 <= tree.groups(),
                Inst::Match => pc == count - 1,
                _ => pc + 1 < count,
            };
            if !valid {
                return Err(CompileError::Size);
            }
        }
        Ok(code)
    }
}
