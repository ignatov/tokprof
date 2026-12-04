//! The data of a profile: what each stack of frames spent, by measure, and per minute for JFR.

use std::collections::HashMap;
use std::hash::{BuildHasher, Hasher};

#[derive(Clone, Copy, Debug, Default)]
pub struct Values {
    pub tokens: f64,
    pub usd: f64,
    pub avoidable: f64,
}

impl Values {
    pub fn add(&mut self, o: Values) {
        self.tokens += o.tokens;
        self.usd += o.usd;
        self.avoidable += o.avoidable;
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Measure {
    Tokens,
    Cost,
    Avoidable,
}

impl Measure {
    /// Integer sample value: tokens, or micro-dollars for money.
    pub fn of(self, v: &Values) -> i64 {
        match self {
            Measure::Tokens => v.tokens.round() as i64,
            Measure::Cost => (v.usd * 1e6).round() as i64,
            Measure::Avoidable => (v.avoidable * 1e6).round() as i64,
        }
    }

    pub fn units(self) -> &'static str {
        match self {
            Measure::Tokens => "tokens",
            Measure::Cost | Measure::Avoidable => "µ$",
        }
    }
}

/// What a frame stands for, which decides its color in the flame graph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub enum Tint {
    /// Agent, project, session, chain, model, turn.
    Structure,
    /// Content kind, tool, target.
    Content,
    Read,
    Write,
    Uncached,
    Output,
    /// Re-written prefix and miss causes.
    Miss,
}

impl Tint {
    /// async-profiler frame type, an index into its palette: 0 pale green, 1 green, 2 aqua,
    /// 3 red, 5 orange, 6 yellow-green.
    pub(crate) fn frame_type(self) -> u8 {
        match self {
            Tint::Structure => 0,
            Tint::Content => 1,
            Tint::Read => 2,
            Tint::Miss => 3,
            Tint::Uncached | Tint::Output => 5,
            Tint::Write => 6,
        }
    }

    /// Suffix from which async-profiler's converter reads the same frame type. Red frames have
    /// no suffix; their names must not look like Java or C++ symbols.
    pub(crate) fn suffix(self) -> &'static str {
        match self.frame_type() {
            0 => "_[0]",
            1 => "_[j]",
            2 => "_[i]",
            5 => "_[k]",
            6 => "_[1]",
            _ => "",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
pub struct Frame {
    pub name: String,
    pub tint: Tint,
    /// The dimension the frame comes from; JFR uses it as the class name.
    pub dim: &'static str,
}

/// What each stack of frames spent, in the order the stacks were first added.
///
/// A stack is found by a fingerprint of its frames' names, so that a share of spend whose stack
/// is there already is added without building its frames (see `Stacks::add_parts`).
#[derive(Clone, Debug, Default)]
pub struct Stacks {
    entries: Vec<(Vec<Frame>, Values)>,
    /// The first entry of each fingerprint, and for each entry the next one of its fingerprint.
    first: foldhash::HashMap<u64, u32>,
    next: Vec<u32>,
}

/// No entry: the end of a chain of entries that share a fingerprint.
const NONE: u32 = u32::MAX;

/// Whether a frame's name has a space in place of this byte: `;` ends a frame and a line break
/// ends a stack in the folded formats.
fn special(byte: u8) -> bool {
    byte == b';' || byte == b'\n'
}

/// A frame's name as written: `raw` without the characters that end a frame or a stack.
fn framed(raw: &str) -> String {
    if raw.bytes().any(special) { raw.replace([';', '\n'], " ") } else { raw.to_string() }
}

/// Whether `name` is the frame name of `raw`.
fn is_framed(raw: &str, name: &str) -> bool {
    raw == name || (raw.len() == name.len() && raw.bytes().zip(name.bytes()).all(|(r, n)| r == n || (n == b' ' && special(r))))
}

/// Takes a frame's name into a fingerprint: the same from the name and from what it is made of.
fn take(h: &mut impl Hasher, raw: &str) {
    if raw.bytes().any(special) {
        h.write(framed(raw).as_bytes());
    } else {
        h.write(raw.as_bytes());
    }
    // No name holds this byte, so the names of a stack do not run into each other.
    h.write_u8(0xff);
}

fn hasher() -> impl Hasher {
    foldhash::fast::FixedState::default().build_hasher()
}

/// What a frame's name is made of, before it is written.
#[derive(Clone, Copy, Debug)]
pub(crate) enum Name<'a> {
    Text(&'a str),
    /// `turn N`.
    Turn(u32),
    /// `miss: cause`.
    Miss(&'static str),
}

impl Name<'_> {
    /// Calls `f` with the name as text, before the characters that end a frame are taken out.
    fn with<R>(&self, f: impl FnOnce(&str) -> R) -> R {
        match *self {
            Name::Text(text) => f(text),
            Name::Turn(turn) => {
                // `turn ` and the at most 10 digits of a u32, written from the end.
                let mut buf = *b"turn 0000000000";
                let (mut at, mut n) = (buf.len(), turn);
                loop {
                    at -= 1;
                    buf[at] = b'0' + (n % 10) as u8;
                    n /= 10;
                    if n == 0 {
                        break;
                    }
                }
                let digits = buf.len() - at;
                buf.copy_within(at.., 5);
                f(std::str::from_utf8(&buf[..5 + digits]).expect("ASCII"))
            }
            Name::Miss(cause) => {
                let mut buf = [0u8; 64];
                match buf.get_mut(..6 + cause.len()) {
                    Some(text) => {
                        text[..6].copy_from_slice(b"miss: ");
                        text[6..].copy_from_slice(cause.as_bytes());
                        f(std::str::from_utf8(text).expect("two strings"))
                    }
                    None => f(&format!("miss: {cause}")),
                }
            }
        }
    }
}

/// A frame before it is built: what its name is made of, its tint and its dimension.
#[derive(Clone, Copy, Debug)]
pub(crate) struct Part<'a> {
    pub name: Name<'a>,
    pub tint: Tint,
    pub dim: &'static str,
}

impl Part<'_> {
    pub(crate) fn frame(&self) -> Frame {
        Frame { name: self.name.with(framed), tint: self.tint, dim: self.dim }
    }

    fn is(&self, frame: &Frame) -> bool {
        self.tint == frame.tint && self.dim == frame.dim && self.name.with(|raw| is_framed(raw, &frame.name))
    }
}

impl Stacks {
    pub fn new() -> Stacks {
        Stacks::default()
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    /// The stacks with what each spent, in the order they were first added.
    pub fn iter(&self) -> impl Iterator<Item = (&Vec<Frame>, &Values)> {
        self.into_iter()
    }

    pub fn keys(&self) -> impl Iterator<Item = &Vec<Frame>> {
        self.entries.iter().map(|(stack, _)| stack)
    }

    /// The entry among those of `fingerprint` that `is` says is the stack.
    fn find(&self, fingerprint: u64, is: impl Fn(&[Frame]) -> bool) -> Option<usize> {
        let mut at = self.first.get(&fingerprint).copied().unwrap_or(NONE);
        while at != NONE {
            if is(&self.entries[at as usize].0) {
                return Some(at as usize);
            }
            at = self.next[at as usize];
        }
        None
    }

    /// A new entry of `fingerprint`, before the others of it.
    fn push(&mut self, fingerprint: u64, stack: Vec<Frame>, values: Values) {
        let at = u32::try_from(self.entries.len()).ok().filter(|&at| at != NONE).expect("fewer than 2^32 stacks");
        self.entries.push((stack, values));
        self.next.push(self.first.insert(fingerprint, at).unwrap_or(NONE));
    }

    /// Adds `values` to what `stack` spent.
    pub fn add(&mut self, stack: Vec<Frame>, values: Values) {
        let mut h = hasher();
        stack.iter().for_each(|frame| take(&mut h, &frame.name));
        let fingerprint = h.finish();
        match self.find(fingerprint, |found| found == stack.as_slice()) {
            Some(at) => self.entries[at].1.add(values),
            None => self.push(fingerprint, stack, values),
        }
    }

    /// Adds `values` to what the stack of the frames of `parts` spent, as `add` does with the
    /// frames built; the frames are built only for a stack that is not there yet.
    pub(crate) fn add_parts(&mut self, parts: &[Part], values: Values) {
        let mut h = hasher();
        parts.iter().for_each(|part| part.name.with(|raw| take(&mut h, raw)));
        let fingerprint = h.finish();
        let is = |found: &[Frame]| found.len() == parts.len() && parts.iter().zip(found).all(|(part, frame)| part.is(frame));
        match self.find(fingerprint, is) {
            Some(at) => self.entries[at].1.add(values),
            None => self.push(fingerprint, parts.iter().map(Part::frame).collect(), values),
        }
    }
}

impl<'a> IntoIterator for &'a Stacks {
    type Item = (&'a Vec<Frame>, &'a Values);
    type IntoIter = std::iter::Map<std::slice::Iter<'a, (Vec<Frame>, Values)>, fn(&'a (Vec<Frame>, Values)) -> Self::Item>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.iter().map(|(stack, values)| (stack, values))
    }
}

impl IntoIterator for Stacks {
    type Item = (Vec<Frame>, Values);
    type IntoIter = std::vec::IntoIter<(Vec<Frame>, Values)>;

    fn into_iter(self) -> Self::IntoIter {
        self.entries.into_iter()
    }
}

/// (thread, stack, minute start in epoch ms).
pub type TimedKey = (String, Vec<Frame>, i64);

pub type TimedStacks = HashMap<TimedKey, Values>;
