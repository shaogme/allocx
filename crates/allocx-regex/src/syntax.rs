mod sort;

use crate::{
    limits::{CompileError, Fault, Limit},
    program::Inst,
    storage::Meter,
};
use allocx_core::Release;
use allocx_vec::Vec;
use core::{
    mem::swap,
    ops::Range,
    slice::{from_mut, from_ref},
};
use sort::Sort;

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
    alternatives: usize,
    last_bar: usize,
    class_mark: (usize, usize),
    seq: Option<usize>,
    group: Option<usize>,
    opening: usize,
}

#[derive(Clone, Copy)]
struct Definition {
    start: usize,
    end: usize,
    group: u32,
}

type PairIndex = (usize, usize);
type Pair = (u32, u32);

struct ClassBuilder<'t, S: Release + ?Sized> {
    raw: Vec<Pair, &'t S>,
    normal: Vec<Pair, &'t S>,
    recent: [Option<PairIndex>; 4],
    short: [Option<Inst>; 6],
}

impl<'t, S: Release + ?Sized> ClassBuilder<'t, S> {
    fn new(a: &'t S) -> Self {
        Self {
            raw: Vec::new_in(a),
            normal: Vec::new_in(a),
            recent: [None; 4],
            short: [None; 6],
        }
    }
}

struct Definitions<'t, S: Release + ?Sized> {
    first: Option<Definition>,
    many: Vec<Definition, &'t S>,
    bytes: usize,
}

impl<'t, S: Release + ?Sized> Definitions<'t, S> {
    fn new(a: &'t S) -> Self {
        Self {
            first: None,
            many: Vec::new_in(a),
            bytes: 0,
        }
    }

    fn push(&mut self, def: Definition, m: &mut Meter) -> Result<(), CompileError> {
        self.bytes = self
            .bytes
            .checked_add(def.end - def.start)
            .ok_or(CompileError::Size)?;
        m.limits().check(Limit::NameBytes, self.bytes)?;
        if self.many.is_empty() && self.first.is_none() {
            m.tick(1)?;
            self.first = Some(def);
        } else {
            if let Some(first) = self.first.take() {
                m.push(&mut self.many, first)?;
            }
            m.push(&mut self.many, def)?;
        }
        Ok(())
    }

    fn records(&mut self) -> &mut [Definition] {
        if let Some(ref mut first) = self.first {
            from_mut(first)
        } else {
            &mut self.many
        }
    }
}

type PublishedNames<'a, A> = (Vec<u8, &'a A>, Vec<(u32, u32), &'a A>);

pub(crate) struct Tree<'t, S: Release + ?Sized> {
    nodes: Vec<Node, &'t S>,
    ranges: Vec<(u32, u32), &'t S>,
    defs: Definitions<'t, S>,
    groups: usize,
    classes: usize,
    source_classes: usize,
}

struct Input<'p> {
    text: &'p str,
    pos: usize,
}

impl Input<'_> {
    #[inline]
    fn byte(&self) -> Option<u8> {
        self.text.as_bytes().get(self.pos).copied()
    }

    #[inline]
    fn peek(&self) -> Option<char> {
        let b = self.byte()?;
        if b.is_ascii() {
            Some(char::from(b))
        } else {
            self.text[self.pos..].chars().next()
        }
    }

    #[inline]
    fn take(&mut self) -> Option<char> {
        let c = self.peek()?;
        self.pos += c.len_utf8();
        Some(c)
    }

    #[inline]
    fn eat(&mut self, ascii: u8) -> bool {
        debug_assert!(ascii.is_ascii());
        if self.byte() == Some(ascii) {
            self.pos += 1;
            true
        } else {
            false
        }
    }

    fn err(&self, fault: Fault, start: usize) -> CompileError {
        CompileError::Syntax(fault, start..self.pos)
    }

    fn digits(&mut self, start: usize) -> Result<&str, CompileError> {
        let before = self.pos;
        while self.byte().is_some_and(|c| c.is_ascii_digit()) {
            self.pos += 1;
        }
        if before == self.pos {
            Err(self.err(Fault::BadRepeat, start))
        } else {
            Ok(self.text[before..self.pos].trim_start_matches('0'))
        }
    }

    fn decimal(&mut self, start: usize) -> Result<Range<usize>, CompileError> {
        let len = self.digits(start)?.len();
        Ok(self.pos - len..self.pos)
    }

    fn bounds(
        &mut self,
        start: usize,
        limit: usize,
    ) -> Result<Option<(usize, Option<usize>)>, CompileError> {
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
                let m = self.decimal(start)?;
                // An exact counted form has one textual bound. Validate its syntax,
                // then convert that one value exactly once, avoiding a duplicate
                // lexical ordering comparison and decimal conversion.
                let exact = !self.eat(b',');
                let n = if exact || self.byte() == Some(b'}') {
                    None
                } else {
                    Some(self.decimal(start)?)
                };
                if !self.eat(b'}')
                    || n.as_ref().is_some_and(|v| {
                        v.len() < m.len()
                            || (v.len() == m.len() && self.text[v.clone()] < self.text[m.clone()])
                    })
                {
                    return Err(self.err(Fault::BadRepeat, start));
                }
                let read = |r: Range<usize>| {
                    if r.is_empty() {
                        return Ok(0);
                    }
                    self.text[r]
                        .parse::<usize>()
                        .ok()
                        .filter(|v| *v <= limit)
                        .ok_or(CompileError::Limit(Limit::Repeat))
                };
                let low = read(m)?;
                Some((
                    low,
                    if exact {
                        Some(low)
                    } else {
                        n.map(read).transpose()?
                    },
                ))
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
            defs: Definitions::new(a),
            groups: 0,
            classes: 0,
            source_classes: 0,
        };
        let mut stack = Vec::new_in(a);
        let mut alts = Vec::new_in(a);
        let mut cache = ClassBuilder::new(a);
        let mut frame = Frame::default();
        let mut p = Input {
            text: pattern,
            pos: 0,
        };
        while let Some(c) = p.take() {
            let start = p.pos - c.len_utf8();
            let mark = (t.ranges.len(), t.classes);
            let kind = match c {
                '(' => {
                    let group = t.open_group(&mut p, start, m)?;
                    m.limits().check(Limit::Depth, stack.len() + 1)?;
                    m.push(&mut stack, frame)?;
                    frame = Frame {
                        group,
                        opening: start,
                        class_mark: mark,
                        alternatives: alts.len(),
                        ..Frame::default()
                    };
                    continue;
                }
                ')' => {
                    let outer = stack
                        .pop()
                        .ok_or_else(|| p.err(Fault::UnmatchedGroup, start))?;
                    let child = t.finish(frame, &mut alts, m)?;
                    let group = frame.group;
                    let mark = frame.class_mark;
                    frame = outer;
                    let atom = if let Some(g) = group {
                        t.node(Kind::Group(child, g), m)?
                    } else {
                        child
                    };
                    if t.attach(&mut frame, (atom, false), &mut p, m)? {
                        t.rollback_classes(mark, &mut cache);
                    }
                    continue;
                }
                '|' => {
                    let branch = frame
                        .seq
                        .take()
                        .ok_or_else(|| p.err(Fault::EmptyBranch, start))?;
                    m.push(&mut alts, branch)?;
                    frame.last_bar = start;
                    continue;
                }
                '.' => Kind::Leaf(Inst::Any),
                '^' => Kind::Leaf(Inst::Start),
                '$' => Kind::Leaf(Inst::End),
                '[' => {
                    t.source_classes += 1;
                    read_class(&mut p, start, &mut cache.raw, &mut cache.normal, m)?;
                    Kind::Leaf(t.store_class(&mut cache, m)?)
                }
                '\\' => {
                    let e = p.take().ok_or_else(|| p.err(Fault::BadEscape, start))?;
                    if let Some(slot) = short_slot(e) {
                        t.source_classes += 1;
                        if let Some(op) = cache.short[slot] {
                            Kind::Leaf(op)
                        } else {
                            cache.normal.clear();
                            shorthand(e, &mut cache.normal, m)?;
                            let op = t.store_class(&mut cache, m)?;
                            cache.short[slot] = Some(op);
                            Kind::Leaf(op)
                        }
                    } else {
                        Kind::Leaf(Inst::Char(escape(&mut p, e, start)?))
                    }
                }
                '*' | '+' | '?' | '{' => return Err(p.err(Fault::MissingOperand, start)),
                '}' => return Err(p.err(Fault::BadRepeat, start)),
                other => Kind::Leaf(Inst::Char(other)),
            };
            let atom = t.node(kind, m)?;
            if t.attach(&mut frame, (atom, matches!(c, '^' | '$')), &mut p, m)? {
                t.rollback_classes(mark, &mut cache);
            }
        }
        if !stack.is_empty() {
            return Err(p.err(Fault::UnclosedGroup, frame.opening));
        }
        let root = t.finish(frame, &mut alts, m)?;
        drop(cache);
        t.validate_names(pattern, m)?;
        Ok((t, root))
    }

    fn node(&mut self, k: Kind, m: &mut Meter) -> Result<usize, CompileError> {
        let s = |i| self.size(i);
        let size = match k {
            Kind::Empty => 0,
            Kind::Leaf(_) => 1,
            Kind::Cat(a, b) => s(a).saturating_add(s(b)),
            Kind::Alt(a, b) => s(a)
                .saturating_add(s(b))
                .saturating_add(usize::from(s(a) != 0) + usize::from(s(b) != 0)),
            Kind::Group(a, _) => s(a).saturating_add(2),
            Kind::Repeat(a, _, _, _) if s(a) == 0 => 0,
            Kind::Repeat(a, min, Some(n), _) => s(a).saturating_mul(n).saturating_add(n - min),
            Kind::Repeat(a, min, None, _) => s(a)
                .saturating_mul(min.max(1))
                .saturating_add(if min == 0 { 2 } else { 1 }),
        };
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
    ) -> Result<bool, CompileError> {
        let mut dead = false;
        let (mut atom, assertion) = token;
        let start = p.pos;
        if matches!(p.byte(), Some(b'*' | b'+' | b'?' | b'{'))
            && let Some((min, max)) = p.bounds(start, m.limits().get(Limit::Repeat))?
        {
            if assertion {
                return Err(p.err(Fault::QuantifiedAssertion, start));
            }
            m.limits().check(Limit::Repeat, max.unwrap_or(min))?;
            let greedy = !p.eat(b'?');
            dead = max == Some(0);
            atom = self.node(Kind::Repeat(atom, min, max, greedy), m)?;
        }
        f.seq = Some(if let Some(prev) = f.seq {
            self.node(Kind::Cat(prev, atom), m)?
        } else {
            atom
        });
        Ok(dead)
    }

    fn finish(
        &mut self,
        f: Frame,
        alts: &mut Vec<usize, &'t S>,
        m: &mut Meter,
    ) -> Result<usize, CompileError> {
        let mut branch = match f.seq {
            Some(v) => v,
            None if f.alternatives == alts.len() => return self.node(Kind::Empty, m),
            None => {
                return Err(CompileError::Syntax(
                    Fault::EmptyBranch,
                    f.last_bar..f.last_bar + 1,
                ));
            }
        };
        while alts.len() > f.alternatives {
            let prev = alts.pop().ok_or(CompileError::Size)?;
            branch = self.node(Kind::Alt(prev, branch), m)?;
        }
        Ok(branch)
    }

    fn open_group(
        &mut self,
        p: &mut Input<'_>,
        start: usize,
        m: &mut Meter,
    ) -> Result<Option<usize>, CompileError> {
        let name = if p.eat(b'?') {
            if p.eat(b':') {
                return Ok(None);
            }
            let legacy = p.eat(b'P');
            if !p.eat(b'<') {
                return Err(CompileError::Unsupported(start..p.pos));
            }
            if !legacy && matches!(p.byte(), Some(b'=' | b'!')) {
                p.pos += 1;
                return Err(CompileError::Unsupported(start..p.pos));
            }
            let b = p.pos;
            while p
                .byte()
                .is_some_and(|c| c.is_ascii_alphanumeric() || c == b'_')
            {
                p.pos += 1;
            }
            let n = &p.text.as_bytes()[b..p.pos];
            if n.is_empty() || n[0].is_ascii_digit() || !p.eat(b'>') {
                return Err(p.err(Fault::InvalidName, start));
            }
            Some(b..b + n.len())
        } else {
            None
        };
        self.groups += 1;
        m.limits().check(Limit::Groups, self.groups)?;
        if let Some(n) = name {
            self.defs.push(
                Definition {
                    start: n.start,
                    end: n.end,
                    group: narrow(self.groups)?,
                },
                m,
            )?;
        }
        Ok(Some(self.groups))
    }

    fn validate_names(&mut self, pattern: &str, m: &mut Meter) -> Result<(), CompileError> {
        let bytes = pattern.as_bytes();
        let defs = self.defs.records();
        Sort::run(
            defs,
            |a, b, work| {
                work.tick(1 + (a.end - a.start).min(b.end - b.start))?;
                Ok(bytes[a.start..a.end]
                    .cmp(&bytes[b.start..b.end])
                    .then(a.group.cmp(&b.group)))
            },
            m,
        )?;
        let mut previous = None;
        for def in defs {
            let name = &bytes[def.start..def.end];
            if let Some(prev) = previous {
                m.tick(1 + name.len())?;
                if prev == name {
                    return Err(CompileError::Syntax(
                        Fault::DuplicateName,
                        def.start..def.end,
                    ));
                }
            }
            previous = Some(name);
        }
        Ok(())
    }

    fn rollback_classes(&mut self, mark: (usize, usize), cache: &mut ClassBuilder<'t, S>) {
        if self.classes != mark.1 {
            self.ranges.truncate(mark.0);
            cache.short = [None; 6];
            cache.recent = [None; 4];
        }
        self.classes = mark.1;
    }

    fn store_class(
        &mut self,
        cache: &mut ClassBuilder<'t, S>,
        m: &mut Meter,
    ) -> Result<Inst, CompileError> {
        for &(a, b) in cache.recent.iter().flatten() {
            if b - a == cache.normal.len() {
                m.tick(1 + (b - a))?;
                if self.ranges[a..b] == *cache.normal {
                    return Ok(Inst::Class(narrow(a)?, narrow(b)?));
                }
            }
        }
        let a = self.ranges.len();
        if a == 0 && self.ranges.usable_capacity() == 0 {
            // The first normalized class is already in the temporary domain of the
            // IR. Transfer its owner; retaining this buffer is the published tree's
            // responsibility, not another allocation and copy during parsing.
            swap(&mut self.ranges, &mut cache.normal);
        } else {
            for &range in cache.normal.iter() {
                append(&mut self.ranges, range, m)?;
            }
        }
        let b = self.ranges.len();
        cache.recent.rotate_right(1);
        cache.recent[0] = Some((a, b));
        self.classes += 1;
        Ok(Inst::Class(narrow(a)?, narrow(b)?))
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

    pub(crate) fn publish_names<'a, A: Release + ?Sized>(
        &self,
        pattern: &str,
        allocator: &'a A,
        m: &mut Meter,
    ) -> Result<PublishedNames<'a, A>, CompileError> {
        let defs = if let Some(ref one) = self.defs.first {
            from_ref(one)
        } else {
            &self.defs.many
        };
        let bytes = self.defs.bytes;
        narrow(bytes)?;
        m.tick(bytes)?;
        m.tick(defs.len())?;
        let mut names = Meter::array(bytes, allocator)?;
        let mut table = Meter::array(defs.len(), allocator)?;
        for d in defs {
            let name = &pattern.as_bytes()[d.start..d.end];
            for &b in name {
                names.try_push_reserved(b).map_err(|_| CompileError::Size)?;
            }
            table
                .try_push_reserved((narrow(names.len())?, d.group))
                .map_err(|_| CompileError::Size)?;
        }
        Ok((names, table))
    }

    pub(crate) const fn groups(&self) -> usize {
        self.groups
    }

    pub(crate) const fn source_classes(&self) -> usize {
        self.source_classes
    }

    pub(crate) const fn classes(&self) -> usize {
        self.classes
    }
}

fn narrow(n: usize) -> Result<u32, CompileError> {
    u32::try_from(n).map_err(|_| CompileError::Size)
}

const fn short_slot(c: char) -> Option<usize> {
    match c {
        'd' => Some(0),
        'D' => Some(1),
        's' => Some(2),
        'S' => Some(3),
        'w' => Some(4),
        'W' => Some(5),
        _ => None,
    }
}

const fn ascii(c: char) -> Option<&'static [Pair]> {
    match c {
        'd' | 'D' => Some(&[(48, 57)]),
        's' | 'S' => Some(&[(9, 13), (32, 32)]),
        'w' | 'W' => Some(&[(48, 57), (65, 90), (95, 95), (97, 122)]),
        _ => None,
    }
}

fn escape(p: &mut Input<'_>, c: char, start: usize) -> Result<char, CompileError> {
    match c {
        'n' => Ok('\n'),
        'r' => Ok('\r'),
        't' => Ok('\t'),
        '.' | '+' | '*' | '?' | '(' | ')' | '[' | ']' | '{' | '}' | '|' | '$' | '^' | '-'
        | '\\' => Ok(c),
        'x' => {
            let mut value = 0;
            for _ in 0..2 {
                value = value * 16
                    + p.take()
                        .and_then(|c| c.to_digit(16))
                        .ok_or_else(|| p.err(Fault::BadEscape, start))?;
            }
            char::from_u32(value).ok_or_else(|| p.err(Fault::BadEscape, start))
        }
        'u' => {
            if !p.eat(b'{') {
                return Err(p.err(Fault::BadEscape, start));
            }
            let mut value = 0u32;
            let digits = p.pos;
            while let Some(d) = p.peek().and_then(|c| c.to_digit(16)) {
                p.take();
                value = value.saturating_mul(16).saturating_add(d);
            }
            if p.pos == digits || !p.eat(b'}') {
                return Err(p.err(Fault::BadEscape, start));
            }
            char::from_u32(value).ok_or_else(|| p.err(Fault::BadEscape, start))
        }
        _ => Err(CompileError::Unsupported(start..p.pos)),
    }
}

fn append<S: Release>(dst: &mut Vec<Pair, S>, r: Pair, m: &mut Meter) -> Result<(), CompileError> {
    m.limits().check(Limit::Ranges, dst.len() + 1)?;
    m.push(dst, r)
}

fn scalars<S: Release>(
    a: u32,
    b: u32,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<(), CompileError> {
    if a <= b {
        if a <= 0xd7ff {
            append(dst, (a, b.min(0xd7ff)), m)?;
        }
        if b >= 0xe000 {
            append(dst, (a.max(0xe000), b), m)?;
        }
    }
    Ok(())
}

fn normalized<S: Release>(
    src: &[Pair],
    neg: bool,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<(), CompileError> {
    // Merge on numeric code points first. Clip either the union or its complement
    // against valid scalars only when emitting a range: no crossing interval is lost.
    let mut merged: Option<Pair> = None;
    let mut cursor = 0;
    for &(a, b) in src {
        m.tick(1)?;
        if let Some((lo, hi)) = merged {
            if a <= hi + 1 {
                let end = hi.max(b);
                merged = Some((lo, end));
                cursor = end + 1;
                continue;
            }
            if !neg {
                scalars(lo, hi, dst, m)?;
            }
        }
        if neg && cursor < a {
            scalars(cursor, a - 1, dst, m)?;
        }
        merged = Some((a, b));
        // For complements, calculate the next gap from the merged end, not from a
        // nested interval with a smaller high endpoint.
        if neg {
            cursor = b + 1;
        }
    }
    if let Some((a, b)) = merged {
        if !neg {
            scalars(a, b, dst, m)?;
        }
        cursor = b + 1;
    }
    if neg {
        scalars(cursor, 0x10ffff, dst, m)?;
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
    let token = p.pos;
    let Some(c) = p.take() else {
        return Err(p.err(Fault::UnclosedClass, start));
    };
    if c == '['
        || (c == '&' && p.peek() == Some('&'))
        || (c == '~' && p.peek() == Some('~'))
        || (c == '-' && p.peek() == Some('-'))
    {
        if c != '[' {
            p.take();
        }
        return Err(CompileError::Unsupported(token..p.pos));
    }
    if c != '\\' {
        return Ok(Atom::Char(c));
    }
    let c = p.take().ok_or_else(|| p.err(Fault::BadEscape, token))?;
    if ascii(c).is_some() {
        Ok(Atom::Set(c))
    } else {
        Ok(Atom::Char(escape(p, c, token)?))
    }
}

fn read_class<S: Release>(
    p: &mut Input<'_>,
    start: usize,
    raw: &mut Vec<Pair, S>,
    dst: &mut Vec<Pair, S>,
    m: &mut Meter,
) -> Result<PairIndex, CompileError> {
    let neg = p.eat(b'^');
    raw.clear();
    dst.clear();
    let mut seen = 0u8;
    let mut items = 0usize;
    while p.byte().is_some_and(|c| c != b']') {
        items += 1;
        m.limits().check(Limit::Ranges, items)?;
        let first = atom(p, start)?;
        let dash = p.byte() == Some(b'-');
        let next = if dash {
            p.text.as_bytes().get(p.pos + 1).copied()
        } else {
            None
        };
        if next == Some(b'-') {
            return Err(CompileError::Unsupported(p.pos..p.pos + 2));
        }
        if dash && next != Some(b']') {
            p.pos += 1;
            let last = atom(p, start)?;
            match (first, last) {
                (Atom::Char(a), Atom::Char(b)) if a <= b => append(raw, (a as u32, b as u32), m)?,
                _ => return Err(p.err(Fault::InvalidRange, start)),
            }
        } else {
            match first {
                Atom::Char(c) => append(raw, (c as u32, c as u32), m)?,
                Atom::Set(c) => {
                    let bit = 1 << short_slot(c).ok_or(CompileError::Size)?;
                    if seen & bit == 0 {
                        shorthand(c, raw, m)?;
                        seen |= bit;
                    }
                }
            }
        }
    }
    if !p.eat(b']') {
        return Err(p.err(Fault::UnclosedClass, start));
    }
    if raw.is_empty() {
        return Err(p.err(Fault::EmptyClass, start));
    }
    Sort::run(
        raw,
        |a, b, work| {
            work.tick(1)?;
            Ok(a.cmp(b))
        },
        m,
    )?;
    if !neg {
        // After sorting, many classes already are canonical. Reuse their materialized
        // storage as-is unless a surrogate split or a union really changes the shape.
        m.tick(raw.len())?;
        let mut prev = None;
        let canonical = raw.iter().all(|&(lo, hi)| {
            let valid = (hi <= 0xd7ff || lo >= 0xe000) && prev.is_none_or(|p| lo > p + 1);
            prev = Some(hi);
            valid
        });
        if canonical {
            swap(raw, dst);
            return Ok((0, dst.len()));
        }
    }
    normalized(raw, neg, dst, m)?;
    Ok((0, dst.len()))
}
