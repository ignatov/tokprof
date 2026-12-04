//! Reading many logs at once, in parallel, into whatever a command collects.

use std::sync::atomic::{AtomicUsize, Ordering};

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

/// Estimated read work of a log for scheduling largest-first across workers: compressed logs
/// expand several-fold and are bound by single-stream decompression, so they start first.
fn schedule_weight(s: &SessionRef) -> u64 {
    let compressed = s.path().extension().is_some_and(|e| e == "zst" || e == "gz");
    if compressed { s.size.saturating_mul(8) } else { s.size }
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
    if files.is_empty() {
        return Ok((init(), ScanStats::default()));
    }
    // Order indices by estimated work descending so the slowest compressed logs start at t=0.
    let mut order: Vec<usize> = (0..files.len()).collect();
    order.sort_by_key(|&i| std::cmp::Reverse(schedule_weight(&files[i])));

    // Dynamic work-stealing across `workers` threads with ONE accumulator `T` per worker instead
    // of one per file, cutting `init()` and `merge()` calls from O(files) to O(workers).
    let workers = rayon::current_num_threads().min(files.len()).max(1);
    let next = AtomicUsize::new(0);
    let parts: Vec<(T, Vec<String>)> = (0..workers)
        .into_par_iter()
        .map(|_| {
            let mut acc = init();
            let mut unreadable = Vec::new();
            loop {
                let slot = next.fetch_add(1, Ordering::Relaxed);
                let Some(&idx) = order.get(slot) else { break };
                let f = &files[idx];
                match catalog.parse(f) {
                    Ok(s) if query.accepts(&s, f) => fold(&mut acc, &s, f),
                    Ok(_) => {}
                    Err(e) => unreadable.push(format!("{}: {e:#}", f.path().display())),
                }
                on_log();
            }
            (acc, unreadable)
        })
        .collect();

    let (value, unreadable) = parts
        .into_iter()
        .reduce(|(a, mut ua), (b, ub)| {
            ua.extend(ub);
            (merge(a, b), ua)
        })
        .unwrap_or_else(|| (init(), Vec::new()));
    if on_unreadable == OnUnreadable::Fail
        && let Some(first) = unreadable.first()
    {
        bail!("{first}");
    }
    Ok((value, ScanStats { unreadable }))
}
