//! Reading agent logs, without knowing any agent: files that may be zstd- or gzip-compressed, their lines,
//! and the JSON helpers every log format needs.

use std::borrow::Cow;
use std::cell::RefCell;
use std::ffi::OsStr;
use std::fs::{File, Metadata};
use std::io::{BufRead, BufReader, Read, Seek, SeekFrom};
use std::ops::ControlFlow;
use std::path::Path;
use std::sync::mpsc::{Receiver, Sender};
use std::thread::JoinHandle;
use std::time::SystemTime;

use anyhow::{Context, Result, bail};
use serde_json::Value;
use sha2::{Digest, Sha256};

pub mod json;

/// A log file for reading, decompressed when it ends in `.zst` or `.gz`.
pub fn open(path: &Path) -> Result<Box<dyn BufRead>> {
    if is_compressed(path) {
        Ok(Box::new(BufReader::with_capacity(CHUNK, open_compressed(path)?)))
    } else {
        Ok(Box::new(BufReader::with_capacity(CHUNK, open_file(path)?)))
    }
}

/// Like [`open`], but with a small buffer (8 KiB) for callers that only read the first few lines
/// of a file, so a compressed log does not decompress a megabyte for one header line.
pub fn open_small(path: &Path) -> Result<Box<dyn BufRead>> {
    const SMALL: usize = 8 * 1024;
    if is_compressed(path) {
        let reader: Box<dyn Read> = if is_gzip(path) {
            Box::new(flate2::read::MultiGzDecoder::new(BufReader::with_capacity(SMALL, open_file(path)?)))
        } else {
            let zstd = zstd::stream::read::Decoder::with_buffer(BufReader::with_capacity(SMALL, open_file(path)?))
                .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
            Box::new(zstd)
        };
        Ok(Box::new(BufReader::with_capacity(SMALL, reader)))
    } else {
        Ok(Box::new(BufReader::with_capacity(SMALL, open_file(path)?)))
    }
}

/// How much is read from a log at once.
const CHUNK: usize = 1 << 20;

/// Compressed input read buffer size (larger than std's 8 KiB default to cut `read` syscalls).
const COMPRESSED_IN_BUF: usize = 256 * 1024;

/// How many chunks of a compressed log are decompressed ahead of the lines handed over.
const AHEAD: usize = 4;

fn is_compressed(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "zst" || e == "gz")
}

fn is_gzip(path: &Path) -> bool {
    path.extension().is_some_and(|e| e == "gz")
}

fn open_file(path: &Path) -> Result<File> {
    File::open(path).with_context(|| format!("opening {}", path.display()))
}

/// A compressed log's decoder, which reads every frame (zstd) or member (gzip) of the file one
/// after the other.
fn open_compressed(path: &Path) -> Result<Box<dyn Read + Send>> {
    if is_gzip(path) {
        return Ok(Box::new(flate2::read::MultiGzDecoder::new(BufReader::with_capacity(COMPRESSED_IN_BUF, open_file(path)?))));
    }
    let zstd = zstd::stream::read::Decoder::with_buffer(BufReader::with_capacity(COMPRESSED_IN_BUF, open_file(path)?))
        .map_err(|e| anyhow::anyhow!("{}: {e}", path.display()))?;
    Ok(Box::new(zstd))
}

thread_local! {
    /// Per-thread reusable read and cross-chunk line buffers for plain log files, avoiding
    /// 1 MiB `malloc`/`free` + page zeroing on every file opened.
    static LINE_BUFS: RefCell<(Vec<u8>, Vec<u8>)> = const { RefCell::new((Vec::new(), Vec::new())) };
}

/// Minimum compressed file size to spawn a dedicated ahead-of-time decompression thread. Smaller
/// compressed files decode inline on the caller's worker thread, avoiding thread oversubscription
/// and involuntary context switches during parallel scans across hundreds of `.zst` logs.
const AHEAD_MIN_BYTES: u64 = 16 * 1024 * 1024;

/// Calls `f` for every raw line of a JSONL file (with its trailing `\n`, except a final line
/// without one), before UTF-8 validation. Callers can filter out unwanted lines on bytes alone
/// and convert only kept lines via [`from_utf8_or_lossy`].
pub fn for_each_raw_line(path: &Path, f: impl FnMut(&[u8])) -> Result<()> {
    if is_compressed(path) {
        let spawn_ahead = std::fs::metadata(path).is_ok_and(|m| m.len() >= AHEAD_MIN_BYTES);
        if spawn_ahead { read_compressed_raw(path, Ahead::spawn(open_compressed(path)?), f) } else { read_stream_raw(open_compressed(path)?, f) }
    } else {
        read_stream_raw(open_file(path)?, f)
    }
}

fn read_stream_raw(mut reader: impl Read, mut f: impl FnMut(&[u8])) -> Result<()> {
    LINE_BUFS.with(|cell| -> Result<()> {
        let mut bufs = cell.borrow_mut();
        let (buf, held) = &mut *bufs;
        if buf.len() < CHUNK {
            buf.resize(CHUNK, 0);
        }
        held.clear();
        let res = (|| -> std::io::Result<()> {
            loop {
                let n = match reader.read(buf) {
                    Ok(0) => {
                        if !held.is_empty() {
                            f(held);
                        }
                        return Ok(());
                    }
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => return Err(e),
                };
                let chunk = &buf[..n];
                let mut at = 0;
                for newline in memchr::memchr_iter(b'\n', chunk) {
                    let line = &chunk[at..=newline];
                    if held.is_empty() {
                        f(line);
                    } else {
                        held.extend_from_slice(line);
                        f(held);
                        held.clear();
                    }
                    at = newline + 1;
                }
                held.extend_from_slice(&chunk[at..]);
            }
        })();
        if held.capacity() > CHUNK {
            *held = Vec::new();
        } else {
            held.clear();
        }
        Ok(res?)
    })
}

/// Calls `f` for every line of a JSONL file, tolerating invalid UTF-8. A compressed file is
/// decompressed on a thread of its own, a few chunks ahead, so that its lines are handled while
/// the next ones are decompressed; the lines and any error are the same as `open` gives.
pub fn for_each_line(path: &Path, mut f: impl FnMut(&str)) -> Result<()> {
    for_each_raw_line(path, |line| hand_text(line, &mut f))
}

/// The lines of a compressed log from the thread that decompresses it ahead, or, when the system
/// refused that thread (a low limit on processes, say), read on this thread as `open` reads it.
fn read_compressed_raw(path: &Path, ahead: std::io::Result<Ahead>, f: impl FnMut(&[u8])) -> Result<()> {
    match ahead {
        Ok(ahead) => Ok(raw_lines(ahead, f)?),
        Err(_) => Ok(raw_lines(open(path)?, f)?),
    }
}

#[cfg(test)]
fn read_compressed(path: &Path, ahead: std::io::Result<Ahead>, mut f: impl FnMut(&str)) -> Result<()> {
    read_compressed_raw(path, ahead, |line| hand_text(line, &mut f))
}

/// The prefix of the names of the threads the log readers start to help the thread that reads:
/// the read-ahead thread here, and the threads of a source that reads logs side by side (Codex's
/// `read_threads` in `sources/codex/src/lib.rs`). A panic on one of them comes back to the thread
/// that started it, as an error here and as the same panic there, so the panic hook of the
/// browser's screen keeps it silent: `install_hook` in `crates/tokprof-browse/src/contain.rs`
/// matches the same prefix, from a copy of its own.
pub const HELPER_THREAD: &str = "tokprof-helper-";

/// A reader's chunks, read on a thread of its own: the bytes it gave, then the error it stopped
/// with, if any. The thread reads as `open`'s buffer does, a chunk's worth at a time, so that the
/// reader gives the same bytes before an error. It stops when the reader ends or fails, or when
/// nothing reads from it any more: an `Ahead` dropped early waits for nothing, and the thread's
/// next send fails. The chunks' buffers go back to it to be filled again. A thread that panics
/// closes the channel too; that is an error, not the end of the log.
struct Ahead {
    chunks: Receiver<std::io::Result<(Vec<u8>, usize)>>,
    spare: Sender<Vec<u8>>,
    /// The thread, joined once the channel closes to tell an end from a panic.
    thread: Option<JoinHandle<()>>,
    /// The chunk being handed over, its length, and how much of it was.
    chunk: Vec<u8>,
    len: usize,
    at: usize,
}

impl Ahead {
    /// Starts the thread, named with `HELPER_THREAD`; the error is the system's refusal.
    fn spawn(mut reader: impl Read + Send + 'static) -> std::io::Result<Ahead> {
        let (send, chunks) = std::sync::mpsc::sync_channel(AHEAD);
        let (spare, spares) = std::sync::mpsc::channel::<Vec<u8>>();
        let thread = std::thread::Builder::new().name(format!("{HELPER_THREAD}decompress")).spawn(move || {
            loop {
                let mut chunk = spares.try_recv().unwrap_or_else(|_| vec![0u8; CHUNK]);
                let read = match reader.read(&mut chunk) {
                    Ok(0) => return,
                    Ok(n) => Ok((chunk, n)),
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(e) => Err(e),
                };
                let failed = read.is_err();
                if send.send(read).is_err() || failed {
                    return;
                }
            }
        })?;
        Ok(Ahead { chunks, spare, thread: Some(thread), chunk: Vec::new(), len: 0, at: 0 })
    }
}

impl Read for Ahead {
    fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
        let held = self.fill_buf()?;
        let n = held.len().min(out.len());
        out[..n].copy_from_slice(&held[..n]);
        self.consume(n);
        Ok(n)
    }
}

impl BufRead for Ahead {
    fn fill_buf(&mut self) -> std::io::Result<&[u8]> {
        if self.at == self.len {
            let done = std::mem::take(&mut self.chunk);
            (self.len, self.at) = (0, 0);
            if !done.is_empty() {
                let _ = self.spare.send(done);
            }
            match self.chunks.recv() {
                Ok(read) => (self.chunk, self.len) = read?,
                // A closed channel: the thread is done, and the reader ended unless it panicked.
                Err(_) => {
                    if let Some(Err(panic)) = self.thread.take().map(JoinHandle::join) {
                        return Err(stopped(panic.as_ref()));
                    }
                }
            }
        }
        Ok(&self.chunk[self.at..self.len])
    }

    fn consume(&mut self, n: usize) {
        self.at = (self.at + n).min(self.len);
    }
}

/// The error of a decompression whose thread panicked, with the panic's text when it has one.
fn stopped(panic: &(dyn std::any::Any + Send)) -> std::io::Error {
    let text = panic.downcast_ref::<&str>().copied().or_else(|| panic.downcast_ref::<String>().map(String::as_str));
    std::io::Error::other(match text {
        Some(text) => format!("the decompression stopped: {text}"),
        None => "the decompression stopped".to_string(),
    })
}

#[cfg(test)]
fn lines(reader: impl BufRead, mut f: impl FnMut(&str)) -> Result<()> {
    Ok(raw_lines(reader, |line| hand_text(line, &mut f))?)
}

/// Calls `f` for every line of a reader, with its newline, and then for what follows the last
/// newline, if anything. A line that lies in one of the reader's chunks is handed over where it
/// lies; only a line that crosses chunks is put together first. The newlines are found with the
/// SIMD instructions of the processor, with a scalar fallback. After an error of the reader, the
/// line it broke is not handed over.
fn raw_lines(mut reader: impl BufRead, mut f: impl FnMut(&[u8])) -> std::io::Result<()> {
    // The start of a line whose end is in a later chunk.
    let mut held: Vec<u8> = Vec::new();
    loop {
        let chunk = match reader.fill_buf() {
            Ok(chunk) => chunk,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(e),
        };
        if chunk.is_empty() {
            if !held.is_empty() {
                f(&held);
            }
            return Ok(());
        }
        let mut at = 0;
        for newline in memchr::memchr_iter(b'\n', chunk) {
            let line = &chunk[at..=newline];
            if held.is_empty() {
                f(line);
            } else {
                held.extend_from_slice(line);
                f(&held);
                held.clear();
            }
            at = newline + 1;
        }
        held.extend_from_slice(&chunk[at..]);
        let read = chunk.len();
        reader.consume(read);
    }
}

/// Converts a raw line slice to UTF-8 using SIMD validation, falling back to lossy replacement
/// only when invalid UTF-8 bytes are present.
#[inline]
pub fn from_utf8_or_lossy(line: &[u8]) -> Cow<'_, str> {
    match simdutf8::basic::from_utf8(line) {
        Ok(s) => Cow::Borrowed(s),
        Err(_) => String::from_utf8_lossy(line),
    }
}

/// Hands a line over as text, with what is not UTF-8 in it replaced. Whether it is UTF-8 is
/// checked with the SIMD instructions of the processor, and as the standard library does without
/// them.
#[inline]
pub fn hand_text(line: &[u8], f: &mut impl FnMut(&str)) {
    match simdutf8::basic::from_utf8(line) {
        Ok(s) => f(s),
        Err(_) => f(&String::from_utf8_lossy(line)),
    }
}

/// What `for_each_line_from` read.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ReadOn {
    /// The byte after the newline of the last line handed over: where the next read goes on.
    pub end: u64,
    /// Up to `CHECK` bytes before `end`, which the next read checks the file still holds.
    pub check: Vec<u8>,
    /// The file goes on after `end` with a last line without a newline that is a whole JSON
    /// value: `for_each_line` would hand it over, and a reader that goes on from `end` misses it.
    pub open: bool,
}

/// How many bytes before where a read stopped the next read checks.
pub const CHECK: usize = 256;

/// Calls `f` for the lines of a plain JSONL file from byte `from` on that end with a newline,
/// as `for_each_line` hands them over, for a reader that follows a file as it grows. `from` is
/// where an earlier read ended, and `check` the bytes before it that the read returned; `None`
/// means the file no longer holds them there, as after it was written anew, or that it is
/// compressed and cannot be read from the middle. A last line without a newline is left for the
/// next read.
pub fn for_each_line_from(path: &Path, from: u64, check: &[u8], mut f: impl FnMut(&str)) -> Result<Option<ReadOn>> {
    if is_compressed(path) {
        return Ok(None);
    }
    let Some(start) = from.checked_sub(check.len() as u64) else { return Ok(None) };
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    file.seek(SeekFrom::Start(start))?;
    let mut held = vec![0u8; check.len()];
    if file.read_exact(&mut held).is_err() || held != check {
        return Ok(None);
    }
    let reader = BufReader::with_capacity(1 << 20, file);
    let mut end = from;
    // The bytes before `end`, for the next check.
    let mut last = check.to_vec();
    let mut open = false;
    raw_lines(reader, |line| {
        if line.last() != Some(&b'\n') {
            // What follows the last newline: the last thing handed over.
            open = serde_json::from_str::<Value>(&String::from_utf8_lossy(line)).is_ok();
            return;
        }
        end += line.len() as u64;
        last.extend_from_slice(&line[line.len().saturating_sub(CHECK)..]);
        last.drain(..last.len().saturating_sub(CHECK));
        hand_text(line, &mut f);
    })?;
    Ok(Some(ReadOn { end, check: last, open }))
}

/// Calls `f` for the lines of a plain JSONL file from the last to the first, without their
/// newlines, until `f` breaks. It reads blocks from the end of the file, so finding something
/// near the end costs no more than reading that far back. Empty lines are skipped, a last line
/// still being written is handed over like the others, and invalid UTF-8 is replaced. A
/// compressed file cannot be read this way.
pub fn for_each_line_back(path: &Path, f: impl FnMut(&str) -> ControlFlow<()>) -> Result<()> {
    lines_back(path, 64 * 1024, f)
}

fn lines_back(path: &Path, mut block: u64, mut f: impl FnMut(&str) -> ControlFlow<()>) -> Result<()> {
    if is_compressed(path) {
        bail!("{} is compressed and cannot be read from its end", path.display());
    }
    let mut file = File::open(path).with_context(|| format!("opening {}", path.display()))?;
    let mut pos = file.metadata()?.len();
    // The start of a line whose end is in the blocks already read.
    let mut carry: Vec<u8> = Vec::new();
    while pos > 0 {
        let start = pos.saturating_sub(block);
        let mut buf = vec![0u8; (pos - start) as usize];
        file.seek(SeekFrom::Start(start))?;
        file.read_exact(&mut buf).with_context(|| format!("reading {}", path.display()))?;
        buf.extend_from_slice(&carry);
        let mut end = buf.len();
        while let Some(nl) = buf[..end].iter().rposition(|&b| b == b'\n') {
            if hand_over(&buf[nl + 1..end], &mut f).is_break() {
                return Ok(());
            }
            end = nl;
        }
        if end == buf.len() {
            // A line longer than a block: read more at once, so that a long line costs no more
            // than twice its length.
            block = block.saturating_mul(2);
        }
        buf.truncate(end);
        carry = buf;
        pos = start;
    }
    let _ = hand_over(&carry, &mut f);
    Ok(())
}

fn hand_over(line: &[u8], f: &mut impl FnMut(&str) -> ControlFlow<()>) -> ControlFlow<()> {
    if line.is_empty() {
        return ControlFlow::Continue(());
    }
    match std::str::from_utf8(line) {
        Ok(s) => f(s),
        Err(_) => f(&String::from_utf8_lossy(line)),
    }
}

/// A text to look for in many lines, such as the name of a field that tells whether a line is
/// worth reading. The search uses the SIMD instructions of the processor, with a scalar fallback.
pub struct Needle(memchr::memmem::Finder<'static>);

impl Needle {
    pub fn new(text: &'static str) -> Needle {
        Needle(memchr::memmem::Finder::new(text))
    }

    /// Whether the line holds the text.
    #[inline]
    pub fn is_in(&self, line: &str) -> bool {
        self.0.find(line.as_bytes()).is_some()
    }

    /// Whether raw bytes hold the text.
    #[inline]
    pub fn is_in_bytes(&self, line: &[u8]) -> bool {
        self.0.find(line).is_some()
    }

    /// First match index in raw bytes, if any.
    #[inline]
    pub fn find_bytes(&self, line: &[u8]) -> Option<usize> {
        self.0.find(line)
    }

    /// Whether the line holds the text right before one of `ends`.
    #[inline]
    pub fn is_before(&self, line: &str, ends: &[&str]) -> bool {
        let rest = |at: usize| &line.as_bytes()[at + self.0.needle().len()..];
        self.0.find_iter(line.as_bytes()).any(|at| ends.iter().any(|end| rest(at).starts_with(end.as_bytes())))
    }

    /// Whether raw bytes hold the text right before one of `ends`.
    #[inline]
    pub fn is_before_bytes(&self, line: &[u8], ends: &[&[u8]]) -> bool {
        let nlen = self.0.needle().len();
        self.0.find_iter(line).any(|at| {
            let rest = &line[at + nlen..];
            ends.iter().any(|end| rest.starts_with(end))
        })
    }
}

pub fn parse_ts_ms(v: Option<&Value>) -> Option<i64> {
    match v? {
        Value::String(s) => json::parse_rfc3339_ms(s),
        Value::Number(n) => n.as_i64().map(|t| if t < 100_000_000_000 { t * 1000 } else { t }),
        _ => None,
    }
}

pub fn u64_at(v: &Value, key: &str) -> u64 {
    v.get(key).and_then(Value::as_u64).unwrap_or(0)
}

pub fn str_at<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
    v.get(key).and_then(Value::as_str)
}

/// SHA-256 of the canonical JSON form (sorted keys, no whitespace, UTF-8), as agents that
/// address messages by content hash compute it.
pub fn canonical_hash(v: &Value) -> String {
    let mut out = Vec::with_capacity(4096);
    write_canonical(v, &mut out);
    hex(&Sha256::digest(&out))
}

/// The bytes as lowercase hex digits.
fn hex(bytes: &[u8]) -> String {
    const DIGITS: &[u8; 16] = b"0123456789abcdef";
    let mut out = String::with_capacity(bytes.len() * 2);
    for &b in bytes {
        out.push(DIGITS[(b >> 4) as usize] as char);
        out.push(DIGITS[(b & 15) as usize] as char);
    }
    out
}

pub fn canonical_string(v: &Value) -> String {
    let mut out = Vec::new();
    write_canonical(v, &mut out);
    String::from_utf8(out).unwrap_or_default()
}

fn write_canonical(v: &Value, out: &mut Vec<u8>) {
    match v {
        Value::Object(map) => {
            let mut keys: Vec<&String> = map.keys().collect();
            keys.sort();
            out.push(b'{');
            for (i, k) in keys.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                serde_json::to_writer(&mut *out, k).expect("writing to a Vec cannot fail");
                out.push(b':');
                write_canonical(&map[k.as_str()], out);
            }
            out.push(b'}');
        }
        Value::Array(items) => {
            out.push(b'[');
            for (i, item) in items.iter().enumerate() {
                if i > 0 {
                    out.push(b',');
                }
                write_canonical(item, out);
            }
            out.push(b']');
        }
        scalar => serde_json::to_writer(&mut *out, scalar).expect("writing to a Vec cannot fail"),
    }
}

/// JSON length of a value, used as a size estimate for structured content.
pub fn json_len(v: &Value) -> u64 {
    match v {
        Value::Null => 0,
        Value::String(s) => s.len() as u64,
        other => serde_json::to_string(other).map_or(0, |s| s.len() as u64),
    }
}

/// Calls `f` for every file under `dir`, at any depth, with its metadata. A directory that cannot
/// be read adds nothing.
pub fn walk(dir: &Path, f: &mut dyn FnMut(&Path, &Metadata)) {
    walk_matching(dir, &|_| true, f);
}

/// Like [`walk`], but checks `want(file_name)` before calling `metadata()` on files, avoiding
/// `fstatat` syscalls on directories and non-matching files where the OS reports `d_type` in
/// directory entries. Symlinks fall back to `metadata()` to preserve symlink-following semantics.
pub fn walk_matching(dir: &Path, want: &dyn Fn(&OsStr) -> bool, f: &mut dyn FnMut(&Path, &Metadata)) {
    let Ok(entries) = std::fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else { continue };
        if ft.is_dir() {
            walk_matching(&entry.path(), want, f);
        } else if ft.is_file() {
            if want(&entry.file_name())
                && let Ok(meta) = entry.metadata()
            {
                f(&entry.path(), &meta);
            }
        } else if ft.is_symlink() {
            let Ok(meta) = entry.metadata() else { continue };
            let path = entry.path();
            if meta.is_dir() {
                walk_matching(&path, want, f);
            } else if meta.is_file() && want(&entry.file_name()) {
                f(&path, &meta);
            }
        }
    }
}

/// When a file was last modified, in epoch nanoseconds so that files written within one
/// millisecond keep their order, and when it was created, in epoch ms. A file system that keeps no
/// modification time gives 0, and one that keeps no creation time gives `None`.
pub fn file_times(meta: &Metadata) -> (i128, Option<i64>) {
    let since_epoch = |t: SystemTime| t.duration_since(SystemTime::UNIX_EPOCH).unwrap_or_default();
    (since_epoch(meta.modified().unwrap_or(SystemTime::UNIX_EPOCH)).as_nanos() as i128, meta.created().ok().map(|t| since_epoch(t).as_millis() as i64))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    /// The lines `lines_back` hands over for a file with this content, read in blocks of `block`
    /// bytes, stopping after `take` lines.
    fn back(name: &str, content: &[u8], block: u64, take: usize) -> Vec<String> {
        let path = std::env::temp_dir().join(format!("tokprof-logio-{}-{name}.jsonl", std::process::id()));
        std::fs::write(&path, content).unwrap();
        let mut out = Vec::new();
        lines_back(&path, block, |line| {
            out.push(line.to_string());
            if out.len() == take { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .unwrap();
        std::fs::remove_file(&path).ok();
        out
    }

    #[test]
    fn lines_from_the_end() {
        assert_eq!(back("cross", b"a\nbb\nccc\n", 4, 99), ["ccc", "bb", "a"], "lines that cross block boundaries");
        assert_eq!(back("open", b"a\nb", 64, 99), ["b", "a"], "a last line without a newline");
        assert!(back("empty", b"", 4, 99).is_empty(), "an empty file");
        let long = format!("x\n{}\nz\n", "y".repeat(100));
        assert_eq!(back("long", long.as_bytes(), 8, 99), ["z".to_string(), "y".repeat(100), "x".to_string()], "a line longer than a block");
        assert_eq!(back("gaps", b"a\n\n\nb\n", 3, 99), ["b", "a"], "empty lines are skipped");
        assert_eq!(back("stop", b"a\nb\nc\n", 2, 1), ["c"], "it stops when told to");
        assert_eq!(back("utf8", "é\nя\n".as_bytes(), 2, 99), ["я", "é"], "a block may split a character");
    }

    #[test]
    fn a_growing_file_is_read_on_from_where_a_read_stopped() {
        let path = std::env::temp_dir().join(format!("tokprof-logio-{}-on.jsonl", std::process::id()));
        let read = |from: u64, check: &[u8]| {
            let mut lines = Vec::new();
            let on = for_each_line_from(&path, from, check, |l| lines.push(l.to_string())).unwrap();
            (lines, on)
        };
        std::fs::write(&path, "{\"a\":1}\n{\"b\":").unwrap();
        let (lines, on) = read(0, b"");
        let on = on.unwrap();
        assert_eq!(
            (lines, on.end, on.check.as_slice(), on.open),
            (vec!["{\"a\":1}\n".to_string()], 8, b"{\"a\":1}\n".as_slice(), false),
            "a line being written is left"
        );

        std::fs::write(&path, "{\"a\":1}\n{\"b\":2}\n{\"c\":3}").unwrap();
        let (lines, next) = read(on.end, &on.check);
        let next = next.unwrap();
        assert_eq!((lines, next.end, next.open), (vec!["{\"b\":2}\n".to_string()], 16, true), "a whole value without a newline is named");

        std::fs::write(&path, "{\"x\":1}\n{\"b\":2}\n{\"c\":3}\n").unwrap();
        assert_eq!(read(on.end, &on.check).1, None, "a file written anew");
        assert_eq!(read(99, b"").1.map(|r| r.end), Some(99), "nothing past the end");
        assert_eq!(for_each_line_from(Path::new("/x/rollout-1.jsonl.zst"), 0, b"", |_| {}).unwrap(), None, "compressed");

        let long = format!("{{\"y\":\"{}\"}}\n", "y".repeat(1000));
        std::fs::write(&path, &long).unwrap();
        let on = read(0, b"").1.unwrap();
        assert_eq!((on.end as usize, on.check.len()), (long.len(), CHECK), "the check keeps the last bytes");
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn compressed_logs_are_not_read_from_the_end() {
        let error = for_each_line_back(Path::new("/x/rollout-1.jsonl.zst"), |_| ControlFlow::Continue(())).unwrap_err();
        assert!(error.to_string().contains("compressed"), "{error}");
    }

    /// The lines a read hands over, and the error it ends with.
    fn read_all(read: impl FnOnce(&mut dyn FnMut(&str)) -> Result<()>) -> (Vec<String>, Option<String>) {
        let mut lines = Vec::new();
        let end = read(&mut |l| lines.push(l.to_string()));
        (lines, end.err().map(|e| format!("{e:#}")))
    }

    #[test]
    fn a_compressed_log_decompressed_ahead_gives_the_lines_and_the_error_a_plain_read_does() {
        // Lines of many sizes over several chunks, the last one without a newline.
        let mut text = String::new();
        for i in 0..40_000 {
            text.push_str(&format!("{{\"n\":{i},\"pad\":\"{}\"}}\n", "x".repeat(i % 300)));
        }
        text.push_str("{\"last\":true}");
        assert!(text.len() > 3 * CHUNK);
        let packed = zstd::encode_all(text.as_bytes(), 1).unwrap();
        let dir = std::env::temp_dir().join(format!("tokprof-logio-ahead-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let whole = dir.join("rollout-whole.jsonl.zst");
        let cut = dir.join("rollout-cut.jsonl.zst");
        std::fs::write(&whole, &packed).unwrap();
        std::fs::write(&cut, &packed[..packed.len() * 3 / 5]).unwrap();

        let ahead = read_all(|f| for_each_line(&whole, f));
        assert_eq!(ahead, read_all(|f| lines(open(&whole)?, f)));
        assert_eq!(ahead.0.len(), 40_001);
        assert_eq!(ahead.0.concat(), text);

        // A log cut short: the same lines before the same error.
        let ahead = read_all(|f| for_each_line(&cut, f));
        assert!(ahead.1.is_some() && !ahead.0.is_empty(), "{:?}", ahead.1);
        assert_eq!(ahead, read_all(|f| lines(open(&cut)?, f)));

        // A refused thread: the log is read on the caller's thread, to the same lines and error.
        let refused = || Err(std::io::Error::other("refused"));
        assert_eq!(read_all(|f| read_compressed(&whole, refused(), f)), read_all(|f| lines(open(&whole)?, f)));
        assert_eq!(read_all(|f| read_compressed(&cut, refused(), f)), ahead);

        // A file that is no zstd frame fails as it opens.
        let junk = dir.join("rollout-junk.jsonl.zst");
        std::fs::write(&junk, b"not zstd").unwrap();
        assert_eq!(read_all(|f| for_each_line(&junk, f)), read_all(|f| lines(open(&junk)?, f)));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_compressed_log_of_several_frames_is_read_to_the_end() {
        // Frames written one after the other, as a writer that flushes a frame at a time leaves them.
        let mut packed = Vec::new();
        for frame in ["{\"a\":1}\n{\"b\":", "2}\n", "", "{\"c\":3}\n"] {
            packed.extend(zstd::encode_all(frame.as_bytes(), 1).unwrap());
        }
        let path = std::env::temp_dir().join(format!("tokprof-logio-{}-frames.jsonl.zst", std::process::id()));
        std::fs::write(&path, &packed).unwrap();
        let ahead = read_all(|f| for_each_line(&path, f));
        assert_eq!(ahead, read_all(|f| lines(open(&path)?, f)));
        assert_eq!(ahead, (vec!["{\"a\":1}\n".to_string(), "{\"b\":2}\n".to_string(), "{\"c\":3}\n".to_string()], None));
        std::fs::remove_file(&path).ok();
    }

    #[test]
    fn a_gzip_log_of_several_members_is_read_to_the_end() {
        use std::io::Write;
        let member = |text: &str| {
            let mut e = flate2::write::GzEncoder::new(Vec::new(), flate2::Compression::fast());
            e.write_all(text.as_bytes()).unwrap();
            e.finish().unwrap()
        };
        let mut packed = member("data: {\"a\":1}\n\ndata: {\"b\":");
        packed.extend(member("2}\n"));
        let dir = std::env::temp_dir().join(format!("tokprof-logio-{}-gzip", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("s.sse.gz");
        std::fs::write(&path, &packed).unwrap();
        let ahead = read_all(|f| for_each_line(&path, f));
        assert_eq!(ahead, read_all(|f| lines(open(&path)?, f)));
        assert_eq!(ahead, (vec!["data: {\"a\":1}\n".to_string(), "\n".to_string(), "data: {\"b\":2}\n".to_string()], None));
        assert_eq!(for_each_line_from(&path, 0, b"", |_| {}).unwrap(), None, "a gzip log is not read on");
        assert!(for_each_line_back(&path, |_| ControlFlow::Continue(())).is_err(), "nor from its end");
        // A file that is no gzip fails while it is read, as a plain read does.
        let junk = dir.join("junk.sse.gz");
        std::fs::write(&junk, b"not gzip").unwrap();
        let (_, error) = read_all(|f| for_each_line(&junk, f));
        assert!(error.is_some());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// Gives its bytes a few at a time, then panics, or gives them without end; it says when it
    /// is dropped.
    struct Feed {
        bytes: Vec<u8>,
        at: usize,
        endless: bool,
        dropped: std::sync::Arc<std::sync::atomic::AtomicBool>,
    }

    impl Read for Feed {
        fn read(&mut self, out: &mut [u8]) -> std::io::Result<usize> {
            if self.endless {
                out.fill(b'\n');
                return Ok(out.len());
            }
            if self.at == self.bytes.len() {
                panic!("damaged frame");
            }
            let n = 3.min(self.bytes.len() - self.at).min(out.len());
            out[..n].copy_from_slice(&self.bytes[self.at..self.at + n]);
            self.at += n;
            Ok(n)
        }
    }

    impl Drop for Feed {
        fn drop(&mut self) {
            self.dropped.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    fn feed(bytes: &[u8], endless: bool) -> (Feed, std::sync::Arc<std::sync::atomic::AtomicBool>) {
        let dropped = std::sync::Arc::default();
        (Feed { bytes: bytes.to_vec(), at: 0, endless, dropped: std::sync::Arc::clone(&dropped) }, dropped)
    }

    #[test]
    fn a_decompression_that_panics_is_an_error_after_the_lines_before_it() {
        let (reader, _) = feed(b"{\"a\":1}\n{\"b\":2}\n{\"c\"", false);
        let (lines_read, error) = read_all(|f| lines(Ahead::spawn(reader).unwrap(), f));
        assert_eq!(lines_read, ["{\"a\":1}\n", "{\"b\":2}\n"]);
        assert_eq!(error.as_deref(), Some("the decompression stopped: damaged frame"));
    }

    #[test]
    fn an_ahead_dropped_early_leaves_no_thread_behind() {
        let (reader, dropped) = feed(b"", true);
        let mut ahead = Ahead::spawn(reader).unwrap();
        assert!(!ahead.fill_buf().unwrap().is_empty());
        // The thread is filling a full channel without end; dropping the reader must not wait.
        let started = std::time::Instant::now();
        drop(ahead);
        assert!(started.elapsed() < std::time::Duration::from_secs(1));
        while !dropped.load(std::sync::atomic::Ordering::SeqCst) {
            assert!(started.elapsed() < std::time::Duration::from_secs(10), "the thread is still running");
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }

    #[test]
    fn canonical_form_sorts_keys_and_keeps_unicode() {
        let v = json!({"role": "user", "content": [{"type": "text", "text": "привет \"x\"\n"}]});
        assert_eq!(canonical_string(&v), r#"{"content":[{"text":"привет \"x\"\n","type":"text"}],"role":"user"}"#);
    }
}
