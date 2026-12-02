//! ↓ through Sessions on the logs of this machine, timed: what a key costs the window's thread,
//! and how long the inspector waits for its X-ray. It reads every log, so it runs only when asked:
//!
//! ```sh
//! TOKPROF_LAG_BENCH=1 cargo test --release lag_bench -- --ignored --nocapture
//! ```
//!
//! `TOKPROF_LAG_MONTH=1` asks for the current month's read just before the keys, as a visit to
//! Month does, and leaves it running; `TOKPROF_LAG_KEYS` sets how many ↓ are pressed (40 by
//! default); `TOKPROF_LAG_SAMPLE=<file>` samples the process while they are; and
//! `TOKPROF_LAG_MONTH_TIME=1` only times the month's read. The window's own platform work
//! (tooltips, the display link) is not in a frame without a window.

use std::collections::HashSet;
use std::time::{Duration, Instant};

use rune::{Env, Runtime};

use super::*;

fn stats(name: &str, mut ms: Vec<f64>) {
    if ms.is_empty() {
        return;
    }
    ms.sort_by(f64::total_cmp);
    let at = |q: f64| ms[((ms.len() - 1) as f64 * q).round() as usize];
    println!("{name}: n {} · median {:.1} ms · p90 {:.1} ms · worst {:.1} ms", ms.len(), at(0.5), at(0.9), ms[ms.len() - 1]);
}

#[test]
#[ignore]
fn lag_bench() {
    if std::env::var_os("TOKPROF_LAG_BENCH").is_none() {
        return;
    }
    // The window's thread is the app's main thread, which macOS runs as user-interactive.
    // SAFETY: it changes only this thread's own class, and takes no pointer.
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) };
    let keys: usize = std::env::var("TOKPROF_LAG_KEYS").ok().and_then(|v| v.parse().ok()).unwrap_or(40);
    let started = Instant::now();
    let cli = Cli::parse_from(["tokprof-desk"]);
    let mut desk = desk(&cli, paths::placing(tokprof_sources::catalog()), true, Arc::new(|| {})).unwrap();
    println!("desk built in {:.1} s, {} sessions", started.elapsed().as_secs_f64(), desk.browser.len());
    // `TOKPROF_LAG_MONTH_TIME=1` only times the current month's read, as Month waits for it.
    if std::env::var_os("TOKPROF_LAG_MONTH_TIME").is_some() {
        reports::show(&mut desk, reports::Mode::Month);
        let key = desk.reports.key();
        let changes = desk.browser.changes();
        let t = Instant::now();
        desk.reports.data.settle(&key, changes, Duration::from_secs(590));
        let took = desk.reports.data.get(&key).map(|r| r.took.as_secs_f64());
        println!("the month's read took {took:.1?} s ({:.1} s waited)", t.elapsed().as_secs_f64());
        return;
    }
    select_newest(&mut desk);
    let costed = Instant::now();
    sessions::scene(&mut desk);
    println!("costs settled in {:.1} s", costed.elapsed().as_secs_f64());
    // The month's read starts just before the keys, so that it runs while they are pressed, as
    // after a visit to Month.
    if std::env::var_os("TOKPROF_LAG_MONTH").is_some() {
        reports::show(&mut desk, reports::Mode::Month);
        let key = desk.reports.key();
        let changes = desk.browser.changes();
        desk.reports.data.tick(&key, changes);
        reports::show(&mut desk, reports::Mode::Sessions);
        println!("the month's read asked for");
    }

    let mut rt = Runtime::new(desk, view::view, (1400.0, 900.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.on_key = Some(on_key);
    for _ in 0..90 {
        rt.frame(1.0 / 60.0);
    }
    // The elements with a tooltip of their own, by where they are: AppKit registers each, and
    // removes and adds again each one that moved or changed (cut texts add more, uncounted).
    let regions = |rt: &Runtime<Desk>| -> HashSet<String> { rt.elements().into_iter().filter_map(|e| e.help.map(|h| format!("{:?}{h}", e.rect))).collect() };
    let mut have = regions(&rt);
    let (mut key_ms, mut idle_ms, mut changed) = (Vec::new(), Vec::new(), Vec::new());
    let mut most_regions = have.len();
    // `TOKPROF_LAG_SAMPLE=<file>` samples this process with macOS `sample` while the keys run.
    let sampler = std::env::var("TOKPROF_LAG_SAMPLE").ok().and_then(|file| {
        std::process::Command::new("sample").args([std::process::id().to_string(), "8".into(), "1".into(), "-file".into(), file]).spawn().ok()
    });
    for _ in 0..keys {
        let t = Instant::now();
        rt.key(KeyEvent::from(RuneKey::Down));
        rt.frame(1.0 / 60.0);
        key_ms.push(t.elapsed().as_secs_f64() * 1e3);
        let want = regions(&rt);
        changed.push(have.symmetric_difference(&want).count() as f64);
        most_regions = most_regions.max(want.len());
        have = want;
        // Keys repeat about 30 times a second: the frames between two presses.
        let until = t + Duration::from_millis(33);
        while Instant::now() < until {
            let f = Instant::now();
            rt.frame(1.0 / 60.0);
            idle_ms.push(f.elapsed().as_secs_f64() * 1e3);
        }
    }
    if let Some(mut s) = sampler {
        let _ = s.wait();
    }
    stats("a ↓ and its frame", key_ms);
    stats("the frames between presses", idle_ms);
    stats("tooltips added or removed per ↓ (count, not ms)", changed);
    println!("tooltips at most: {most_regions}");
    let month_read = rt.state.reports.data.progress().map(|p| format!("{} of {} logs", p.done, p.total));
    println!("the month's read when the keys stopped: {}", month_read.unwrap_or_else(|| "not running".into()));
    // How long the inspector of the next row waits for its X-ray after the keys stop: one more
    // ↓ to a row not passed yet.
    rt.key(KeyEvent::from(RuneKey::Down));
    rt.frame(1.0 / 60.0);
    let what = match rt.state.browser.report() {
        tokprof_browse::browser::Pane::Computing(n) => n,
        _ => "shown already".to_string(),
    };
    let t = Instant::now();
    while rt.state.browser.xray().is_none() && t.elapsed() < Duration::from_secs(300) {
        rt.frame(1.0 / 60.0);
        std::thread::sleep(Duration::from_millis(5));
    }
    println!(
        "the X-ray of the next row ({what}) shows {:.2} s after its ↓{}",
        t.elapsed().as_secs_f64(),
        if rt.state.browser.xray().is_none() { " (not yet: gave up)" } else { "" }
    );
}
