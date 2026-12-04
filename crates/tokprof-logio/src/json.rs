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
    /// The fields in source order (may contain duplicate keys; the last wins).
    UnsortedObject(&'a [(&'a str, Json<'a>)]),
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
        matches!(self.0, Node::Object(_) | Node::UnsortedObject(_))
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

    /// The raw JSON string between quotes, without decoding escapes.
    pub fn raw_str(&self) -> Option<&'a str> {
        match self.0 {
            Node::Plain(s) | Node::Text(s) => Some(s),
            Node::Lazy(l) => Some(l.raw),
            _ => None,
        }
    }

    /// Whether this value is a string with JSON escapes not yet decoded.
    pub fn is_escaped(&self) -> bool {
        matches!(self.0, Node::Lazy(_))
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

    /// The fields of an object, sorted by key when parsed with [`parse`].
    pub fn as_object(&self) -> Option<&'a [(&'a str, Json<'a>)]> {
        match self.0 {
            Node::Object(fields) | Node::UnsortedObject(fields) => Some(fields),
            _ => None,
        }
    }

    /// The field of an object.
    pub fn get(&self, key: &str) -> Option<Json<'a>> {
        match self.0 {
            Node::Object(fields) => fields.iter().find(|(k, _)| *k == key).map(|(_, v)| *v),
            Node::UnsortedObject(fields) => fields.iter().rev().find(|(k, _)| *k == key).map(|(_, v)| *v),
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
            Node::Object(fields) | Node::UnsortedObject(fields) => Value::Object(fields.iter().map(|(k, v)| (k.to_string(), v.to_value())).collect()),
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
        Some(s) => parse_rfc3339_ms(s),
        None => v.as_i64().map(|t| if t < 100_000_000_000 { t * 1000 } else { t }),
    }
}

/// Fast RFC 3339 timestamp parser to epoch ms, handling the common `YYYY-MM-DDTHH:MM:SS(.fff)Z`
/// UTC form without allocating or scanning format tables, falling back to `chrono` for offsets
/// and other valid RFC 3339 forms.
pub fn parse_rfc3339_ms(s: &str) -> Option<i64> {
    if let Some(ms) = parse_utc_rfc3339_fast(s.as_bytes()) {
        return Some(ms);
    }
    chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp_millis())
}

#[inline]
fn parse_utc_rfc3339_fast(b: &[u8]) -> Option<i64> {
    // Must end in 'Z' and be at least "YYYY-MM-DDTHH:MM:SSZ" (20 bytes).
    if b.len() < 20 || *b.last()? != b'Z' || b[4] != b'-' || b[7] != b'-' || b[10] != b'T' || b[13] != b':' || b[16] != b':' {
        return None;
    }
    let d2 = |i: usize| -> Option<u32> {
        let a = b[i].wrapping_sub(b'0');
        let c = b[i + 1].wrapping_sub(b'0');
        (a < 10 && c < 10).then(|| u32::from(a) * 10 + u32::from(c))
    };
    let year = (d2(0)? * 100 + d2(2)?) as i64;
    let month = d2(5)?;
    let day = d2(8)?;
    let hour = d2(11)?;
    let min = d2(14)?;
    let sec = d2(17)?;
    if !(1..=12).contains(&month) || day == 0 || hour > 23 || min > 59 || sec > 59 {
        return None;
    }
    let leap = year % 4 == 0 && (year % 100 != 0 || year % 400 == 0);
    let max_day = match month {
        1 | 3 | 5 | 7 | 8 | 10 | 12 => 31,
        4 | 6 | 9 | 11 => 30,
        2 if leap => 29,
        2 => 28,
        _ => return None,
    };
    if day > max_day {
        return None;
    }
    let frac = &b[19..b.len() - 1];
    let ms = if frac.is_empty() {
        0i64
    } else if frac[0] == b'.' && frac.len() >= 2 && frac.len() <= 10 {
        let digits = &frac[1..];
        let mut val = 0u64;
        for &c in digits {
            let d = c.wrapping_sub(b'0');
            if d >= 10 {
                return None;
            }
            val = val * 10 + u64::from(d);
        }
        match digits.len() {
            1 => (val * 100) as i64,
            2 => (val * 10) as i64,
            3 => val as i64,
            n => (val / 10u64.pow((n - 3) as u32)) as i64,
        }
    } else {
        return None;
    };
    // Howard Hinnant's civil-from-days inverse: days since 1970-01-01.
    let y = year - i64::from(month <= 2);
    let era = y.div_euclid(400);
    let yoe = y - era * 400;
    let mp = i64::from(month) + if month > 2 { -3 } else { 9 };
    let doy = (153 * mp + 2) / 5 + i64::from(day) - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    let days = era * 146_097 + doe - 719_468;
    let secs = days * 86_400 + i64::from(hour) * 3600 + i64::from(min) * 60 + i64::from(sec);
    Some(secs * 1000 + ms)
}

/// The value of a line's JSON text, in the arena; `None` where `serde_json` fails on the text.
pub fn parse<'a>(arena: &'a Arena, text: &'a str) -> Option<Json<'a>> {
    parse_mode(arena, text, true)
}

/// Like [`parse`], but keeps object fields in source order without sorting or deduplicating keys.
/// Faster when canonical serialization or sorted `as_object()` order is not needed; `get()` still
/// returns the last occurrence of duplicate keys, and `canonical_*` still sorts when called.
pub fn parse_unsorted<'a>(arena: &'a Arena, text: &'a str) -> Option<Json<'a>> {
    parse_mode(arena, text, false)
}

/// Like [`parse`], but reads raw bytes directly, validating UTF-8 lazily per string (with
/// zero-cost ASCII detection inside the SIMD string scan) and replacing invalid UTF-8 bytes inside
/// strings identically to [`crate::for_each_line`].
pub fn parse_bytes<'a>(arena: &'a Arena, src: &'a [u8]) -> Option<Json<'a>> {
    parse_bytes_mode(arena, src, true)
}

/// Like [`parse_bytes`], keeping object fields in source order without sorting keys.
pub fn parse_unsorted_bytes<'a>(arena: &'a Arena, src: &'a [u8]) -> Option<Json<'a>> {
    parse_bytes_mode(arena, src, false)
}

fn parse_bytes_mode<'a>(arena: &'a Arena, src: &'a [u8], sort_keys: bool) -> Option<Json<'a>> {
    let bump = &arena.0;
    let mut reader = Reader { src, at: 0, arena: bump, depth: 0, sort_keys, trusted_utf8: false, values: BumpVec::new_in(bump), fields: BumpVec::new_in(bump) };
    match reader.document() {
        Some(v) => Some(v),
        None => {
            let text = crate::from_utf8_or_lossy(src);
            serde_json::from_str::<Value>(&text).ok().map(|v| from_value(bump, &v))
        }
    }
}

/// Parses a single JSON value starting at byte offset `at` from raw bytes (no leading whitespace
/// expected) into `arena`, returning the value and the byte offset immediately after it.
pub fn parse_value_bytes_at<'a>(arena: &'a Arena, src: &'a [u8], at: usize, sort_keys: bool) -> Option<(Json<'a>, usize)> {
    let bump = &arena.0;
    let mut reader = Reader { src, at, arena: bump, depth: 0, sort_keys, trusted_utf8: false, values: BumpVec::new_in(bump), fields: BumpVec::new_in(bump) };
    let v = reader.value()?;
    Some((v, reader.at))
}

fn parse_mode<'a>(arena: &'a Arena, text: &'a str, sort_keys: bool) -> Option<Json<'a>> {
    let bump = &arena.0;
    let mut reader = Reader {
        src: text.as_bytes(),
        at: 0,
        arena: bump,
        depth: 0,
        sort_keys,
        trusted_utf8: true,
        values: BumpVec::new_in(bump),
        fields: BumpVec::new_in(bump),
    };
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
    src: &'a [u8],
    at: usize,
    arena: &'a Bump,
    depth: u8,
    sort_keys: bool,
    /// True when `src` came from a valid `&str`, so slices need no UTF-8 check.
    trusted_utf8: bool,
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
        // Any other number is read as `serde_json` reads it; every byte in `token` is ASCII.
        let tok_str = unsafe { std::str::from_utf8_unchecked(token) };
        let n: serde_json::Number = serde_json::from_str(tok_str).ok()?;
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
        if self.sort_keys {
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
        } else {
            let object = self.arena.alloc_slice_copy(&self.fields[base..base + len]);
            self.fields.truncate(base);
            Some(Json(Node::UnsortedObject(object)))
        }
    }

    /// Reads a string to its closing quote; the opening one is passed. It checks what `serde_json`
    /// checks: no control character, only the escapes JSON has, and surrogates only in pairs.
    fn string(&mut self) -> Option<Scanned<'a>> {
        let src = self.src;
        let start = self.at;
        let (end, shrink, canonical, escaped, ascii) = scan_string_inner(src, start, self.trusted_utf8)?;
        self.at = end;
        let raw_bytes = &src[start..end - 1];
        let raw: &'a str = if self.trusted_utf8 || ascii {
            // SAFETY: either `src` came from a valid `&str` and `start`/`end - 1` sit on ASCII `"`
            // boundaries, or every byte in `raw_bytes` was verified < 0x80 during the scan.
            unsafe { std::str::from_utf8_unchecked(raw_bytes) }
        } else {
            match simdutf8::basic::from_utf8(raw_bytes) {
                Ok(s) => s,
                Err(_) => self.arena.alloc_str(&String::from_utf8_lossy(raw_bytes)),
            }
        };
        Some(if escaped { Scanned::Escaped { raw, len: raw.len() - shrink, canonical } } else { Scanned::Plain(raw) })
    }
}

/// Fused string scanner returning `(end_after_quote, shrink, canonical, escaped, is_ascii)`.
/// Keeps NEON constants in registers across `\n`/`\"`/etc. escapes instead of calling out per
/// escape on multi-line JSON text.
#[inline]
fn scan_string_inner(src: &[u8], start: usize, trusted_utf8: bool) -> Option<(usize, usize, bool, bool, bool)> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        unsafe { scan_string_inner_neon(src, start, trusted_utf8) }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        scan_string_inner_generic(src, start, trusted_utf8)
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn scan_string_inner_neon(src: &[u8], start: usize, trusted_utf8: bool) -> Option<(usize, usize, bool, bool, bool)> {
    use std::arch::aarch64::*;
    let len = src.len();
    let ptr = src.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut hi = vdupq_n_u8(0);
    let mut at = start;
    let (mut shrink, mut canonical, mut escaped, mut ascii) = (0usize, true, false, true);

    loop {
        // Fast inline 16-byte probe (catches keys and short escape-separated lines in 1 vector).
        if at + 16 <= len {
            let v = unsafe { vld1q_u8(ptr.add(at)) };
            let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
            if vmaxvq_u8(m) != 0 {
                let off = unsafe { neon_first_match(m) };
                let pos = at + off;
                let b = unsafe { *ptr.add(pos) };
                if b < 0x20 {
                    return None;
                }
                if !trusted_utf8 && ascii && vmaxvq_u8(v) >= 0x80 {
                    ascii = src[at..pos].iter().all(|&c| c < 0x80);
                }
                at = pos;
            } else {
                if !trusted_utf8 {
                    hi = vorrq_u8(hi, v);
                }
                at += 16;
                // 64-byte unrolled loop for long unescaped runs (base64, long prose/code lines).
                let mut hit = false;
                while at + 64 <= len {
                    let (v0, v1, v2, v3) =
                        unsafe { (vld1q_u8(ptr.add(at)), vld1q_u8(ptr.add(at + 16)), vld1q_u8(ptr.add(at + 32)), vld1q_u8(ptr.add(at + 48))) };
                    let m0 = vorrq_u8(vorrq_u8(vceqq_u8(v0, vq), vceqq_u8(v0, vbs)), vcltq_u8(v0, vsp));
                    let m1 = vorrq_u8(vorrq_u8(vceqq_u8(v1, vq), vceqq_u8(v1, vbs)), vcltq_u8(v1, vsp));
                    let m2 = vorrq_u8(vorrq_u8(vceqq_u8(v2, vq), vceqq_u8(v2, vbs)), vcltq_u8(v2, vsp));
                    let m3 = vorrq_u8(vorrq_u8(vceqq_u8(v3, vq), vceqq_u8(v3, vbs)), vcltq_u8(v3, vsp));
                    if vmaxvq_u8(vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3))) != 0 {
                        let off = if vmaxvq_u8(m0) != 0 {
                            unsafe { neon_first_match(m0) }
                        } else if vmaxvq_u8(m1) != 0 {
                            if !trusted_utf8 {
                                hi = vorrq_u8(hi, v0);
                            }
                            16 + unsafe { neon_first_match(m1) }
                        } else if vmaxvq_u8(m2) != 0 {
                            if !trusted_utf8 {
                                hi = vorrq_u8(hi, vorrq_u8(v0, v1));
                            }
                            32 + unsafe { neon_first_match(m2) }
                        } else {
                            if !trusted_utf8 {
                                hi = vorrq_u8(hi, vorrq_u8(vorrq_u8(v0, v1), v2));
                            }
                            48 + unsafe { neon_first_match(m3) }
                        };
                        let pos = at + off;
                        if unsafe { *ptr.add(pos) } < 0x20 {
                            return None;
                        }
                        if !trusted_utf8 && ascii {
                            let tail_start = at + (off & !15);
                            ascii = src[tail_start..pos].iter().all(|&c| c < 0x80);
                        }
                        at = pos;
                        hit = true;
                        break;
                    }
                    if !trusted_utf8 {
                        hi = vorrq_u8(hi, vorrq_u8(vorrq_u8(v0, v1), vorrq_u8(v2, v3)));
                    }
                    at += 64;
                }
                if !hit {
                    while at + 16 <= len {
                        let v = unsafe { vld1q_u8(ptr.add(at)) };
                        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
                        if vmaxvq_u8(m) != 0 {
                            let off = unsafe { neon_first_match(m) };
                            let pos = at + off;
                            if unsafe { *ptr.add(pos) } < 0x20 {
                                return None;
                            }
                            if !trusted_utf8 && ascii && vmaxvq_u8(v) >= 0x80 {
                                ascii = src[at..pos].iter().all(|&c| c < 0x80);
                            }
                            at = pos;
                            hit = true;
                            break;
                        }
                        if !trusted_utf8 {
                            hi = vorrq_u8(hi, v);
                        }
                        at += 16;
                    }
                }
                if !hit {
                    let (step, tail_ascii) = if trusted_utf8 { (string_stop_swar(&src[at..])?, true) } else { string_stop_swar_ascii(&src[at..])? };
                    ascii &= tail_ascii;
                    at += step;
                }
            }
        } else {
            let (step, tail_ascii) = if trusted_utf8 { (string_stop_swar(&src[at..])?, true) } else { string_stop_swar_ascii(&src[at..])? };
            ascii &= tail_ascii;
            at += step;
        }

        if src[at] == b'"' {
            if !trusted_utf8 {
                ascii &= vmaxvq_u8(hi) < 0x80;
            }
            return Some((at + 1, shrink, canonical, escaped, ascii));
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
                        canonical &= lower && n < 0x20 && !matches!(n, 8 | 9 | 10 | 12 | 13);
                        at += 6;
                    }
                }
            }
            _ => return None,
        }
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
#[inline]
fn scan_string_inner_generic(src: &[u8], start: usize, trusted_utf8: bool) -> Option<(usize, usize, bool, bool, bool)> {
    let mut at = start;
    let (mut shrink, mut canonical, mut escaped, mut ascii) = (0usize, true, false, true);
    loop {
        let (step, run_ascii) = if trusted_utf8 { (string_stop(&src[at..])?, true) } else { string_stop_ascii(&src[at..])? };
        ascii &= run_ascii;
        at += step;
        if src[at] == b'"' {
            return Some((at + 1, shrink, canonical, escaped, ascii));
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
                        canonical &= lower && n < 0x20 && !matches!(n, 8 | 9 | 10 | 12 | 13);
                        at += 6;
                    }
                }
            }
            _ => return None,
        }
    }
}

/// Like [`string_stop`], and also reports whether every scanned byte before the stop is ASCII
/// (`< 0x80`), at virtually zero extra cost in the SIMD pass.
///
/// Checks the first 16 bytes inline (catching ~95% of JSON keys and short strings in ~6
/// instructions) before entering the 64-byte unrolled loop for long strings.
#[inline(always)]
pub fn string_stop_ascii(rest: &[u8]) -> Option<(usize, bool)> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if rest.len() >= 16 {
            use std::arch::aarch64::*;
            let ptr = rest.as_ptr();
            // SAFETY: `rest.len() >= 16`, NEON is guaranteed by `target_feature = "neon"`.
            unsafe {
                let v = vld1q_u8(ptr);
                let vq = vdupq_n_u8(b'"');
                let vbs = vdupq_n_u8(b'\\');
                let vsp = vdupq_n_u8(0x20);
                let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
                if vmaxvq_u8(m) != 0 {
                    let pos = neon_first_match(m);
                    if *ptr.add(pos) < 0x20 {
                        return None;
                    }
                    let is_ascii = vmaxvq_u8(v) < 0x80 || rest[..pos].iter().all(|&b| b < 0x80);
                    return Some((pos, is_ascii));
                }
                return string_stop_neon_ascii_long(rest, v);
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", not(target_feature = "neon")))]
    {
        if rest.len() >= 16 {
            return unsafe { string_stop_neon_ascii(rest) };
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if rest.len() >= 16 {
            return unsafe { string_stop_sse2_ascii(rest) };
        }
    }
    string_stop_swar_ascii(rest)
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[target_feature(enable = "neon")]
#[inline(never)]
unsafe fn string_stop_neon_ascii_long(rest: &[u8], first16: std::arch::aarch64::uint8x16_t) -> Option<(usize, bool)> {
    use std::arch::aarch64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut hi = first16;
    let mut at = 16;

    while at + 64 <= len {
        let (v0, v1, v2, v3) = unsafe { (vld1q_u8(ptr.add(at)), vld1q_u8(ptr.add(at + 16)), vld1q_u8(ptr.add(at + 32)), vld1q_u8(ptr.add(at + 48))) };

        let m0 = vorrq_u8(vorrq_u8(vceqq_u8(v0, vq), vceqq_u8(v0, vbs)), vcltq_u8(v0, vsp));
        let m1 = vorrq_u8(vorrq_u8(vceqq_u8(v1, vq), vceqq_u8(v1, vbs)), vcltq_u8(v1, vsp));
        let m2 = vorrq_u8(vorrq_u8(vceqq_u8(v2, vq), vceqq_u8(v2, vbs)), vcltq_u8(v2, vsp));
        let m3 = vorrq_u8(vorrq_u8(vceqq_u8(v3, vq), vceqq_u8(v3, vbs)), vcltq_u8(v3, vsp));

        let m01 = vorrq_u8(m0, m1);
        let m23 = vorrq_u8(m2, m3);
        if vmaxvq_u8(vorrq_u8(m01, m23)) != 0 {
            let off = if vmaxvq_u8(m0) != 0 {
                unsafe { neon_first_match(m0) }
            } else if vmaxvq_u8(m1) != 0 {
                hi = vorrq_u8(hi, v0);
                16 + unsafe { neon_first_match(m1) }
            } else if vmaxvq_u8(m2) != 0 {
                hi = vorrq_u8(hi, vorrq_u8(v0, v1));
                32 + unsafe { neon_first_match(m2) }
            } else {
                hi = vorrq_u8(hi, vorrq_u8(vorrq_u8(v0, v1), v2));
                48 + unsafe { neon_first_match(m3) }
            };
            let pos = at + off;
            if unsafe { *ptr.add(pos) } < 0x20 {
                return None;
            }
            let mut is_ascii = vmaxvq_u8(hi) < 0x80;
            if is_ascii {
                let tail_start = at + (off & !15);
                is_ascii = rest[tail_start..pos].iter().all(|&b| b < 0x80);
            }
            return Some((pos, is_ascii));
        }
        hi = vorrq_u8(hi, vorrq_u8(vorrq_u8(v0, v1), vorrq_u8(v2, v3)));
        at += 64;
    }

    while at + 16 <= len {
        let v = unsafe { vld1q_u8(ptr.add(at)) };
        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
        if vmaxvq_u8(m) != 0 {
            let off = unsafe { neon_first_match(m) };
            let pos = at + off;
            if unsafe { *ptr.add(pos) } < 0x20 {
                return None;
            }
            let is_ascii = vmaxvq_u8(hi) < 0x80 && (vmaxvq_u8(v) < 0x80 || rest[at..pos].iter().all(|&b| b < 0x80));
            return Some((pos, is_ascii));
        }
        hi = vorrq_u8(hi, v);
        at += 16;
    }

    let (off, tail_ascii) = string_stop_swar_ascii(&rest[at..])?;
    Some((at + off, vmaxvq_u8(hi) < 0x80 && tail_ascii))
}

#[cfg(all(target_arch = "aarch64", not(target_feature = "neon")))]
#[target_feature(enable = "neon")]
unsafe fn string_stop_neon_ascii(rest: &[u8]) -> Option<(usize, bool)> {
    use std::arch::aarch64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut hi = vdupq_n_u8(0);
    let mut at = 0;

    while at + 16 <= len {
        let v = unsafe { vld1q_u8(ptr.add(at)) };
        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
        if vmaxvq_u8(m) != 0 {
            let off = unsafe { neon_first_match(m) };
            let pos = at + off;
            if unsafe { *ptr.add(pos) } < 0x20 {
                return None;
            }
            let is_ascii = vmaxvq_u8(hi) < 0x80 && rest[at..pos].iter().all(|&b| b < 0x80);
            return Some((pos, is_ascii));
        }
        hi = vorrq_u8(hi, v);
        at += 16;
    }

    let (off, tail_ascii) = string_stop_swar_ascii(&rest[at..])?;
    Some((at + off, vmaxvq_u8(hi) < 0x80 && tail_ascii))
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn string_stop_sse2_ascii(rest: &[u8]) -> Option<(usize, bool)> {
    use std::arch::x86_64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = _mm_set1_epi8(b'"' as i8);
    let vbs = _mm_set1_epi8(b'\\' as i8);
    let v1f = _mm_set1_epi8(0x1f);
    let zero = _mm_setzero_si128();
    let mut hi = zero;
    let mut at = 0;

    while at + 16 <= len {
        let v = unsafe { _mm_loadu_si128(ptr.add(at) as *const __m128i) };
        let mq = _mm_cmpeq_epi8(v, vq);
        let mbs = _mm_cmpeq_epi8(v, vbs);
        let mctrl = _mm_cmpeq_epi8(_mm_subs_epu8(v, v1f), zero);
        let mask = _mm_movemask_epi8(_mm_or_si128(_mm_or_si128(mq, mbs), mctrl)) as u32;
        if mask != 0 {
            let off = mask.trailing_zeros() as usize;
            let pos = at + off;
            if unsafe { *ptr.add(pos) } < 0x20 {
                return None;
            }
            let is_ascii = _mm_movemask_epi8(hi) == 0 && rest[at..pos].iter().all(|&b| b < 0x80);
            return Some((pos, is_ascii));
        }
        hi = _mm_or_si128(hi, v);
        at += 16;
    }

    let (off, tail_ascii) = string_stop_swar_ascii(&rest[at..])?;
    Some((at + off, _mm_movemask_epi8(hi) == 0 && tail_ascii))
}

#[inline]
fn string_stop_swar_ascii(rest: &[u8]) -> Option<(usize, bool)> {
    const ONES: u64 = u64::MAX / 255;
    let mut hi = 0u64;
    let mut at = 0;
    while at + 8 <= rest.len() {
        let word = u64::from_le_bytes(rest[at..at + 8].try_into().unwrap_or_default());
        let control = word.wrapping_sub(ONES * 0x20) & !word;
        let quote = word ^ (ONES * u64::from(b'"'));
        let backslash = word ^ (ONES * u64::from(b'\\'));
        let found = (control | (quote.wrapping_sub(ONES) & !quote) | (backslash.wrapping_sub(ONES) & !backslash)) & (ONES << 7);
        if found != 0 {
            let off = (found.trailing_zeros() / 8) as usize;
            let pos = at + off;
            if rest[pos] < 0x20 {
                return None;
            }
            let is_ascii = (hi & (ONES << 7)) == 0 && rest[at..pos].iter().all(|&b| b < 0x80);
            return Some((pos, is_ascii));
        }
        hi |= word;
        at += 8;
    }
    let mut tail_ascii = (hi & (ONES << 7)) == 0;
    for (i, &b) in rest[at..].iter().enumerate() {
        if b == b'"' || b == b'\\' {
            return Some((at + i, tail_ascii));
        }
        if b < 0x20 {
            return None;
        }
        tail_ascii &= b < 0x80;
    }
    None
}

/// How many bytes of a string come before its next quote or backslash; `None` when there is none,
/// or when a control character comes first.
///
/// Single-pass SIMD on aarch64 (inline 16-byte NEON fast-path + 64-byte unrolled loop) and x86_64
/// (SSE2, 16 bytes/iter), with an 8-byte SWAR path for short runs and other architectures.
#[inline(always)]
pub fn string_stop(rest: &[u8]) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        if rest.len() >= 16 {
            use std::arch::aarch64::*;
            let ptr = rest.as_ptr();
            unsafe {
                let v = vld1q_u8(ptr);
                let vq = vdupq_n_u8(b'"');
                let vbs = vdupq_n_u8(b'\\');
                let vsp = vdupq_n_u8(0x20);
                let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
                if vmaxvq_u8(m) != 0 {
                    let pos = neon_first_match(m);
                    return (*ptr.add(pos) >= 0x20).then_some(pos);
                }
                return string_stop_neon_long(rest);
            }
        }
    }
    #[cfg(all(target_arch = "aarch64", not(target_feature = "neon")))]
    {
        if rest.len() >= 16 {
            return unsafe { string_stop_neon(rest) };
        }
    }
    #[cfg(target_arch = "x86_64")]
    {
        if rest.len() >= 16 {
            return unsafe { string_stop_sse2(rest) };
        }
    }
    string_stop_swar(rest)
}

#[cfg(target_arch = "aarch64")]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn neon_first_match(m: std::arch::aarch64::uint8x16_t) -> usize {
    use std::arch::aarch64::*;
    let nibbles = vreinterpret_u64_u8(vshrn_n_u16(vreinterpretq_u16_u8(m), 4));
    let mask = vget_lane_u64(nibbles, 0);
    (mask.trailing_zeros() >> 2) as usize
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[target_feature(enable = "neon")]
#[inline(never)]
unsafe fn string_stop_neon_long(rest: &[u8]) -> Option<usize> {
    use std::arch::aarch64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut at = 16;

    // 64 bytes per iteration: 4 independent NEON lanes saturate Apple Silicon's execution units
    // and check quotes, backslashes and control characters in a single memory pass.
    while at + 64 <= len {
        let (v0, v1, v2, v3) = unsafe { (vld1q_u8(ptr.add(at)), vld1q_u8(ptr.add(at + 16)), vld1q_u8(ptr.add(at + 32)), vld1q_u8(ptr.add(at + 48))) };

        let m0 = vorrq_u8(vorrq_u8(vceqq_u8(v0, vq), vceqq_u8(v0, vbs)), vcltq_u8(v0, vsp));
        let m1 = vorrq_u8(vorrq_u8(vceqq_u8(v1, vq), vceqq_u8(v1, vbs)), vcltq_u8(v1, vsp));
        let m2 = vorrq_u8(vorrq_u8(vceqq_u8(v2, vq), vceqq_u8(v2, vbs)), vcltq_u8(v2, vsp));
        let m3 = vorrq_u8(vorrq_u8(vceqq_u8(v3, vq), vceqq_u8(v3, vbs)), vcltq_u8(v3, vsp));

        let m01 = vorrq_u8(m0, m1);
        let m23 = vorrq_u8(m2, m3);
        if vmaxvq_u8(vorrq_u8(m01, m23)) != 0 {
            let off = if vmaxvq_u8(m0) != 0 {
                unsafe { neon_first_match(m0) }
            } else if vmaxvq_u8(m1) != 0 {
                16 + unsafe { neon_first_match(m1) }
            } else if vmaxvq_u8(m2) != 0 {
                32 + unsafe { neon_first_match(m2) }
            } else {
                48 + unsafe { neon_first_match(m3) }
            };
            let pos = at + off;
            return (unsafe { *ptr.add(pos) } >= 0x20).then_some(pos);
        }
        at += 64;
    }

    while at + 16 <= len {
        let v = unsafe { vld1q_u8(ptr.add(at)) };
        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
        if vmaxvq_u8(m) != 0 {
            let pos = at + unsafe { neon_first_match(m) };
            return (unsafe { *ptr.add(pos) } >= 0x20).then_some(pos);
        }
        at += 16;
    }

    string_stop_swar(&rest[at..]).map(|off| at + off)
}

#[cfg(all(target_arch = "aarch64", not(target_feature = "neon")))]
#[target_feature(enable = "neon")]
unsafe fn string_stop_neon(rest: &[u8]) -> Option<usize> {
    use std::arch::aarch64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut at = 0;

    while at + 16 <= len {
        let v = unsafe { vld1q_u8(ptr.add(at)) };
        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
        if vmaxvq_u8(m) != 0 {
            let pos = at + unsafe { neon_first_match(m) };
            return (unsafe { *ptr.add(pos) } >= 0x20).then_some(pos);
        }
        at += 16;
    }

    string_stop_swar(&rest[at..]).map(|off| at + off)
}

#[cfg(target_arch = "x86_64")]
#[target_feature(enable = "sse2")]
unsafe fn string_stop_sse2(rest: &[u8]) -> Option<usize> {
    use std::arch::x86_64::*;
    let len = rest.len();
    let ptr = rest.as_ptr();
    let vq = _mm_set1_epi8(b'"' as i8);
    let vbs = _mm_set1_epi8(b'\\' as i8);
    let v1f = _mm_set1_epi8(0x1f);
    let zero = _mm_setzero_si128();
    let mut at = 0;

    while at + 16 <= len {
        let v = unsafe { _mm_loadu_si128(ptr.add(at) as *const __m128i) };
        let mq = _mm_cmpeq_epi8(v, vq);
        let mbs = _mm_cmpeq_epi8(v, vbs);
        let mctrl = _mm_cmpeq_epi8(_mm_subs_epu8(v, v1f), zero);
        let mask = _mm_movemask_epi8(_mm_or_si128(_mm_or_si128(mq, mbs), mctrl)) as u32;
        if mask != 0 {
            let pos = at + mask.trailing_zeros() as usize;
            return (unsafe { *ptr.add(pos) } >= 0x20).then_some(pos);
        }
        at += 16;
    }

    string_stop_swar(&rest[at..]).map(|off| at + off)
}

#[inline]
fn string_stop_swar(rest: &[u8]) -> Option<usize> {
    const ONES: u64 = u64::MAX / 255;
    let mut at = 0;
    while at + 8 <= rest.len() {
        let word = u64::from_le_bytes(rest[at..at + 8].try_into().unwrap_or_default());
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
    for (i, &b) in rest[at..].iter().enumerate() {
        if b == b'"' || b == b'\\' {
            return Some(at + i);
        }
        if b < 0x20 {
            return None;
        }
    }
    None
}

/// Scans a JSON string starting right after its opening quote (`start`), validating all escapes and
/// control characters. Returns `(end_after_quote, decoded_byte_len, escaped, canonical)`.
#[inline]
pub fn scan_string_bytes(src: &[u8], start: usize) -> Option<(usize, usize, bool, bool)> {
    let (end, shrink, canonical, escaped, _) = scan_string_inner(src, start, true)?;
    let raw_len = (end - 1) - start;
    Some((end, raw_len - shrink, escaped, canonical))
}

/// Skips a JSON string starting right after its opening quote (`start`), validating escapes and
/// control characters without tracking decoded length or canonicality.
#[inline]
pub fn skip_string_bytes(src: &[u8], start: usize) -> Option<usize> {
    #[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
    {
        unsafe { skip_string_bytes_neon(src, start) }
    }
    #[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
    {
        skip_string_bytes_generic(src, start)
    }
}

#[cfg(all(target_arch = "aarch64", target_feature = "neon"))]
#[target_feature(enable = "neon")]
#[inline]
unsafe fn skip_string_bytes_neon(src: &[u8], start: usize) -> Option<usize> {
    use std::arch::aarch64::*;
    let len = src.len();
    let ptr = src.as_ptr();
    let vq = vdupq_n_u8(b'"');
    let vbs = vdupq_n_u8(b'\\');
    let vsp = vdupq_n_u8(0x20);
    let mut at = start;

    loop {
        if at + 16 <= len {
            let v = unsafe { vld1q_u8(ptr.add(at)) };
            let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
            if vmaxvq_u8(m) != 0 {
                let pos = at + unsafe { neon_first_match(m) };
                if unsafe { *ptr.add(pos) } < 0x20 {
                    return None;
                }
                at = pos;
            } else {
                at += 16;
                let mut hit = false;
                while at + 64 <= len {
                    let (v0, v1, v2, v3) =
                        unsafe { (vld1q_u8(ptr.add(at)), vld1q_u8(ptr.add(at + 16)), vld1q_u8(ptr.add(at + 32)), vld1q_u8(ptr.add(at + 48))) };
                    let m0 = vorrq_u8(vorrq_u8(vceqq_u8(v0, vq), vceqq_u8(v0, vbs)), vcltq_u8(v0, vsp));
                    let m1 = vorrq_u8(vorrq_u8(vceqq_u8(v1, vq), vceqq_u8(v1, vbs)), vcltq_u8(v1, vsp));
                    let m2 = vorrq_u8(vorrq_u8(vceqq_u8(v2, vq), vceqq_u8(v2, vbs)), vcltq_u8(v2, vsp));
                    let m3 = vorrq_u8(vorrq_u8(vceqq_u8(v3, vq), vceqq_u8(v3, vbs)), vcltq_u8(v3, vsp));
                    if vmaxvq_u8(vorrq_u8(vorrq_u8(m0, m1), vorrq_u8(m2, m3))) != 0 {
                        let off = if vmaxvq_u8(m0) != 0 {
                            unsafe { neon_first_match(m0) }
                        } else if vmaxvq_u8(m1) != 0 {
                            16 + unsafe { neon_first_match(m1) }
                        } else if vmaxvq_u8(m2) != 0 {
                            32 + unsafe { neon_first_match(m2) }
                        } else {
                            48 + unsafe { neon_first_match(m3) }
                        };
                        let pos = at + off;
                        if unsafe { *ptr.add(pos) } < 0x20 {
                            return None;
                        }
                        at = pos;
                        hit = true;
                        break;
                    }
                    at += 64;
                }
                if !hit {
                    while at + 16 <= len {
                        let v = unsafe { vld1q_u8(ptr.add(at)) };
                        let m = vorrq_u8(vorrq_u8(vceqq_u8(v, vq), vceqq_u8(v, vbs)), vcltq_u8(v, vsp));
                        if vmaxvq_u8(m) != 0 {
                            let pos = at + unsafe { neon_first_match(m) };
                            if unsafe { *ptr.add(pos) } < 0x20 {
                                return None;
                            }
                            at = pos;
                            hit = true;
                            break;
                        }
                        at += 16;
                    }
                }
                if !hit {
                    at += string_stop_swar(&src[at..])?;
                }
            }
        } else {
            at += string_stop_swar(&src[at..])?;
        }

        if src[at] == b'"' {
            return Some(at + 1);
        }
        match *src.get(at + 1)? {
            b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => at += 2,
            b'u' => {
                let (n, _) = hex4(src, at + 2)?;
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
                        at += 12;
                    }
                    _ => at += 6,
                }
            }
            _ => return None,
        }
    }
}

#[cfg(not(all(target_arch = "aarch64", target_feature = "neon")))]
#[inline]
fn skip_string_bytes_generic(src: &[u8], start: usize) -> Option<usize> {
    let mut at = start;
    loop {
        at += string_stop(&src[at..])?;
        if src[at] == b'"' {
            return Some(at + 1);
        }
        match *src.get(at + 1)? {
            b'"' | b'\\' | b'/' | b'b' | b'f' | b'n' | b'r' | b't' => at += 2,
            b'u' => {
                let (n, _) = hex4(src, at + 2)?;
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
                        at += 12;
                    }
                    _ => at += 6,
                }
            }
            _ => return None,
        }
    }
}

/// Skips any valid JSON value starting at `at` (no leading whitespace expected) without allocating
/// or building DOM nodes. Returns the byte index right after the value, or `None` if invalid.
pub fn skip_value(src: &[u8], at: usize) -> Option<usize> {
    skip_value_depth(src, at, 0)
}

#[inline]
pub fn skip_ws(src: &[u8], mut at: usize) -> usize {
    while let Some(b' ' | b'\n' | b'\t' | b'\r') = src.get(at) {
        at += 1;
    }
    at
}

fn skip_value_depth(src: &[u8], at: usize, depth: u8) -> Option<usize> {
    match *src.get(at)? {
        b'"' => skip_string_bytes(src, at + 1),
        b'{' => {
            if depth >= MAX_DEPTH {
                return None;
            }
            let mut i = skip_ws(src, at + 1);
            if src.get(i) == Some(&b'}') {
                return Some(i + 1);
            }
            loop {
                if src.get(i) != Some(&b'"') {
                    return None;
                }
                i = skip_string_bytes(src, i + 1)?;
                i = skip_ws(src, i);
                if src.get(i) != Some(&b':') {
                    return None;
                }
                i = skip_ws(src, i + 1);
                i = skip_value_depth(src, i, depth + 1)?;
                i = skip_ws(src, i);
                let next = *src.get(i)?;
                i += 1;
                match next {
                    b',' => i = skip_ws(src, i),
                    b'}' => return Some(i),
                    _ => return None,
                }
            }
        }
        b'[' => {
            if depth >= MAX_DEPTH {
                return None;
            }
            let mut i = skip_ws(src, at + 1);
            if src.get(i) == Some(&b']') {
                return Some(i + 1);
            }
            loop {
                i = skip_value_depth(src, i, depth + 1)?;
                i = skip_ws(src, i);
                let next = *src.get(i)?;
                i += 1;
                match next {
                    b',' => i = skip_ws(src, i),
                    b']' => return Some(i),
                    _ => return None,
                }
            }
        }
        b't' => src[at..].starts_with(b"true").then_some(at + 4),
        b'f' => src[at..].starts_with(b"false").then_some(at + 5),
        b'n' => src[at..].starts_with(b"null").then_some(at + 4),
        b'-' | b'0'..=b'9' => skip_number(src, at),
        _ => None,
    }
}

/// Validates and skips a JSON number starting at `at`.
#[inline]
pub fn skip_number(src: &[u8], mut at: usize) -> Option<usize> {
    if src.get(at) == Some(&b'-') {
        at += 1;
    }
    match *src.get(at)? {
        b'0' => at += 1,
        b'1'..=b'9' => {
            at += 1;
            while src.get(at).is_some_and(u8::is_ascii_digit) {
                at += 1;
            }
        }
        _ => return None,
    }
    if src.get(at) == Some(&b'.') {
        at += 1;
        if !src.get(at).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        at += 1;
        while src.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
    }
    if matches!(src.get(at), Some(b'e' | b'E')) {
        at += 1;
        if matches!(src.get(at), Some(b'+' | b'-')) {
            at += 1;
        }
        if !src.get(at).is_some_and(u8::is_ascii_digit) {
            return None;
        }
        at += 1;
        while src.get(at).is_some_and(u8::is_ascii_digit) {
            at += 1;
        }
    }
    Some(at)
}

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

    /// The raw 32-byte SHA-256 digest.
    pub fn finish_bytes(mut self) -> [u8; 32] {
        self.flush();
        self.sha.finalize().into()
    }
}

const HEX_LUT: [u8; 256] = {
    let mut t = [0xFFu8; 256];
    let mut i = 0;
    while i < 10 {
        t[(b'0' as usize) + i] = i as u8;
        i += 1;
    }
    let mut j = 0;
    while j < 6 {
        t[(b'a' as usize) + j] = (10 + j) as u8;
        t[(b'A' as usize) + j] = (10 + j) as u8;
        j += 1;
    }
    t
};

/// Parses a 64-character hex string into 32 raw digest bytes.
#[inline]
pub fn parse_hex32(s: &[u8]) -> Option<[u8; 32]> {
    if s.len() != 64 {
        return None;
    }
    let mut out = [0u8; 32];
    let mut bad = 0u8;
    for i in 0..32 {
        let hi = HEX_LUT[usize::from(s[i * 2])];
        let lo = HEX_LUT[usize::from(s[i * 2 + 1])];
        bad |= hi | lo;
        out[i] = (hi << 4) | lo;
    }
    (bad < 16).then_some(out)
}

/// Parses a single JSON value starting at byte offset `at` (no leading whitespace expected)
/// into `arena`, returning the value and the byte offset immediately after it.
pub fn parse_value_at<'a>(arena: &'a Arena, text: &'a str, at: usize, sort_keys: bool) -> Option<(Json<'a>, usize)> {
    let bump = &arena.0;
    let mut reader =
        Reader { src: text.as_bytes(), at, arena: bump, depth: 0, sort_keys, trusted_utf8: true, values: BumpVec::new_in(bump), fields: BumpVec::new_in(bump) };
    let v = reader.value()?;
    Some((v, reader.at))
}

/// Computes the canonical SHA-256 digest of a raw JSON value slice in a single linear pass using
/// `arena` (which is NOT reset by this call).
pub fn canonical_hash_slice(arena: &Arena, text: &str) -> Option<[u8; 32]> {
    let v = parse(arena, text)?;
    let mut hash = CanonicalHash::new();
    hash.value(v);
    Some(hash.finish_bytes())
}

/// Computes the canonical SHA-256 digest directly from a valid UTF-8 JSON value slice.
pub fn canonical_hash_raw(text: &str) -> Option<[u8; 32]> {
    let arena = Arena::new();
    canonical_hash_slice(&arena, text)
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
        Node::UnsortedObject(fields) => {
            let mut sorted: Vec<(&str, Json<'_>)> = fields.to_vec();
            sorted.sort_by(|a, b| key_cmp(a.0, b.0));
            let mut len = 0;
            for i in 0..sorted.len() {
                if i + 1 == sorted.len() || sorted[i].0 != sorted[i + 1].0 {
                    sorted[len] = sorted[i];
                    len += 1;
                }
            }
            out.put("{");
            let mut first = true;
            for (key, value) in sorted[..len].iter().filter(|(k, _)| without != Some(*k)) {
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
        Reader {
            src: text.as_bytes(),
            at: 0,
            arena: bump,
            depth: 0,
            sort_keys: true,
            trusted_utf8: true,
            values: BumpVec::new_in(bump),
            fields: BumpVec::new_in(bump),
        }
        .document()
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

    #[test]
    fn fast_rfc3339_matches_chrono() {
        for s in [
            "1970-01-01T00:00:00Z",
            "1970-01-01T00:00:00.000Z",
            "2000-02-29T23:59:59.999Z",
            "2024-02-29T12:34:56.1Z",
            "2024-02-29T12:34:56.12Z",
            "2024-02-29T12:34:56.123456Z",
            "2024-02-29T12:34:56.123456789Z",
            "2026-10-01T10:00:05.250Z",
            "2026-12-31T23:59:59Z",
            "2026-03-01T00:00:00+02:00",
            "2026-02-29T00:00:00Z",
            "1900-02-29T00:00:00Z",
            "1969-12-31T23:59:59.999Z",
            "2026-13-01T00:00:00Z",
            "not-a-date",
            "",
        ] {
            let expected = chrono::DateTime::parse_from_rfc3339(s).ok().map(|t| t.timestamp_millis());
            assert_eq!(parse_rfc3339_ms(s), expected, "{s}");
        }
    }

    #[test]
    fn simd_string_stop_matches_swar_across_lengths_and_bytes() {
        for len in 0..160 {
            let mut buf = vec![b'a'; len];
            assert_eq!(string_stop(&buf), string_stop_swar(&buf), "no stop len={len}");
            for pos in [0, 1, 7, 8, 15, 16, 31, 32, 63, 64, 65, 127, 128, len.saturating_sub(1)] {
                if pos >= len {
                    continue;
                }
                for stop in [b'"', b'\\', 0x00, 0x0a, 0x1f] {
                    buf[pos] = stop;
                    assert_eq!(string_stop(&buf), string_stop_swar(&buf), "len={len} pos={pos} stop={stop:#x}");
                    buf[pos] = b'a';
                }
            }
        }
    }

    #[test]
    fn unsorted_skip_and_raw_hash_match_parse() {
        let mut rng = Rng(0x517C_C1B7_2722_0A95);
        let mut text = String::new();
        let mut arena = Arena::new();
        for _ in 0..5_000 {
            text.clear();
            random_value(&mut rng, 0, &mut text);
            arena.reset();
            let sorted = parse(&arena, &text).unwrap();
            let unsorted = parse_unsorted(&arena, &text).unwrap();
            assert_eq!(canonical_string(unsorted), canonical_string(sorted), "{text}");
            assert_eq!(unsorted.get("a").map(canonical_string), sorted.get("a").map(canonical_string), "{text}");
            let start = skip_ws(text.as_bytes(), 0);
            let end = skip_value(text.as_bytes(), start).unwrap();
            assert_eq!(skip_ws(text.as_bytes(), end), text.len(), "skip {text}");
            let raw_h = canonical_hash_raw(&text).unwrap();
            assert_eq!(crate::hex(&raw_h), canonical_hash(sorted), "raw hash {text}");
            assert_eq!(parse_hex32(canonical_hash(sorted).as_bytes()), Some(raw_h));
            let from_bytes = parse_bytes(&arena, text.as_bytes()).unwrap();
            assert_eq!(canonical_string(from_bytes), canonical_string(sorted), "parse_bytes {text}");
        }
    }

    #[test]
    fn parse_bytes_replaces_invalid_utf8_inside_strings() {
        let mut raw = b"{\"plain\":\"ok".to_vec();
        raw.extend_from_slice(&[0xff, 0xfe]);
        raw.extend_from_slice(b"\",\"esc\":\"a\\n");
        raw.push(0x80);
        raw.extend_from_slice(b"b\"}");
        let lossy = String::from_utf8_lossy(&raw).into_owned();
        let arena = Arena::new();
        let a = parse_bytes(&arena, &raw).unwrap();
        let b = parse(&arena, &lossy).unwrap();
        assert_eq!(canonical_string(a), canonical_string(b));
        assert_eq!(str_at(a, "plain"), str_at(b, "plain"));
        assert_eq!(str_at(a, "esc"), str_at(b, "esc"));
        assert_eq!(len_at(a, "esc"), len_at(b, "esc"));
    }
}
