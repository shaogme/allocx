use crate::{limits::CompileError, program::Inst, storage::Meter};

#[derive(Clone, Copy, Debug)]
pub(crate) struct SearchPlan {
    consumers: usize,
    splits: usize,
    anchored: bool,
    first: Option<(u8, u8)>,
    terminal: Option<u8>,
}

impl SearchPlan {
    pub(crate) fn analyze(
        code: &[Inst],
        consumers: usize,
        splits: usize,
        match_only_from_previous: bool,
        meter: &mut Meter,
    ) -> Result<Self, CompileError> {
        let last = code.len() - 1;
        // Without explicit incoming edges, the only way to enter Match is its
        // physical predecessor. Absence of that character's lead byte proves a miss.
        let terminal = match code.get(last.wrapping_sub(1)) {
            Some(Inst::Char(ch)) if match_only_from_previous => {
                Some(ch.encode_utf8(&mut [0; 4]).as_bytes()[0])
            }
            _ => None,
        };
        let mut pending = [(0usize, false); 32];
        let mut len = 1;
        let mut anchored = true;
        let mut known = true;
        let mut first = None;
        // Fixed proof budget. Epsilon cycles, wide alternatives and unsupported
        // beginnings simply lose a hint; they retain ordinary VM semantics.
        for _ in 0..64 {
            if len == 0 {
                break;
            }
            meter.tick(1)?;
            len -= 1;
            let (pc, seen_start) = pending[len];
            match code[pc] {
                Inst::Split(a, b) | Inst::Branch(a, b) if len + 2 <= pending.len() => {
                    pending[len] = (b as usize, seen_start);
                    pending[len + 1] = (a as usize, seen_start);
                    len += 2;
                }
                Inst::Split(_, _) | Inst::Branch(_, _) => {
                    known = false;
                    anchored = false;
                    break;
                }
                Inst::Jump(a) => {
                    pending[len] = (a as usize, seen_start);
                    len += 1;
                }
                Inst::Save(_) | Inst::Start | Inst::End => {
                    pending[len] = (pc + 1, seen_start || matches!(code[pc], Inst::Start));
                    len += 1;
                }
                Inst::Char(ch) => {
                    anchored &= seen_start;
                    let byte = ch.encode_utf8(&mut [0; 4]).as_bytes()[0];
                    match first {
                        None => first = Some((byte, byte)),
                        Some((a, b)) if a == byte || b == byte => {}
                        Some((a, b)) if a == b => first = Some((a, byte)),
                        _ => known = false,
                    }
                }
                Inst::Any | Inst::Class(_, _) | Inst::Match => {
                    anchored &= seen_start;
                    known = false;
                }
            }
        }
        Ok(Self {
            consumers,
            splits,
            anchored: anchored && len == 0,
            first: if known && len == 0 { first } else { None },
            terminal,
        })
    }

    pub(crate) const fn consumers(&self) -> usize {
        self.consumers
    }

    pub(crate) const fn splits(&self) -> usize {
        self.splits
    }

    pub(crate) const fn anchored(&self) -> bool {
        self.anchored
    }

    pub(crate) const fn first(&self) -> Option<(u8, u8)> {
        self.first
    }

    pub(crate) const fn terminal(&self) -> Option<u8> {
        self.terminal
    }
}
