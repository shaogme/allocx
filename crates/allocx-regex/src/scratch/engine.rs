use crate::{
    limits::{SearchError, Work},
    program::{Inst, Regex, SearchInput},
    search_plan::SearchPlan,
};
use allocx_core::Release;
use core::{mem::swap, ops::Range};

pub(super) struct Engine<'a> {
    curr: &'a mut [usize],
    next: &'a mut [usize],
    stack: &'a mut [usize],
    sparse: &'a mut [usize],
    dense: &'a mut [usize],
    rows: &'a mut [usize],
    width: usize,
}

fn consume<P: Release + ?Sized>(
    op: Inst,
    re: &Regex<'_, P>,
    ch: Option<char>,
    work: &mut Work,
) -> Result<bool, SearchError> {
    let Some(c) = ch else {
        return Ok(false);
    };
    Ok(match op {
        Inst::Any => c != '\n',
        Inst::Char(want) => c == want,
        Inst::Class(lo, hi) => {
            let ranges = re.ranges(lo as usize..hi as usize);
            let mut a = 0;
            let mut b = ranges.len();
            while a < b {
                work.debit(1)?;
                let mid = a + (b - a) / 2;
                if ranges[mid].1 < c as u32 {
                    a = mid + 1;
                } else {
                    b = mid;
                }
            }
            ranges.get(a).is_some_and(|r| r.0 <= c as u32)
        }
        _ => false,
    })
}

#[inline]
fn copy_to_later(rows: &mut [usize], from: usize, to: usize, width: usize) {
    let (before, after) = rows.split_at_mut(to);
    after[..width].copy_from_slice(&before[from..from + width]);
}

#[inline]
fn copy_to_earlier(rows: &mut [usize], from: usize, to: usize, width: usize) {
    let (before, after) = rows.split_at_mut(from);
    before[to..to + width].copy_from_slice(&after[..width]);
}

fn seek(bytes: &[u8], (a, b): (u8, u8), w: &mut Work) -> Result<usize, SearchError> {
    // Debit each bounded chunk before inspecting it. If the remaining budget
    // only covers a prefix, search that prefix; never inspect an unpaid byte.
    let mut off = 0;
    while off < bytes.len() {
        let n = (bytes.len() - off).min(64).min(w.remaining());
        if n == 0 {
            return Err(SearchError::WorkLimit);
        }
        w.debit(n)?;
        let part = &bytes[off..off + n];
        let found = if a == b {
            part.iter().position(|&byte| byte == a)
        } else {
            part.iter().position(|&byte| byte == a || byte == b)
        };
        if let Some(i) = found {
            return Ok(off + i);
        }
        off += n;
    }
    Ok(bytes.len())
}

impl<'a> Engine<'a> {
    pub(super) fn new(
        buf: &'a mut [usize],
        states: usize,
        consumers: usize,
        splits: usize,
        width: usize,
    ) -> Self {
        let (curr, tail) = buf.split_at_mut(consumers);
        let (next, tail) = tail.split_at_mut(consumers);
        let (stack, tail) = tail.split_at_mut(splits);
        let (sparse, tail) = tail.split_at_mut(states);
        let (dense, rows) = tail.split_at_mut(states);
        Self {
            curr,
            next,
            stack,
            sparse,
            dense,
            rows,
            width,
        }
    }

    #[inline]
    pub(super) fn prefilter<'t>(
        plan: SearchPlan,
        input: SearchInput<'t>,
        w: &mut Work,
    ) -> Result<Option<SearchInput<'t>>, SearchError> {
        let text = input.text();
        let mut pos = input.start();
        // A necessary final character is a separate certificate from a possible
        // first byte. Never scan short inputs just to check this negative filter.
        let tail = &text.as_bytes()[pos..];
        let reject = if let Some(end) = plan.terminal()
            && !plan.anchored()
            && tail.len() >= 256
        {
            // Both certificates apply only to future starts. At entry there are
            // no older threads or winners; exclude a long irrelevant prefix once
            // instead of making both byte searches traverse it.
            let skip = if let Some((a, b)) = plan.first() {
                w.debit(1)?;
                if tail[0] == a || tail[0] == b {
                    0
                } else {
                    1 + seek(&tail[1..], (a, b), w)?
                }
            } else {
                0
            };
            pos += skip;
            let rest = &tail[skip..];
            rest.is_empty() || (rest.len() >= 256 && seek(rest, (end, end), w)? == rest.len())
        } else {
            false
        };
        Ok((!reject).then(|| SearchInput::at(text, pos)))
    }

    pub(super) fn execute<const MODE: u8, P: Release + ?Sized>(
        self,
        re: &Regex<'_, P>,
        input: SearchInput<'_>,
        w: &mut Work,
        out: Option<&mut [Option<Range<usize>>]>,
    ) -> Result<Option<Range<usize>>, SearchError> {
        let Self {
            mut curr,
            mut next,
            stack,
            sparse,
            dense,
            rows,
            width,
        } = self;
        let plan = re.search_plan();
        let text = input.text();
        let mut pos = input.start();
        let mut curr_base = 0;
        let mut next_base = curr.len();
        let stack_base = 2 * curr.len();
        let winner = (stack_base + stack.len() + 1) * width;
        let mut curr_len = 0;
        let mut best = None;
        let code = re.code();
        loop {
            w.debit(1)?;
            let anchored_off = pos != 0 && plan.anchored();
            if anchored_off && curr_len == 0 {
                break;
            }
            if curr_len == 0
                && best.is_none()
                && let Some(needle) = plan.first()
            {
                let tail = &text.as_bytes()[pos..];
                if tail.first().is_none_or(|&b| b != needle.0 && b != needle.1) {
                    // An absolute seed cannot move to a later occurrence.
                    if plan.anchored() {
                        break;
                    }
                    let n = seek(tail, needle, w)?;
                    if n == tail.len() {
                        break;
                    }
                    // Only a real UTF-8 leading byte can be in the proven set.
                    pos += n;
                }
            }
            let ch = text[pos..].chars().next();
            let mut next_len = 0;
            let mut seen = 0;
            let inject = best.is_none() && !anchored_off;
            'seeds: for i in 0..curr_len + usize::from(inject) {
                w.debit(1)?;
                let fresh = i == curr_len;
                let mut pc = if fresh { 0 } else { curr[i] };
                let start = if MODE == 1 && !fresh {
                    rows[curr_base + i]
                } else {
                    pos
                };
                if MODE == 2 {
                    w.debit(width)?;
                    let base = stack_base * width;
                    if fresh {
                        let row = &mut rows[base..base + width];
                        row.fill(usize::MAX);
                        row[0] = pos;
                    } else {
                        let from = (curr_base + i) * width;
                        copy_to_later(rows, from, base, width);
                    }
                }
                let mut sp = 0;
                loop {
                    w.debit(1)?;
                    let ix = sparse[pc];
                    if ix >= seen || dense[ix] != pc {
                        sparse[pc] = seen;
                        dense[seen] = pc;
                        seen += 1;
                        match code[pc] {
                            op @ (Inst::Split(first, other) | Inst::Branch(first, other)) => {
                                // Forward alternation tends to benefit less from a
                                // speculative sparse-set probe. The regular pop still
                                // performs the same definitive visited check.
                                let other = other as usize;
                                let push = if matches!(op, Inst::Branch(_, _)) {
                                    true
                                } else {
                                    w.debit(1)?;
                                    let ox = sparse[other];
                                    ox >= seen || dense[ox] != other
                                };
                                if push {
                                    stack[sp] = other;
                                    if MODE == 2 {
                                        w.debit(width)?;
                                        let from = (stack_base + sp) * width;
                                        copy_to_later(rows, from, from + width, width);
                                    }
                                    sp += 1;
                                }
                                pc = first as usize;
                                continue;
                            }
                            Inst::Jump(target) => {
                                pc = target as usize;
                                continue;
                            }
                            Inst::Save(k) => {
                                if MODE == 2 {
                                    rows[(stack_base + sp) * width + k as usize] = pos;
                                }
                                pc += 1;
                                continue;
                            }
                            Inst::Start if pos == 0 => {
                                pc += 1;
                                continue;
                            }
                            Inst::End if pos == text.len() => {
                                pc += 1;
                                continue;
                            }
                            Inst::Start | Inst::End => {}
                            Inst::Match => {
                                if MODE == 0 {
                                    return Ok(Some(pos..pos));
                                }
                                let mut at = start;
                                if MODE == 2 {
                                    w.debit(width)?;
                                    let from = (stack_base + sp) * width;
                                    at = rows[from];
                                    rows[from + 1] = pos;
                                    copy_to_later(rows, from, winner, width);
                                }
                                best = Some(at..pos);
                                break 'seeds;
                            }
                            op => {
                                if consume(op, re, ch, w)? {
                                    next[next_len] = pc + 1;
                                    if MODE == 1 {
                                        rows[next_base + next_len] = start;
                                    } else if MODE == 2 {
                                        w.debit(width)?;
                                        let from = (stack_base + sp) * width;
                                        copy_to_earlier(
                                            rows,
                                            from,
                                            (next_base + next_len) * width,
                                            width,
                                        );
                                    }
                                    next_len += 1;
                                }
                            }
                        }
                    }
                    if sp == 0 {
                        break;
                    }
                    sp -= 1;
                    pc = stack[sp];
                }
            }
            if ch.is_none() || (best.is_some() && next_len == 0) {
                break;
            }
            pos += ch.map_or(0, char::len_utf8);
            curr_len = next_len;
            swap(&mut curr, &mut next);
            swap(&mut curr_base, &mut next_base);
        }
        if let Some(out) = out {
            let count = re.capture_count();
            w.debit(count)?;
            if best.is_some() {
                for (slot, pair) in out[..count]
                    .iter_mut()
                    .zip(rows[winner..winner + width].as_chunks::<2>().0)
                {
                    *slot =
                        (pair[0] != usize::MAX && pair[1] != usize::MAX).then(|| pair[0]..pair[1]);
                }
            } else {
                out[..count].fill(None);
            }
        }
        Ok(best)
    }
}
