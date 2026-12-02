//! Reading the JSON of a log line fast, for the decoders that read gigabytes of them.
//!
//! [`parse`] gives the value `serde_json` gives for the same text, or `None` where `serde_json`
//! fails: an object holds its keys sorted, and the last of two equal keys, as `serde_json`'s map
//! does. It differs in what it costs. The value lives in an [`Arena`] that the next line uses
//! again, so a line costs no allocation of its own. A string borrows the line; one with escapes is
//! decoded only when it is asked for, so the megabytes of a tool result that nobody looks into are
//! never copied. The ends of strings are found with `memchr`, which uses the SIMD instructions of
//! the processor and has a scalar fallback.
//!
//! The canonical form (sorted keys, no whitespace, UTF-8) is the one `serde_json` writes for its
//! own value: a string whose escapes are already written that way goes out as the line has it.

use std::cell::Cell;
use std::fmt::Write as _;

use bumpalo::Bump;
use bumpalo::collections::{String as BumpString, Vec as BumpVec};
use serde_json::Value;
use sha2::{Digest, Sha256};

/// The most bytes an arena keeps for the next line.
const KEEP: usize = 1 << 20;

/// The deepest nesting of arrays and objects read: `serde_json` fails at 128.
const MAX_DEPTH: u8 = 127;

/// Where the values of one line live. `reset` makes room for the next line.
pub struct Arena(Bump);

impl Arena {
    pub fn new() -> Arena {
        Arena(Bump::new())
    }

    /// Forgets the values read so far. The memory is kept for the next line, unless a huge line
    /// made it large.
    pub fn reset(&mut self) {
        if self.0.allocated_bytes() > KEEP {
            self.0 = Bump::new();
        } else {
            self.0.reset();
        }
    }
}

impl Default for Arena {
    fn default() -> Arena {
        Arena::new()
    }
}

/// A decoder that is cloned starts with an arena of its own: an arena holds nothing between lines.
impl Clone for Arena {
    fn clone(&self) -> Arena {
        Arena::new()
    }
}

/// A JSON value of a line, read by [`parse`].
#[derive(Clone, Copy)]
pub struct Json<'a>(Node<'a>);

#[derive(Clone, Copy)]
enum Node<'a> {
    Null,
    Bool(bool),
    U(u64),
    I(i64),
    F(f64),
    /// A string the line holds without escapes: nothing in it needs one.
    Plain(&'a str),
    /// A decoded string.
    Text(&'a str),
    /// A string the line holds with escapes, decoded when it is asked for.
    Lazy(&'a Lazy<'a>),
    Array(&'a [Json<'a>]),
    /// The fields, sorted by key, each key once.
    Object(&'a [(&'a str, Json<'a>)]),
}

struct Lazy<'a> {
    /// The string as the line holds it, between its quotes.
    raw: &'a str,
    /// The length of the decoded string.
    len: usize,
    /// Every escape is written as the canonical form writes it.
    canonical: bool,
    text: Cell<Option<&'a str>>,
    arena: &'a Bump,
}

impl<'a> Lazy<'a> {
    fn text(&self) -> &'a str {
        if let Some(text) = self.text.get() {
            return text;
        }
        let text = decode(self.arena, self.raw, self.len);
        self.text.set(Some(text));
        text
    }
}

impl<'a> Json<'a> {
    pub const NULL: Json<'a> = Json(Node::Null);

    pub fn is_null(&self) -> bool {
        matches!(self.0, Node::Null)
    }

    pub fn is_object(&self) -> bool {
        matches!(self.0, Node::Object(_))
    }

    pub fn as_bool(&self) -> Option<bool> {
        match self.0 {
            Node::Bool(b) => Some(b),
            _ => None,
        }
    }

    pub fn as_u64(&self) -> Option<u64> {
        match self.0 {
            Node::U(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_i64(&self) -> Option<i64> {
        match self.0 {
            Node::U(n) => i64::try_from(n).ok(),
            Node::I(n) => Some(n),
            _ => None,
        }
    }

    pub fn as_f64(&self) -> Option<f64> {
        match self.0 {
            Node::U(n) => Some(n as f64),
            Node::I(n) => Some(n as f64),
            Node::F(n) => Some(n),
            _ => None,
        }
    }

    /// The string, decoded.
    pub fn as_str(&self) -> Option<&'a str> {
        match self.0 {
            Node::Plain(s) | Node::Text(s) => Some(s),
            Node::Lazy(l) => Some(l.text()),
            _ => None,
        }
    }

    /// The length of the decoded string in bytes, without decoding it.
    pub fn str_len(&self) -> Option<usize> {
        match self.0 {
            Node::Plain(s) | Node::Text(s) => Some(s.len()),
            Node::Lazy(l) => Some(l.len),
            _ => None,
        }
    }

    pub fn as_array(&self) -> Option<&'a [Json<'a>]> {
        match self.0 {
            Node::Array(items) => Some(items),
            _ => None,
        }
    }

    /// The fields of an object, sorted by key.
    pub fn as_object(&self) -> Option<&'a [(&'a str, Json<'a>)]> {
        match self.0 {
            Node::Object(fields) => Some(fields),
            _ => None,
        }
    }

    /// The field of an object.
    pub fn get(&self, key: &str) -> Option<Json<'a>> {
        match self.0 {
            Node::Object(fields) => fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v),
            _ => None,
        }
    }

    /// The same value as `serde_json` holds it.
    pub fn to_value(&self) -> Value {
        match self.0 {
            Node::Null => Value::Null,
            Node::Bool(b) => Value::Bool(b),
            Node::U(n) => Value::from(n),
            Node::I(n) => Value::from(n),
            Node::F(n) => Value::from(n),
            Node::Plain(_) | Node::Text(_) | Node::Lazy(_) => Value::String(self.as_str().unwrap_or_default().to_string()),
            Node::Array(items) => Value::Array(items.iter().map(Json::to_value).collect()),
            Node::Object(fields) => Value::Object(fields.iter().map(|(k, v)| (k.to_string(), v.to_value())).collect()),
        }
    }
}

/// The string field of an object.
pub fn str_at<'a>(v: Json<'a>, key: &str) -> Option<&'a str> {
    v.get(key).and_then(|s| s.as_str())
}

/// The length of the string field of an object, without decoding it.
pub fn len_at(v: Json<'_>, key: &str) -> Option<u64> {
    v.get(key).and_then(|s| s.str_len()).map(|n| n as u64)
}

pub fn u64_at(v: Json<'_>, key: &str) -> u64 {
    v.get(key).and_then(|n| n.as_u64()).unwrap_or(0)
}

/// A time in epoch ms: an RFC 3339 string, or a number of seconds or of milliseconds.
pub fn ts_ms(v: Option<Json<'_>>) -> Option<i64> {
    let v = v?;
    match v.as_str() {
        Some(s) => chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp_millis()),
        None => v.as_i64().map(|t| if t < 100_000_000_000 { t * 1000 } else { t }),
    }
}

/// The value of a line's JSON text, in the arena; `None` where `serde_json` fails on the text.
pub fn parse<'a>(arena: &'a Arena, text: &'a str) -> Option<Json<'a>> {
    let bump = &arena.0;
    let mut reader = Reader { text, src: text.as_bytes(), at: 0, arena: bump, depth: 0, values: BumpVec::new_in(bump), fields: BumpVec::new_in(bump) };
    match reader.document() {
        Some(v) => Some(v),
        // `serde_json` has the last word on a text this reader refuses, so that a rule this reader
        // has wrong costs time and no line.
        None => serde_json::from_str::<Value>(text).ok().map(|v| from_value(bump, &v)),
    }
}

fn from_value<'a>(bump: &'a Bump, v: &Value) -> Json<'a> {
    Json(match v {
        Value::Null => Node::Null,
        Value::Bool(b) => Node::Bool(*b),
        Value::Number(n) => number(n).unwrap_or(Node::Null),
        Value::String(s) => Node::Text(bump.alloc_str(s)),
        Value::Array(items) => Node::Array(bump.alloc_slice_fill_iter(items.iter().map(|i| from_value(bump, i)))),
        Value::Object(map) => {
            let mut fields: Vec<(&'a str, Json<'a>)> = map.iter().map(|(k, v)| (&*bump.alloc_str(k), from_value(bump, v))).collect();
            fields.sort_by(|a, b| a.0.cmp(b.0));
            Node::Object(bump.alloc_slice_copy(&fields))
        }
    })
}

fn number<'a>(n: &serde_json::Number) -> Option<Node<'a>> {
    if let Some(u) = n.as_u64() {
        Some(Node::U(u))
    } else if let Some(i) = n.as_i64() {
        Some(Node::I(i))
    } else {
        n.as_f64().map(Node::F)
    }
}

/// A string as the reader found it.
enum Scanned<'a> {
    Plain(&'a str),
    Escaped { raw: &'a str, len: usize, canonical: bool },
}

struct Reader<'a> {
    text: &'a str,
    src: &'a [u8],
    at: usize,
    arena: &'a Bump,
    depth: u8,
    /// The items of the arrays being read, innermost last.
    values: BumpVec<'a, Json<'a>>,
    /// The fields of the objects being read, innermost last.
    fields: BumpVec<'a, (&'a str, Json<'a>)>,
}

impl<'a> Reader<'a> {
    fn document(&mut self) -> Option<Json<'a>> {
        self.space();
        let v = self.value()?;
        self.space();
        (self.at == self.src.len()).then_some(v)
    }

    fn space(&mut self) {
        while let Some(b' ' | b'\n' | b'\t' | b'\r') = self.src.get(self.at) {
            self.at += 1;
        }
    }

    fn value(&mut self) -> Option<Json<'a>> {
        match *self.src.get(self.at)? {
            b'"' => {
                self.at += 1;
                Some(Json(match self.string()? {
                    Scanned::Plain(s) => Node::Plain(s),
                    Scanned::Escaped { raw, len, canonical } => {
                        Node::Lazy(self.arena.alloc(Lazy { raw, len, canonical, text: Cell::new(None), arena: self.arena }))
                    }
                }))
            }
            b'{' => self.object(),
            b'[' => self.array(),
            b't' => self.word("true", Node::Bool(true)),
            b'f' => self.word("false", Node::Bool(false)),
            b'n' => self.word("null", Node::Null),
            b'-' | b'0'..=b'9' => self.number(),
            _ => None,
        }
    }

    fn word(&mut self, word: &str, node: Node<'a>) -> Option<Json<'a>> {
        self.src[self.at..].starts_with(word.as_bytes()).then(|| {
            self.at += word.len();
            Json(node)
        })
    }

    fn number(&mut self) -> Option<Json<'a>> {
        let start = self.at;
        while let Some(b'0'..=b'9' | b'-' | b'+' | b'.' | b'e' | b'E') = self.src.get(self.at) {
            self.at += 1;
        }
        let token = &self.src[start..self.at];
        let (negative, digits) = match token.split_first() {
            Some((b'-', digits)) => (true, digits),
            _ => (false, token),
        };
        // A whole number that fits: its digits are its value.
        if !digits.is_empty() && digits.len() <= 18 && digits.iter().all(u8::is_ascii_digit) && (digits[0] != b'0' || digits.len() == 1) {
            let n = digits.iter().fold(0u64, |n, d| n * 10 + u64::from(d - b'0'));
            return Some(Json(match (negative, n) {
                (false, n) => Node::U(n),
                // `serde_json` reads `-0` as the float.
                (true, 0) => Node::F(-0.0),
                (true, n) => Node::I(-(n as i64)),
            }));
        }
        // Any other number is read as `serde_json` reads it.
        let n: serde_json::Number = serde_json::from_str(&self.text[start..self.at]).ok()?;
        number(&n).map(Json)
    }

    /// Steps into an array or an object.
    fn enter(&mut self) -> Option<()> {
        if self.depth >= MAX_DEPTH {
            return None;
        }
        self.depth += 1;
        self.at += 1;
        self.space();
        Some(())
    }

    fn array(&mut self) -> Option<Json<'a>> {
        self.enter()?;
        let base = self.values.len();
        if self.src.get(self.at) == Some(&b']') {
            self.at += 1;
        } else {
            loop {
                let v = self.value()?;
                self.values.push(v);
                self.space();
                let next = *self.src.get(self.at)?;
                self.at += 1;
                match next {
                    b',' => self.space(),
                    b']' => break,
                    _ => return None,
                }
            }
        }
        self.depth -= 1;
        let items = self.arena.alloc_slice_copy(&self.values[base..]);
        self.values.truncate(base);
        Some(Json(Node::Array(items)))
    }

    fn object(&mut self) -> Option<Json<'a>> {
        self.enter()?;
        let base = self.fields.len();
        if self.src.get(self.at) == Some(&b'}') {
            self.at += 1;
        } else {
            loop {
                if self.src.get(self.at) != Some(&b'"') {
                    return None;
                }
                self.at += 1;
                let key = match self.string()? {
                    Scanned::Plain(s) => s,
                    Scanned::Escaped { raw, len, .. } => decode(self.arena, raw, len),
                };
                self.space();
                if self.src.get(self.at) != Some(&b':') {
                    return None;
                }
                self.at += 1;
                self.space();
                let v = self.value()?;
                self.fields.push((key, v));
                self.space();
                let next = *self.src.get(self.at)?;
                self.at += 1;
                match next {
                    b',' => self.space(),
                    b'}' => break,
                    _ => return None,
                }
            }
        }
        self.depth -= 1;
        let fields = &mut self.fields[base..];
        let mut len = fields.len();
        if !fields.windows(2).all(|w| key_cmp(w[0].0, w[1].0).is_lt()) {
            // The sort keeps equal keys in the line's order, and the last one stays.
            if fields.len() <= 24 {
                for i in 1..fields.len() {
                    let field = fields[i];
                    let mut at = i;
                    while at > 0 && key_cmp(field.0, fields[at - 1].0).is_lt() {
                        fields[at] = fields[at - 1];
                        at -= 1;
                    }
                    fields[at] = field;
                }
            } else {
                fields.sort_by(|a, b| key_cmp(a.0, b.0));
            }
            len = 0;
            for i in 0..fields.len() {
                if i + 1 == fields.len() || fields[i].0 != fields[i + 1].0 {
                    fields[len] = fields[i];
                    len += 1;
                }
            }
        }
        let object = self.arena.alloc_slice_copy(&self.fields[base..base + len]);
        self.fields.truncate(base);
        Some(Json(Node::Object(object)))
    }

    /// Reads a string to its closing quote; the opening one is passed. It checks what `serde_json`
    /// checks: no control character, only the escapes JSON has, and surrogates only in pairs.
    fn string(&mut self) -> Option<Scanned<'a>> {
        let src = self.src;
        let start = self.at;
        let mut at = start;
        let (mut shrink, mut canonical, mut escaped) = (0, true, false);
        loop {
            at += string_stop(&src[at..])?;
            if src[at] == b'"' {
                break;
            }
            escaped = true;
            match *src.get(at + 1)? {
                b'"' | b'\\' | b'b' | b'f' | b'n' | b'r' | b't' => {
                    shrink += 1;
                    at += 2;
                }
                b'/' => {
                    (shrink, canonical) = (shrink + 1, false);
                    at += 2;
                }
                b'u' => {
                    let (n, lower) = hex4(src, at + 2)?;
                    match n {
                        0xDC00..=0xDFFF => return None,
                        0xD800..=0xDBFF => {
                            if src.get(at + 6) != Some(&b'\\') || src.get(at + 7) != Some(&b'u') {
                                return None;
                            }
                            let (low, _) = hex4(src, at + 8)?;
                            if !(0xDC00..=0xDFFF).contains(&low) {
                                return None;
                            }
                            (shrink, canonical) = (shrink + 12 - 4, false);
                            at += 12;
                        }
                        _ => {
                            let width = if n < 0x80 {
                                1
                            } else if n < 0x800 {
                                2
                            } else {
                                3
                            };
                            shrink += 6 - width;
                            // The canonical form writes only the control characters without a
                            // short escape this way, with lowercase digits.
                            canonical &= lower && n < 0x20 && !matches!(n, 8 | 9 | 10 | 12 | 13);
                            at += 6;
                        }
                    }
                }
                _ => return None,
            }
        }
        self.at = at + 1;
        let raw = &self.text[start..at];
        Some(if escaped { Scanned::Escaped { raw, len: raw.len() - shrink, canonical } } else { Scanned::Plain(raw) })
    }
}

/// How many bytes of a string come before its next quote or backslash; `None` when there is none,
/// or when a control character comes first.
fn string_stop(rest: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::MAX / 255;
    // Most strings are short, and text has an escape every few words: eight bytes at a time, the
    // lowest byte that is a quote, a backslash or a control character sets the lowest high bit.
    let mut at = 0;
    while at < NEAR
        && let Some(chunk) = rest.get(at..at + 8)
    {
        let word = u64::from_le_bytes(chunk.try_into().unwrap_or_default());
        let control = word.wrapping_sub(ONES * 0x20) & !word;
        let quote = word ^ (ONES * u64::from(b'"'));
        let backslash = word ^ (ONES * u64::from(b'\\'));
        let found = (control | (quote.wrapping_sub(ONES) & !quote) | (backslash.wrapping_sub(ONES) & !backslash)) & (ONES << 7);
        if found != 0 {
            at += (found.trailing_zeros() / 8) as usize;
            return (rest[at] >= 0x20).then_some(at);
        }
        at += 8;
    }
    if at < NEAR {
        // The last bytes of the text.
        for (i, &b) in rest[at..].iter().enumerate() {
            if b == b'"' || b == b'\\' {
                return Some(at + i);
            }
            if b < 0x20 {
                return None;
            }
        }
        return None;
    }
    // A long run without an escape, such as an image: the search that uses SIMD.
    let stop = at + memchr::memchr2(b'"', b'\\', &rest[at..])?;
    let control = rest[at..stop].iter().fold(false, |any, &b| any | (b < 0x20));
    (!control).then_some(stop)
}

/// How far into a run of a string its end is looked for eight bytes at a time.
const NEAR: usize = 128;

/// Whether one key sorts before another, as strings compare. Keys are short and differ early,
/// so this compares their first bytes in place.
fn key_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    let (x, y) = (a.as_bytes(), b.as_bytes());
    for i in 0..x.len().min(y.len()).min(8) {
        if x[i] != y[i] {
            return x[i].cmp(&y[i]);
        }
    }
    x.cmp(y)
}

/// The four hex digits at `at`, and whether none is an uppercase letter.
fn hex4(src: &[u8], at: usize) -> Option<(u32, bool)> {
    let digits = src.get(at..at + 4)?;
    let (mut n, mut lower) = (0, true);
    for &d in digits {
        let v = match d {
            b'0'..=b'9' => d - b'0',
            b'a'..=b'f' => d - b'a' + 10,
            b'A'..=b'F' => {
                lower = false;
                d - b'A' + 10
            }
            _ => return None,
        };
        n = n * 16 + u32::from(v);
    }
    Some((n, lower))
}

/// The string a checked raw string stands for, in the arena.
fn decode<'a>(bump: &'a Bump, raw: &str, len: usize) -> &'a str {
    let mut out = BumpString::with_capacity_in(len, bump);
    let bytes = raw.as_bytes();
    let mut at = 0;
    while let Some(i) = memchr::memchr(b'\\', &bytes[at..]) {
        out.push_str(&raw[at..at + i]);
        at += i;
        let (ch, used) = match bytes[at + 1] {
            b'b' => ('\u{8}', 2),
            b'f' => ('\u{c}', 2),
            b'n' => ('\n', 2),
            b'r' => ('\r', 2),
            b't' => ('\t', 2),
            b'u' => {
                let n = hex4(bytes, at + 2).map_or(0, |(n, _)| n);
                if (0xD800..=0xDBFF).contains(&n) {
                    let low = hex4(bytes, at + 8).map_or(0, |(n, _)| n);
                    (char::from_u32(((n - 0xD800) << 10 | (low.wrapping_sub(0xDC00) & 0x3FF)) + 0x1_0000).unwrap_or(char::REPLACEMENT_CHARACTER), 12)
                } else {
                    (char::from_u32(n).unwrap_or(char::REPLACEMENT_CHARACTER), 6)
                }
            }
            // A quote, a backslash or a slash stands for itself.
            other => (other as char, 2),
        };
        out.push(ch);
        at += used;
    }
    out.push_str(&raw[at..]);
    out.into_bump_str()
}

/// What takes the pieces of a canonical form.
pub trait Sink {
    fn put(&mut self, text: &str);
}

impl Sink for String {
    fn put(&mut self, text: &str) {
        self.push_str(text);
    }
}

/// Counts the bytes.
struct Count(u64);

impl Sink for Count {
    fn put(&mut self, text: &str) {
        self.0 += text.len() as u64;
    }
}

/// Writes whole numbers as `serde_json` does.
struct Digits<'s, S: Sink>(&'s mut S);

impl<S: Sink> std::fmt::Write for Digits<'_, S> {
    fn write_str(&mut self, s: &str) -> std::fmt::Result {
        self.0.put(s);
        Ok(())
    }
}

/// A SHA-256 over canonical forms and the text between them, for a message that is hashed in
/// pieces. The agents that address messages by content hash compute it over the same bytes.
#[derive(Clone)]
pub struct CanonicalHash {
    sha: Sha256,
    /// The short pieces not hashed yet: a canonical form is mostly quotes, commas and short
    /// strings, and hashing each on its own costs more than the hash.
    held: [u8; 2 * HASH_AT_ONCE],
    len: usize,
}

/// A piece this long is hashed as it is, and so are the held pieces once they are this many bytes.
const HASH_AT_ONCE: usize = 1024;

impl Sink for CanonicalHash {
    fn put(&mut self, text: &str) {
        if text.len() >= HASH_AT_ONCE {
            self.flush();
            self.sha.update(text.as_bytes());
        } else {
            self.held[self.len..self.len + text.len()].copy_from_slice(text.as_bytes());
            self.len += text.len();
            if self.len >= HASH_AT_ONCE {
                self.flush();
            }
        }
    }
}

impl Default for CanonicalHash {
    fn default() -> CanonicalHash {
        CanonicalHash::new()
    }
}

impl CanonicalHash {
    pub fn new() -> CanonicalHash {
        CanonicalHash { sha: Sha256::new(), held: [0; 2 * HASH_AT_ONCE], len: 0 }
    }

    fn flush(&mut self) {
        self.sha.update(&self.held[..self.len]);
        self.len = 0;
    }

    /// Adds the canonical form of a value.
    pub fn value(&mut self, v: Json<'_>) {
        write_canonical(v, None, self);
    }

    /// The hash, in lowercase hex digits.
    pub fn finish(mut self) -> String {
        self.flush();
        crate::hex(&self.sha.finalize())
    }
}

/// SHA-256 of the canonical form of a value, in lowercase hex digits.
pub fn canonical_hash(v: Json<'_>) -> String {
    let mut hash = CanonicalHash::new();
    hash.value(v);
    hash.finish()
}

pub fn canonical_string(v: Json<'_>) -> String {
    let mut out = String::new();
    write_canonical(v, None, &mut out);
    out
}

/// The canonical form of a value without the fields of this name, at any depth.
pub fn canonical_string_without(v: Json<'_>, field: &str) -> String {
    let mut out = String::new();
    write_canonical(v, Some(field), &mut out);
    out
}

/// Adds the canonical form of a value to `out`.
pub fn canonical_into(v: Json<'_>, out: &mut impl Sink) {
    write_canonical(v, None, out);
}

/// JSON length of a value, used as a size estimate for structured content: the length of a
/// string, of the canonical form of anything else, and 0 for null.
pub fn json_len(v: Json<'_>) -> u64 {
    match v.0 {
        Node::Null => 0,
        Node::Plain(_) | Node::Text(_) | Node::Lazy(_) => v.str_len().unwrap_or(0) as u64,
        _ => {
            let mut count = Count(0);
            write_canonical(v, None, &mut count);
            count.0
        }
    }
}

fn write_canonical<S: Sink>(v: Json<'_>, without: Option<&str>, out: &mut S) {
    match v.0 {
        Node::Null => out.put("null"),
        Node::Bool(true) => out.put("true"),
        Node::Bool(false) => out.put("false"),
        Node::U(n) => {
            let _ = write!(Digits(out), "{n}");
        }
        Node::I(n) => {
            let _ = write!(Digits(out), "{n}");
        }
        Node::F(n) => out.put(&serde_json::to_string(&n).unwrap_or_default()),
        Node::Plain(s) => {
            out.put("\"");
            out.put(s);
            out.put("\"");
        }
        Node::Text(s) => write_string(s, out),
        Node::Lazy(l) if l.canonical => {
            out.put("\"");
            out.put(l.raw);
            out.put("\"");
        }
        Node::Lazy(l) => write_string(l.text(), out),
        Node::Array(items) => {
            out.put("[");
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.put(",");
                }
                write_canonical(*item, without, out);
            }
            out.put("]");
        }
        Node::Object(fields) => {
            out.put("{");
            let mut first = true;
            for (key, value) in fields.iter().filter(|(k, _)| without != Some(*k)) {
                if !first {
                    out.put(",");
                }
                first = false;
                write_string(key, out);
                out.put(":");
                write_canonical(*value, without, out);
            }
            out.put("}");
        }
    }
}

/// Writes a string with the escapes `serde_json` writes.
fn write_string<S: Sink>(s: &str, out: &mut S) {
    const HEX: &str = "0123456789abcdef";
    out.put("\"");
    let mut from = 0;
    for (i, &b) in s.as_bytes().iter().enumerate() {
        let escape = match b {
            b'"' => "\\\"",
            b'\\' => "\\\\",
            0x08 => "\\b",
            0x09 => "\\t",
            0x0A => "\\n",
            0x0C => "\\f",
            0x0D => "\\r",
            0x00..=0x1F => "\\u00",
            _ => continue,
        };
        out.put(&s[from..i]);
        out.put(escape);
        if escape.len() == 4 {
            let (high, low) = ((b >> 4) as usize, (b & 15) as usize);
            out.put(&HEX[high..=high]);
            out.put(&HEX[low..=low]);
        }
        from = i + 1;
    }
    out.put(&s[from..]);
    out.put("\"");
}

#[cfg(test)]
mod tests {
    use super::*;

    /// What `serde_json` makes of a text: its own compact form, which sorts the keys.
    fn serde(text: &str) -> Option<String> {
        serde_json::from_str::<Value>(text).ok().map(|v| serde_json::to_string(&v).unwrap())
    }

    /// What the reader itself makes of a text, without `serde_json`'s last word.
    fn own<'a>(arena: &'a Arena, text: &'a str) -> Option<Json<'a>> {
        let bump = &arena.0;
        Reader { text, src: text.as_bytes(), at: 0, arena: bump, depth: 0, values: BumpVec::new_in(bump), fields: BumpVec::new_in(bump) }.document()
    }

    /// Checks one text against `serde_json`: the same refusal, or the same value in every form.
    fn check(text: &str) {
        let arena = Arena::new();
        let (ours, theirs) = (own(&arena, text), serde(text));
        assert_eq!(ours.is_some(), theirs.is_some(), "accepting {text:?}");
        let (Some(ours), Some(theirs)) = (ours, theirs) else { return };
        assert_eq!(canonical_string(ours), theirs, "the canonical form of {text:?}");
        let value: Value = serde_json::from_str(text).unwrap();
        assert_eq!(serde_json::to_string(&ours.to_value()).unwrap(), theirs, "the value of {text:?}");
        assert_eq!(canonical_hash(ours), crate::canonical_hash(&value), "the hash of {text:?}");
        assert_eq!(json_len(ours), crate::json_len(&value), "the length of {text:?}");
        if let Some(s) = value.as_str() {
            assert_eq!((ours.as_str(), ours.str_len()), (Some(s), Some(s.len())), "the string of {text:?}");
        }
    }

    #[test]
    fn values_are_what_serde_json_reads() {
        for text in [
            "null",
            " true ",
            "false",
            "0",
            "-0",
            "-0.0",
            "7",
            "-7",
            "18446744073709551615",
            "18446744073709551616",
            "-9223372036854775808",
            "-9223372036854775809",
            "999999999999999999",
            "-999999999999999999",
            "1234567890123456789",
            "1.5",
            "1e3",
            "1E-3",
            "2.5e+10",
            "1e400",
            "1e-400",
            "0.1e1",
            "\"\"",
            "\"plain\"",
            r#""a\nb\t\"c\"\\ \/ \b\f\r""#,
            r#""\u0041\u00e9\u20ac\ud83d\ude00""#,
            r#""\u001b[0m \u001B[1m \u0000 \u0009 \u000a""#,
            "\"привет, мир\"",
            "[]",
            "[ ]",
            "{}",
            "{ }",
            "[1, 2 ,3]",
            r#"{"b":1,"a":[true,null,{"z":"","y":-1.25}]}"#,
            r#"{"a":1,"a":2,"b":{"c":1,"c":[],"c":"last"}}"#,
            r#"{"k\n":1,"k\u000a":2,"\u006b":3,"k":4}"#,
            " \t\r\n{\"a\" : [ 1 , { \"b\" : null } ] } \n",
        ] {
            check(text);
        }
    }

    #[test]
    fn what_serde_json_refuses_is_refused() {
        for text in [
            "",
            " ",
            "nul",
            "nulll",
            "True",
            "tru",
            "01",
            "-",
            "+1",
            "1.",
            ".5",
            "1e",
            "1e+",
            "--1",
            "1-2",
            "0x10",
            "NaN",
            "Infinity",
            "1 2",
            "\"",
            "\"a",
            "\"a\\\"",
            "\"\\x\"",
            "\"\\u12\"",
            "\"\\u12G4\"",
            "\"tab\there\"",
            "\"line\nbreak\"",
            "\"nul\u{0}\"",
            r#""\ud83d""#,
            r#""\ud83d x""#,
            r#""\ud83d\n""#,
            r#""\ud83d\u0041""#,
            r#""\ud83d\ud83d\ude00""#,
            r#""\ude00""#,
            "[",
            "[1",
            "[1,",
            "[1,]",
            "[,1]",
            "[1 2]",
            "]",
            "{",
            "{\"a\"",
            "{\"a\":",
            "{\"a\":1",
            "{\"a\":1,",
            "{\"a\":1,}",
            "{a:1}",
            "{1:1}",
            "{\"a\" 1}",
            "{\"a\":1 \"b\":2}",
            "{}x",
            "[]]",
            "\u{feff}{}",
            "{\"a\":1}\n{\"b\":2}",
        ] {
            check(text);
            assert!(serde(text).is_none(), "{text:?} was expected to fail");
        }
    }

    #[test]
    fn nesting_ends_where_serde_json_ends_it() {
        for depth in [1, 2, 126, 127, 128, 129, 200] {
            check(&format!("{}{}", "[".repeat(depth), "]".repeat(depth)));
            check(&format!("{}1{}", "{\"a\":".repeat(depth), "}".repeat(depth)));
            check(&format!("{}{}", "[{\"a\":".repeat(depth / 2), "}]".repeat(depth / 2)));
        }
    }

    /// A small generator of numbers that are the same on every run.
    struct Rng(u64);

    impl Rng {
        fn next(&mut self) -> u64 {
            self.0 ^= self.0 << 13;
            self.0 ^= self.0 >> 7;
            self.0 ^= self.0 << 17;
            self.0
        }

        fn below(&mut self, n: usize) -> usize {
            (self.next() % n as u64) as usize
        }

        fn pick<'t>(&mut self, of: &[&'t str]) -> &'t str {
            of[self.below(of.len())]
        }
    }

    const STRING_PARTS: &[&str] = &[
        "a",
        "key",
        " ",
        "é",
        "я",
        "€",
        "😀",
        "/",
        "\u{7f}",
        "\\n",
        "\\t",
        "\\r",
        "\\b",
        "\\f",
        "\\\"",
        "\\\\",
        "\\/",
        "\\u0041",
        "\\u00e9",
        "\\u00E9",
        "\\u001f",
        "\\u001F",
        "\\u0000",
        "\\u000a",
        "\\u0008",
        "\\u2028",
        "\\ud83d\\ude00",
        "\\uD83D\\uDE00",
        "a much longer part of a string that goes past the short scan of its start",
    ];
    const NUMBERS: &[&str] = &[
        "0",
        "-0",
        "1",
        "-1",
        "42",
        "1.0",
        "-1.5",
        "1e2",
        "1E+2",
        "1e-2",
        "0.000001",
        "123456789012345678",
        "1234567890123456789",
        "12345678901234567890",
        "123456789012345678901234567890",
        "-123456789012345678",
        "-1234567890123456789",
        "-12345678901234567890",
        "1.7976931348623157e308",
        "5e-324",
        "0.1",
        "100000000000000000000.5",
    ];
    const SPACES: &[&str] = &["", "", "", " ", "\n", "\t", "\r", "  "];

    fn random_string(rng: &mut Rng, out: &mut String) {
        out.push('"');
        for _ in 0..rng.below(5) {
            out.push_str(rng.pick(STRING_PARTS));
        }
        out.push('"');
    }

    fn random_value(rng: &mut Rng, depth: usize, out: &mut String) {
        out.push_str(rng.pick(SPACES));
        match rng.below(if depth > 4 { 5 } else { 8 }) {
            0 => out.push_str(rng.pick(&["null", "true", "false"])),
            1 | 2 => out.push_str(rng.pick(NUMBERS)),
            3 | 4 => random_string(rng, out),
            5 => {
                out.push('[');
                for i in 0..rng.below(4) {
                    if i > 0 {
                        out.push(',');
                    }
                    random_value(rng, depth + 1, out);
                }
                out.push_str(rng.pick(SPACES));
                out.push(']');
            }
            _ => {
                out.push('{');
                for i in 0..rng.below(5) {
                    if i > 0 {
                        out.push(',');
                    }
                    out.push_str(rng.pick(SPACES));
                    // Few keys, so that some repeat.
                    match rng.below(3) {
                        0 => out.push_str(rng.pick(&["\"a\"", "\"b\"", "\"type\"", "\"\\u0061\"", "\"a\\n\""])),
                        _ => random_string(rng, out),
                    }
                    out.push_str(rng.pick(SPACES));
                    out.push(':');
                    random_value(rng, depth + 1, out);
                }
                out.push_str(rng.pick(SPACES));
                out.push('}');
            }
        }
        out.push_str(rng.pick(SPACES));
    }

    #[test]
    fn random_values_are_what_serde_json_reads() {
        let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
        let mut text = String::new();
        for _ in 0..20_000 {
            text.clear();
            random_value(&mut rng, 0, &mut text);
            check(&text);
        }
    }

    #[test]
    fn damaged_values_are_refused_where_serde_json_refuses_them() {
        const BYTES: &[&str] = &[
            "\"", "\\", "{", "}", "[", "]", ",", ":", " ", "0", "1", "-", ".", "e", "u", "n", "t", "d", "D", "8", "c", "\n", "\t", "\u{1}", "x", "é", "\\u",
            "\\ud83d",
        ];
        let mut rng = Rng(0x2545_F491_4F6C_DD1D);
        let mut text = String::new();
        let (mut refused, mut read) = (0, 0);
        for _ in 0..60_000 {
            text.clear();
            random_value(&mut rng, 0, &mut text);
            for _ in 0..1 + rng.below(3) {
                // Cut, insert or replace at a character boundary.
                let at = (0..=rng.below(text.len() + 1)).rev().find(|&i| text.is_char_boundary(i)).unwrap_or(0);
                match rng.below(3) {
                    0 => text.truncate(at),
                    1 => text.insert_str(at, rng.pick(BYTES)),
                    _ => {
                        let end = (at + 1..=text.len()).find(|&i| text.is_char_boundary(i)).unwrap_or(text.len());
                        text.replace_range(at..end, rng.pick(BYTES));
                    }
                }
            }
            check(&text);
            match serde(&text) {
                Some(_) => read += 1,
                None => refused += 1,
            }
        }
        assert!(refused > 10_000 && read > 1_000, "{refused} refused, {read} read");
    }

    #[test]
    fn a_long_string_is_checked_past_its_start() {
        let long = "x".repeat(100);
        check(&format!("\"{long}\""));
        check(&format!("\"{long}\\n{long}\""));
        check(&format!("\"{long}\u{1}{long}\""));
        check(&format!("\"{long}\t\""));
        check(&format!("\"{long}"));
        check(&format!("[\"{long}\\u00e9{long}\\ud83d\\ude00\", \"{long}\\ud83d\"]"));
    }

    #[test]
    fn a_string_is_decoded_only_when_asked_and_keeps_its_length() {
        let arena = Arena::new();
        let v = parse(&arena, r#"{"text":"a\nb \u00e9 \ud83d\ude00","plain":"abc"}"#).unwrap();
        assert_eq!(len_at(v, "text"), Some("a\nb é 😀".len() as u64));
        assert_eq!(str_at(v, "text"), Some("a\nb é 😀"));
        assert_eq!((str_at(v, "plain"), len_at(v, "plain"), str_at(v, "none")), (Some("abc"), Some(3), None));
        assert_eq!(canonical_string(v), r#"{"plain":"abc","text":"a\nb é 😀"}"#);
    }

    #[test]
    fn fields_can_be_left_out_of_the_canonical_form() {
        let arena = Arena::new();
        let v = parse(&arena, r#"{"b":[{"cache_control":1,"x":2},{"cache_control":{"y":1}}],"cache_control":3,"a":1}"#).unwrap();
        assert_eq!(canonical_string_without(v, "cache_control"), r#"{"a":1,"b":[{"x":2},{}]}"#);
    }

    #[test]
    fn a_hash_in_pieces_is_the_hash_of_the_whole() {
        let arena = Arena::new();
        let whole = parse(&arena, r#"{"role":"assistant","content":[{"type":"text","text":"a\"b"},{"n":1}]}"#).unwrap();
        let mut hash = CanonicalHash::new();
        hash.put("{\"content\":[");
        for (i, item) in whole.get("content").unwrap().as_array().unwrap().iter().enumerate() {
            if i > 0 {
                hash.put(",");
            }
            hash.value(*item);
        }
        hash.put("],\"role\":\"assistant\"}");
        assert_eq!(hash.finish(), canonical_hash(whole));
    }

    #[test]
    fn times_are_read_as_the_value_helpers_read_them() {
        let arena = Arena::new();
        for text in ["\"2026-10-01T10:00:05.250Z\"", "\"not a time\"", "1790000000", "1790000000123", "1.5", "null", "true"] {
            let value: Value = serde_json::from_str(text).unwrap();
            assert_eq!(ts_ms(parse(&arena, text)), crate::parse_ts_ms(Some(&value)), "{text}");
        }
        assert_eq!(ts_ms(None), None);
    }

    #[test]
    fn an_arena_is_used_again_and_a_huge_line_leaves_it_small() {
        let mut arena = Arena::new();
        let line = format!("{{\"text\":\"{}\"}}", "a\\n".repeat(KEEP));
        assert_eq!(parse(&arena, &line).and_then(|v| str_at(v, "text")).map(str::len), Some(2 * KEEP));
        assert!(arena.0.allocated_bytes() > KEEP);
        arena.reset();
        assert!(arena.0.allocated_bytes() <= KEEP);
        assert_eq!(parse(&arena, "[1]").map(canonical_string).as_deref(), Some("[1]"));
    }
}
