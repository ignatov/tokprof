//! The window's start on the logs of this machine, timed: when today's sessions are costed,
//! when the day store comes, when today's day shows, and when every session is costed. It reads
//! every log, so it runs only when asked:
//!
//! ```sh
//! TOKPROF_START_BENCH=1 cargo test --release start_bench -- --ignored --nocapture
//! ```
//!
//! `TOKPROF_START_SCREEN=sessions` starts on Sessions instead of Day. Point `TOKPROF_CACHE_DIR`
//! at a folder with a copy of the day store, or at an empty one, to time a store that is up to
//! date or one read from nothing.

use std::time::{Duration, Instant};

use rune::{Env, Runtime};

use super::*;

#[test]
#[ignore]
fn start_bench() {
    if std::env::var_os("TOKPROF_START_BENCH").is_none() {
        return;
    }
    unsafe { libc::pthread_set_qos_class_self_np(libc::qos_class_t::QOS_CLASS_USER_INTERACTIVE, 0) };
    let started = Instant::now();
    let at = || started.elapsed().as_secs_f64();
    let cli = Cli::parse_from(["tokprof-desk"]);
    let mut desk = desk(&cli, paths::placing(tokprof_sources::catalog()), false, Arc::new(|| {})).unwrap();
    if std::env::var("TOKPROF_START_SCREEN").as_deref() == Ok("sessions") {
        reports::show(&mut desk, reports::Mode::Sessions);
    }
    println!("{:6.2} s  listed {} sessions", at(), desk.browser.len());
    let mut rt = Runtime::new(desk, view::view, (1400.0, 900.0), Env::new(true, 1.0));
    rt.poll = Some(poll);
    rt.on_key = Some(on_key);
    let today = rhythm::date_of(now_ms(), &rhythm::local_offset);
    let on_today = |b: &Book, r: usize| rhythm::date_of(b.active_ms(r), &rhythm::local_offset) == today;
    let (mut rows_today, mut rows_all, mut store, mut day, mut today_store) = (None, None, None, None, None);
    let mut seen = std::collections::HashSet::new();
    while started.elapsed() < Duration::from_secs(600) {
        rt.frame(1.0 / 60.0);
        let b = &rt.state.browser;
        let n = b.len();
        for r in (0..n).filter(|&r| on_today(b, r)) {
            if let Some(g) = b.glance(r)
                && seen.insert(r)
            {
                println!("{:6.2} s  today's row {r} costed: {} requests", at(), g.requests);
            }
        }
        let today_n = (0..n).filter(|&r| on_today(b, r)).count();
        if rows_today.is_none() && (0..n).filter(|&r| on_today(b, r)).all(|r| b.glance(r).is_some()) {
            rows_today = Some(at());
            println!("{:6.2} s  today's {today_n} sessions costed", at());
        }
        if rows_all.is_none() && (0..n).all(|r| b.glance(r).is_some()) {
            rows_all = Some(at());
            println!("{:6.2} s  all {n} sessions costed", at());
        }
        if today_store.is_none() && (rt.state.calendar.data.early().is_some() || rt.state.calendar.data.get().is_some()) {
            today_store = Some(at());
            println!("{:6.2} s  the store holds today", at());
            // What the screens show then: Day's Spend card and Sessions' header of today.
            let spend = details::day_spend(&rt.state).map(|d| d.map(|d| d.day.usd));
            let layout = sessions::layout(&rt.state);
            let header = layout.headers.get(&layout.today).map(|h| (h.count, h.spend));
            let full = rt.state.calendar.data.get().is_some();
            println!("          Day's spend {spend:?} · today's header {header:?} · full store {full}");
        }
        if store.is_none() && rt.state.calendar.data.get().is_some() {
            store = Some(at());
            println!("{:6.2} s  the day store came", at());
            let spend = details::day_spend(&rt.state).map(|d| d.map(|d| d.day.usd));
            let layout = sessions::layout(&rt.state);
            let header = layout.headers.get(&layout.today).map(|h| (h.count, h.spend));
            println!("          Day's spend {spend:?} · today's header {header:?}");
        }
        if day.is_none() && b.day_is_latest() && b.day_parts().is_some() {
            day = Some(at());
            println!("{:6.2} s  today's day shows", at());
        }
        if rows_today.is_some() && rows_all.is_some() && store.is_some() && day.is_some() {
            break;
        }
        std::thread::sleep(Duration::from_millis(5));
    }
    println!(
        "summary: today costed {:.2} · store holds today {:.2} · day store {:.2} · today's day {:.2} · all costed {:.2}",
        rows_today.unwrap_or(f64::NAN),
        today_store.unwrap_or(f64::NAN),
        store.unwrap_or(f64::NAN),
        day.unwrap_or(f64::NAN),
        rows_all.unwrap_or(f64::NAN)
    );
}
