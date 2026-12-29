use crate::{
    limits::{CompileError, Fault, Limit},
    program::Inst,
    storage::Meter,
};
use allocx_core::Release;
use allocx_vec::Vec;
use core::ops::Range;

#[derive(Clone, Copy)]
pub(crate) enum Kind {
    Leaf(Inst),
    Empty,
    Cat(usize, usize),
    Alt(usize, usize),
    Group(usize, usize),
    Repeat(usize, usize, Option<usize>, bool),
}

#[derive(Clone, Copy)]
struct Node {
    kind: Kind,
    size: usize,
}

#[derive(Clone, Copy, Default)]
struct Frame {
    alt: Option<usize>,
    seq: Option<usize>,
    group: Option<usize>,
    opening: usize,
}

pub(crate) struct Tree<'t, S: Release + ?Sized> {
    nodes: Vec<Node, &'t S>,
    ranges: Vec<(u32, u32), &'t S>,
    names: Vec<u8, &'t S>,
    table: Vec<((usize, usize), usize), &'t S>,
    raw: Vec<(u32, u32), &'t S>,
    groups: usize,
    classes: usize,
}

struct Input<'p> {
    text: &'p str,
    pos: usize,
}

impl Input<'_> {
    fn peek(&self) -> Option<char> {
        self.text[self.pos..].chars().next()
    }

    fn take(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    fn eat(&mut self, c: char) -> bool {
        if self.peek() == Some(c) {
            self.take();
            true
        } else {
            false
        }
    }

    fn err(&self, fault: Fault, start: usize) -> CompileError {
        CompileError::Syntax(fault, start..self.pos)
    }

    fn number(&mut self, start: usize) -> Result<usize, CompileError> {
        let before = self.pos;
        let mut n = 0usize;
        while let Some(c @ '0'..='9') = self.peek() {
            self.take();
            n = n
                .checked_mul(10)
                .and_then(|v| v.checked_add(c as usize - '0' as usize))
                .ok_or(CompileError::Size)?;
        }
        if before == self.pos {
            Err(self.err(Fault::BadRepeat, start))
        } else {
            Ok(n)
        }
    }

    fn bounds(&mut self, start: usize) -> Result<Option<(usize, Option<usize>)>, CompileError> {
        Ok(match self.peek() {
            Some('*') => {
                self.take();
                Some((0, None))
            }
            Some('+') => {
                self.take();
                Some((1, None))
            }
            Some('?') => {
                self.take();
                Some((0, Some(1)))
            }
            Some('{') => {
                self.take();
                let m = self.number(start)?;
                let n = if self.eat(',') {
                    if self.peek() == Some('}') {
                        None
                    } else {
                        Some(self.number(start)?)
                    }
                } else {
                    Some(m)
                };
                if !self.eat('}') || n.is_some_and(|v| v < m) {
                    return Err(self.err(Fault::BadRepeat, start));
                }
                Some((m, n))
            }
            _ => None,
        })
    }
}

impl<'t, S: Release + ?Sized> Tree<'t, S> {
    pub(crate) fn parse(
        pattern: &str,
        a: &'t S,
        m: &mut Meter,
    ) -> Result<(Self, usize), CompileError> {
        let mut t = Self {
            nodes: Vec::new_in(a),
            ranges: Vec::new_in(a),
            names: Vec::new_in(a),
            table: Vec::new_in(a),
            raw: Vec::new_in(a),
            groups: 0,
            classes: 0,
        };
        let mut stack = Vec::new_in(a);
        let mut frame = Frame::default();
        let mut p = Input {
            text: pattern,
            pos: 0,
        };
        while let Some(c) = p.peek() {
            let start = p.pos;
            p.take();
            let kind = match c {
                '(' => {
                    let group = t.open_group(&mut p, start, m)?;
                    m.limits().check(Limit::Depth, stack.len() + 1)?;
                    m.push(&mut stack, frame)?;
                    frame = Frame {
                        group,
                        opening: start,
                        ..Frame::default()
                    };
                    continue;
                }
                ')' => {
                    let outer = stack
                        .pop()
                        .ok_or_else(|| p.err(Fault::UnmatchedGroup, start))?;
                    let child = t.finish(frame, &p, m)?;
                    let group = frame.group;
                    frame = outer;
                    let atom = if let Some(g) = group {
                        t.node(Kind::Group(child, g), m)?
                    } else {
                        child
                    };
                    t.attach(&mut frame, (atom, false), &mut p, m)?;
                    continue;
                }
                '|' => {
                    if frame.seq.is_none() {
                        return Err(p.err(Fault::EmptyBranch, start));
                    }
                    frame.alt = Some(t.finish(frame, &p, m)?);
                    frame.seq = None;
                    continue;
                }
                '.' => Kind::Leaf(Inst::Any),
                '^' => Kind::Leaf(Inst::Start),
                '$' => Kind::Leaf(Inst::End),
                '[' => {
                    let (lo, hi) = read_class(&mut p, start, &mut t.raw, &mut t.ranges, m)?;
                    t.classes += 1;
                    Kind::Leaf(Inst::Class(lo, hi))
                }
                '\\' => {
                    let e = p.take().ok_or_else(|| p.err(Fault::BadEscape, start))?;
                    if let Some((lo, hi)) = shorthand(e, &mut t.ranges, m)? {
                        t.classes += 1;
                        Kind::Leaf(Inst::Class(lo, hi))
                    } else {
                        Kind::Leaf(Inst::Char(escape(e, start..p.pos)?))
                    }
                }
                '*' | '+' | '?' | '{' => return Err(p.err(Fault::MissingOperand, start)),
                other => Kind::Leaf(Inst::Char(other)),
            };
            let atom = t.node(kind, m)?;
            t.attach(&mut frame, (atom, matches!(c, '^' | '$')), &mut p, m)?;
        }
        if !stack.is_empty() {
            return Err(p.err(Fault::UnclosedGroup, frame.opening));
        }
        let root = t.finish(frame, &p, m)?;
        Ok((t, root))
    }

    fn node(&mut self, k: Kind, m: &mut Meter) -> Result<usize, CompileError> {
        let s = |i| self.size(i);
        let size = match k {
            Kind::Leaf(_) | Kind::Empty => Some(1),
            Kind::Cat(a, b) => s(a).checked_add(s(b)),
            Kind::Alt(a, b) => s(a).checked_add(s(b)).and_then(|v| v.checked_add(2)),
            Kind::Group(a, _) => s(a).checked_add(2),
            Kind::Repeat(a, min, max, _) => {
                if let Some(n) = max {
                    s(a).checked_mul(n)
                        .and_then(|v| v.checked_add(n - min))
                        .map(|v| v.max(1))
                } else {
                    s(a).checked_mul(min.max(1))
                        .and_then(|v| v.checked_add(if min == 0 { 2 } else { 1 }))
                }
            }
        }
        .ok_or(CompileError::Size)?;
        let i = self.nodes.len();
        m.limits().check(Limit::Nodes, i + 1)?;
        m.push(&mut self.nodes, Node { kind: k, size })?;
        Ok(i)
    }

    fn attach(
        &mut self,
        f: &mut Frame,
        token: (usize, bool),
        p: &mut Input<'_>,
        m: &mut Meter,
    ) -> Result<(), CompileError> {
        let (mut atom, assertion) = token;
        let start = p.pos;
        if let Some((min, max)) = p.bounds(start)? {
            if assertion {
                return Err(p.err(Fault::QuantifiedAssertion, start));
            }
            m.limits().check(Limit::Repeat, max.unwrap_or(min))?;
            let greedy = !p.eat('?');
            atom = self.node(Kind::Repeat(atom, min, max, greedy), m)?;
        }
        f.seq = Some(if let Some(prev) = f.seq {
            self.node(Kind::Cat(prev, atom), m)?
        } else {
            atom
        });
        Ok(())
    }

    fn finish(&mut self, f: Frame, p: &Input<'_>, m: &mut Meter) -> Result<usize, CompileError> {
        match (f.alt, f.seq) {
            (Some(a), Some(b)) => self.node(Kind::Alt(a, b), m),
            (Some(_), None) => Err(p.err(Fault::EmptyBranch, p.pos)),
            (None, Some(a)) => Ok(a),
            (None, None) => self.node(Kind::Empty, m),
        }
    }

    fn open_group(
        &mut self,
        p: &mut Input<'_>,
        start: usize,
        m: &mut Meter,
    ) -> Result<Option<usize>, CompileError> {
        let name = if p.eat('?') {
            if p.eat(':') {
                return Ok(None);
            }
            if !(p.eat('P') && p.eat('<')) {
                return Err(CompileError::Unsupported(start..p.pos));
            }
            let b = p.pos;
            while p
                .peek()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == '_')
            {
                p.take();
            }
            let n = &p.text.as_bytes()[b..p.pos];
            if n.is_empty() || n[0].is_ascii_digit() || !p.eat('>') {
                return Err(p.err(Fault::InvalidName, start));
            }
            Some(n)
        } else {
            None
        };
        self.groups += 1;
        m.limits().check(Limit::Groups, self.groups)?;
        if let Some(n) = name {
            for &((a, b), _) in self.table.iter() {
                m.tick(1 + n.len().min(b - a))?;
                if &self.names[a..b] == n {
                    return Err(p.err(Fault::DuplicateName, start));
                }
            }
            let a = self.names.len();
            m.limits().check(
                Limit::NameBytes,
                a.checked_add(n.len()).ok_or(CompileError::Size)?,
            )?;
            for &c in n {
                m.push(&mut self.names, c)?;
            }
            m.push(&mut self.table, ((a, self.names.len()), self.groups))?;
        }
        Ok(Some(self.groups))
    }

    pub(crate) fn size(&self, i: usize) -> usize {
        self.nodes[i].size
    }

    pub(crate) fn kind(&self, i: usize) -> Kind {
        self.nodes[i].kind
    }

    pub(crate) fn ranges(&self) -> &[(u32, u32)] {
        &self.ranges
    }

    pub(crate) fn names(&self) -> &[u8] {
        &self.names
    }

    pub(crate) fn table(&self) -> &[((usize, usize), usize)] {
        &self.table
    }

    pub(crate) const fn groups(&self) -> usize {
        self.groups
    }

    pub(crate) const fn classes(&self) -> usize {
        self.classes
    }
}

type PairIndex = (usize, usize);
type Pair = (u32, u32);

const fn ascii(c: char) -> Option<&'static [Pair]> {
    match c {
        'd' | 'D' => Some(&[(48, 57)]),
        's' | 'S' => Some(&[(9, 13), (32, 32)]),
        'w' | 'W' => Some(&[(48, 57), (65, 90), (95, 95), (97, 122)]),
        _ => None,
    }
}

fn escape(c: char, span: Range<usize>) -> Result<char, CompileError> {
    match c {
        'n' => Ok('\n'),
        'r' => Ok('\r'),
        't' => Ok('\t'),
        '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '$' | '^' | '-'
        | '\\' => Ok(c),
        _ => Err(CompileError::Unsupported(span)),
    }
}

fn append<S: Release>(dst: &mut Vec<Pair, S>, r: Pair, m: &mut Meter) -> Result<(), CompileError> {
    m.limits().check(Limit::Ranges, dst.len() + 1)?;
    m.push(dst, r)
}

fn normalized<S: Release>(
    src: &[Pair],
    neg: bool,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<(), CompileError> {
    for (first, last) in [(0, 0xd7ff), (0xe000, 0x10ffff)] {
        let mut at = first;
        let mut open = None;
        for &(a, b) in src {
            m.tick(1)?;
            let a = a.max(first);
            let b = b.min(last);
            if a > b {
                continue;
            }
            if a > at {
                if neg {
                    append(dst, (at, a - 1), m)?;
                } else if let Some(v) = open.take() {
                    append(dst, (v, at - 1), m)?;
                }
            }
            if !neg && open.is_none() {
                open = Some(a);
            }
            at = at.max(b + 1);
        }
        if neg && at <= last {
            append(dst, (at, last), m)?;
        } else if let Some(v) = open {
            append(dst, (v, at - 1), m)?;
        }
    }
    Ok(())
}

fn shorthand<S: Release>(
    c: char,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<Option<PairIndex>, CompileError> {
    if let Some(src) = ascii(c) {
        let start = dst.len();
        normalized(src, c.is_ascii_uppercase(), dst, m)?;
        Ok(Some((start, dst.len())))
    } else {
        Ok(None)
    }
}

enum Atom {
    Char(char),
    Set(char),
}

fn atom(p: &mut Input<'_>, start: usize) -> Result<Atom, CompileError> {
    let Some(c) = p.take() else {
        return Err(p.err(Fault::UnclosedClass, start));
    };
    if c == '['
        || (c == '&' && p.peek() == Some('&'))
        || (c == '~' && p.peek() == Some('~'))
        || (c == '-' && p.peek() == Some('-'))
    {
        return Err(CompileError::Unsupported(start..p.pos));
    }
    if c != '\\' {
        return Ok(Atom::Char(c));
    }
    let c = p.take().ok_or_else(|| p.err(Fault::BadEscape, start))?;
    if ascii(c).is_some() {
        Ok(Atom::Set(c))
    } else {
        Ok(Atom::Char(escape(c, start..p.pos)?))
    }
}

fn read_class<S: Release>(
    p: &mut Input<'_>,
    start: usize,
    raw: &mut Vec<Pair, S>,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<PairIndex, CompileError> {
    let neg = p.eat('^');
    raw.clear();
    while p.peek().is_some() && p.peek() != Some(']') {
        let first = atom(p, start)?;
        if p.text[p.pos..].starts_with("--") {
            return Err(CompileError::Unsupported(p.pos..p.pos + 2));
        }
        if p.peek() == Some('-') && !p.text[p.pos..].starts_with("-]") {
            p.take();
            let last = atom(p, start)?;
            match (first, last) {
                (Atom::Char(a), Atom::Char(b)) if a <= b => append(raw, (a as u32, b as u32), m)?,
                _ => return Err(p.err(Fault::InvalidRange, start)),
            }
        } else {
            match first {
                Atom::Char(c) => append(raw, (c as u32, c as u32), m)?,
                Atom::Set(c) => {
                    shorthand(c, raw, m)?;
                }
            }
        }
    }
    if !p.eat(']') {
        return Err(p.err(Fault::UnclosedClass, start));
    }
    if raw.is_empty() {
        return Err(p.err(Fault::EmptyClass, start));
    }
    // Insertion sort is interruptible. Charge a comparison before every comparison/move.
    for i in 1..raw.len() {
        let mut j = i;
        while j > 0 {
            m.tick(1)?;
            if raw[j - 1] <= raw[j] {
                break;
            }
            raw.swap(j - 1, j);
            j -= 1;
        }
    }
    let b = dst.len();
    normalized(raw, neg, dst, m)?;
    Ok((b, dst.len()))
}
