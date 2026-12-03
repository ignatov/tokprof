//! Reading many logs at once, in parallel, into whatever a command collects.

use anyhow::{Result, bail};
use rayon::prelude::*;

use crate::catalog::Catalog;
use crate::model::Session;
use crate::query::Query;
use crate::source::SessionRef;

/// What to do with a log that cannot be opened, read or decompressed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum OnUnreadable {
    /// Leave it out and report it in `ScanStats`.
    Skip,
    /// Fail the scan with its error.
    Fail,
}

/// What a scan read.
#[derive(Clone, Debug, Default)]
pub struct ScanStats {
    /// The logs that could not be read, as `<path>: <error>`, in no particular order.
    pub unreadable: Vec<String>,
}

/// The logs a report reads: every log of the agents the query names, largest first, that the
/// session filter holds; a session's subagent logs go with it.
pub fn report_logs(catalog: &Catalog, query: &Query) -> Vec<SessionRef> {
    let mut files = catalog.discover(&query.agents);
    files.retain(|f| query.holds(f));
    files
}

/// Parses each log in parallel, keeps the sessions the query accepts, and folds them into a `T`
/// per thread, which `merge` then joins. Logs are taken largest first, as `Catalog::discover`
/// gives them, so that the parse does not end on one huge file.
pub fn scan<T: Send>(
    catalog: &Catalog,
    files: &[SessionRef],
    query: &Query,
    on_unreadable: OnUnreadable,
    init: impl Fn() -> T + Sync + Send,
    fold: impl Fn(&mut T, &Session, &SessionRef) + Sync + Send,
    merge: impl Fn(T, T) -> T + Sync + Send,
) -> Result<(T, ScanStats)> {
    scan_counted(catalog, files, query, on_unreadable, init, fold, merge, || {})
}

/// How many logs, the largest, each start on a worker of their own.
const AT_ONCE: usize = 64;

/// Reads each of `logs` and gives what the reads give, the last log first, with what `rest` gives
/// before them. Each read starts as soon as a worker is free, in the order of the logs. Rayon's
/// parallel iterator starts the first logs of a list, which are the largest, on one worker, one
/// after another, so the second largest log would wait for the largest, and a scan would end
/// later than its largest logs need. The reads are not joined here: joined as they nest, each log
/// would take in all that the logs after it gave, which moves that once for every log.
fn each_at_once<R: Send>(logs: &[SessionRef], read: &(impl Fn(&SessionRef) -> R + Sync), rest: impl FnOnce() -> R + Send) -> Vec<R> {
    let Some((first, others)) = logs.split_first() else {
        let mut read = Vec::with_capacity(AT_ONCE + 1);
        read.push(rest());
        return read;
    };
    let (a, mut after) = rayon::join(|| read(first), || each_at_once(others, read, rest));
    after.push(a);
    after
}

/// `scan`, calling `on_log` after each log is read, whether it was kept or not, so that a screen
/// can count them.
#[allow(clippy::too_many_arguments)]
pub fn scan_counted<T: Send>(
    catalog: &Catalog,
    files: &[SessionRef],
    query: &Query,
    on_unreadable: OnUnreadable,
    init: impl Fn() -> T + Sync + Send,
    fold: impl Fn(&mut T, &Session, &SessionRef) + Sync + Send,
    merge: impl Fn(T, T) -> T + Sync + Send,
    on_log: impl Fn() + Sync + Send,
) -> Result<(T, ScanStats)> {
    let read = |f: &SessionRef| {
        let mut t = init();
        let mut unreadable = Vec::new();
        match catalog.parse(f) {
            Ok(s) if query.accepts(&s, f) => fold(&mut t, &s, f),
            Ok(_) => {}
            Err(e) => unreadable.push(format!("{}: {e:#}", f.path().display())),
        }
        on_log();
        (t, unreadable)
    };
    let join = |(a, mut ua): (T, Vec<String>), (b, ub): (T, Vec<String>)| {
        ua.extend(ub);
        (merge(a, b), ua)
    };
    let (largest, others) = files.split_at(files.len().min(AT_ONCE));
    // One log per job: rayon would otherwise hand each worker a run of neighbouring logs.
    let read_last_first = each_at_once(largest, &read, || others.par_iter().with_max_len(1).map(&read).reduce(|| (init(), Vec::new()), &join));
    // Joined in the order of the logs, each into what the logs before it gave: a `merge` that
    // moves its second value into its first, as those of the commands do, moves each once.
    let (value, unreadable) = read_last_first.into_iter().rev().reduce(&join).unwrap_or_else(|| (init(), Vec::new()));
    if on_unreadable == OnUnreadable::Fail
        && let Some(first) = unreadable.first()
    {
        bail!("{first}");
    }
    Ok((value, ScanStats { unreadable }))
}
