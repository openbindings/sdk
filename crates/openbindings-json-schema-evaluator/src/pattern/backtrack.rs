//! The matcher for valid patterns with lookaround or backreferences, which no
//! linear-time engine matches. It follows the pattern semantics of ECMA-262
//! 11th edition, §21.2.2, with Unicode semantics (the `u` flag) and no other
//! flag. Each Matcher and Continuation the specification composes is an
//! instruction here, run over an explicit stack instead of the call stack, so
//! the specification's order of attempts and its capture rules carry over:
//! a quantifier resets the captures of its atom on each iteration and refuses
//! an empty iteration once its minimum is met, a lookaround is atomic, and a
//! backreference to a group that has not matched matches the empty string.
//!
//! Every instruction run and every choice taken back is one step. A search
//! that would take more steps than its allowance, or a stack larger than its
//! storage allowance, stops without deciding.
use super::{Groups, Member, Parser, Refusal, among, complement};

/// A pattern compiled for the backtracking matcher.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Program {
    insts: Box<[Inst]>,
    sets: Box<[Ranges]>,
    // One more than the capturing groups: as in the specification, group
    // numbers start at 1.
    captures: usize,
    loops: usize,
    looks: Box<[Look]>,
}
/// A set's sorted, disjoint, inclusive code point ranges.
type Ranges = Box<[(u32, u32)]>;
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Look {
    negative: bool,
    // The instruction after the lookaround's end.
    exit: u32,
}
// A count with no upper bound.
const UNBOUNDED: u64 = u64::MAX;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Inst {
    /// One character of a set, read forward, or backward inside a lookbehind.
    Char {
        set: u32,
        backward: bool,
    },
    /// Between `min` and `max` characters of one set: a quantified single
    /// character, whose iterations each read one character and reset no
    /// capture, so its attempts are the quantifier's own.
    Run {
        set: u32,
        backward: bool,
        greedy: bool,
        min: u64,
        max: u64,
    },
    Start,
    End,
    Boundary {
        negated: bool,
    },
    /// Try the next instruction, and on failure `second`.
    Split {
        second: u32,
    },
    Jump {
        to: u32,
    },
    /// Enter capturing group `group`.
    Open {
        group: u32,
    },
    /// Leave it, capturing what it matched.
    Close {
        group: u32,
        backward: bool,
    },
    Backreference {
        group: u32,
        backward: bool,
    },
    /// Start a quantifier whose atom is not a single character.
    RepeatStart {
        slot: u32,
    },
    /// The quantifier's RepeatMatcher, at its own state.
    Repeat {
        slot: u32,
        greedy: bool,
        min: u64,
        max: u64,
        exit: u32,
    },
    /// One iteration: reset the atom's captures, then match it.
    Iterate {
        slot: u32,
        first: u32,
        count: u32,
    },
    /// The iteration's continuation.
    Iterated {
        slot: u32,
        min: u64,
        repeat: u32,
    },
    LookStart {
        slot: u32,
    },
    LookEnd {
        slot: u32,
    },
    Match,
}

#[derive(Clone, Copy)]
enum Frame {
    /// Resume at `pc` and `pos`.
    Choice {
        pc: u32,
        pos: usize,
    },
    /// A greedy run that can give back characters down to `low`.
    Fewer {
        pc: u32,
        set: u32,
        backward: bool,
        low: usize,
        at: usize,
    },
    /// A lazy run that can take `left` more characters.
    More {
        pc: u32,
        set: u32,
        backward: bool,
        left: u64,
        at: usize,
    },
    Capture {
        group: u32,
        old: Option<(usize, usize)>,
    },
    Opened {
        group: u32,
        old: usize,
    },
    Counted {
        slot: u32,
        count: u64,
        start: usize,
    },
    Looked {
        slot: u32,
        mark: usize,
        pos: usize,
    },
    /// The bottom of a lookaround's own attempts.
    Mark {
        slot: u32,
    },
}
impl Frame {
    fn undoes(&self) -> bool {
        matches!(
            self,
            Self::Capture { .. } | Self::Opened { .. } | Self::Counted { .. } | Self::Looked { .. }
        )
    }
}

/// Why a search stopped without deciding.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Stop {
    Work,
    Storage,
}
/// A search's result, the steps it took and the most storage it held.
#[derive(Debug)]
pub(crate) struct Searched {
    pub(crate) found: Result<bool, Stop>,
    pub(crate) steps: u64,
    pub(crate) bytes: usize,
}

// A parsed pattern, before compilation.
enum Node {
    Set(Vec<(u32, u32)>),
    Start,
    End,
    Boundary(bool),
    Capture(u32, Box<Node>),
    Look {
        ahead: bool,
        negative: bool,
        body: Box<Node>,
    },
    Backreference(u32),
    Repeat {
        body: Box<Node>,
        min: u64,
        max: u64,
        greedy: bool,
        first: u32,
        count: u32,
    },
    Sequence(Vec<Node>),
    Alternatives(Vec<Node>),
}

/// The most storage compiling a source of `source_bytes` bytes holds at once,
/// given `reading`, what reading the source is charged: the second reading
/// allocates no more than the first, and the tree and program take at most
/// [`CONSTRUCTION_BYTES`] for each source byte more.
pub(crate) fn construction_bytes(source_bytes: usize, reading: usize) -> Option<usize> {
    source_bytes
        .checked_mul(CONSTRUCTION_BYTES)?
        .checked_add(reading)
}
// A source byte adds at most one tree node, its set and the instructions
// emitted for it, each in a vector that may have doubled, and sealing the
// program copies the instructions and the set list. A run of `.`, the
// costliest, holds about 240 bytes for each source byte.
const CONSTRUCTION_BYTES: usize = 384;

/// Compile a pattern that [`super::read`] read as needing this matcher.
/// `None` if it is not a valid pattern within `max_depth` group levels.
pub(crate) fn compile(pattern: &str, max_depth: usize) -> Option<Program> {
    let chars: Vec<char> = pattern.chars().collect();
    let groups = Groups::scan(&chars).ok()?;
    let mut tree = Tree {
        parser: Parser {
            chars: &chars,
            at: 0,
            groups,
            max_depth: max_depth.min(super::MAX_GROUP_DEPTH),
            max_form: usize::MAX,
            out: String::new(),
            unsupported: None,
            backtracking: false,
            lookaround: false,
            property: false,
            shape: None,
        },
        captured: 0,
    };
    let node = tree.disjunction(0).ok()?;
    if tree.parser.at != chars.len() || tree.parser.property {
        return None;
    }
    let mut compiler = Compiler {
        insts: Vec::new(),
        sets: Vec::new(),
        loops: 0,
        looks: Vec::new(),
    };
    compiler.emit(&node, false);
    compiler.insts.push(Inst::Match);
    Some(Program {
        insts: super::exact(compiler.insts),
        sets: super::exact(compiler.sets.into_iter().map(super::exact).collect()),
        captures: tree.captured as usize + 1,
        loops: compiler.loops,
        looks: super::exact(compiler.looks),
    })
}

struct Tree<'a> {
    parser: Parser<'a>,
    // The capturing groups opened so far.
    captured: u32,
}
impl Tree<'_> {
    // The reader writes a form as it reads; this pass keeps none of it.
    fn leaf<T>(&mut self, read: impl FnOnce(&mut Parser<'_>) -> T) -> T {
        let value = read(&mut self.parser);
        self.parser.out.clear();
        value
    }
    fn disjunction(&mut self, depth: usize) -> Result<Node, Refusal> {
        let mut alternatives = vec![self.alternative(depth)?];
        while self.parser.eat('|') {
            alternatives.push(self.alternative(depth)?);
        }
        Ok(if alternatives.len() == 1 {
            alternatives.pop().expect("one alternative")
        } else {
            Node::Alternatives(alternatives)
        })
    }
    fn alternative(&mut self, depth: usize) -> Result<Node, Refusal> {
        let mut terms = Vec::new();
        while let Some(c) = self.parser.peek() {
            if c == '|' || c == ')' {
                break;
            }
            terms.push(self.term(depth)?);
        }
        Ok(Node::Sequence(terms))
    }
    fn group(&mut self, depth: usize) -> Result<Box<Node>, Refusal> {
        if depth >= self.parser.max_depth {
            return Err(Refusal::Depth);
        }
        let body = self.disjunction(depth + 1)?;
        if !self.parser.eat(')') {
            return Err(Refusal::Invalid);
        }
        Ok(Box::new(body))
    }
    fn term(&mut self, depth: usize) -> Result<Node, Refusal> {
        let parser = &mut self.parser;
        match (parser.peek(), parser.peek_at(1), parser.peek_at(2)) {
            (Some('^'), ..) => {
                parser.at += 1;
                return Ok(Node::Start);
            }
            (Some('$'), ..) => {
                parser.at += 1;
                return Ok(Node::End);
            }
            (Some('\\'), Some(c @ ('b' | 'B')), _) => {
                parser.at += 2;
                return Ok(Node::Boundary(c == 'B'));
            }
            (Some('('), Some('?'), Some(c @ ('=' | '!'))) => {
                parser.at += 3;
                let body = self.group(depth)?;
                return Ok(Node::Look {
                    ahead: true,
                    negative: c == '!',
                    body,
                });
            }
            (Some('('), Some('?'), Some('<')) if matches!(parser.peek_at(3), Some('=' | '!')) => {
                let negative = parser.peek_at(3) == Some('!');
                parser.at += 4;
                let body = self.group(depth)?;
                return Ok(Node::Look {
                    ahead: false,
                    negative,
                    body,
                });
            }
            _ => {}
        }
        let before = self.captured;
        let atom = self.atom(depth)?;
        let Some((min, max, greedy)) = self.quantifier()? else {
            return Ok(atom);
        };
        Ok(Node::Repeat {
            body: Box::new(atom),
            min,
            max,
            greedy,
            first: before + 1,
            count: self.captured - before,
        })
    }
    fn atom(&mut self, depth: usize) -> Result<Node, Refusal> {
        Ok(match self.parser.next()? {
            '.' => Node::Set(complement(super::DOT)),
            '(' => {
                if self.parser.eat('?') {
                    match self.parser.next()? {
                        ':' => return Ok(*self.group(depth)?),
                        '<' => {
                            super::group_name(self.parser.chars, &mut self.parser.at)?;
                        }
                        _ => return Err(Refusal::Invalid),
                    }
                }
                self.captured += 1;
                let group = self.captured;
                Node::Capture(group, self.group(depth)?)
            }
            '[' => Node::Set(self.leaf(|parser| parser.class())?),
            '\\' => match self.parser.peek().ok_or(Refusal::Invalid)? {
                '1'..='9' => {
                    let mut value: usize = 0;
                    while let Some(digit) = self.parser.peek().and_then(|c| c.to_digit(10)) {
                        value = value.saturating_mul(10).saturating_add(digit as usize);
                        self.parser.at += 1;
                    }
                    if value > self.parser.groups.count {
                        return Err(Refusal::Invalid);
                    }
                    Node::Backreference(value as u32)
                }
                'k' => {
                    self.parser.at += 1;
                    if !self.parser.eat('<') {
                        return Err(Refusal::Invalid);
                    }
                    let name = super::group_name(self.parser.chars, &mut self.parser.at)?;
                    let group = *self
                        .parser
                        .groups
                        .names
                        .get(&name)
                        .ok_or(Refusal::Invalid)?;
                    Node::Backreference(group as u32)
                }
                _ => Node::Set(self.leaf(|parser| {
                    Ok::<_, Refusal>(match parser.class_escape(false)? {
                        Member::Char(c) => parser.literal(c),
                        Member::Set(set) => parser.set(&set, false),
                    })
                })?),
            },
            '*' | '+' | '?' | '{' | '}' | ']' | ')' | '|' => return Err(Refusal::Invalid),
            c => Node::Set(self.leaf(|parser| parser.literal(c as u32))),
        })
    }
    // A quantifier's counts, saturated: no string is long enough to tell a
    // larger count from `u64::MAX`, and an unbounded maximum is that too.
    fn quantifier(&mut self) -> Result<Option<(u64, u64, bool)>, Refusal> {
        let parser = &mut self.parser;
        let Some(c @ ('*' | '+' | '?' | '{')) = parser.peek() else {
            return Ok(None);
        };
        parser.at += 1;
        let (min, max) = match c {
            '*' => (0, UNBOUNDED),
            '+' => (1, UNBOUNDED),
            '?' => (0, 1),
            _ => {
                let min = count(parser)?;
                let max = if !parser.eat(',') {
                    min
                } else if parser.peek() == Some('}') {
                    UNBOUNDED
                } else {
                    count(parser)?
                };
                if !parser.eat('}') || min > max {
                    return Err(Refusal::Invalid);
                }
                (min, max)
            }
        };
        let greedy = !parser.eat('?');
        Ok(Some((min, max, greedy)))
    }
}
fn count(parser: &mut Parser<'_>) -> Result<u64, Refusal> {
    let start = parser.at;
    let mut value: u64 = 0;
    while let Some(digit) = parser.peek().and_then(|c| c.to_digit(10)) {
        value = value.saturating_mul(10).saturating_add(u64::from(digit));
        parser.at += 1;
    }
    if parser.at == start {
        return Err(Refusal::Invalid);
    }
    Ok(value)
}

struct Compiler {
    insts: Vec<Inst>,
    sets: Vec<Vec<(u32, u32)>>,
    loops: usize,
    looks: Vec<Look>,
}
impl Compiler {
    fn here(&self) -> u32 {
        self.insts.len() as u32
    }
    fn set(&mut self, ranges: &[(u32, u32)]) -> u32 {
        self.sets.push(ranges.to_vec());
        self.sets.len() as u32 - 1
    }
    // Groups nest at most 32 deep, so this recursion is bounded.
    fn emit(&mut self, node: &Node, backward: bool) {
        match node {
            Node::Set(ranges) => {
                let set = self.set(ranges);
                self.insts.push(Inst::Char { set, backward });
            }
            Node::Start => self.insts.push(Inst::Start),
            Node::End => self.insts.push(Inst::End),
            Node::Boundary(negated) => self.insts.push(Inst::Boundary { negated: *negated }),
            Node::Backreference(group) => self.insts.push(Inst::Backreference {
                group: *group,
                backward,
            }),
            Node::Capture(group, body) => {
                self.insts.push(Inst::Open { group: *group });
                self.emit(body, backward);
                self.insts.push(Inst::Close {
                    group: *group,
                    backward,
                });
            }
            Node::Look {
                ahead,
                negative,
                body,
            } => {
                let slot = self.looks.len() as u32;
                self.looks.push(Look {
                    negative: *negative,
                    exit: 0,
                });
                self.insts.push(Inst::LookStart { slot });
                // A lookahead reads forward and a lookbehind backward,
                // wherever they appear.
                self.emit(body, !*ahead);
                self.insts.push(Inst::LookEnd { slot });
                self.looks[slot as usize].exit = self.here();
            }
            Node::Sequence(terms) => {
                // A backward sequence matches its last term first.
                if backward {
                    for term in terms.iter().rev() {
                        self.emit(term, backward);
                    }
                } else {
                    for term in terms {
                        self.emit(term, backward);
                    }
                }
            }
            Node::Alternatives(alternatives) => {
                let mut jumps = Vec::new();
                let last = alternatives.len() - 1;
                for (index, alternative) in alternatives.iter().enumerate() {
                    if index == last {
                        self.emit(alternative, backward);
                        break;
                    }
                    let split = self.insts.len();
                    self.insts.push(Inst::Split { second: 0 });
                    self.emit(alternative, backward);
                    jumps.push(self.insts.len());
                    self.insts.push(Inst::Jump { to: 0 });
                    let second = self.here();
                    self.insts[split] = Inst::Split { second };
                }
                let end = self.here();
                for jump in jumps {
                    self.insts[jump] = Inst::Jump { to: end };
                }
            }
            Node::Repeat {
                body,
                min,
                max,
                greedy,
                first,
                count,
            } => {
                // RepeatMatcher with a zero maximum continues without
                // resetting anything.
                if *max == 0 {
                    return;
                }
                if let Node::Set(ranges) = body.as_ref() {
                    let set = self.set(ranges);
                    self.insts.push(Inst::Run {
                        set,
                        backward,
                        greedy: *greedy,
                        min: *min,
                        max: *max,
                    });
                    return;
                }
                let slot = self.loops as u32;
                self.loops += 1;
                self.insts.push(Inst::RepeatStart { slot });
                let repeat = self.here();
                self.insts.push(Inst::Repeat {
                    slot,
                    greedy: *greedy,
                    min: *min,
                    max: *max,
                    exit: 0,
                });
                self.insts.push(Inst::Iterate {
                    slot,
                    first: *first,
                    count: *count,
                });
                self.emit(body, backward);
                self.insts.push(Inst::Iterated {
                    slot,
                    min: *min,
                    repeat,
                });
                let exit = self.here();
                if let Inst::Repeat { exit: at, .. } = &mut self.insts[repeat as usize] {
                    *at = exit;
                }
            }
        }
    }
}

// The registers of one search, whose earlier values the stack keeps.
struct Registers {
    captures: Vec<Option<(usize, usize)>>,
    opened: Vec<usize>,
    // Each quantifier's completed iterations and where its current one began.
    counts: Vec<(u64, usize)>,
    // Each lookaround's stack mark and the position it tests.
    looks: Vec<(usize, usize)>,
}

impl Program {
    /// Retained heap bytes, not counting allocator overhead.
    pub(crate) fn heap_bytes(&self) -> usize {
        self.insts.len() * size_of::<Inst>()
            + self.sets.len() * size_of::<Ranges>()
            + self
                .sets
                .iter()
                .map(|set| set.len() * size_of::<(u32, u32)>())
                .sum::<usize>()
            + self.looks.len() * size_of::<Look>()
    }
    // Storage a search holds before its stack.
    fn registers_bytes(&self) -> usize {
        self.captures * (size_of::<Option<(usize, usize)>>() + size_of::<usize>())
            + self.loops * size_of::<(u64, usize)>()
            + self.looks.len() * size_of::<(usize, usize)>()
    }
    /// Search `text` for a match starting at any character, as `RegExp`
    /// `test` does, within `steps` steps and `bytes` of storage.
    pub(crate) fn search(&self, text: &str, steps: u64, bytes: usize) -> Searched {
        let fixed = self.registers_bytes();
        let mut searched = Searched {
            found: Err(Stop::Storage),
            steps: 0,
            bytes: fixed,
        };
        if fixed > bytes {
            return searched;
        }
        // Growing the stack holds the old and new backing at once.
        let frames = (bytes - fixed) / (2 * size_of::<Frame>());
        let mut search = Search {
            program: self,
            text,
            registers: Registers {
                captures: vec![None; self.captures],
                opened: vec![0; self.captures],
                counts: vec![(0, 0); self.loops],
                looks: vec![(0, 0); self.looks.len()],
            },
            stack: Vec::new(),
            frames,
            left: steps,
        };
        let mut start = 0;
        searched.found = loop {
            match search.run(start) {
                Ok(true) => break Ok(true),
                Ok(false) => {}
                Err(stop) => break Err(stop),
            }
            match text[start..].chars().next() {
                Some(c) => start += c.len_utf8(),
                None => break Ok(false),
            }
        };
        searched.steps = steps - search.left;
        searched.bytes = fixed + 2 * search.stack.capacity() * size_of::<Frame>();
        searched
    }
}

struct Search<'a> {
    program: &'a Program,
    text: &'a str,
    registers: Registers,
    stack: Vec<Frame>,
    // The most frames the storage allowance holds.
    frames: usize,
    left: u64,
}
impl Search<'_> {
    fn step(&mut self, steps: u64) -> Result<(), Stop> {
        self.left = self.left.checked_sub(steps).ok_or(Stop::Work)?;
        Ok(())
    }
    fn push(&mut self, frame: Frame) -> Result<(), Stop> {
        if self.stack.len() == self.stack.capacity() {
            let wanted = self
                .stack
                .capacity()
                .saturating_mul(2)
                .max(16)
                .min(self.frames);
            if wanted <= self.stack.len()
                || self
                    .stack
                    .try_reserve_exact(wanted - self.stack.len())
                    .is_err()
            {
                return Err(Stop::Storage);
            }
        }
        self.stack.push(frame);
        Ok(())
    }
    // The character after `pos`, or before it when `backward`, and the
    // position past it.
    fn read(&self, pos: usize, backward: bool) -> Option<(char, usize)> {
        if backward {
            let c = self.text[..pos].chars().next_back()?;
            Some((c, pos - c.len_utf8()))
        } else {
            let c = self.text[pos..].chars().next()?;
            Some((c, pos + c.len_utf8()))
        }
    }
    fn holds(&self, set: u32, c: char) -> bool {
        among(&self.program.sets[set as usize], c as u32)
    }
    // Whether a match starts at `start`.
    fn run(&mut self, start: usize) -> Result<bool, Stop> {
        let program = self.program;
        self.step(self.registers.captures.len() as u64)?;
        self.registers.captures.fill(None);
        self.stack.clear();
        let bytes = self.text.as_bytes();
        let mut pc = 0u32;
        let mut pos = start;
        loop {
            self.step(1)?;
            let advanced = match program.insts[pc as usize] {
                Inst::Char { set, backward } => match self.read(pos, backward) {
                    Some((c, next)) if self.holds(set, c) => {
                        pos = next;
                        true
                    }
                    _ => false,
                },
                Inst::Run {
                    set,
                    backward,
                    greedy,
                    min,
                    max,
                } => {
                    let mut taken = 0;
                    let mut at = pos;
                    let mut low = pos;
                    let wanted = if greedy { max } else { min };
                    while taken < wanted {
                        match self.read(at, backward) {
                            Some((c, next)) if self.holds(set, c) => {
                                self.step(1)?;
                                at = next;
                                taken += 1;
                                if taken == min {
                                    low = at;
                                }
                            }
                            _ => break,
                        }
                    }
                    if taken < min {
                        false
                    } else {
                        if greedy {
                            if at != low {
                                self.push(Frame::Fewer {
                                    pc: pc + 1,
                                    set,
                                    backward,
                                    low,
                                    at,
                                })?;
                            }
                        } else if max > min {
                            self.push(Frame::More {
                                pc: pc + 1,
                                set,
                                backward,
                                left: max - min,
                                at,
                            })?;
                        }
                        pos = at;
                        true
                    }
                }
                Inst::Start => pos == 0,
                Inst::End => pos == bytes.len(),
                Inst::Boundary { negated } => {
                    let word = |byte: u8| byte.is_ascii_alphanumeric() || byte == b'_';
                    let before = pos > 0 && word(bytes[pos - 1]);
                    let after = pos < bytes.len() && word(bytes[pos]);
                    (before != after) != negated
                }
                Inst::Split { second } => {
                    self.push(Frame::Choice { pc: second, pos })?;
                    true
                }
                Inst::Jump { to } => {
                    pc = to;
                    continue;
                }
                Inst::Open { group } => {
                    let old = self.registers.opened[group as usize];
                    self.push(Frame::Opened { group, old })?;
                    self.registers.opened[group as usize] = pos;
                    true
                }
                Inst::Close { group, backward } => {
                    let opened = self.registers.opened[group as usize];
                    let span = if backward {
                        (pos, opened)
                    } else {
                        (opened, pos)
                    };
                    let old = self.registers.captures[group as usize];
                    self.push(Frame::Capture { group, old })?;
                    self.registers.captures[group as usize] = Some(span);
                    true
                }
                Inst::Backreference { group, backward } => {
                    match self.registers.captures[group as usize] {
                        // A group that has not matched matches the empty string.
                        None => true,
                        Some((from, to)) => {
                            let len = to - from;
                            self.step(len as u64 / 16)?;
                            let range = if backward {
                                pos.checked_sub(len).map(|first| first..pos)
                            } else {
                                Some(pos..pos + len).filter(|range| range.end <= bytes.len())
                            };
                            match range {
                                Some(range) if bytes[range.clone()] == bytes[from..to] => {
                                    pos = if backward { range.start } else { range.end };
                                    true
                                }
                                _ => false,
                            }
                        }
                    }
                }
                Inst::RepeatStart { slot } => {
                    let (count, start) = self.registers.counts[slot as usize];
                    self.push(Frame::Counted { slot, count, start })?;
                    self.registers.counts[slot as usize] = (0, pos);
                    true
                }
                Inst::Repeat {
                    slot,
                    greedy,
                    min,
                    max,
                    exit,
                } => {
                    let done = self.registers.counts[slot as usize].0;
                    if max != UNBOUNDED && done >= max {
                        pc = exit;
                        continue;
                    }
                    if done < min {
                        true
                    } else if greedy {
                        self.push(Frame::Choice { pc: exit, pos })?;
                        true
                    } else {
                        self.push(Frame::Choice { pc: pc + 1, pos })?;
                        pc = exit;
                        continue;
                    }
                }
                Inst::Iterate { slot, first, count } => {
                    let (done, start) = self.registers.counts[slot as usize];
                    self.push(Frame::Counted {
                        slot,
                        count: done,
                        start,
                    })?;
                    self.registers.counts[slot as usize].1 = pos;
                    for group in first..first + count {
                        self.step(1)?;
                        let old = self.registers.captures[group as usize];
                        if old.is_some() {
                            self.push(Frame::Capture { group, old })?;
                            self.registers.captures[group as usize] = None;
                        }
                    }
                    true
                }
                Inst::Iterated { slot, min, repeat } => {
                    let (done, start) = self.registers.counts[slot as usize];
                    // An iteration past the minimum must not be empty.
                    if done >= min && pos == start {
                        false
                    } else {
                        self.push(Frame::Counted {
                            slot,
                            count: done,
                            start,
                        })?;
                        self.registers.counts[slot as usize].0 = done.saturating_add(1);
                        pc = repeat;
                        continue;
                    }
                }
                Inst::LookStart { slot } => {
                    let (mark, at) = self.registers.looks[slot as usize];
                    self.push(Frame::Looked {
                        slot,
                        mark,
                        pos: at,
                    })?;
                    self.registers.looks[slot as usize] = (self.stack.len(), pos);
                    self.push(Frame::Mark { slot })?;
                    true
                }
                Inst::LookEnd { slot } => {
                    let (mark, at) = self.registers.looks[slot as usize];
                    let look = program.looks[slot as usize];
                    if look.negative {
                        // The negated body matched: undo it and fail.
                        while self.stack.len() > mark {
                            self.step(1)?;
                            let frame = self.stack.pop().expect("frame above the mark");
                            self.undo(frame);
                        }
                        false
                    } else {
                        // Keep the body's captures, but not its other attempts.
                        self.step((self.stack.len() - mark) as u64)?;
                        let mut kept = mark;
                        for index in mark..self.stack.len() {
                            if self.stack[index].undoes() {
                                self.stack[kept] = self.stack[index];
                                kept += 1;
                            }
                        }
                        self.stack.truncate(kept);
                        pos = at;
                        true
                    }
                }
                Inst::Match => return Ok(true),
            };
            if advanced {
                pc += 1;
                continue;
            }
            // Take back the latest choice.
            loop {
                self.step(1)?;
                let Some(frame) = self.stack.pop() else {
                    return Ok(false);
                };
                match frame {
                    Frame::Choice { pc: at, pos: from } => {
                        pc = at;
                        pos = from;
                        break;
                    }
                    Frame::Fewer {
                        pc: at,
                        set,
                        backward,
                        low,
                        at: from,
                    } => {
                        // Give back one character.
                        let (_, next) = self.read(from, !backward).expect("a read character");
                        if next != low {
                            self.stack.push(Frame::Fewer {
                                pc: at,
                                set,
                                backward,
                                low,
                                at: next,
                            });
                        }
                        pc = at;
                        pos = next;
                        break;
                    }
                    Frame::More {
                        pc: at,
                        set,
                        backward,
                        left,
                        at: from,
                    } => match self.read(from, backward) {
                        Some((c, next)) if self.holds(set, c) => {
                            if left > 1 {
                                self.stack.push(Frame::More {
                                    pc: at,
                                    set,
                                    backward,
                                    left: left - 1,
                                    at: next,
                                });
                            }
                            pc = at;
                            pos = next;
                            break;
                        }
                        _ => {}
                    },
                    Frame::Mark { slot } => {
                        let look = program.looks[slot as usize];
                        // The negated body failed: the lookaround holds.
                        if look.negative {
                            pc = look.exit;
                            pos = self.registers.looks[slot as usize].1;
                            break;
                        }
                    }
                    frame => self.undo(frame),
                }
            }
        }
    }
    fn undo(&mut self, frame: Frame) {
        match frame {
            Frame::Capture { group, old } => self.registers.captures[group as usize] = old,
            Frame::Opened { group, old } => self.registers.opened[group as usize] = old,
            Frame::Counted { slot, count, start } => {
                self.registers.counts[slot as usize] = (count, start);
            }
            Frame::Looked { slot, mark, pos } => self.registers.looks[slot as usize] = (mark, pos),
            Frame::Choice { .. }
            | Frame::Fewer { .. }
            | Frame::More { .. }
            | Frame::Mark { .. } => {}
        }
    }
}
