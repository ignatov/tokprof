//! The session browser without its screen: the sessions on the left, the X-ray of the selected
//! one on the right, and the day view, as `tokprof ui` and `tokprof-desk` show them. Costs fill in
//! from a background pass over all logs; X-rays are computed on a worker thread, newest request
//! first, and kept. The list follows the log directories: new sessions show up, and a session that
//! is still being written is costed and X-rayed again as it grows. Rows move only when the user
//! sorts or filters; what arrives in the background fills in cells.
//!
//! A screen gives the browser its keys and the size of its panes, and draws what it reads back:
//! the rows' cells, the titles, the footer and the texts, which the screen turns from text with
//! color codes into what it draws once, when they arrive.

use std::cmp::Ordering;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::mpsc::{self, Receiver, Sender};
use std::time::{Duration, Instant};

use anyhow::{Result, bail};

use tokprof_core::catalog::Catalog;
use tokprof_core::fmt::{local_time, usd};
use tokprof_core::labels::display_path;
use tokprof_core::pricing::Pricing;
use tokprof_core::query::Query;
use tokprof_core::rhythm;
use tokprof_core::source::{Locator, SessionRef};
use tokprof_core::xray::{self, Glance, SessionRow, XRay};

use crate::render_rhythm::DayParts;
use crate::watch::{self, Change};

/// The least a day shown beside the list waits before it is computed again after the logs
/// changed.
const BESIDE_DAY_PAUSE: Duration = Duration::from_secs(20);

/// The X-rays computed at once: the one asked for last, beside one still computed for a session
/// the selection left, which goes on so that its X-ray is there when the session is selected
/// again.
const XRAYS_AT_ONCE: usize = 2;
/// How long the selection rests on a session before its X-ray starts beside one still being
/// computed: keys that repeat pass a row in less, so the rows passed start none.
const XRAY_BESIDE_AFTER: Duration = Duration::from_millis(100);

/// The X-ray of a row of the entries, at a version of its log.
type XrayJob = (usize, u32, SessionRef);

/// What the X-rays' scheduler hears: an X-ray asked for, when, an X-ray that ended, and that no
/// one can ask any more.
enum XrayEvent {
    Asked(Box<XrayJob>, Instant),
    Done,
    Closed,
}

/// Drops an X-ray that may be the last hold on it on a thread of its own: freeing the X-ray of a
/// long session takes long enough to hold up a frame of the screen that let it go.
pub fn let_go(x: Option<Arc<XRay>>) {
    if let Some(x) = x
        && Arc::strong_count(&x) == 1
    {
        std::thread::spawn(move || drop(x));
    }
}

/// Starts the X-rays asked for in `inbox` with `start`: the newest at once while none is being
/// computed, beside one once it was the newest for `XRAY_BESIDE_AFTER`, and never more than
/// `XRAYS_AT_ONCE`; a newer ask replaces one that waits. Returns when no one can ask any more,
/// leaving the X-rays being computed to end on their own.
fn schedule_xrays(inbox: &Receiver<XrayEvent>, mut start: impl FnMut(XrayJob)) {
    let mut running = 0;
    let mut waiting: Option<(XrayJob, Instant)> = None;
    loop {
        let event = match &waiting {
            Some((_, at)) if running < XRAYS_AT_ONCE => match inbox.recv_timeout(XRAY_BESIDE_AFTER.saturating_sub(at.elapsed())) {
                Ok(event) => Some(event),
                Err(mpsc::RecvTimeoutError::Timeout) => None,
                Err(mpsc::RecvTimeoutError::Disconnected) => return,
            },
            _ => match inbox.recv() {
                Ok(event) => Some(event),
                Err(_) => return,
            },
        };
        match event {
            Some(XrayEvent::Asked(job, at)) => waiting = Some((*job, at)),
            Some(XrayEvent::Done) => running -= 1,
            Some(XrayEvent::Closed) => return,
            None => {}
        }
        if let Some((_, at)) = &waiting
            && (running == 0 || (running < XRAYS_AT_ONCE && at.elapsed() >= XRAY_BESIDE_AFTER))
            && let Some((job, _)) = waiting.take()
        {
            running += 1;
            start(job);
        }
    }
}

/// The order of the list: the column it sorts by. Each order sorts numbers and times greatest
/// first and text from A to Z, unless the list is reversed (see [`Browser::sort_reversed`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Sort {
    /// The last activity.
    Time,
    Cost,
    /// What the next request would cost now.
    Next,
    /// The sessions that wait for the user, the longest wait first, then the others by time;
    /// only with the waiting option.
    Waiting,
    Agent,
    Project,
    Title,
    /// When the session started.
    Started,
    /// From the start to the last activity.
    Duration,
    Requests,
    /// The avoidable dollars of its misses.
    Avoidable,
    /// Its cold returns.
    Cold,
    /// The model of most of its requests.
    Model,
}

impl Sort {
    /// The orders `s` cycles through, the last one only with the waiting option.
    pub const ALL: [Sort; 4] = [Sort::Time, Sort::Cost, Sort::Next, Sort::Waiting];

    /// The columns of the window's Sessions table, in their order (desk-sessions, Table
    /// columns): last activity, the agent, project, title, started, duration, requests, cost,
    /// avoidable, cold returns, next request and model.
    pub const COLUMNS: [Sort; 12] = [
        Sort::Time,
        Sort::Agent,
        Sort::Project,
        Sort::Title,
        Sort::Started,
        Sort::Duration,
        Sort::Requests,
        Sort::Cost,
        Sort::Avoidable,
        Sort::Cold,
        Sort::Next,
        Sort::Model,
    ];

    pub fn name(self) -> &'static str {
        match self {
            Sort::Time => "time",
            Sort::Cost => "cost",
            Sort::Next => "next request",
            Sort::Waiting => "waiting",
            Sort::Agent => "agent",
            Sort::Project => "project",
            Sort::Title => "title",
            Sort::Started => "start",
            Sort::Duration => "duration",
            Sort::Requests => "requests",
            Sort::Avoidable => "avoidable",
            Sort::Cold => "cold returns",
            Sort::Model => "model",
        }
    }

    /// Whether the order sorts text, from A to Z first; the others sort numbers and times,
    /// greatest first.
    pub fn is_text(self) -> bool {
        matches!(self, Sort::Agent | Sort::Project | Sort::Title | Sort::Model)
    }

    /// The order after this one, with or without the waiting option; from an order that `s` does
    /// not cycle through, time.
    fn following(self, waiting: bool) -> Sort {
        match self {
            Sort::Time => Sort::Cost,
            Sort::Cost => Sort::Next,
            Sort::Next if waiting => Sort::Waiting,
            _ => Sort::Time,
        }
    }
}

/// The quick filters of the window's Sessions screen. Each one that is set narrows the list
/// together with the text filter; the agents keep the sessions of any of them. The terminal
/// browser sets none.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct QuickFilters {
    /// The sessions whose agent works now (see [`Glance::runs_at`]).
    pub running: bool,
    /// The sessions whose cache is warm now, as their next-request cell counts down (see
    /// [`Glance::warm_at`]).
    pub warm: bool,
    /// The sessions last active since 00:00 local time on Monday of the current week.
    pub this_week: bool,
    /// Agent names; empty keeps every agent.
    pub agents: Vec<String>,
    /// A project as the sessions name it; `None` keeps every project.
    pub project: Option<String>,
}

impl QuickFilters {
    /// Whether no quick filter is set.
    pub fn is_empty(&self) -> bool {
        *self == QuickFilters::default()
    }

    /// Whether the clock can take a session out of what these filters keep.
    fn timed(&self) -> bool {
        self.running || self.warm || self.this_week
    }

    /// Whether these filters keep a session with this row and glance at `now`; `monday` is the
    /// start of the current week.
    fn keep(&self, r: &SessionRow, g: Option<&Glance>, now: i64, monday: i64) -> bool {
        (!self.running || g.is_some_and(|g| g.runs_at(now)))
            && (!self.warm || g.is_some_and(|g| g.warm_at(now)))
            && (!self.this_week || r.active_ms >= monday)
            && (self.agents.is_empty() || self.agents.iter().any(|a| a == r.file.agent.name()))
            && self.project.as_ref().is_none_or(|p| *p == r.project)
    }
}

/// The value a session sorts by: a number or a time, a text, or not known yet.
#[derive(Clone, Copy, Debug, PartialEq)]
enum SortKey<'a> {
    Num(f64),
    Text(&'a str),
    Unknown,
}

/// A key as the browser takes it, from a terminal or a window.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Key {
    Char(char),
    Up,
    Down,
    Left,
    Right,
    PageUp,
    PageDown,
    Home,
    End,
    Enter,
    Esc,
    Backspace,
    /// Ctrl+C, which quits from anywhere, also while a filter is being typed.
    Interrupt,
}

/// How much the screen shows: the rows of the list that make a page, and the lines of the right
/// pane, which a full-screen X-ray or day scrolls through.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Viewport {
    pub page: usize,
    pub lines: usize,
}

/// What a screen does with the texts it shows. Each text arrives as text with color codes; the
/// screen turns it into what it draws once, when it arrives.
pub struct Frontend<T> {
    /// The text as the screen draws it.
    pub show: fn(String) -> T,
    /// The lines of a shown text, which scrolling stops at.
    pub lines: fn(&T) -> usize,
    /// The day's layout in a pane of this size.
    pub day_layout: fn((u16, u16)) -> rhythm::Layout,
}

/// Wakes the screen when the background work sent something, so that a screen that sleeps until
/// something happens draws it.
pub type Wake = Arc<dyn Fn() + Send + Sync>;

/// What the right pane shows.
pub enum Pane<'a, T> {
    Text(&'a T),
    /// The text is being computed: dim.
    Computing(String),
    /// There is nothing to show.
    Empty(&'static str),
}

/// The cells of a listed session.
pub struct Cells<'a> {
    /// The last activity, local `MM-DD HH:MM`.
    pub time: String,
    pub agent: &'a str,
    /// The agent's place in the registry, which picks its color.
    pub agent_place: usize,
    pub project: &'a str,
    /// The session's cost so far, or `…` while it is being costed.
    pub cost: String,
    /// The same in dollars, once known.
    pub usd: Option<f64>,
    /// The next-request cell, and whether the cache is cold.
    pub next: Option<(String, bool)>,
    /// The session's title, once its glance found one.
    pub title: Option<&'a str>,
    /// The last activity, in epoch ms.
    pub active_ms: i64,
    /// While the cache is warm, when it goes cold, in epoch ms.
    pub warm_until: Option<i64>,
    /// What the next request costs now.
    pub next_usd: Option<f64>,
}

enum Note {
    /// A session's glance, the version of its logs it was computed from, and how long it took.
    Glance(usize, u32, Glance, Duration),
    /// The same for an X-ray: its text, and the X-ray itself unless it failed.
    Report(usize, u32, String, Option<Arc<XRay>>, Duration),
    Change(Change),
    Status(Status),
    /// A day view: the day asked for (`None` for the day of the latest action), the date it shows,
    /// the count of log changes and the screen size it was computed for, the local hour its strip
    /// starts at, its text and its parts, and how long it took.
    Day(Option<i64>, i64, u32, (u16, u16), i64, String, Option<Arc<DayParts>>, Duration),
}

/// Sends what the background work found, and wakes the screen.
#[derive(Clone)]
struct Notify {
    tx: Sender<Note>,
    wake: Wake,
}

impl Notify {
    /// Whether the browser still takes notes.
    fn send(&self, note: Note) -> bool {
        let sent = self.tx.send(note).is_ok();
        (self.wake)();
        sent
    }
}

/// A status message as it was written, and the text to show in its place while prices are
/// hidden when masking its amounts is not enough.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
struct Status {
    text: String,
    without_money: Option<String>,
}

impl From<String> for Status {
    fn from(text: String) -> Self {
        Status { text, without_money: None }
    }
}

/// A kept text as the screen shows it: masked while prices are hidden.
fn shown_text(raw: &str) -> String {
    if tokprof_core::fmt::prices_hidden() { tokprof_core::fmt::mask(raw) } else { raw.to_string() }
}

/// A day's kept parts as the screen shows them: their text masked while prices are hidden.
fn shown_parts(raw: &Arc<DayParts>) -> Arc<DayParts> {
    if !tokprof_core::fmt::prices_hidden() {
        return raw.clone();
    }
    let mut parts = DayParts::clone(raw);
    parts.above = tokprof_core::fmt::mask(&parts.above);
    parts.below = tokprof_core::fmt::mask(&parts.below);
    if let Some((strip, _)) = &mut parts.strip {
        for line in &mut strip.lines {
            *line = tokprof_core::fmt::mask(line);
        }
    }
    Arc::new(parts)
}

/// A day the browser computed.
struct DayText<T> {
    /// The local date it shows.
    date: i64,
    /// The text as shown, masked while prices are hidden, and as it was written.
    text: T,
    raw: String,
    /// The parts as they were written; `parts` holds them as shown.
    raw_parts: Option<Arc<DayParts>>,
    /// The text above the strip, the strip and its lanes, and the text below; none for a day
    /// that failed.
    parts: Option<Arc<DayParts>>,
    /// The count of log changes it was computed after, and the screen size it was laid out for.
    changes: u32,
    size: (u16, u16),
}

/// What the day worker is asked: the day, the count of log changes, the screen size, and the local
/// hour the strip starts at once a first day set it.
type DayJob = (Option<i64>, u32, (u16, u16), Option<i64>);

/// A day job, with the main logs the browser knows when it follows the log directories, which the
/// day reads instead of listing the directories again.
type DayAsk = (DayJob, Option<Vec<SessionRef>>);

/// A listed session and what is known about it.
struct Entry<T> {
    row: SessionRow,
    /// Counts the changes of the session's logs. Glances and X-rays carry the version they were
    /// computed from; an older one is shown until a newer one is ready.
    version: u32,
    glance: Option<Glance>,
    glanced: u32,
    glancing: bool,
    /// When the session may be costed again: one that keeps changing waits as long as its last
    /// costing took, so that it takes at most half of a core.
    glance_after: Instant,
    report: Option<T>,
    /// The report as it was written, before a mask of hidden prices.
    raw_report: Option<String>,
    /// The X-ray the report was drawn from, for a screen that draws it itself.
    xray: Option<Arc<XRay>>,
    reported: u32,
    /// The session's main log is gone.
    gone: bool,
}

impl<T> Entry<T> {
    fn new(row: SessionRow) -> Entry<T> {
        Entry {
            row,
            version: 1,
            glance: None,
            glanced: 0,
            glancing: false,
            glance_after: Instant::now(),
            report: None,
            raw_report: None,
            xray: None,
            reported: 0,
            gone: false,
        }
    }

    /// Whether this is the entry of the session with this id: the id its row names, or the one
    /// its log's file name gives, which the day's lanes may name it by.
    fn is(&self, session: &str) -> bool {
        let r = &self.row;
        r.session_id == session || r.file.session_id == session || r.file.main_id == session
    }
}

pub struct Browser<T> {
    catalog: Arc<Catalog>,
    frontend: Frontend<T>,
    entries: Vec<Entry<T>>,
    /// Entries by the session's main log: its file, or its row in a store that holds many.
    by_log: HashMap<Locator, usize>,
    pricing: Arc<Pricing>,
    /// The X-ray asked for last.
    pending: Option<(usize, u32)>,
    /// When the X-ray of a session that changed may be computed again, as for glances.
    report_after: Instant,
    visible: Vec<usize>,
    /// The selected row of the list.
    selected: Option<usize>,
    /// The first row on the screen.
    top: usize,
    /// The first line of the right pane on the screen.
    scroll: usize,
    zoom: bool,
    filter: String,
    editing: bool,
    /// The text filter also matches the session's title; only the window sets it.
    match_titles: bool,
    /// The window's quick filters, which narrow the list with the text filter.
    quick: QuickFilters,
    sort: Sort,
    /// The order runs the other way: least and Z first; unknown values still go last.
    reversed: bool,
    status: Status,
    notes: Receiver<Note>,
    notify: Notify,
    /// The X-ray worker; none for a detached browser.
    xray_tx: Option<Sender<XrayJob>>,
    /// The day shown in the right pane instead of the X-ray: `Some(None)` is the day of the
    /// latest action, `Some(Some(date))` another day.
    day: Option<Option<i64>>,
    /// The days computed, by the day asked for.
    days: HashMap<Option<i64>, DayText<T>>,
    /// Counts the changes of the log directories, after which the current day is computed again.
    changes: u32,
    day_pending: Option<DayJob>,
    /// When the current day may be computed again, as for X-rays.
    day_after: Instant,
    /// The day worker; none for a detached browser.
    day_tx: Option<Sender<DayAsk>>,
    /// The list holds every main log the day may read: the log directories are followed, and
    /// no filter leaves a session out.
    knows_all: bool,
    /// The size of the pane the day is drawn in, when it was last drawn.
    pane: (u16, u16),
    /// The local hour the first day shown starts its strip at; later days start theirs there too.
    day_axis: Option<i64>,
    /// Whether the browser costs sessions in the background; a detached one does not.
    costs: bool,
    /// Counts the times the list was put in place again after the logs changed.
    relisted: u32,
    /// The screen shows a day beside the list at all times, as the window does (see
    /// `keep_day_beside`).
    beside: bool,
    /// The screen shows no session, so the selected one's X-ray is not computed (see
    /// `hold_reports`).
    hold_reports: bool,
    /// The waiting option: the list may be sorted by waiting, and shows waits then.
    waiting: bool,
    /// The temporary folders, whose sessions never wait.
    temp: Arc<Vec<String>>,
    /// What each log added to its session's cost, so that a session that grows is costed again
    /// from the logs that changed only.
    costed: Arc<xray::GlanceParts>,
}

impl<T> Browser<T> {
    /// Lists every session that `select` selects, starts the workers that compute X-rays and days,
    /// and costs every session in the background. With `follow`, it also follows the agents' log
    /// directories. Fails when no session is found.
    pub fn start(catalog: Arc<Catalog>, pricing: Pricing, select: Query, follow: bool, wake: Wake, frontend: Frontend<T>) -> Result<Browser<T>> {
        let (notes_tx, notes) = mpsc::channel();
        let notify = Notify { tx: notes_tx, wake };
        // Sessions that grow are read again and again: only what was appended is read.
        catalog.keep_logs();
        // The log directories are watched from before the sessions are listed, so that no change
        // is missed.
        let following = match follow {
            false => Ok(()),
            true => {
                let (notify, select) = (notify.clone(), select.clone());
                watch::watch(catalog.clone(), select.agents.clone(), move |change| {
                    // Only the sessions the filters select join the list.
                    let change = match change {
                        Change::Session(row) if !select.row(&row) => return true,
                        Change::All(rows) => Change::All(rows.into_iter().filter(|r| select.row(r)).collect()),
                        change => change,
                    };
                    notify.send(Note::Change(change))
                })
            }
        };
        let rows = xray::rows(&catalog, &select, usize::MAX);
        if rows.is_empty() {
            bail!("no session logs found");
        }
        let pricing = Arc::new(pricing);

        // Days, one at a time, as X-rays are.
        let (day_tx, day_rx) = mpsc::channel::<DayAsk>();
        {
            let (catalog, pricing, notify, select, layout) = (catalog.clone(), pricing.clone(), notify.clone(), select.clone(), frontend.day_layout);
            std::thread::spawn(move || {
                // A pool of its own, so that a day does not wait behind the costing of every session.
                let pool = crate::contain::pool(4, crate::contain::Urgency::Asked);
                while let Ok(mut ask) = day_rx.recv() {
                    while let Ok(newer) = day_rx.try_recv() {
                        ask = newer;
                    }
                    let ((key, changes, size, axis), known) = ask;
                    let started = Instant::now();
                    let style = tokprof_core::fmt::Style::with_color(true);
                    let build = || crate::day::build(&catalog, &select, &pricing, key, now_ms(), layout(size), axis, &style, known.as_deref());
                    // A day that panicked fails as one that could not be read.
                    let built = match &pool {
                        Some(pool) => crate::contain::run_on(Some(pool), build),
                        None => crate::contain::run(build),
                    };
                    let (date, hour, text, parts) = match built.map_err(anyhow::Error::msg).and_then(|day| day) {
                        Ok(day) => (day.date, day.axis_hour, day.text, Some(Arc::new(day.parts))),
                        Err(e) => (key.unwrap_or_else(|| rhythm::date_of(now_ms(), &rhythm::local_offset)), axis.unwrap_or(0), format!("error: {e:#}"), None),
                    };
                    if !notify.send(Note::Day(key, date, changes, size, hour, text, parts, started.elapsed())) {
                        return;
                    }
                }
            });
        }

        // X-rays on the pool of what the user waits for, so that none waits behind the costing of
        // every session or a period's read; a newer request replaces the ones still waiting.
        let (xray_tx, xray_rx) = mpsc::channel::<XrayJob>();
        {
            let (catalog, pricing, notify) = (catalog.clone(), pricing.clone(), notify.clone());
            let (events, inbox) = mpsc::channel::<XrayEvent>();
            let asks = events.clone();
            std::thread::spawn(move || {
                for job in xray_rx {
                    if asks.send(XrayEvent::Asked(Box::new(job), Instant::now())).is_err() {
                        return;
                    }
                }
                let _ = asks.send(XrayEvent::Closed);
            });
            std::thread::spawn(move || {
                schedule_xrays(&inbox, |(i, version, file)| {
                    let (catalog, pricing, notify, events) = (catalog.clone(), pricing.clone(), notify.clone(), events.clone());
                    std::thread::spawn(move || {
                        let started = Instant::now();
                        // An X-ray that panicked fails as one that could not be computed.
                        let computed = crate::contain::run_on(crate::contain::asked(), || {
                            xray::xray(&catalog, &file, &pricing, now_ms()).map(|x| {
                                let style = tokprof_core::fmt::Style::with_color(true);
                                (crate::render_xray::text(&x, &style, &crate::paths::profile_dir(), catalog.home()), Some(Arc::new(x)))
                            })
                        });
                        let (text, data) = match computed.map_err(anyhow::Error::msg).and_then(|x| x) {
                            Ok(x) => x,
                            Err(e) => (format!("error: {e:#}"), None),
                        };
                        notify.send(Note::Report(i, version, text, data, started.elapsed()));
                        let _ = events.send(XrayEvent::Done);
                    });
                });
            });
        }

        let mut browser = Browser::new(catalog, rows, pricing, frontend, notes, notify, Some(xray_tx), Some(day_tx));
        match following {
            Err(e) => browser.status = format!("not following the logs: {e:#}").into(),
            Ok(()) => {
                let unfiltered = select.project.is_none() && select.session.is_none() && select.client.is_none();
                browser.knows_all = follow && unfiltered && select.since_ms.is_none() && select.until_ms.is_none();
            }
        }
        // Costs of every session, in the background.
        browser.request_glances();
        Ok(browser)
    }

    /// A browser of these rows that computes nothing in the background, for tests.
    pub fn detached(catalog: Arc<Catalog>, rows: Vec<SessionRow>, pricing: Pricing, frontend: Frontend<T>) -> Browser<T> {
        let (notes_tx, notes) = mpsc::channel();
        let notify = Notify { tx: notes_tx, wake: Arc::new(|| {}) };
        let mut browser = Browser::new(catalog, rows, Arc::new(pricing), frontend, notes, notify, None, None);
        browser.costs = false;
        browser
    }

    #[allow(clippy::too_many_arguments)]
    fn new(
        catalog: Arc<Catalog>,
        rows: Vec<SessionRow>,
        pricing: Arc<Pricing>,
        frontend: Frontend<T>,
        notes: Receiver<Note>,
        notify: Notify,
        xray_tx: Option<Sender<XrayJob>>,
        day_tx: Option<Sender<DayAsk>>,
    ) -> Browser<T> {
        let by_log = rows.iter().enumerate().map(|(i, r)| (r.file.locator.clone(), i)).collect();
        let mut browser = Browser {
            catalog,
            frontend,
            entries: rows.into_iter().map(Entry::new).collect(),
            by_log,
            pricing,
            pending: None,
            report_after: Instant::now(),
            visible: Vec::new(),
            selected: None,
            top: 0,
            scroll: 0,
            zoom: false,
            filter: String::new(),
            editing: false,
            match_titles: false,
            quick: QuickFilters::default(),
            sort: Sort::Time,
            reversed: false,
            status: Status::default(),
            notes,
            notify,
            xray_tx,
            day: None,
            days: HashMap::new(),
            changes: 0,
            day_pending: None,
            day_after: Instant::now(),
            day_tx,
            knows_all: false,
            pane: (0, 0),
            day_axis: None,
            costs: true,
            relisted: 0,
            beside: false,
            hold_reports: false,
            waiting: false,
            temp: Arc::new(crate::day::temp_folders()),
            costed: Arc::default(),
        };
        browser.refilter();
        browser
    }

    /// Takes in what the background work sent, and asks for what is due: costs of sessions that
    /// changed, the selected session's X-ray, and the shown day. Returns whether anything
    /// arrived.
    pub fn tick(&mut self) -> bool {
        let arrived = self.absorb();
        self.follow_clock(now_ms());
        self.request_glances();
        self.request_report();
        self.request_day();
        arrived
    }

    /// When `tick` would next ask for something it holds back now: the cost of a session that
    /// keeps changing, the X-ray of the selected one, or the current day, each of which waits as
    /// long as its last computation took. A screen that sleeps until something happens wakes
    /// then.
    pub fn next_due(&self) -> Option<Instant> {
        let now = Instant::now();
        let glance = self.entries.iter().filter(|e| !e.gone && !e.glancing && e.glanced < e.version && e.glance_after > now).map(|e| e.glance_after).min();
        let report = self.selected_entry().filter(|_| !self.hold_reports).filter(|&i| {
            let e = &self.entries[i];
            e.reported != e.version && self.pending != Some((i, e.version)) && e.report.is_some() && now < self.report_after
        });
        let day = self.day.filter(|key| key.is_none() && self.days.get(key).is_some_and(|d| d.changes != self.changes) && now < self.day_after);
        [glance, report.map(|_| self.report_after), day.map(|_| self.day_after)].into_iter().flatten().min()
    }

    /// Waits up to 20 s for the X-ray of the selected session, then 0.5 s more for costs, for a
    /// screen that draws one frame and exits.
    pub fn settle(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        self.request_report();
        while Instant::now() < deadline && !self.hold_reports && self.selected_entry().is_some_and(|i| self.entries[i].report.is_none()) {
            std::thread::sleep(Duration::from_millis(50));
            self.absorb();
        }
        std::thread::sleep(Duration::from_millis(500));
        self.absorb();
    }

    /// Shows the day of `date` full size, as `d` and the arrows reach it; in the window's mode,
    /// beside the list, where the date of the latest action is that day, as Today shows it.
    pub fn show_day(&mut self, date: i64) {
        let latest = self.days.get(&None).map(|d| d.date);
        self.day = Some(if self.beside && latest == Some(date) { None } else { Some(date) });
        self.zoom = !self.beside;
        self.scroll = 0;
    }

    /// Puts the browser in the window's mode: a day is shown beside the list at all times, the
    /// day of the latest action to start with. Selecting a session shows its day, ← and → (and
    /// `h`, `l`, `[`, `]`) step the day instead of opening and closing the X-ray, `d` shows the
    /// selected session's day, ⏎ shows the X-ray full size and esc ends that.
    pub fn keep_day_beside(&mut self) {
        self.beside = true;
        self.day = Some(None);
        self.zoom = false;
    }

    /// In the window's mode, shows the selected session's day, even after the arrows went
    /// elsewhere, as `d` does; also while a filter is being typed, which it leaves as it is.
    pub fn show_selected_day(&mut self) {
        if self.beside {
            self.day = Some(None);
            self.follow_selection();
        }
    }

    /// Steps the day by `delta` days, as the buttons beside its name do.
    pub fn step_day_by(&mut self, delta: i64) {
        self.step_day(delta);
    }

    /// Clears the filter, typed or being typed, as a field's clear button does.
    pub fn clear_filter(&mut self) {
        self.editing = false;
        if !self.filter.is_empty() {
            self.filter.clear();
            self.refilter();
        }
    }

    /// Sets the filter to `text`, as typing it and ⏎ would; in the window's mode the day follows
    /// the session it leaves selected.
    pub fn set_filter(&mut self, text: &str) {
        self.editing = false;
        self.filter = text.to_string();
        self.refilter();
        self.follow_selection();
    }

    /// Counts the changes of the log directories the browser took in, for work that is done
    /// again after them.
    pub fn changes(&self) -> u32 {
        self.changes
    }

    /// Shows the day of the latest action again, as Today does.
    pub fn show_latest_day(&mut self) {
        if self.day.is_some() {
            self.day = Some(None);
            self.scroll = 0;
        }
    }

    /// Whether the day shown is the day of the latest action.
    pub fn day_is_latest(&self) -> bool {
        self.day == Some(None)
    }

    /// The noon of the date the day shown shows, or will once it is computed.
    pub fn day_noon(&self) -> i64 {
        self.shown_day().1
    }

    /// In the window's mode, shows the day of the selected session unless the day shown has its
    /// lane: the local date of its last activity five hours earlier, since a day runs from the
    /// middle of one night to the middle of the next.
    fn follow_selection(&mut self) {
        let Some(i) = self.selected_entry().filter(|_| self.beside) else { return };
        let shown = self.day_parts().and_then(|p| p.strip.as_ref()).is_some_and(|(_, lanes)| lanes.lanes.iter().any(|l| self.entries[i].is(&l.id)));
        if shown {
            return;
        }
        let date = rhythm::date_of(self.entries[i].row.active_ms - 5 * 3_600_000, &rhythm::local_offset);
        let latest = self.days.get(&None).map(|d| d.date);
        self.day = Some(if latest == Some(date) { None } else { Some(date) });
        self.scroll = 0;
    }

    /// Waits up to 20 s for the day shown, for a screen that draws one frame and exits. The day
    /// is laid out for the pane set last.
    pub fn settle_day(&mut self) {
        let deadline = Instant::now() + Duration::from_secs(20);
        self.request_day();
        while Instant::now() < deadline && self.day.is_some_and(|key| !self.days.contains_key(&key)) {
            std::thread::sleep(Duration::from_millis(50));
            self.absorb();
        }
    }

    /// The selected session's entry.
    fn selected_entry(&self) -> Option<usize> {
        self.selected.and_then(|s| self.visible.get(s).copied())
    }

    /// Sets the selected row; without one, the screen starts at the top again.
    fn select(&mut self, row: Option<usize>) {
        self.selected = row;
        if row.is_none() {
            self.top = 0;
        }
    }

    /// Takes in what the background work sent; returns whether anything arrived. It fills in
    /// cells and never moves a row that stays listed: rows move only when the user sorts or
    /// filters.
    fn absorb(&mut self) -> bool {
        let (mut listed, mut arrived) = (false, false);
        while let Ok(note) = self.notes.try_recv() {
            arrived = true;
            match note {
                Note::Glance(i, version, g, took) => {
                    // A filter that reads the glance may now keep the session, or no longer.
                    listed |= self.reads_glance();
                    let e = &mut self.entries[i];
                    e.glance = Some(g);
                    e.glanced = version;
                    e.glancing = false;
                    e.glance_after = Instant::now() + took;
                }
                Note::Report(i, version, text, data, took) => {
                    let shown = (self.frontend.show)(shown_text(&text));
                    let e = &mut self.entries[i];
                    e.report = Some(shown);
                    e.raw_report = Some(text);
                    let_go(std::mem::replace(&mut e.xray, data));
                    e.reported = version;
                    self.report_after = Instant::now() + took;
                }
                Note::Change(change) => {
                    self.changes += 1;
                    listed |= self.apply(change);
                }
                Note::Status(s) => self.status = s,
                Note::Day(key, date, changes, size, hour, text, parts, took) => {
                    let day = self.day_text(date, text, parts, changes, size);
                    self.days.insert(key, day);
                    self.day_axis.get_or_insert(hour);
                    if self.day_pending.is_some_and(|p| (p.0, p.1, p.2) == (key, changes, size)) {
                        self.day_pending = None;
                    }
                    // Beside the list, the day is on the screen all the time and reads every log of
                    // the day, so it waits longer: the lanes need no second-by-second freshness.
                    let pause = if self.beside { (took * 4).max(BESIDE_DAY_PAUSE) } else { took };
                    self.day_after = Instant::now() + pause;
                }
            }
        }
        if listed && self.listed_out_of_date(now_ms()) {
            self.relist();
        }
        arrived
    }

    /// Whether the filters read what a glance tells: the title, or whether the session runs or
    /// is warm.
    fn reads_glance(&self) -> bool {
        (self.match_titles && !self.filter.is_empty()) || self.quick.running || self.quick.warm
    }

    /// Whether the rows listed are not the ones the filters keep at `now`.
    fn listed_out_of_date(&self, now: i64) -> bool {
        let monday = week_start(now, &rhythm::local_offset);
        let kept = (0..self.entries.len()).filter(|&i| self.shows_at(i, now, monday)).count();
        kept != self.visible.len() || self.visible.iter().any(|&i| !self.shows_at(i, now, monday))
    }

    /// Takes out, at `now`, the rows that the quick filters no longer keep as the clock turned
    /// a session cold or idle or the week ended, without moving the rows that stay (see
    /// `relist`).
    fn follow_clock(&mut self, now: i64) {
        if self.quick.timed() && self.listed_out_of_date(now) {
            self.relist_at(now);
        }
    }

    /// Takes in what the log directories changed without moving the rows that stay listed: a
    /// session that is gone takes its row with it, and a new one is put before the first row that
    /// the current order puts after it. Rows that come or go above the screen move the screen
    /// with them, so the rows on it stay where they are. When the selected session is gone, the
    /// cursor stays on its row.
    fn relist(&mut self) {
        self.relist_at(now_ms());
    }

    /// `relist` as the filters keep the sessions at `now`.
    fn relist_at(&mut self, now: i64) {
        self.relisted += 1;
        let (kept, at) = (self.selected_entry(), self.selected);
        let first = self.top;
        let mut offset = first;
        let listed: HashSet<usize> = self.visible.iter().copied().collect();
        let mut rows = Vec::with_capacity(self.visible.len());
        let monday = week_start(now, &rhythm::local_offset);
        for (row, &i) in self.visible.iter().enumerate() {
            if self.shows_at(i, now, monday) {
                rows.push(i);
            } else if row < first {
                offset -= 1;
            }
        }
        let keys = self.keys(now);
        for i in (0..self.entries.len()).filter(|&i| !listed.contains(&i) && self.shows_at(i, now, monday)) {
            let place = rows.iter().position(|&j| order(&keys, self.reversed, i, j) == Ordering::Less).unwrap_or(rows.len());
            if place < offset {
                offset += 1;
            }
            rows.insert(place, i);
        }
        self.visible = rows;
        self.top = offset;
        match kept.and_then(|k| self.visible.iter().position(|&i| i == k)) {
            Some(row) => self.select(Some(row)),
            None if self.visible.is_empty() => self.select(None),
            None => {
                self.select(Some(at.unwrap_or(0).min(self.visible.len() - 1)));
                self.scroll = 0;
            }
        }
    }

    /// Takes in a change of the log directories as the watcher sends it: the rows that stay
    /// listed keep their places (see `relist`).
    pub fn apply_change(&mut self, change: Change) {
        self.changes += 1;
        if self.apply(change) {
            self.relist();
        }
    }

    /// Takes in a change of the log directories; returns whether the list changed.
    fn apply(&mut self, change: Change) -> bool {
        let mut changed = false;
        match change {
            Change::Session(row) => changed = self.upsert(*row),
            Change::Gone(path) => {
                for e in self.entries.iter_mut().filter(|e| !e.gone && e.row.file.path().starts_with(&path)) {
                    e.gone = true;
                    changed = true;
                }
            }
            Change::Held { store, logs } => {
                let held: HashSet<&Locator> = logs.iter().collect();
                let of_store = |l: &Locator| matches!(l, Locator::Row { db, .. } if *db == store);
                for e in self.entries.iter_mut().filter(|e| !e.gone && of_store(&e.row.file.locator) && !held.contains(&e.row.file.locator)) {
                    e.gone = true;
                    changed = true;
                }
            }
            Change::All(rows) => {
                let found: HashSet<&Locator> = rows.iter().map(|r| &r.file.locator).collect();
                for e in self.entries.iter_mut().filter(|e| !e.gone && !found.contains(&e.row.file.locator)) {
                    e.gone = true;
                    changed = true;
                }
                for row in rows {
                    changed |= self.upsert(row);
                }
            }
        }
        changed
    }

    /// Adds a session, or takes in the new state of its logs; returns whether anything changed.
    fn upsert(&mut self, row: SessionRow) -> bool {
        // A Codex rollout read before its first line was written looked like a session of its
        // own; it is listed with the session that spawned it.
        let mut changed = false;
        for sub in &row.subagents {
            if let Some(&j) = self.by_log.get(&sub.locator)
                && !self.entries[j].gone
            {
                self.entries[j].gone = true;
                changed = true;
            }
        }
        let Some(&i) = self.by_log.get(&row.file.locator) else {
            self.by_log.insert(row.file.locator.clone(), self.entries.len());
            self.entries.push(Entry::new(row));
            return true;
        };
        let e = &mut self.entries[i];
        if !e.gone && e.row.file == row.file && e.row.subagents == row.subagents {
            return changed;
        }
        e.row = row;
        e.version += 1;
        e.gone = false;
        true
    }

    /// Costs the sessions that are new or changed since their last glance, on a worker thread.
    fn request_glances(&mut self) {
        if !self.costs {
            return;
        }
        let now = Instant::now();
        let mut due: Vec<(usize, u32, SessionRow)> = self
            .entries
            .iter_mut()
            .enumerate()
            .filter(|(_, e)| !e.gone && !e.glancing && e.glanced < e.version && e.glance_after <= now)
            .map(|(i, e)| {
                e.glancing = true;
                (i, e.version, e.row.clone())
            })
            .collect();
        if due.is_empty() {
            return;
        }
        glance_order(&mut due, crate::day::window(None, now_ms(), &rhythm::local_offset).0);
        let (catalog, pricing, notify, temp) = (self.catalog.clone(), self.pricing.clone(), self.notify.clone(), self.temp.clone());
        let costed = self.costed.clone();
        std::thread::spawn(move || {
            let _ = crate::contain::run(|| {
                let costings: Vec<LogByLog> = due.iter().map(|(i, version, row)| LogByLog::new(*i, *version, &catalog, row, &pricing, &costed)).collect();
                // Each log is a job of its own, and the jobs start in the order of `due` as soon
                // as a worker is free: a parallel iterator would give the first sessions of the
                // list to one worker, one after another, so today's would be costed among the
                // last. A session that read its logs in parallel inside one job would wait for
                // the worker that started it, which takes other whole sessions while it waits
                // for a log another worker reads.
                rayon::scope_fifo(|scope| {
                    for costing in &costings {
                        for k in 0..costing.logs.logs() {
                            let (notify, temp) = (notify.clone(), &temp);
                            scope.spawn_fifo(move |_| {
                                if let Some((g, took)) = costing.read(k, temp) {
                                    notify.send(Note::Glance(costing.i, costing.version, g, took));
                                }
                            });
                        }
                    }
                });
            });
        });
    }

    fn request_report(&mut self) {
        let Some(i) = self.selected_entry().filter(|_| !self.hold_reports) else { return };
        let e = &self.entries[i];
        if e.reported == e.version || self.pending == Some((i, e.version)) {
            return;
        }
        if e.report.is_some() && Instant::now() < self.report_after {
            return;
        }
        self.pending = Some((i, e.version));
        let job = (i, e.version, e.row.file.clone());
        // A worker that is gone computes nothing more: the X-ray fails instead of waiting.
        if let Some(tx) = &self.xray_tx
            && tx.send(job).is_err()
        {
            let e = &mut self.entries[i];
            let text = "error: the worker that computes the X-rays stopped".to_string();
            e.report = Some((self.frontend.show)(text.clone()));
            e.raw_report = Some(text);
            e.xray = None;
            e.reported = e.version;
        }
    }

    /// Asks for the shown day when it has no view for the pane's width yet, or when it is the
    /// current day and a log changed since, once a pause as long as its last computation passed.
    fn request_day(&mut self) {
        let Some(key) = self.day else { return };
        let size = self.pane;
        if size.0 == 0 || self.day_pending.is_some_and(|p| (p.0, p.1, p.2) == (key, self.changes, size)) {
            return;
        }
        if let Some(d) = self.days.get(&key)
            && d.size == size
            && (key.is_some() || d.changes == self.changes || Instant::now() < self.day_after)
        {
            return;
        }
        let job = (key, self.changes, size, self.day_axis);
        self.day_pending = Some(job);
        // A worker that is gone computes nothing more: the day fails instead of waiting.
        if let Some(tx) = &self.day_tx
            && tx.send((job, self.known_logs())).is_err()
        {
            self.day_pending = None;
            let date = key.unwrap_or_else(|| rhythm::date_of(now_ms(), &rhythm::local_offset));
            let day = self.day_text(date, "error: the worker that computes the days stopped".to_string(), None, self.changes, size);
            self.days.insert(key, day);
        }
    }

    /// The main logs of the listed sessions and of those a filter hides, when they are every main
    /// log the day may read, largest first as the log directories list them.
    fn known_logs(&self) -> Option<Vec<SessionRef>> {
        if !self.knows_all {
            return None;
        }
        let mut logs: Vec<SessionRef> = self.entries.iter().filter(|e| !e.gone).map(|e| e.row.file.clone()).collect();
        logs.sort_by(|a, b| b.size.cmp(&a.size).then_with(|| a.path().cmp(b.path())));
        Some(logs)
    }

    /// Steps the shown day by `delta` days, never past the day of the latest action.
    fn step_day(&mut self, delta: i64) {
        let Some(key) = self.day else { return };
        let latest = self.days.get(&None).map(|d| d.date);
        let Some(current) = key.or(latest) else { return };
        let next = current + delta;
        self.day = Some(match latest {
            Some(l) if next >= l => None,
            None if delta > 0 => key,
            _ => Some(next),
        });
        self.scroll = 0;
    }

    /// Whether entry `i` is listed at `now`: its main log is there, it matches the text filter,
    /// and the quick filters keep it; `monday` is the start of the current week.
    fn shows_at(&self, i: usize, now: i64, monday: i64) -> bool {
        let e = &self.entries[i];
        !e.gone && self.matches_text(e) && self.quick.keep(&e.row, e.glance.as_ref(), now, monday)
    }

    /// Whether the text filter keeps an entry: its agent, project or id contain the text,
    /// ignoring case, or, when the window asks for it, its title does.
    fn matches_text(&self, e: &Entry<T>) -> bool {
        if self.filter.is_empty() {
            return true;
        }
        let r = &e.row;
        let text = self.filter.to_lowercase();
        format!("{} {} {}", r.file.agent.name(), r.project, r.id).to_lowercase().contains(&text)
            || (self.match_titles && e.glance.as_ref().and_then(|g| g.title.as_deref()).is_some_and(|t| t.to_lowercase().contains(&text)))
    }

    fn refilter(&mut self) {
        let keep = self.selected_entry();
        let now = now_ms();
        let monday = week_start(now, &rhythm::local_offset);
        self.visible = (0..self.entries.len()).filter(|&i| self.shows_at(i, now, monday)).collect();
        self.sort_keeping(keep);
    }

    /// Sorts the list again in its order. The list then shows from its first row, as far as
    /// the selection allows, so that the top of the new order is on the screen.
    fn sort(&mut self) {
        self.sort_keeping(self.selected_entry());
        self.top = 0;
    }

    /// The value of each entry that the current order sorts by at `now`, with its last
    /// activity, which breaks ties.
    fn keys(&self, now: i64) -> Vec<(SortKey<'_>, i64)> {
        use SortKey::{Num, Text, Unknown};
        self.entries
            .iter()
            .map(|e| {
                let g = e.glance.as_ref();
                let num = |f: fn(&Glance) -> f64| g.map_or(Unknown, |g| Num(f(g)));
                let k = match self.sort {
                    Sort::Time => Num(e.row.active_ms as f64),
                    Sort::Cost => num(|g| g.cost),
                    Sort::Next => g.and_then(|g| g.next(now)).map_or(Unknown, |(usd, _)| Num(usd)),
                    // A wait sorts above every time, the oldest first; the others follow by time.
                    Sort::Waiting => match g {
                        None => Unknown,
                        Some(g) => match g.waiting_since.filter(|&w| rhythm::waits_at(w, now)) {
                            Some(since) => Num(2.0 * now as f64 - since as f64),
                            None => Num(e.row.active_ms as f64),
                        },
                    },
                    Sort::Agent => Text(e.row.file.agent.name()),
                    Sort::Project => Text(&e.row.project),
                    Sort::Title => g.and_then(|g| g.title.as_deref()).map_or(Unknown, Text),
                    Sort::Started => g.and_then(|g| g.started_ms).map_or(Unknown, |t| Num(t as f64)),
                    // The span the cell reads: from the first request to the last.
                    Sort::Duration => g
                        .and_then(|g| g.started_ms.map(|t| (t, g.ended_ms.unwrap_or(e.row.active_ms))))
                        .map_or(Unknown, |(t, end)| Num((end - t).max(0) as f64)),
                    Sort::Requests => num(|g| g.requests as f64),
                    Sort::Avoidable => num(|g| g.avoidable),
                    Sort::Cold => num(|g| g.cold_returns as f64),
                    Sort::Model => g.and_then(|g| g.model()).map_or(Unknown, |(m, _)| Text(m)),
                };
                (k, e.row.active_ms)
            })
            .collect()
    }

    fn sort_keeping(&mut self, keep: Option<usize>) {
        let mut visible = std::mem::take(&mut self.visible);
        let keys = self.keys(now_ms());
        visible.sort_by(|&a, &b| order(&keys, self.reversed, a, b));
        drop(keys);
        self.visible = visible;
        let at = keep.and_then(|k| self.visible.iter().position(|&i| i == k));
        self.select(if self.visible.is_empty() { None } else { Some(at.unwrap_or(0)) });
    }

    /// Whether sorting again at `now` would change the order of the list.
    fn out_of_date(&self, now: i64) -> bool {
        let keys = self.keys(now);
        self.visible.windows(2).any(|w| order(&keys, self.reversed, w[0], w[1]) == Ordering::Greater)
    }

    fn move_by(&mut self, delta: isize) {
        if self.visible.is_empty() {
            return;
        }
        let at = self.selected.unwrap_or(0) as isize + delta;
        self.select(Some(at.clamp(0, self.visible.len() as isize - 1) as usize));
        self.scroll = 0;
    }

    /// Handles a key; returns false to quit.
    pub fn on_key(&mut self, key: Key, view: Viewport) -> bool {
        let (before, typing) = (self.selected_entry().map(|i| self.entries[i].row.session_id.clone()), self.editing);
        let go_on = match self.beside_key(key) {
            Some(go_on) => go_on,
            None => self.key(key, view),
        };
        // The day follows a session the user moved to, not the first one a filter being typed
        // happens to leave.
        if !typing && self.selected_entry().map(|i| &self.entries[i].row.session_id) != before.as_ref() {
            self.follow_selection();
        }
        go_on
    }

    /// The keys that mean something else in the window's mode, where the day is always beside
    /// the list; `None` for the others and outside that mode.
    fn beside_key(&mut self, key: Key) -> Option<bool> {
        if !self.beside || self.editing || key == Key::Interrupt {
            return None;
        }
        match key {
            Key::Left | Key::Char('h') | Key::Char('[') => self.step_day(-1),
            Key::Right | Key::Char('l') | Key::Char(']') => self.step_day(1),
            Key::Char('d') => self.show_selected_day(),
            Key::Enter => self.zoom = true,
            Key::Backspace => self.zoom = false,
            Key::Esc if self.zoom => self.zoom = false,
            Key::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            Key::Esc => return Some(false),
            _ => return None,
        }
        Some(true)
    }

    /// What a key does outside the window's mode, and in it for the keys that mean the same.
    fn key(&mut self, key: Key, view: Viewport) -> bool {
        if key == Key::Interrupt {
            return false;
        }
        if self.editing {
            match key {
                Key::Char(c) => self.filter.push(c),
                Key::Backspace => {
                    self.filter.pop();
                }
                Key::Enter => self.editing = false,
                Key::Esc => {
                    self.filter.clear();
                    self.editing = false;
                }
                _ => return true,
            }
            self.refilter();
            return true;
        }
        let page = view.page.max(1);
        match key {
            Key::Char('q') => return false,
            // The day takes the whole screen; these go back to the list with the X-ray, and the
            // arrows step through days.
            Key::Char('d') | Key::Esc | Key::Backspace if self.day.is_some() => {
                self.day = None;
                self.zoom = false;
                self.scroll = 0;
            }
            Key::Left | Key::Char('h') | Key::Char('[') if self.day.is_some() => self.step_day(-1),
            Key::Right | Key::Char('l') | Key::Char(']') if self.day.is_some() => self.step_day(1),
            Key::Esc if self.zoom => self.zoom = false,
            Key::Esc if !self.filter.is_empty() => {
                self.filter.clear();
                self.refilter();
            }
            Key::Esc => return false,
            Key::Up | Key::Char('k') if self.zoom => self.scroll = self.scroll.saturating_sub(1),
            Key::Down | Key::Char('j') if self.zoom => self.scroll = self.scroll.saturating_add(1).min(self.max_scroll(view.lines)),
            Key::PageUp if self.zoom => self.scroll = self.scroll.saturating_sub(page),
            Key::PageDown | Key::Char(' ') if self.zoom => self.scroll = self.scroll.saturating_add(page).min(self.max_scroll(view.lines)),
            Key::Up | Key::Char('k') => self.move_by(-1),
            Key::Down | Key::Char('j') => self.move_by(1),
            Key::PageUp => self.move_by(-(page as isize)),
            Key::PageDown => self.move_by(page as isize),
            Key::Home | Key::Char('g') => self.move_by(isize::MIN / 2),
            Key::End | Key::Char('G') => self.move_by(isize::MAX / 2),
            Key::Enter | Key::Right | Key::Char('l') => self.zoom = true,
            Key::Left | Key::Char('h') | Key::Backspace => self.zoom = false,
            Key::Char('/') => self.editing = true,
            Key::Char('s') => {
                self.sort = self.sort.following(self.waiting);
                self.reversed = false;
                self.sort();
            }
            Key::Char('r') => self.sort(),
            Key::Char('$') => self.set_prices_hidden(!self.prices_hidden()),
            Key::Char('f') => self.export("jfr", false),
            Key::Char('o') => self.export("html", true),
            Key::Char('c') => self.handoff(),
            Key::Char('d') => {
                self.day = Some(None);
                self.zoom = true;
                self.scroll = 0;
            }
            _ => {}
        }
        true
    }

    /// Copies the line that starts a new session from the selected one.
    fn handoff(&mut self) {
        let Some(i) = self.selected_entry() else { return };
        let row = &self.entries[i].row;
        self.status = match crate::clipboard::copy(&tokprof_core::handoff::line(&self.catalog, &row.file)) {
            Some(_) => format!("copied the handoff line for {}: paste it into a new session", row.id),
            None => format!("no clipboard tool ({}); run: tokprof handoff {}", crate::clipboard::TOOLS, row.id),
        }
        .into();
    }

    /// How far the full-screen X-ray or day scrolls: until its last line is at the bottom of a
    /// pane of `shown` lines.
    fn max_scroll(&self, shown: usize) -> usize {
        let lines = match self.day {
            Some(key) => self.days.get(&key).map_or(0, |d| (self.frontend.lines)(&d.text)),
            None => self.selected_entry().and_then(|i| self.entries[i].report.as_ref()).map_or(0, |t| (self.frontend.lines)(t)),
        };
        lines.saturating_sub(shown)
    }

    /// Writes the selected session's profile on a worker thread; HTML opens in the browser.
    fn export(&mut self, ext: &str, open: bool) {
        let Some(i) = self.selected_entry() else { return };
        let row = self.entries[i].row.clone();
        let dir = crate::paths::profile_dir();
        let path = dir.join(format!("{}.{ext}", row.id));
        self.status = format!("writing {}…", display_path(&path.to_string_lossy(), None, self.catalog.home())).into();
        let (catalog, pricing, notify) = (self.catalog.clone(), self.pricing.clone(), self.notify.clone());
        std::thread::spawn(move || {
            // An export that panicked fails as one that could not be written.
            let written = crate::contain::run_on(None, || {
                std::fs::create_dir_all(&dir).map_err(anyhow::Error::from).and_then(|_| xray::export(&catalog, &row, &pricing, &path))
            });
            let note = written
                .map_err(anyhow::Error::msg)
                .and_then(|w| w)
                .map(|written| {
                    if open {
                        let (program, target) = opener(&path);
                        let _ = std::process::Command::new(program).arg(target).spawn();
                    }
                    Status { text: format!("wrote {}", written.text), without_money: Some(format!("wrote {}", written.without_money)) }
                })
                .unwrap_or_else(|e| format!("export failed: {e:#}").into());
            notify.send(Note::Status(note));
        });
    }

    /// The count of listed sessions.
    pub fn len(&self) -> usize {
        self.visible.len()
    }

    pub fn is_empty(&self) -> bool {
        self.visible.is_empty()
    }

    /// The cells of row `row` of the list at `now`.
    pub fn cells(&self, row: usize, now: i64) -> Cells<'_> {
        let r = &self.entries[self.visible[row]].row;
        let g = self.entries[self.visible[row]].glance.as_ref();
        let time = match self.wait_of(self.visible[row], now) {
            Some(wait) => format!("waits {}", rhythm::duration(wait)),
            None => local_time(r.active_ms, "%m-%d %H:%M"),
        };
        Cells {
            time,
            agent: r.file.agent.name(),
            agent_place: self.catalog.order(&r.file.agent).0,
            project: &r.project,
            cost: g.map_or_else(|| "…".to_string(), |g| usd(g.cost)),
            usd: g.map(|g| g.cost),
            next: g.and_then(|g| crate::render_sessions::next_cell(g, now)),
            title: g.and_then(|g| g.title.as_deref()),
            active_ms: r.active_ms,
            // A cache without a known lifetime never goes cold: there is no time to count down to.
            warm_until: g.and_then(|g| g.next(now)).filter(|(_, cold)| !cold).and(g.map(|g| g.cold_at_ms)).filter(|&at| at != i64::MAX),
            next_usd: g.and_then(|g| g.next(now)).map(|(usd, _)| usd),
        }
    }

    /// The session id of row `row`, which names its row while rows come and go.
    pub fn session(&self, row: usize) -> &str {
        &self.entries[self.visible[row]].row.session_id
    }

    /// The short id of row `row`'s session, as its lane and the X-ray name it.
    pub fn short_id(&self, row: usize) -> &str {
        &self.entries[self.visible[row]].row.id
    }

    /// The row of the session with this id: the id its row names, or the one its log's file name
    /// gives, which the day's lanes may name it by.
    pub fn row_of(&self, session: &str) -> Option<usize> {
        self.visible.iter().position(|&i| self.entries[i].is(session))
    }

    /// The row of the session that `agent` shows by this short id, as the reports name sessions.
    pub fn row_of_short(&self, agent: &tokprof_core::source::AgentId, short: &str) -> Option<usize> {
        self.visible.iter().position(|&i| {
            let r = &self.entries[i].row;
            r.file.agent == *agent && (r.id == short || tokprof_core::model::short_id(agent, &r.session_id) == short)
        })
    }

    /// When the session with this id sent its main conversation's latest request and when its
    /// cache goes or went cold, in epoch ms, once its glance knows; listed or not.
    pub fn cache_life(&self, session: &str) -> Option<(i64, i64)> {
        let g = self.entries.iter().find(|e| !e.gone && e.is(session))?.glance.as_ref()?;
        (g.last_ms > 0 && g.cold_at_ms != i64::MAX).then_some((g.last_ms, g.cold_at_ms))
    }

    /// When the session of row `row` was last active, in epoch ms.
    pub fn active_ms(&self, row: usize) -> i64 {
        self.entries[self.visible[row]].row.active_ms
    }

    /// The total of the costs known of the listed sessions, and how many are still being costed.
    pub fn known_total(&self) -> (f64, usize) {
        let known = self.visible.iter().filter_map(|&i| self.entries[i].glance.as_ref().map(|g| g.cost)).sum();
        (known, self.visible.iter().filter(|&&i| self.entries[i].glance.is_none()).count())
    }

    /// How long the session of entry `i` has waited for the user at `now`, while the list is
    /// sorted by waiting and the wait is within the waiting limit.
    fn wait_of(&self, i: usize, now: i64) -> Option<i64> {
        if self.sort != Sort::Waiting {
            return None;
        }
        let since = self.entries[i].glance.as_ref()?.waiting_since?;
        rhythm::waits_at(since, now).then_some((now - since).max(0))
    }

    /// How long each listed session that waits for the user has waited at `now`, while the list
    /// is sorted by waiting, by row.
    pub fn wait(&self, row: usize, now: i64) -> Option<i64> {
        self.wait_of(self.visible[row], now)
    }

    /// How many listed sessions wait for the user at `now`.
    pub fn waiting_count(&self, now: i64) -> usize {
        self.visible.iter().filter(|&&i| self.entries[i].glance.as_ref().and_then(|g| g.waiting_since).is_some_and(|w| rhythm::waits_at(w, now))).count()
    }

    /// The waiting option: whether the list may be sorted by waiting. Turning it off while the
    /// list is sorted by waiting sorts it by time.
    pub fn set_waiting(&mut self, on: bool) {
        self.waiting = on;
        if !on && self.sort == Sort::Waiting {
            self.sort_by(Sort::Time);
        }
    }

    pub fn waiting(&self) -> bool {
        self.waiting
    }

    /// The orders `s` cycles through.
    pub fn sorts(&self) -> &'static [Sort] {
        if self.waiting { &Sort::ALL } else { &Sort::ALL[..3] }
    }

    /// When the wait a waiting row shows next changes its text or passes the waiting limit, after
    /// `now`, while the list is sorted by waiting.
    pub fn next_wait_change(&self, now: i64) -> Option<i64> {
        if self.sort != Sort::Waiting {
            return None;
        }
        self.visible
            .iter()
            .filter_map(|&i| self.entries[i].glance.as_ref()?.waiting_since)
            .filter(|&since| rhythm::waits_at(since, now))
            .map(|since| {
                let wait = (now - since).max(0);
                // The span reads in seconds, tenths of minutes, minutes, then tenths of hours.
                let step = match wait {
                    w if w < 60_000 => 1_000,
                    w if w < 600_000 => 6_000,
                    w if w < 3_600_000 => 60_000,
                    _ => 360_000,
                };
                (since + (wait / step + 1) * step).min(since + rhythm::WAITING_LIMIT_MS)
            })
            .min()
    }

    /// Takes these parts as the day of `key` (`None` for the day of the latest action) that shows
    /// `date`, as the day worker would give them; for the tests of a screen, whose browser
    /// computes nothing itself.
    #[doc(hidden)]
    pub fn put_day(&mut self, key: Option<i64>, date: i64, parts: DayParts) {
        let day = self.day_text(date, parts.text(), Some(Arc::new(parts)), self.changes, self.pane);
        self.days.insert(key, day);
    }

    /// Takes this glance for the session with this id, as the costing would give it; for the
    /// tests of a screen, whose browser costs nothing itself.
    #[doc(hidden)]
    pub fn put_glance(&mut self, session: &str, glance: Glance) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.is(session)) {
            e.glance = Some(glance);
        }
    }

    /// Takes this X-ray for the session with this id, as the report would give it; for the tests
    /// of a screen that draws an X-ray built by hand.
    #[doc(hidden)]
    pub fn put_xray(&mut self, session: &str, xray: XRay) {
        if let Some(e) = self.entries.iter_mut().find(|e| e.is(session)) {
            e.xray = Some(Arc::new(xray));
        }
    }

    /// The list's order.
    pub fn sort_order(&self) -> Sort {
        self.sort
    }

    /// Orders the list by `sort`, as `s` does until it gets there: greatest or A first. The
    /// selection stays.
    pub fn sort_by(&mut self, sort: Sort) {
        self.set_sort(sort, false);
    }

    /// Orders the list by `sort`, reversed or not; the selection stays.
    pub fn set_sort(&mut self, sort: Sort, reversed: bool) {
        self.sort = sort;
        self.reversed = reversed;
        self.sort();
    }

    /// Orders the list by a column as a click on its header does: by another column greatest
    /// or A first, by the same column the other way.
    pub fn sort_by_column(&mut self, sort: Sort) {
        let reversed = sort == self.sort && !self.reversed;
        self.set_sort(sort, reversed);
    }

    /// Whether the order runs the other way: least, oldest or Z first.
    pub fn sort_reversed(&self) -> bool {
        self.reversed
    }

    /// Sets the window's quick filters; the selected session stays selected while they keep
    /// it, otherwise the first row is selected, as for the text filter.
    pub fn set_quick_filters(&mut self, quick: QuickFilters) {
        if quick != self.quick {
            self.quick = quick;
            self.refilter();
            self.follow_selection();
        }
    }

    pub fn quick_filters(&self) -> &QuickFilters {
        &self.quick
    }

    /// How many sessions the text filter and `quick` keep at `now`, whatever quick filters are
    /// set: the count a pill shows.
    pub fn quick_count(&self, quick: &QuickFilters, now: i64) -> usize {
        let monday = week_start(now, &rhythm::local_offset);
        self.entries.iter().filter(|e| !e.gone && self.matches_text(e) && quick.keep(&e.row, e.glance.as_ref(), now, monday)).count()
    }

    /// The projects of the sessions the text filter keeps, with their counts, the most sessions
    /// first; for the project picker.
    pub fn projects(&self) -> Vec<(String, usize)> {
        self.counts(|r| r.project.as_str())
    }

    /// The agents of the sessions the text filter keeps, with their counts, in the registry's
    /// order; one pill each.
    pub fn agents(&self) -> Vec<(String, usize)> {
        let mut out = self.counts(|r| r.file.agent.name());
        out.sort_by_key(|(name, _)| self.catalog.agent(name).map_or(usize::MAX, |a| self.catalog.order(&a).0));
        out
    }

    /// The place in the registry of the agent with this name, which picks its color.
    pub fn agent_place(&self, name: &str) -> Option<usize> {
        self.catalog.agent(name).ok().map(|a| self.catalog.order(&a).0)
    }

    fn counts<'a>(&'a self, of: impl Fn(&'a SessionRow) -> &'a str) -> Vec<(String, usize)> {
        let mut counts: HashMap<&str, usize> = HashMap::new();
        for e in self.entries.iter().filter(|e| !e.gone && self.matches_text(e)) {
            *counts.entry(of(&e.row)).or_default() += 1;
        }
        let mut out: Vec<(String, usize)> = counts.into_iter().map(|(k, n)| (k.to_string(), n)).collect();
        out.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
        out
    }

    /// The text filter also matches the sessions' titles, as the window's does; `tokprof ui`
    /// never sets it.
    pub fn set_match_titles(&mut self, on: bool) {
        if on != self.match_titles {
            self.match_titles = on;
            self.refilter();
        }
    }

    pub fn match_titles(&self) -> bool {
        self.match_titles
    }

    /// The listed sessions whose title holds `text`, ignoring case, while their agent, project
    /// and ids do not: those that Week's filter, which has no titles, does not count.
    pub fn title_only(&self, text: &str) -> usize {
        let t = text.trim().to_lowercase();
        if t.is_empty() {
            return 0;
        }
        self.visible
            .iter()
            .map(|&i| &self.entries[i])
            .filter(|e| e.glance.as_ref().and_then(|g| g.title.as_deref()).is_some_and(|x| x.to_lowercase().contains(&t)))
            .filter(|e| {
                let r = &e.row;
                !tokprof_core::calendar::text_matches(&t, r.file.agent.name(), &r.project, &r.file.session_id, &r.file.main_id)
                    && !r.id.to_lowercase().contains(&t)
                    && !r.session_id.to_lowercase().contains(&t)
            })
            .count()
    }

    /// When the clock next takes a listed session out of what the quick filters keep, after
    /// `now`: its cache goes cold, its agent falls silent, or the week ends.
    pub fn next_filter_change(&self, now: i64) -> Option<i64> {
        let glances = self.visible.iter().filter_map(|&i| self.entries[i].glance.as_ref());
        let cold = glances.clone().filter(|_| self.quick.warm).map(|g| g.cold_at_ms);
        let silent = glances.filter(|_| self.quick.running).filter_map(|g| g.working_last).map(|t| t + rhythm::GAP_MS);
        let week = self.quick.this_week.then(|| {
            let offset = &rhythm::local_offset;
            let date = rhythm::date_of(week_start(now, offset), offset);
            rhythm::midnight(date + 7, offset)
        });
        cold.chain(silent).chain(week).filter(|&t| t > now && t != i64::MAX).min()
    }

    /// Every session the browser lists, whatever the filters keep: how many there are, and when
    /// the first of them started, as far as its glance or its log tells; for the window's `All
    /// sessions` and `since <date>`.
    pub fn all_sessions(&self) -> (usize, Option<i64>) {
        let live = self.entries.iter().filter(|e| !e.gone);
        let first = live
            .clone()
            .map(|e| e.glance.as_ref().and_then(|g| g.started_ms).or(e.row.file.created_ms).unwrap_or(e.row.active_ms).min(e.row.active_ms))
            .filter(|&t| t > 0)
            .min();
        (live.count(), first)
    }

    /// Whether the browser costs its sessions in the background; a detached one does not.
    pub fn costs(&self) -> bool {
        self.costs
    }

    /// The glance of row `row`, once the session is costed: its cost, counts and state.
    pub fn glance(&self, row: usize) -> Option<&Glance> {
        self.entries[self.visible[row]].glance.as_ref()
    }

    /// The agent and the main session id of row `r`, as the day store names its session.
    pub fn store_key(&self, r: usize) -> (&str, &str) {
        let f = &self.entries[self.visible[r]].row.file;
        (f.agent.name(), f.main_id.as_str())
    }

    /// The listed sessions as the day store names them: agent and main session id; for the
    /// day store's spend of what the filters keep.
    pub fn store_keys(&self) -> HashSet<(&str, &str)> {
        self.visible.iter().map(|&i| (self.entries[i].row.file.agent.name(), self.entries[i].row.file.main_id.as_str())).collect()
    }

    /// The X-ray of the selected session as computed last, for a screen that draws it itself.
    pub fn xray(&self) -> Option<&XRay> {
        self.selected_entry().and_then(|i| self.entries[i].xray.as_deref())
    }

    /// The same X-ray, shared: a screen that keys what it built from it by the X-ray can hold
    /// this, so that no later X-ray takes its place in memory and its key.
    pub fn xray_shared(&self) -> Option<Arc<XRay>> {
        self.selected_entry().and_then(|i| self.entries[i].xray.clone())
    }

    /// Selects row `row`, as a click on it does; its X-ray shows from its top.
    pub fn select_row(&mut self, row: usize) {
        if row < self.visible.len() {
            self.select(Some(row));
            self.scroll = 0;
            self.follow_selection();
        }
    }

    /// Holds back the X-ray of the selected session while a screen shows no session, as the
    /// window's Day does with none selected; the X-ray is asked for again once it is let go.
    pub fn hold_reports(&mut self, hold: bool) {
        self.hold_reports = hold;
    }

    /// Shows the selected session's X-ray full size, as ⏎ does.
    pub fn zoom_in(&mut self) {
        self.zoom = true;
    }

    /// The dearest of the costs known of the listed sessions.
    pub fn dearest(&self) -> Option<f64> {
        self.visible.iter().filter_map(|&i| self.entries[i].glance.as_ref().map(|g| g.cost)).max_by(f64::total_cmp)
    }

    /// The selected row of the list.
    pub fn selected(&self) -> Option<usize> {
        self.selected
    }

    /// The first row on the screen.
    pub fn top(&self) -> usize {
        self.top
    }

    /// Counts the times the list was put in place again after the logs changed; a screen whose
    /// own scrolling would keep other rows on it puts the first row back on `top` then.
    pub fn relisted(&self) -> u32 {
        self.relisted
    }

    /// Takes in the first row the screen shows after it drew the list.
    pub fn set_top(&mut self, top: usize) {
        self.top = top;
    }

    /// The first line of the right pane on the screen.
    pub fn scroll(&self) -> usize {
        self.scroll
    }

    /// Whether the right pane takes the whole screen.
    pub fn zoomed(&self) -> bool {
        self.zoom
    }

    /// Whether the right pane shows the day instead of the X-ray.
    pub fn showing_day(&self) -> bool {
        self.day.is_some()
    }

    /// Takes in the size of the pane the right pane was drawn in, which the day is laid out for.
    pub fn set_pane(&mut self, size: (u16, u16)) {
        self.pane = size;
    }

    /// The size of the pane the right pane was last drawn in.
    pub fn pane(&self) -> (u16, u16) {
        self.pane
    }

    /// Whether a filter is being typed.
    pub fn editing(&self) -> bool {
        self.editing
    }

    pub fn filter(&self) -> &str {
        &self.filter
    }

    /// Whether prices are hidden (see hidden-prices).
    pub fn prices_hidden(&self) -> bool {
        tokprof_core::fmt::prices_hidden()
    }

    /// Hides prices or shows them again, on every screen of this run: the kept X-rays and days
    /// are shown again from what was written, the rest is written anew each frame.
    pub fn set_prices_hidden(&mut self, hidden: bool) {
        tokprof_core::fmt::set_prices_hidden(hidden);
        let show = self.frontend.show;
        for e in &mut self.entries {
            if let Some(raw) = &e.raw_report {
                e.report = Some(show(shown_text(raw)));
            }
        }
        for d in self.days.values_mut() {
            d.text = show(shown_text(&d.raw));
            d.parts = d.raw_parts.as_ref().map(shown_parts);
        }
    }

    /// A day's text and parts, kept as written and as shown.
    fn day_text(&self, date: i64, raw: String, raw_parts: Option<Arc<DayParts>>, changes: u32, size: (u16, u16)) -> DayText<T> {
        let text = (self.frontend.show)(shown_text(&raw));
        let parts = raw_parts.as_ref().map(shown_parts);
        DayText { date, text, raw, raw_parts, parts, changes, size }
    }

    /// The latest status message as it was written, whatever the switch of hidden prices is: it
    /// changes only when a new message comes.
    pub fn status_written(&self) -> &str {
        &self.status.text
    }

    /// Takes this status message, and the text to show while prices are hidden, as a worker would
    /// send them; for the tests of a screen.
    #[doc(hidden)]
    pub fn put_status(&mut self, text: &str, without_money: Option<&str>) {
        self.status = Status { text: text.to_string(), without_money: without_money.map(str::to_string) };
    }

    /// The latest status message, as the screen shows it: while prices are hidden, its amounts
    /// are masked, and a written profile is named without its count of samples.
    pub fn status(&self) -> String {
        if !self.prices_hidden() {
            return self.status.text.clone();
        }
        match &self.status.without_money {
            Some(text) => tokprof_core::fmt::mask(text),
            None => tokprof_core::fmt::mask(&self.status.text),
        }
    }

    /// The list's title, like ` 756 sessions · $2,065 · by time · costing 396… · next = one more
    /// request `, where the amount is the total of the costs known so far.
    pub fn list_title(&self, now: i64) -> String {
        let known: f64 = self.visible.iter().filter_map(|&i| self.entries[i].glance.as_ref().map(|g| g.cost)).sum();
        let pending = self.visible.iter().filter(|&&i| self.entries[i].glance.is_none()).count();
        let waits = match (self.sort, self.waiting_count(now)) {
            (Sort::Waiting, 0) => ", none waits".to_string(),
            (Sort::Waiting, n) => format!(", {n} wait"),
            _ => String::new(),
        };
        format!(
            " {} sessions · {} · by {}{waits}{}{} · next = one more request{} ",
            self.visible.len(),
            usd(known),
            self.sort.name(),
            if self.out_of_date(now) { ", r re-sorts" } else { "" },
            if pending > 0 { format!(" · costing {pending}…") } else { String::new() },
            if self.prices_hidden() { " · prices hidden" } else { "" }
        )
    }

    /// The X-ray pane's title: ` <agent> <id> · <project> `, with ` · updating…` while a newer
    /// X-ray is being computed.
    pub fn report_title(&self) -> String {
        match self.selected_entry() {
            Some(i) => {
                let (e, r) = (&self.entries[i], &self.entries[i].row);
                // The session grew since this X-ray; a new one follows.
                let updating = if e.report.is_some() && e.reported < e.version { " · updating…" } else { "" };
                format!(" {} {} · {}{updating} ", r.file.agent.name(), r.id, r.project)
            }
            None => " X-ray ".to_string(),
        }
    }

    /// What the X-ray pane shows.
    pub fn report(&self) -> Pane<'_, T> {
        match self.selected_entry() {
            Some(i) => {
                let (e, r) = (&self.entries[i], &self.entries[i].row);
                match &e.report {
                    Some(text) => Pane::Text(text),
                    None => Pane::Computing(format!("computing the X-ray of {} ({:.1} MB)…", r.id, r.bytes as f64 / 1e6)),
                }
            }
            None if self.filter.is_empty() => Pane::Empty("no sessions"),
            None => Pane::Empty("no session matches the filter"),
        }
    }

    /// The day shown, if computed, and the noon of the date it shows or will show.
    fn shown_day(&self) -> (Option<&DayText<T>>, i64) {
        let key = self.day.flatten();
        let shown = self.day.and_then(|k| self.days.get(&k));
        let offset = &rhythm::local_offset;
        let date = shown.map(|d| d.date).or(key).unwrap_or_else(|| rhythm::date_of(now_ms(), offset));
        (shown, rhythm::midnight(date, offset) + 12 * 3_600_000)
    }

    /// The day pane's title, like ` day · Tue 2026-11-03 `, with ` · updating…` while a newer
    /// view of the day is being computed.
    pub fn day_title(&self) -> String {
        let (shown, noon) = self.shown_day();
        let updating = if shown.is_some() && self.day_pending.is_some_and(|p| Some(p.0) == self.day) { " · updating…" } else { "" };
        format!(" day · {}{updating} ", local_time(noon, "%a %Y-%m-%d"))
    }

    /// The parts of the day shown, once it is computed: the text above its strip, the strip with
    /// its lanes, and the text below.
    pub fn day_parts(&self) -> Option<&DayParts> {
        self.shown_day().0.and_then(|d| d.parts.as_deref())
    }

    /// Selects the session with this id and goes back to the list with its X-ray, as a click on
    /// its lane in the day does. Returns whether it is listed.
    pub fn open_session(&mut self, session: &str) -> bool {
        let Some(row) = self.row_of(session) else { return false };
        if !self.beside {
            self.day = None;
        }
        self.zoom = false;
        self.select_row(row);
        true
    }

    /// What the day pane shows.
    pub fn day_pane(&self) -> Pane<'_, T> {
        match self.shown_day() {
            (Some(d), _) => Pane::Text(&d.text),
            (None, noon) => Pane::Computing(format!("computing the day of {}…", local_time(noon, "%Y-%m-%d"))),
        }
    }

    /// The keys the footer names in the view shown.
    pub fn footer_keys(&self) -> &'static str {
        if self.day.is_some() {
            " ↑↓ PgUp PgDn scroll · ← → days · esc back · f JFR · o HTML · c handoff · $ prices · q quit"
        } else if self.zoom {
            " ↑↓ PgUp PgDn scroll · ← back · f JFR · o HTML · c handoff · $ prices · q quit · d day"
        } else {
            if self.waiting {
                " ↑↓ move · ⏎ zoom · / filter · s sort: time, cost, next, waiting · r re-sort · f JFR for IntelliJ · o HTML · c handoff · $ prices · q quit · d day"
            } else {
                " ↑↓ move · ⏎ zoom · / filter · s sort: time, cost, next · r re-sort · f JFR for IntelliJ · o HTML · c handoff · $ prices · q quit · d day"
            }
        }
    }

    /// When the next-request cell of a listed session turns to the cold cost after `now`: the
    /// earliest time a listed session's prompt cache goes cold.
    pub fn next_cold(&self, now: i64) -> Option<i64> {
        self.visible
            .iter()
            .filter_map(|&i| self.entries[i].glance.as_ref())
            .filter(|g| g.next_warm.is_some() || g.next_cold.is_some())
            .map(|g| g.cold_at_ms)
            .filter(|&at| at > now && at != i64::MAX)
            .min()
    }
}

/// The command that opens a file with the program registered for it, with the path as it takes
/// it: `open` on macOS, `explorer` on Windows, which misreads `/` in a path, and `xdg-open`
/// elsewhere.
fn opener(path: &Path) -> (&'static str, PathBuf) {
    if cfg!(target_os = "macos") {
        ("open", path.to_path_buf())
    } else if cfg!(windows) {
        ("explorer", PathBuf::from(path.to_string_lossy().replace('/', "\\")))
    } else {
        ("xdg-open", path.to_path_buf())
    }
}

/// The order of the list: the larger number or the text nearer A first, the other way when
/// `reversed`; values not known yet last either way; then the session active last, then the one
/// listed first.
fn order(keys: &[(SortKey, i64)], reversed: bool, a: usize, b: usize) -> Ordering {
    let ((ka, ta), (kb, tb)) = (&keys[a], &keys[b]);
    let by_value = match (ka, kb) {
        (SortKey::Unknown, SortKey::Unknown) => Ordering::Equal,
        (SortKey::Unknown, _) => Ordering::Greater,
        (_, SortKey::Unknown) => Ordering::Less,
        (SortKey::Num(x), SortKey::Num(y)) => y.total_cmp(x),
        (SortKey::Text(x), SortKey::Text(y)) => x.chars().flat_map(char::to_lowercase).cmp(y.chars().flat_map(char::to_lowercase)),
        _ => Ordering::Equal,
    };
    let known = !matches!(ka, SortKey::Unknown) && !matches!(kb, SortKey::Unknown);
    let by_value = if reversed && known { by_value.reverse() } else { by_value };
    by_value.then(tb.cmp(ta)).then(a.cmp(&b))
}

/// The costing of entry `i` at `version`, a job per log.
struct LogByLog<'a> {
    i: usize,
    version: u32,
    logs: xray::Costing<'a>,
    /// The logs not read yet.
    left: std::sync::atomic::AtomicUsize,
    /// Whether the reading of a log panicked.
    failed: std::sync::atomic::AtomicBool,
    /// When its first log's job started.
    started: std::sync::OnceLock<Instant>,
}

impl<'a> LogByLog<'a> {
    fn new(i: usize, version: u32, catalog: &'a Catalog, row: &'a SessionRow, pricing: &'a Pricing, kept: &'a xray::GlanceParts) -> LogByLog<'a> {
        let logs = xray::Costing::new(catalog, row, pricing, now_ms(), Some(kept));
        let left = std::sync::atomic::AtomicUsize::new(logs.logs());
        LogByLog { i, version, logs, left, failed: Default::default(), started: Default::default() }
    }

    /// Reads log `k`; after the session's last log, gives its glance and the time since its
    /// first log's job started, once. A session with a log whose reading panicked counts as one
    /// whose logs could not be read, and the others of the batch go on.
    fn read(&self, k: usize, temp: &[String]) -> Option<(Glance, Duration)> {
        use std::sync::atomic::Ordering::{AcqRel, Relaxed};
        let started = *self.started.get_or_init(Instant::now);
        if crate::contain::run(|| self.logs.read(k)).is_err() {
            self.failed.store(true, Relaxed);
        }
        if self.left.fetch_sub(1, AcqRel) != 1 {
            return None;
        }
        let glance = if self.failed.load(Relaxed) { None } else { crate::contain::run(|| self.logs.finish(now_ms(), temp)).ok() };
        Some((glance.unwrap_or_else(|| Glance { cold_at_ms: i64::MAX, ..Glance::default() }), started.elapsed()))
    }
}

/// The order sessions are costed in: those active since `recent_ms`, the latest first, so that
/// the rows of today and of the day shown fill in first; then the others, the largest logs
/// first, so that the costing does not end on one huge log started last.
fn glance_order(due: &mut [(usize, u32, SessionRow)], recent_ms: i64) {
    let bytes = |r: &SessionRow| r.file.size + r.subagents.iter().map(|s| s.size).sum::<u64>();
    due.sort_by(|(i, _, a), (j, _, b)| {
        match (a.active_ms >= recent_ms, b.active_ms >= recent_ms) {
            (true, true) => b.active_ms.cmp(&a.active_ms),
            (false, false) => bytes(b).cmp(&bytes(a)),
            (x, y) => y.cmp(&x),
        }
        .then(i.cmp(j))
    });
}

/// The start of the current week at `now_ms`: 00:00 local time on its Monday.
pub fn week_start(now_ms: i64, offset: rhythm::Offset) -> i64 {
    let date = rhythm::date_of(now_ms, offset);
    rhythm::midnight(date - tokprof_core::calendar::weekday(date) as i64, offset)
}

pub fn now_ms() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |d| d.as_millis() as i64)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Session `i` in `project`, its log last written `at` seconds after the epoch.
    fn row(i: usize, project: &str, at: u64) -> SessionRow {
        SessionRow {
            file: SessionRef {
                source: "test",
                agent: tokprof_core::source::AgentId::unknown("claude"),
                locator: tokprof_core::source::Locator::File(format!("/x/{i}.jsonl").into()),
                session_id: format!("id{i}"),
                main_id: format!("id{i}"),
                subagent: false,
                size: 1 + at,
                modified_ns: at as i128 * 1_000_000_000,
                created_ms: None,
            },
            subagents: Vec::new(),
            project: project.to_string(),
            folder: String::new(),
            placed: None,
            id: format!("id{i}"),
            session_id: format!("id{i}"),
            bytes: 1 + at,
            active_ms: at as i64 * 1000,
            client: None,
        }
    }

    #[test]
    fn the_sessions_active_lately_are_costed_first_the_latest_first_then_the_largest() {
        // Active at 100, 300 and 200 s, the recent ones from 150 s; sizes 1 + their times, and
        // session 3 of 50 s has a large subagent.
        let mut big = row(3, "p", 50);
        big.subagents.push(SessionRef { size: 1000, ..row(9, "p", 50).file });
        let mut due: Vec<(usize, u32, SessionRow)> =
            vec![(0, 0, row(0, "p", 100)), (1, 0, row(1, "p", 300)), (2, 0, row(2, "p", 200)), (3, 0, big), (4, 0, row(4, "p", 10))];
        glance_order(&mut due, 150_000);
        assert_eq!(due.iter().map(|d| d.0).collect::<Vec<_>>(), [1, 2, 3, 0, 4]);
    }

    /// Session `i`'s row, its log last written `written` seconds after the epoch and the session
    /// last active `active` seconds after it, as when bookkeeping is written to an idle session.
    fn resumed(i: usize, project: &str, written: u64, active: u64) -> SessionRow {
        SessionRow { active_ms: active as i64 * 1000, ..row(i, project, written) }
    }

    /// Texts kept as they arrive.
    fn plain() -> Frontend<String> {
        Frontend { show: |s| s, lines: |t| t.lines().count(), day_layout: |_| rhythm::Layout::TERMINAL }
    }

    fn app_of(rows: Vec<SessionRow>) -> Browser<String> {
        Browser::detached(Arc::new(Catalog::new(Vec::new(), PathBuf::new())), rows, Pricing::defaults(), plain())
    }

    fn app(projects: &[&str]) -> Browser<String> {
        app_of(projects.iter().enumerate().map(|(i, p)| row(i, p, 0)).collect())
    }

    /// 30 sessions, session `i` last active `1000 - i` seconds after the epoch: listed 0, 1, 2…
    fn thirty() -> Browser<String> {
        app_of((0..30).map(|i| row(i, "~/p", 1000 - i as u64)).collect())
    }

    /// A key on a screen 30 rows high: pages of 26 rows, and a right pane of 27 lines.
    fn press(app: &mut Browser<String>, key: Key) -> bool {
        app.on_key(key, Viewport { page: 26, lines: 27 })
    }

    fn take(app: &mut Browser<String>, change: Change) {
        app.notify.tx.send(Note::Change(change)).unwrap();
        app.absorb();
    }

    #[test]
    fn a_page_opens_with_the_platform_s_opener() {
        let (program, path) = opener(Path::new("C:/Users/me/tokprof/a.html"));
        if cfg!(target_os = "macos") {
            assert_eq!((program, path), ("open", PathBuf::from("C:/Users/me/tokprof/a.html")));
        } else if cfg!(windows) {
            assert_eq!((program, path), ("explorer", PathBuf::from(r"C:\Users\me\tokprof\a.html")));
        } else {
            assert_eq!((program, path), ("xdg-open", PathBuf::from("C:/Users/me/tokprof/a.html")));
        }
    }

    /// Session `i` of a store that holds many, last written `at` seconds after the epoch.
    fn stored(i: usize, at: u64) -> SessionRow {
        let mut r = row(i, "~/p", at);
        r.file.locator = Locator::Row { db: "/x/store.db".into(), id: format!("id{i}") };
        r
    }

    #[test]
    fn sessions_of_one_store_are_rows_of_their_own() {
        let mut a = app_of(vec![stored(0, 0), stored(1, 5)]);
        assert_eq!(a.entries.len(), 2);
        take(&mut a, Change::Session(Box::new(stored(0, 10))));
        assert_eq!((a.entries.len(), a.entries[0].version, a.entries[1].version), (2, 2, 1), "only the session that changed");
        take(&mut a, Change::Session(Box::new(stored(2, 20))));
        assert_eq!(a.entries.len(), 3, "a new session of the store joins the list");
        let held = |ids: &[usize]| ids.iter().map(|i| Locator::Row { db: "/x/store.db".into(), id: format!("id{i}") }).collect();
        take(&mut a, Change::Held { store: "/x/other.db".into(), logs: Vec::new() });
        assert!(a.entries.iter().all(|e| !e.gone), "another store's sessions stay");
        take(&mut a, Change::Held { store: "/x/store.db".into(), logs: held(&[0, 1, 2]) });
        assert!(a.entries.iter().all(|e| !e.gone));
        take(&mut a, Change::Held { store: "/x/store.db".into(), logs: held(&[0, 2]) });
        assert_eq!(a.entries.iter().map(|e| e.gone).collect::<Vec<_>>(), [false, true, false], "a session deleted from its store leaves");
        take(&mut a, Change::All(vec![stored(0, 10), stored(2, 20)]));
        assert_eq!(a.entries.iter().map(|e| e.gone).collect::<Vec<_>>(), [false, true, false], "a rescan leaves out the session no longer there");
    }

    #[test]
    fn the_list_follows_the_logs() {
        let mut a = app(&["~/src/a", "~/src/b"]);
        press(&mut a, Key::Down);
        a.entries[1].report = Some("X-ray of b".to_string());
        a.entries[1].reported = 1;

        take(&mut a, Change::Session(Box::new(row(2, "~/src/c", 10))));
        assert_eq!((a.visible.clone(), a.selected_entry()), (vec![2, 0, 1], Some(1)), "a new session goes on top; the cursor stays on its session");

        take(&mut a, Change::Session(Box::new(row(0, "~/src/a", 0))));
        assert_eq!(a.entries[0].version, 1, "an unchanged session stays as it is");

        take(&mut a, Change::Session(Box::new(row(1, "~/src/b", 20))));
        assert_eq!((a.visible.clone(), a.selected_entry()), (vec![2, 0, 1], Some(1)), "a session that grew keeps its row");
        assert_eq!(a.entries[1].row.active_ms, 20_000, "with its new time");
        assert_eq!((a.entries[1].version, a.entries[1].reported), (2, 1));
        a.request_report();
        assert_eq!(a.pending, Some((1, 2)), "and is X-rayed again");

        press(&mut a, Key::Home);
        take(&mut a, Change::Gone("/x/2.jsonl".into()));
        assert_eq!((a.visible.clone(), a.selected_entry()), (vec![0, 1], Some(0)), "a gone session leaves the cursor where it was");

        take(&mut a, Change::All(vec![row(0, "~/src/a", 0), row(2, "~/src/c", 30)]));
        assert_eq!(a.visible, vec![2, 0], "a rescan drops the sessions that are gone and brings back the ones that are there");
        assert_eq!(a.entries[2].version, 2);

        let mut parent = row(0, "~/src/a", 40);
        parent.subagents.push(row(2, "~/src/c", 30).file);
        take(&mut a, Change::Session(Box::new(parent)));
        assert_eq!(a.visible, vec![0], "a log that turns out to be a subagent's leaves the list");
    }

    #[test]
    fn rows_stay_in_place() {
        let mut a = thirty();
        let listed: Vec<usize> = (0..30).collect();
        assert_eq!(a.visible, listed);

        take(&mut a, Change::Session(Box::new(resumed(12, "~/p", 2000, 1000 - 12))));
        assert_eq!(a.visible, listed, "a change that keeps the last activity moves nothing");
        assert_eq!(a.entries[12].version, 2, "the session is costed again");
        assert!(!a.out_of_date(now_ms()), "and the order still holds");

        take(&mut a, Change::Session(Box::new(row(12, "~/p", 3000))));
        assert_eq!(a.visible, listed, "a session that works keeps its row");
        assert_eq!(a.entries[12].row.active_ms, 3_000_000, "and its time updates");

        let before = a.visible.clone();
        let rows: Vec<SessionRow> = a.entries.iter().map(|e| e.row.clone()).collect();
        take(&mut a, Change::All(rows));
        assert_eq!(a.visible, before, "a rescan after dropped events keeps the listed rows in place");

        press(&mut a, Key::Char('s'));
        let by_cost = a.visible.clone();
        for i in [29, 5, 17] {
            let g = xray::Glance { cost: i as f64, ..xray::Glance::default() };
            a.notify.tx.send(Note::Glance(i, a.entries[i].version, g, Duration::ZERO)).unwrap();
        }
        a.absorb();
        assert_eq!(a.visible, by_cost, "costs that arrive in cost order fill in their cells and move no row");
        assert_eq!(a.entries[29].glance.as_ref().map(|g| g.cost), Some(29.0));
    }

    #[test]
    fn rows_on_the_screen_stay_when_rows_come_or_go_above_it() {
        let mut a = thirty();
        a.set_top(10);
        a.select(Some(15));
        let screen = |a: &Browser<String>| a.visible[a.top()..a.top() + 10].to_vec();
        let shown = screen(&a);

        take(&mut a, Change::Session(Box::new(row(30, "~/p", 5000))));
        assert_eq!(a.visible[0], 30, "a new session goes on top in time order");
        assert_eq!((screen(&a), a.selected_entry()), (shown.clone(), Some(15)), "the rows on the screen stay, and so does the selection");
        assert_eq!(a.top(), 11, "the screen moves down by the row that came above it");

        take(&mut a, Change::Gone("/x/3.jsonl".into()));
        assert_eq!((screen(&a), a.selected_entry()), (shown.clone(), Some(15)), "a session that leaves above the screen moves nothing on it");
        assert_eq!(a.top(), 10, "the screen moves up by the row that left above it");

        take(&mut a, Change::Gone("/x/12.jsonl".into()));
        assert_eq!(screen(&a)[..2], shown[..2], "a session that leaves on the screen keeps the rows above it");
        assert_eq!(screen(&a)[2..9], shown[3..10], "and pulls the rows below it up by one");
        assert_eq!(a.selected_entry(), Some(15));
    }

    #[test]
    fn a_click_selects_a_row_by_its_session_and_a_double_click_zooms() {
        let mut a = thirty();
        let row = a.row_of("id7").unwrap();
        assert_eq!(a.session(row), "id7");
        a.scroll = 5;
        a.select_row(row);
        assert_eq!((a.selected(), a.selected_entry(), a.scroll), (Some(row), Some(7), 0), "its X-ray shows from its top");
        a.select_row(99);
        assert_eq!(a.selected(), Some(row), "a row that is not listed selects nothing");
        a.zoom_in();
        assert!(a.zoomed());
        assert_eq!(a.row_of("nope"), None);

        a.show_day(100);
        assert!(a.showing_day() && a.zoomed());
        assert!(a.open_session("id9"), "a click on a lane of the day");
        assert_eq!((a.showing_day(), a.zoomed(), a.selected_entry()), (false, false, Some(9)), "goes back to the list with that session selected");
        assert!(!a.open_session("nope"));
    }

    #[test]
    fn notes_say_what_arrived_and_next_due_when_held_back_work_is_due() {
        let mut a = app(&["~/src/a", "~/src/b"]);
        // `tick` returns what `absorb` does; these sessions cannot be costed without a source.
        assert!(!a.absorb(), "nothing arrived");
        a.entries[0].glanced = 1;
        a.entries[1].glanced = 1;
        assert_eq!(a.next_due(), None, "nothing is held back");
        assert_eq!(a.dearest(), None, "no cost is known yet");
        // Session 1 was costed and took 60 s; it changed since, so its next costing waits.
        let later = Instant::now() + Duration::from_secs(60);
        a.entries[1].glance = Some(xray::Glance { cost: 3.0, ..xray::Glance::default() });
        a.entries[1].glanced = 1;
        a.entries[1].version = 2;
        a.entries[1].glance_after = later;
        assert_eq!(a.next_due(), Some(later), "the costing held back is due then");
        a.entries[0].glance = Some(xray::Glance { cost: 12.0, ..xray::Glance::default() });
        assert_eq!(a.dearest(), Some(12.0));
        take(&mut a, Change::Gone("/x/1.jsonl".into()));
        assert_eq!(a.next_due(), None, "a session that left holds nothing back");
        a.notify.tx.send(Note::Status(String::from("hi").into())).unwrap();
        assert!(a.absorb(), "a note arrived");
    }

    /// Sessions 0..5 last active 1000 - i s after the epoch, costed, with sessions 1, 3 and 4
    /// waiting since 40m, 16m and 2m before `now`.
    fn waiting_app(now: i64) -> Browser<String> {
        let mut a = app_of((0..5).map(|i| row(i, "~/p", 1000 - i as u64)).collect());
        for (i, e) in a.entries.iter_mut().enumerate() {
            let since = match i {
                1 => Some(now - 40 * 60_000),
                3 => Some(now - 16 * 60_000),
                4 => Some(now - 2 * 60_000),
                _ => None,
            };
            e.glance = Some(xray::Glance { cost: 1.0, waiting_since: since, cold_at_ms: i64::MAX, ..xray::Glance::default() });
        }
        a
    }

    fn sessions(a: &Browser<String>) -> Vec<&str> {
        (0..a.len()).map(|r| a.session(r)).collect()
    }

    #[test]
    fn without_the_waiting_option_s_cycles_three_orders() {
        let mut a = waiting_app(now_ms());
        assert_eq!(a.sorts(), [Sort::Time, Sort::Cost, Sort::Next]);
        for _ in 0..3 {
            press(&mut a, Key::Char('s'));
        }
        assert_eq!(a.sort_order(), Sort::Time);
        assert!(a.footer_keys().contains("s sort: time, cost, next · "), "{}", a.footer_keys());
        assert!((0..a.len()).all(|r| !a.cells(r, now_ms()).time.starts_with("waits")), "no row shows a wait");
        a.set_waiting(true);
        assert!(a.footer_keys().contains("s sort: time, cost, next, waiting · "), "{}", a.footer_keys());
        assert_eq!(a.sort_order(), Sort::Time, "the list still starts in time order");
    }

    #[test]
    fn by_waiting_the_longest_wait_comes_first() {
        let now = now_ms();
        let mut a = waiting_app(now);
        a.set_waiting(true);
        for _ in 0..2 {
            press(&mut a, Key::Char('s'));
        }
        a.top = 3;
        press(&mut a, Key::Char('s'));
        assert_eq!(a.top(), 0, "after a sort the list shows from its first row");
        assert_eq!(a.sort_order(), Sort::Waiting);
        assert_eq!(sessions(&a), ["id1", "id3", "id4", "id0", "id2"], "the waits, the longest first, then the others newest first");
        assert!(a.list_title(now).contains("· by waiting, 3 wait · "), "{}", a.list_title(now));
        assert_eq!(a.cells(0, now).time, "waits 40m");
        assert_eq!(a.cells(2, now).time, "waits 2.0m");
        assert!(a.cells(3, now).time.contains(':'), "a row that does not wait shows its time");
        assert_eq!(a.wait(1, now), Some(16 * 60_000));
        assert_eq!(a.next_wait_change(now), Some(now + 6_000), "the 2.0m wait reads 2.1m in 6 s");
        press(&mut a, Key::Char('s'));
        assert_eq!(a.sort_order(), Sort::Time, "back to time after four presses");
        assert!((0..a.len()).all(|r| !a.cells(r, now).time.starts_with("waits")), "no wait by time");
        assert_eq!(a.next_wait_change(now), None);
    }

    #[test]
    fn an_answered_wait_keeps_its_row() {
        let now = now_ms();
        let mut a = waiting_app(now);
        a.set_waiting(true);
        a.sort_by(Sort::Waiting);
        // The user typed in session 3; once it is costed again it no longer waits.
        a.entries[3].glance.as_mut().unwrap().waiting_since = None;
        assert_eq!(sessions(&a)[1], "id3", "the row stays where it is");
        assert!(a.cells(1, now).time.contains(':'));
        assert!(a.list_title(now).contains("· by waiting, 2 wait, r re-sorts · "), "{}", a.list_title(now));
    }

    #[test]
    fn waits_pass_the_limit_and_none_waits() {
        let now = now_ms();
        let mut a = waiting_app(now);
        a.set_waiting(true);
        a.sort_by(Sort::Waiting);
        let later = now + 2 * 3_600_000 - 40 * 60_000;
        assert_eq!(a.waiting_count(later), 2, "the 40m wait passed the 2-hour limit");
        assert!(a.cells(0, later).time.contains(':'));
        for e in &mut a.entries {
            e.glance.as_mut().unwrap().waiting_since = None;
        }
        a.sort_by(Sort::Waiting);
        assert!(a.list_title(now).contains("· by waiting, none waits · "), "{}", a.list_title(now));
        assert_eq!(sessions(&a), ["id0", "id1", "id2", "id3", "id4"], "time order");
        a.set_waiting(false);
        assert_eq!(a.sort_order(), Sort::Time, "turning the option off sorts by time");
    }

    #[test]
    fn r_re_sorts_an_order_out_of_date() {
        let mut a = thirty();
        press(&mut a, Key::Char('j'));
        let title = a.list_title(now_ms());
        assert!(title.contains("· by time · ") && !title.contains("r re-sorts"), "{title}");
        assert!(a.footer_keys().contains("s sort: time, cost, next · r re-sort"), "{}", a.footer_keys());

        take(&mut a, Change::Session(Box::new(row(12, "~/p", 3000))));
        assert_eq!(a.visible[12], 12);
        let title = a.list_title(now_ms());
        assert!(title.contains("· by time, r re-sorts · "), "a request in a session down the list puts the order out of date: {title}");

        press(&mut a, Key::Char('r'));
        assert_eq!((a.visible[0], a.selected_entry()), (12, Some(1)), "r puts that session on top and keeps the selection");
        let title = a.list_title(now_ms());
        assert!(!title.contains("r re-sorts"), "{title}");

        // By next request, a cache that goes cold changes the order with no new note.
        let now = now_ms();
        for (i, e) in a.entries.iter_mut().enumerate() {
            let (warm, cold, cold_at) = if i == 7 { (0.1, 5.0, now + 60_000) } else { (1.0, 1.0, i64::MAX) };
            e.glance = Some(xray::Glance { cost: 10.0, next_warm: Some(warm), next_cold: Some(cold), cold_at_ms: cold_at, ..Default::default() });
        }
        press(&mut a, Key::Char('s'));
        press(&mut a, Key::Char('s'));
        assert_eq!(*a.visible.last().unwrap(), 7, "the cheapest next request goes last while the cache is warm");
        assert!(!a.out_of_date(now));
        assert!(a.out_of_date(now + 120_000), "once the cache is cold, the order is out of date");
        assert_eq!(*a.visible.last().unwrap(), 7, "and the row stays where it is");
    }

    #[test]
    fn keys_move_filter_sort_and_quit() {
        let mut a = app(&["~/src/a", "~/src/beta", "~/src/b2"]);
        assert_eq!(a.selected_entry(), Some(0));
        press(&mut a, Key::Down);
        press(&mut a, Key::Down);
        press(&mut a, Key::Down);
        assert_eq!(a.selected_entry(), Some(2), "stops at the last row");

        for c in "/b".chars() {
            press(&mut a, Key::Char(c));
        }
        assert!(a.editing);
        assert_eq!(a.visible, vec![1, 2]);
        assert_eq!(a.selected_entry(), Some(2), "keeps the selected session when it still matches");
        press(&mut a, Key::Enter);
        press(&mut a, Key::Esc);
        assert!(a.filter.is_empty() && a.visible.len() == 3);

        let glance = |cost, next| xray::Glance { cost, next_warm: Some(next), next_cold: Some(next), cold_at_ms: i64::MAX, ..Default::default() };
        for (e, g) in a.entries.iter_mut().zip([Some(glance(1.0, 9.0)), Some(glance(5.0, 0.1)), None]) {
            e.glance = g;
        }
        press(&mut a, Key::Char('s'));
        assert_eq!(a.visible, vec![1, 0, 2], "most expensive first, unknown last");
        press(&mut a, Key::Char('s'));
        assert_eq!(a.visible, vec![0, 1, 2], "dearest next request first");
        press(&mut a, Key::Char('s'));
        press(&mut a, Key::Char('s'));

        press(&mut a, Key::Enter);
        assert!(a.zoom);
        // 40 lines in a pane of 27 (30 rows less the footer and the borders) scroll by 13.
        a.entries[2].report = Some(vec!["line"; 40].join("\n"));
        press(&mut a, Key::Down);
        assert_eq!((a.scroll, a.selected_entry()), (1, Some(2)), "arrows scroll the report when zoomed");
        for _ in 0..3 {
            press(&mut a, Key::PageDown);
        }
        assert_eq!(a.scroll, 13, "scrolling stops at the last page");
        assert!(press(&mut a, Key::Esc) && !a.zoom);
        assert!(!press(&mut a, Key::Char('q')));
    }

    /// Session `i` of `agent` in `project`, last active `at` seconds after the epoch.
    fn of_agent(i: usize, agent: &str, project: &str, at: u64) -> SessionRow {
        let mut r = row(i, project, at);
        r.file.agent = tokprof_core::source::AgentId::unknown(agent);
        r
    }

    /// Four sessions; the last one is still being costed.
    fn columns_app() -> Browser<String> {
        let mut a = app_of(vec![
            of_agent(0, "claude", "~/b", 4000),
            of_agent(1, "codex", "~/a", 3000),
            of_agent(2, "claude", "~/c", 2000),
            of_agent(3, "codex", "~/d", 1000),
        ]);
        let glance = |cost, title: &str, started: i64, requests, avoidable, cold_returns, model: &str, next| xray::Glance {
            cost,
            title: Some(title.into()),
            started_ms: Some(started * 1000),
            requests,
            avoidable,
            cold_returns,
            models: vec![(model.into(), 5)],
            next_warm: Some(next),
            next_cold: Some(next),
            cold_at_ms: i64::MAX,
            ..Default::default()
        };
        a.entries[0].glance = Some(glance(3.0, "Beta", 1000, 30, 2.0, 1, "m-b", 0.5));
        a.entries[1].glance = Some(glance(1.0, "alpha", 2900, 10, 5.0, 3, "m-a", 0.2));
        a.entries[2].glance = Some(glance(2.0, "gamma", 500, 20, 0.0, 0, "m-c", 0.9));
        a
    }

    #[test]
    fn every_column_sorts_both_ways_with_unknown_values_last() {
        let mut a = columns_app();
        let expected = [
            (Sort::Time, ["id0", "id1", "id2", "id3"], ["id3", "id2", "id1", "id0"]),
            (Sort::Agent, ["id0", "id2", "id1", "id3"], ["id1", "id3", "id0", "id2"]),
            (Sort::Project, ["id1", "id0", "id2", "id3"], ["id3", "id2", "id0", "id1"]),
            (Sort::Title, ["id1", "id0", "id2", "id3"], ["id2", "id0", "id1", "id3"]),
            (Sort::Started, ["id1", "id0", "id2", "id3"], ["id2", "id0", "id1", "id3"]),
            (Sort::Duration, ["id0", "id2", "id1", "id3"], ["id1", "id2", "id0", "id3"]),
            (Sort::Requests, ["id0", "id2", "id1", "id3"], ["id1", "id2", "id0", "id3"]),
            (Sort::Cost, ["id0", "id2", "id1", "id3"], ["id1", "id2", "id0", "id3"]),
            (Sort::Avoidable, ["id1", "id0", "id2", "id3"], ["id2", "id0", "id1", "id3"]),
            (Sort::Cold, ["id1", "id0", "id2", "id3"], ["id2", "id0", "id1", "id3"]),
            (Sort::Next, ["id2", "id0", "id1", "id3"], ["id1", "id0", "id2", "id3"]),
            (Sort::Model, ["id1", "id0", "id2", "id3"], ["id2", "id0", "id1", "id3"]),
        ];
        assert_eq!(expected.iter().map(|e| e.0).collect::<Vec<_>>(), Sort::COLUMNS, "every column of the table");
        for (sort, first, second) in expected {
            // A first click comes from another column.
            a.sort_by(if sort == Sort::Time { Sort::Cost } else { Sort::Time });
            a.sort_by_column(sort);
            assert_eq!((sessions(&a), a.sort_reversed()), (first.to_vec(), false), "a first click on {}", sort.name());
            a.sort_by_column(sort);
            assert_eq!((sessions(&a), a.sort_reversed()), (second.to_vec(), true), "a second click on {}", sort.name());
        }
        // `alpha` before `Beta`: text ignores case.
        a.set_sort(Sort::Title, false);
        assert_eq!(&sessions(&a)[..2], ["id1", "id0"]);
        // `s` goes on with time, in its first direction.
        press(&mut a, Key::Char('s'));
        assert_eq!((a.sort_order(), a.sort_reversed(), sessions(&a)), (Sort::Time, false, vec!["id0", "id1", "id2", "id3"]));
        press(&mut a, Key::Char('s'));
        assert_eq!(a.sort_order(), Sort::Cost);
        assert!(a.list_title(now_ms()).contains(" · by cost"), "{}", a.list_title(now_ms()));
    }

    #[test]
    fn duration_sorts_by_the_span_from_the_first_request_to_the_last_as_the_cell_reads_it() {
        // id0 was active long after its last request; id1 worked longer but stopped at once.
        let mut a = app_of(vec![row(0, "~/p", 10_000), row(1, "~/p", 5_000)]);
        let span = |started: i64, ended: i64| xray::Glance {
            started_ms: Some(started * 1000),
            ended_ms: Some(ended * 1000),
            cold_at_ms: i64::MAX,
            ..Default::default()
        };
        a.entries[0].glance = Some(span(1_000, 2_000));
        a.entries[1].glance = Some(span(1_000, 5_000));
        a.sort_by_column(Sort::Duration);
        assert_eq!(sessions(&a), ["id1", "id0"], "4,000 s before 1,000 s, not 9,000 s to the last activity");
    }

    #[test]
    fn ties_go_newest_last_activity_first_in_both_directions() {
        let mut a = app_of(vec![row(0, "~/p", 1000), row(1, "~/p", 3000), row(2, "~/p", 2000)]);
        for e in &mut a.entries {
            e.glance = Some(xray::Glance { avoidable: 1.0, cold_at_ms: i64::MAX, ..Default::default() });
        }
        a.sort_by_column(Sort::Avoidable);
        assert_eq!(sessions(&a), ["id1", "id2", "id0"]);
        a.sort_by_column(Sort::Avoidable);
        assert_eq!(sessions(&a), ["id1", "id2", "id0"]);
        a.sort_by_column(Sort::Project);
        assert_eq!(sessions(&a), ["id1", "id2", "id0"], "one project");
    }

    #[test]
    fn rows_stay_in_place_in_a_reversed_order_as_costs_arrive() {
        let mut a = columns_app();
        a.sort_by_column(Sort::Avoidable);
        a.sort_by_column(Sort::Avoidable);
        let before = sessions(&a).iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let g = xray::Glance { avoidable: 0.5, cold_at_ms: i64::MAX, ..Default::default() };
        a.notify.tx.send(Note::Glance(3, a.entries[3].version, g, Duration::ZERO)).unwrap();
        a.absorb();
        assert_eq!(sessions(&a), before, "the cost fills in its cell and moves no row");
        assert!(a.out_of_date(now_ms()), "and r would sort it in");
        press(&mut a, Key::Char('r'));
        assert_eq!((sessions(&a), a.sort_reversed()), (vec!["id2", "id3", "id0", "id1"], true), "r keeps the direction");
    }

    #[test]
    fn quick_filters_narrow_the_list_and_agents_keep_any_of_theirs() {
        let now = now_ms();
        let mut a = columns_app();
        // id0 and id1 are warm for 10 minutes more, id2 went cold a minute ago; id3 is not costed.
        for (i, cold_at) in [(0, now + 600_000), (1, now + 600_000), (2, now - 60_000)] {
            let g = a.entries[i].glance.as_mut().unwrap();
            g.cold_at_ms = cold_at;
        }
        let warm = QuickFilters { warm: true, ..QuickFilters::default() };
        let codex = QuickFilters { agents: vec!["codex".into()], ..QuickFilters::default() };
        assert_eq!((a.quick_count(&warm, now), a.quick_count(&codex, now)), (2, 2), "each pill counts what it alone keeps");
        a.set_quick_filters(QuickFilters { warm: true, agents: vec!["codex".into()], ..QuickFilters::default() });
        assert_eq!(sessions(&a), ["id1"], "the warm Codex sessions");
        a.set_quick_filters(QuickFilters { agents: vec!["claude".into(), "codex".into()], ..QuickFilters::default() });
        assert_eq!(sessions(&a).len(), 4, "either agent");
        a.set_quick_filters(QuickFilters { agents: vec!["claude".into()], project: Some("~/c".into()), ..QuickFilters::default() });
        assert_eq!(sessions(&a), ["id2"]);
        // The text filter narrows the pills' counts too.
        a.set_quick_filters(QuickFilters::default());
        a.set_filter("codex");
        assert_eq!((a.quick_count(&warm, now), a.quick_count(&codex, now)), (1, 2));
        assert_eq!(a.agents(), [("codex".to_string(), 2)]);
        a.set_filter("");
        assert_eq!(a.projects().len(), 4);
        assert!(a.quick_filters().is_empty());
    }

    #[test]
    fn a_quick_filter_keeps_the_selection_while_it_keeps_the_session() {
        let mut a = columns_app();
        press(&mut a, Key::Down);
        assert_eq!(a.selected_entry(), Some(1));
        a.set_quick_filters(QuickFilters { agents: vec!["codex".into()], ..QuickFilters::default() });
        assert_eq!((sessions(&a), a.selected_entry()), (vec!["id1", "id3"], Some(1)), "the selected session stays selected");
        a.set_quick_filters(QuickFilters { agents: vec!["claude".into()], ..QuickFilters::default() });
        assert_eq!(a.selected(), Some(0), "otherwise the first row");
    }

    #[test]
    fn the_clock_takes_out_a_session_that_goes_cold_or_falls_silent() {
        let now = now_ms();
        let mut a = columns_app();
        a.entries[0].glance.as_mut().unwrap().cold_at_ms = now + 60_000;
        a.entries[1].glance.as_mut().unwrap().cold_at_ms = now + 600_000;
        a.set_quick_filters(QuickFilters { warm: true, ..QuickFilters::default() });
        assert_eq!(sessions(&a), ["id0", "id1"]);
        assert_eq!(a.next_filter_change(now), Some(now + 60_000));
        a.follow_clock(now + 60_000);
        assert_eq!(sessions(&a), ["id1"], "gone cold, gone from the list");
        assert_eq!(a.quick_count(a.quick_filters(), now + 60_000), 1);

        let mut a = columns_app();
        a.entries[2].glance.as_mut().unwrap().working_last = Some(now - 14 * 60_000);
        a.set_quick_filters(QuickFilters { running: true, ..QuickFilters::default() });
        assert_eq!(sessions(&a), ["id2"]);
        assert_eq!(a.next_filter_change(now), Some(now + 60_000));
        a.follow_clock(now + 60_000);
        assert!(sessions(&a).is_empty(), "a silence of 15 minutes");

        // A session that starts running joins the list when its glance arrives, and one that
        // fell silent long ago stays out.
        a.entries[2].glance.as_mut().unwrap().working_last = Some(now - 20 * 60_000);
        let g = xray::Glance { working_last: Some(now), cold_at_ms: i64::MAX, ..Default::default() };
        a.notify.tx.send(Note::Glance(3, a.entries[3].version, g, Duration::ZERO)).unwrap();
        a.absorb();
        assert_eq!(sessions(&a), ["id3"]);
    }

    #[test]
    fn this_week_starts_on_monday_at_midnight() {
        let offset = &rhythm::local_offset;
        let now = now_ms();
        let monday = week_start(now, offset);
        assert!(monday <= now && now - monday < 7 * 86_400_000 + 3_600_000);
        assert_eq!(tokprof_core::calendar::weekday(rhythm::date_of(monday, offset)), 0);
        assert_eq!((monday + offset(monday)).rem_euclid(86_400_000), 0, "00:00 local time");
        let secs = |ms: i64| (ms / 1000) as u64;
        let mut a = app_of(vec![row(0, "~/p", secs(monday)), row(1, "~/p", secs(monday) - 1), row(2, "~/p", secs(now))]);
        a.set_quick_filters(QuickFilters { this_week: true, ..QuickFilters::default() });
        assert_eq!(sessions(&a), ["id2", "id0"], "Monday 00:00 is in the week, Sunday 23:59:59 is not");
        let next = a.next_filter_change(now).expect("the end of the week");
        assert_eq!(tokprof_core::calendar::weekday(rhythm::date_of(next, offset)), 0);
        assert!(next > now && next - monday >= 6 * 86_400_000);
    }

    #[test]
    fn this_week_on_a_thursday_starts_on_the_monday_before() {
        // Thursday 12 November 2026, 15:00 in a zone one hour east of UTC.
        let cet = |_: i64| 3_600_000;
        let thursday = 1_793_574_000_000 + 10 * 86_400_000 + 15 * 3_600_000;
        assert_eq!(week_start(thursday, &cet), 1_793_574_000_000 + 7 * 86_400_000, "Monday 9 November 00:00");
        assert_eq!(week_start(1_793_574_000_000 + 7 * 86_400_000, &cet), 1_793_574_000_000 + 7 * 86_400_000, "Monday 00:00 itself");
    }

    #[test]
    fn all_sessions_counts_what_the_filters_hide_and_starts_at_the_first_start() {
        let mut a = columns_app();
        a.set_quick_filters(QuickFilters { agents: vec!["codex".into()], ..QuickFilters::default() });
        a.set_filter("~/d");
        assert_eq!(a.len(), 1);
        // id2 started at 500 s; id3 has no glance and was last active at 1000 s.
        assert_eq!(a.all_sessions(), (4, Some(500_000)), "every session, the earliest start");
        a.entries[2].gone = true;
        assert_eq!(a.all_sessions(), (3, Some(1_000_000)), "a gone session is not counted");
    }

    #[test]
    fn titles_match_only_where_the_window_asks() {
        let mut a = columns_app();
        a.entries[2].glance.as_mut().unwrap().title = Some("Python chat bugs".into());
        a.set_filter("python");
        assert!(sessions(&a).is_empty(), "`tokprof ui` matches agent, project and id only");
        assert!(!a.match_titles());
        a.set_match_titles(true);
        assert_eq!(sessions(&a), ["id2"], "the window's filter matches the title, ignoring case");
        a.set_filter("~/a");
        assert_eq!(sessions(&a), ["id1"], "and still the project");
        // A title that arrives with a glance brings its session into the list.
        a.set_filter("delta");
        assert!(sessions(&a).is_empty());
        let g = xray::Glance { title: Some("Delta report".into()), cold_at_ms: i64::MAX, ..Default::default() };
        a.notify.tx.send(Note::Glance(3, a.entries[3].version, g, Duration::ZERO)).unwrap();
        a.absorb();
        assert_eq!(sessions(&a), ["id3"]);
    }

    #[test]
    fn the_listed_sessions_name_their_store_keys() {
        let mut a = columns_app();
        a.set_quick_filters(QuickFilters { agents: vec!["codex".into()], ..QuickFilters::default() });
        let keys = a.store_keys();
        assert_eq!(keys, [("codex", "id1"), ("codex", "id3")].into_iter().collect());
        assert_eq!(a.glance(0).map(|g| g.requests), Some(10));
    }

    #[test]
    fn ctrl_c_quits_while_a_filter_is_typed_and_q_is_typed_into_it() {
        let mut a = app(&["~/src/a"]);
        press(&mut a, Key::Char('/'));
        assert!(press(&mut a, Key::Char('q')), "q is typed into the filter");
        assert_eq!(a.filter, "q");
        assert!(!press(&mut a, Key::Interrupt), "Ctrl+C quits");
    }

    #[test]
    fn the_next_cold_cache_is_the_first_of_the_listed_sessions() {
        let mut a = app(&["~/src/a", "~/src/b", "~/src/c", "~/src/d"]);
        let now = 1_000_000;
        let glance = |cold_at_ms| Some(xray::Glance { cost: 10.0, next_warm: Some(0.1), next_cold: Some(2.0), cold_at_ms, ..Default::default() });
        a.entries[0].glance = glance(now + 300_000);
        a.entries[1].glance = glance(now + 60_000);
        a.entries[2].glance = glance(now - 1);
        a.entries[3].glance = Some(xray::Glance { cost: 10.0, next_warm: None, next_cold: None, cold_at_ms: now + 10_000, ..Default::default() });
        assert_eq!(a.next_cold(now), Some(now + 60_000), "a cache already cold and a session without a forecast change no cell");
        let row = a.visible.iter().position(|&i| i == 1).unwrap();
        assert_eq!(a.cells(row, now + 59_999).next, Some(("$0.10   1%".to_string(), false)), "warm until then");
        assert_eq!(a.cells(row, now + 60_000).next, Some(("$2.00  20%".to_string(), true)), "cold from that moment");

        for c in "/src/a".chars() {
            press(&mut a, Key::Char(c));
        }
        assert_eq!(a.next_cold(now), Some(now + 300_000), "only the listed sessions count");
        assert_eq!(a.next_cold(now + 300_000), None, "and none goes cold after the last");
    }

    /// The day view the worker would send for `key`, showing `date`.
    fn day_note(app: &mut Browser<String>, key: Option<i64>, date: i64, changes: u32, text: &str) {
        app.notify.tx.send(Note::Day(key, date, changes, app.pane, 4, text.to_string(), None, Duration::ZERO)).unwrap();
        app.absorb();
    }

    /// The day pane's text, or what it says while the day is being computed.
    fn day_body(app: &Browser<String>) -> String {
        match app.day_pane() {
            Pane::Text(t) => t.clone(),
            Pane::Computing(t) => t,
            Pane::Empty(t) => t.to_string(),
        }
    }

    /// The full-screen pane of a screen 160 columns by 20 rows: all of it but the footer.
    const FULL: (u16, u16) = (160, 19);

    fn today() -> i64 {
        rhythm::date_of(now_ms(), &rhythm::local_offset)
    }

    fn label(date: i64, format: &str) -> String {
        local_time(rhythm::midnight(date, &rhythm::local_offset) + 12 * 3_600_000, format)
    }

    #[test]
    fn d_shows_the_day_and_d_again_the_xray() {
        let mut a = app(&["~/src/a"]);
        press(&mut a, Key::Char('d'));
        a.set_pane(FULL);
        let title = a.day_title();
        assert!(title.contains(&format!(" day · {} ", label(today(), "%a %Y-%m-%d"))), "{title}");
        assert!(matches!(a.day_pane(), Pane::Computing(_)));
        assert!(day_body(&a).contains(&format!("computing the day of {}…", label(today(), "%Y-%m-%d"))), "{}", day_body(&a));
        a.request_day();
        assert!(a.zoom, "the day takes the whole screen");
        assert_eq!(a.day_pending, Some((None, 0, FULL, None)), "the day is asked for at the screen's width");
        day_note(&mut a, None, today() - 1, 0, "tokprof · day\nday       …");
        let title = a.day_title();
        assert!(title.contains(&format!(" day · {} ", label(today() - 1, "%a %Y-%m-%d"))), "the latest action's day: {title}");
        assert!(day_body(&a).contains("tokprof · day"), "{}", day_body(&a));
        assert_eq!(a.day_axis, Some(4), "the first day sets the hour strips start at");
        press(&mut a, Key::Char('d'));
        assert!(a.day.is_none() && !a.zoom, "d goes back to the list with the X-ray");
        assert!(!a.showing_day());
    }

    #[test]
    fn arrows_step_through_days_but_not_past_the_latest() {
        let mut a = app(&["~/src/a"]);
        press(&mut a, Key::Char('['));
        assert_eq!(a.day, None, "the brackets need the day view");
        press(&mut a, Key::Char('d'));
        press(&mut a, Key::Left);
        assert_eq!(a.day, Some(None), "the latest day is not known before it is computed");
        a.set_pane(FULL);
        day_note(&mut a, None, 100, 0, "latest");
        press(&mut a, Key::Left);
        press(&mut a, Key::Left);
        press(&mut a, Key::Right);
        assert_eq!(a.day, Some(Some(99)));
        press(&mut a, Key::Right);
        assert_eq!(a.day, Some(None), "back on the latest day");
        press(&mut a, Key::Right);
        assert_eq!(a.day, Some(None), "→ on the latest day does nothing");
        for (back, on) in [(Key::Char('h'), Key::Char('l')), (Key::Char('['), Key::Char(']'))] {
            press(&mut a, back);
            assert_eq!(a.day, Some(Some(99)), "{back:?} steps back");
            press(&mut a, on);
            assert_eq!(a.day, Some(None), "{on:?} steps on");
        }
    }

    #[test]
    fn the_day_goes_full_screen_and_the_footer_names_its_keys() {
        let mut a = app(&["~/src/a"]);
        assert!(a.footer_keys().ends_with(" · q quit · d day"), "the list's footer");
        press(&mut a, Key::Char('d'));
        a.set_pane(FULL);
        day_note(&mut a, None, 100, 0, &vec!["line"; 40].join("\n"));
        assert_eq!(a.footer_keys(), " ↑↓ PgUp PgDn scroll · ← → days · esc back · f JFR · o HTML · c handoff · $ prices · q quit");
        press(&mut a, Key::Enter);
        assert!(a.zoom && a.showing_day(), "full screen");
        press(&mut a, Key::Down);
        assert_eq!(a.scroll, 1, "the full-screen day scrolls");
        press(&mut a, Key::Left);
        assert_eq!((a.day, a.zoom, a.scroll), (Some(Some(99)), true, 0), "← steps to the day before, full screen");
        a.request_day();
        assert_eq!(a.day_pending, Some((Some(99), 0, FULL, Some(4))), "the day before starts its strip at the first day's hour");
        for key in [Key::Esc, Key::Char('d'), Key::Backspace] {
            if a.day.is_none() {
                press(&mut a, Key::Char('d'));
            }
            assert!(a.day.is_some() && a.zoom);
            assert!(press(&mut a, key), "{key:?} does not quit");
            assert_eq!((a.day, a.zoom), (None, false), "{key:?} goes back to the list");
        }
    }

    #[test]
    fn the_current_day_follows_the_logs_and_a_past_day_stays() {
        let mut a = app(&["~/src/a"]);
        press(&mut a, Key::Char('d'));
        a.set_pane(FULL);
        day_note(&mut a, None, 100, 0, "latest");
        a.request_day();
        assert_eq!(a.day_pending, None, "fresh: nothing to ask");
        take(&mut a, Change::Session(Box::new(row(0, "~/src/a", 5))));
        a.request_day();
        assert_eq!(a.day_pending, Some((None, 1, FULL, Some(4))), "a log changed: computed again");
        assert!(a.day_title().contains(" · updating…"), "the old view shows until the new one is ready");
        day_note(&mut a, None, 100, 1, "latest again");
        assert!(!a.day_title().contains("updating"));
        // A past day, once computed, shows at once though logs changed since.
        press(&mut a, Key::Char('['));
        day_note(&mut a, Some(99), 99, 1, "the day before");
        take(&mut a, Change::Session(Box::new(row(0, "~/src/a", 6))));
        press(&mut a, Key::Char(']'));
        press(&mut a, Key::Char('['));
        a.request_day();
        assert_eq!(a.day_pending, None, "the past day is not asked for again");
        assert!(day_body(&a).contains("the day before"), "and shows at once");
        press(&mut a, Key::Char(']'));
        a.request_day();
        assert_eq!(a.day_pending, Some((None, 2, FULL, Some(4))), "the current day is, since logs changed");
    }

    /// Seconds after the epoch at `hour` local time on `date`.
    fn at(date: i64, hour: i64) -> u64 {
        ((rhythm::midnight(date, &rhythm::local_offset) + hour * 3_600_000) / 1000) as u64
    }

    #[test]
    fn the_window_s_mode_keeps_a_day_beside_the_list_and_the_arrows_step_it() {
        let mut a = thirty();
        a.keep_day_beside();
        assert_eq!(a.day, Some(None), "the latest day from the start");
        assert!(!a.zoom, "beside the list, not over it");
        a.set_pane(FULL);
        day_note(&mut a, None, 100, 0, "latest");
        assert!(a.day_is_latest());
        press(&mut a, Key::Left);
        assert_eq!(a.day, Some(Some(99)), "← steps the day, not out of the X-ray");
        assert!(!a.day_is_latest());
        press(&mut a, Key::Right);
        assert_eq!(a.day, Some(None));
        for (back, on) in [(Key::Char('h'), Key::Char('l')), (Key::Char('['), Key::Char(']'))] {
            press(&mut a, back);
            assert_eq!(a.day, Some(Some(99)), "{back:?} steps back");
            press(&mut a, on);
            assert_eq!(a.day, Some(None), "{on:?} steps on");
        }
        a.step_day_by(-3);
        assert_eq!(a.day, Some(Some(97)), "the buttons step the day too");
        a.show_latest_day();
        assert!(a.day_is_latest(), "Today goes back to the latest day");
        press(&mut a, Key::Enter);
        assert!(a.zoom, "⏎ shows the X-ray full size");
        press(&mut a, Key::Char('j'));
        assert_eq!(a.selected(), Some(0), "full size, j scrolls instead of moving");
        assert!(press(&mut a, Key::Esc) && !a.zoom, "esc ends full size");
        assert_eq!(a.day, Some(None), "and the day stays");
        press(&mut a, Key::Char('/'));
        press(&mut a, Key::Char('q'));
        assert_eq!(a.filter(), "q", "q is typed into a filter");
        press(&mut a, Key::Enter);
        assert!(!a.zoom, "⏎ ends typing the filter");
        assert!(press(&mut a, Key::Esc) && a.filter().is_empty(), "esc clears the filter first");
        assert!(!press(&mut a, Key::Esc), "then quits");
    }

    #[test]
    fn selecting_a_session_shows_its_day() {
        let (now, offset) = (today(), &rhythm::local_offset);
        let latest = rhythm::date_of(now_ms(), offset);
        // Session 0 was active this afternoon, session 1 two days ago at 16:00, session 2 three
        // days ago at 01:00, which belongs to the day before by the five-hour rule.
        let mut a = app_of(vec![row(0, "~/a", at(now, 13)), row(1, "~/b", at(now - 2, 16)), row(2, "~/c", at(now - 3, 1))]);
        a.keep_day_beside();
        a.set_pane(FULL);
        day_note(&mut a, None, latest, 0, "latest");
        press(&mut a, Key::Char('j'));
        assert_eq!(a.day, Some(Some(now - 2)), "the day of its last activity");
        a.select_row(2);
        assert_eq!(a.day, Some(Some(now - 4)), "a night's work belongs to the day before");
        press(&mut a, Key::Left);
        assert_eq!(a.day, Some(Some(now - 5)));
        press(&mut a, Key::Char('d'));
        assert_eq!(a.day, Some(Some(now - 4)), "d shows the selected session's day again");
        press(&mut a, Key::Char('g'));
        assert_eq!(a.day, Some(None), "the latest day for a session of it");
        assert!(a.open_session("id1") && a.day == Some(Some(now - 2)) && a.selected() == Some(1), "a lane's click keeps the day beside");

        // A filter being typed moves the selection to what it leaves, and the day stays.
        press(&mut a, Key::Char('g'));
        assert_eq!(a.day, Some(None));
        for c in "/~/c".chars() {
            press(&mut a, Key::Char(c));
        }
        assert_eq!((a.selected().map(|r| a.session(r)), a.day), (Some("id2"), Some(None)), "the filter leaves only ~/c, and the day stays");
        press(&mut a, Key::Enter);
        assert_eq!(a.day, Some(None), "and stays once it is typed");
        press(&mut a, Key::Char('d'));
        assert_eq!(a.day, Some(Some(now - 4)), "d shows the selected session's day");
    }

    #[test]
    fn the_terminal_keeps_its_keys() {
        let mut a = thirty();
        press(&mut a, Key::Right);
        assert!(a.zoom && a.day.is_none(), "→ opens the X-ray full screen");
        press(&mut a, Key::Left);
        assert!(!a.zoom);
        a.select_row(5);
        assert_eq!(a.day, None, "a selection shows no day");
    }

    #[test]
    fn the_glance_gives_the_row_its_title_and_the_lane_its_cache_life() {
        let mut a = app(&["~/a", "~/b"]);
        let (last, cold_at) = (1_000_000, 4_600_000);
        a.entries[0].glance = Some(xray::Glance {
            cost: 1.0,
            next_warm: Some(0.1),
            next_cold: Some(2.0),
            cold_at_ms: cold_at,
            last_ms: last,
            title: Some("Fix the export".into()),
            waiting_since: None,
            ..Default::default()
        });
        a.entries[1].glance = Some(xray::Glance { cost: 2.0, cold_at_ms: i64::MAX, ..Default::default() });
        assert_eq!(a.cache_life("id0"), Some((last, cold_at)));
        assert_eq!(a.cache_life("id1"), None, "no request, no cache");
        assert_eq!(a.cache_life("nobody"), None);
        let row = a.row_of("id0").unwrap();
        let warm = a.cells(row, cold_at - 1);
        assert_eq!((warm.title, warm.warm_until, warm.next_usd), (Some("Fix the export"), Some(cold_at), Some(0.1)));
        let cold = a.cells(row, cold_at);
        assert_eq!((cold.warm_until, cold.next_usd), (None, Some(2.0)), "cold: no countdown, the cold cost");
        assert_eq!(a.cells(a.row_of("id1").unwrap(), 0).title, None);
        // A cache without a known lifetime: warm for good, and no time to count down to.
        a.entries[1].glance =
            Some(xray::Glance { cost: 2.0, next_warm: Some(0.3), next_cold: Some(3.0), cold_at_ms: i64::MAX, last_ms: last, ..Default::default() });
        let never = a.cells(a.row_of("id1").unwrap(), last + 1);
        assert_eq!((never.warm_until, never.next_usd), (None, Some(0.3)), "never cold: no countdown, the warm cost");
    }

    #[test]
    fn the_dollar_key_hides_and_shows_prices() {
        tokprof_core::fmt::with_prices(false, || {
            let mut a = app(&["~/a"]);
            let version = a.entries[0].version;
            a.entries[0].glance = Some(xray::Glance { cost: 2065.0, cold_at_ms: i64::MAX, ..Default::default() });
            a.notify.tx.send(Note::Report(0, version, "spend $27.37 · rent $5.21 · $HOME".into(), None, Duration::ZERO)).unwrap();
            a.absorb();
            day_note(&mut a, None, 20_000, 0, "6 cold returns, $3.57 in their first requests");
            assert!(a.list_title(0).contains("$2,065"));
            press(&mut a, Key::Char('$'));
            assert!(a.prices_hidden());
            assert!(a.list_title(0).contains("$•,•••") && a.list_title(0).ends_with(" · prices hidden "), "{}", a.list_title(0));
            assert!(matches!(a.report(), Pane::Text(t) if t == "spend $••.•• · rent $•.•• · $HOME"), "the kept X-ray is masked");
            assert_eq!(a.days[&None].text, "6 cold returns, $•.•• in their first requests", "and the kept day");
            // An X-ray that arrives while prices are hidden is masked too.
            a.notify.tx.send(Note::Report(0, version + 1, "cost $8.53".into(), None, Duration::ZERO)).unwrap();
            a.absorb();
            assert!(matches!(a.report(), Pane::Text(t) if t == "cost $•.••"));
            press(&mut a, Key::Char('$'));
            assert!(!a.prices_hidden() && !a.list_title(0).contains("prices hidden"));
            assert!(matches!(a.report(), Pane::Text(t) if t == "cost $8.53"), "shown again from what was written");
            // Typed into a filter, `$` is a character of it.
            for c in "/$".chars() {
                press(&mut a, Key::Char(c));
            }
            assert!(!a.prices_hidden() && a.filter() == "$");
        });
    }

    #[test]
    fn a_written_profile_shows_no_money_while_prices_are_hidden() {
        tokprof_core::fmt::with_prices(false, || {
            let mut a = app(&["~/a"]);
            let wrote = Status { text: "wrote 27,370 samples (1 = $0.001) to ~/p/a.jfr".into(), without_money: Some("wrote samples to ~/p/a.jfr".into()) };
            a.notify.tx.send(Note::Status(wrote)).unwrap();
            a.absorb();
            assert_eq!(a.status(), "wrote 27,370 samples (1 = $0.001) to ~/p/a.jfr");
            press(&mut a, Key::Char('$'));
            assert_eq!(a.status(), "wrote samples to ~/p/a.jfr", "neither the unit nor the count of samples");
            a.notify.tx.send(Note::Status(String::from("export failed: $5 left").into())).unwrap();
            a.absorb();
            assert_eq!(a.status(), "export failed: $• left", "another status is masked");
            press(&mut a, Key::Char('$'));
            assert_eq!(a.status(), "export failed: $5 left");
        });
    }

    #[test]
    fn the_x_ray_arrives_with_its_text() {
        let mut a = app(&["~/a"]);
        assert!(a.xray().is_none());
        let version = a.entries[0].version;
        let x = Arc::new(crate::render_xray::tests::xray(Vec::new()));
        a.notify.tx.send(Note::Report(0, version, "text".into(), Some(x), Duration::ZERO)).unwrap();
        a.absorb();
        assert_eq!(a.xray().map(|x| x.project.as_str()), Some("~/p"));
        assert!(matches!(a.report(), Pane::Text(t) if t == "text"), "the terminal keeps the text");
        a.notify.tx.send(Note::Report(0, version + 1, "error: gone".into(), None, Duration::ZERO)).unwrap();
        a.absorb();
        assert!(a.xray().is_none(), "a failed X-ray has no data");
    }

    /// Ticks the browser until `done`, at most 20 s.
    fn tick_until(app: &mut Browser<String>, done: impl Fn(&Browser<String>) -> bool) {
        let deadline = Instant::now() + Duration::from_secs(20);
        while !done(app) && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
            app.tick();
        }
    }

    fn shown(app: &Browser<String>) -> Option<String> {
        match app.report() {
            Pane::Text(t) => Some(t.clone()),
            _ => None,
        }
    }

    #[test]
    fn a_session_whose_decoder_panics_shows_the_error_and_the_workers_go_on() {
        use crate::contain::testing::{self, BOOM, BROKEN, HEALTHY};
        let (catalog, _, _) = testing::catalog("browser");
        let select = Query { agents: catalog.agents(), ..Query::default() };
        let mut app = Browser::start(catalog, Pricing::defaults(), select, false, Arc::new(|| {}), plain()).unwrap();
        assert!(app.open_session(BROKEN));
        tick_until(&mut app, |a| shown(a).is_some());
        assert_eq!(shown(&app).as_deref(), Some(format!("error: tokprof panicked: {BOOM}").as_str()));
        assert!(app.xray().is_none());
        // Its row leaves the costing: its logs count as unreadable, as a log that fails to parse.
        let costed = |a: &Browser<String>, id: &str| a.row_of(id).and_then(|row| a.cells(row, now_ms()).usd);
        tick_until(&mut app, |a| costed(a, BROKEN).is_some() && costed(a, HEALTHY).is_some());
        assert_eq!(costed(&app, BROKEN), Some(0.0));
        assert!(costed(&app, HEALTHY).is_some_and(|usd| usd > 0.0), "the rest of the batch was costed");
        // The worker survived: the X-ray of a healthy session still arrives.
        assert!(app.open_session(HEALTHY));
        tick_until(&mut app, |a| shown(a).is_some());
        let text = shown(&app).expect("the healthy X-ray arrived");
        assert!(!text.starts_with("error"), "{text}");
        assert!(app.xray().is_some());
    }

    #[test]
    fn a_session_is_costed_again_from_the_logs_that_changed() {
        use crate::contain::testing::{self, HEALTHY};
        let (catalog, armed, _) = testing::catalog("costed-again");
        armed.store(false, std::sync::atomic::Ordering::SeqCst);
        let select = Query { agents: catalog.agents(), ..Query::default() };
        let row = xray::rows(&catalog, &select, usize::MAX).into_iter().find(|r| r.session_id == HEALTHY).unwrap();
        assert_eq!(row.subagents.len(), 1, "the fixture has a subagent");
        let pricing = Pricing::defaults();
        let kept = xray::GlanceParts::default();
        let costed = |row: &SessionRow, kept: Option<&xray::GlanceParts>| xray::glance(&catalog, row, &pricing, now_ms(), &[], kept);
        // What a glance tells, with its cost to the cent: the sums of two analyses of a log
        // differ in their last bits.
        let told = |g: &Glance| format!("{:?}", Glance { cost: (g.cost * 100.0).round(), ..g.clone() });
        let whole = costed(&row, None);
        assert!(whole.cost > 0.0 && whole.requests > 1);
        assert_eq!(told(&costed(&row, Some(&kept))), told(&whole), "the first costing reads every log");
        assert_eq!(told(&costed(&row, Some(&kept))), told(&whole), "and the next takes their parts");
        // The subagent's log is gone, but its row says it was not written since: it is not read.
        let sub = row.subagents[0].path().to_path_buf();
        let text = std::fs::read(&sub).unwrap();
        std::fs::remove_file(&sub).unwrap();
        assert_eq!(told(&costed(&row, Some(&kept))), told(&whole));
        let main_only = costed(&row, None);
        assert!(main_only.requests < whole.requests && main_only.cost < whole.cost, "a costing that keeps nothing leaves the log out");
        // Its row says it was written: it is read, and left out as a log that cannot be read.
        let mut grown = row.clone();
        grown.subagents[0].size += 1;
        assert_eq!(told(&costed(&grown, Some(&kept))), told(&main_only));
        // The log is back as its first row says: read again, since the part of the other row took
        // its place.
        std::fs::write(&sub, text).unwrap();
        assert_eq!(told(&costed(&row, Some(&kept))), told(&whole));
        // A session whose main log was last written long ago keeps nothing.
        let mut old = row.clone();
        old.file.modified_ns -= 4 * 24 * 3600 * 1_000_000_000;
        let fresh = xray::GlanceParts::default();
        assert_eq!(told(&costed(&old, Some(&fresh))), told(&whole));
        std::fs::remove_file(&sub).unwrap();
        assert_eq!(told(&costed(&old, Some(&fresh))), told(&main_only));
    }

    #[test]
    fn a_session_costed_log_by_log_gives_one_glance_after_its_last_log() {
        use crate::contain::testing::{self, BROKEN, HEALTHY};
        let (catalog, armed, _) = testing::catalog("log-by-log");
        armed.store(false, std::sync::atomic::Ordering::SeqCst);
        let select = Query { agents: catalog.agents(), ..Query::default() };
        let rows = xray::rows(&catalog, &select, usize::MAX);
        let row = rows.iter().find(|r| r.session_id == HEALTHY).unwrap();
        assert_eq!(row.subagents.len(), 1, "the fixture has a subagent");
        let (pricing, kept) = (Pricing::defaults(), xray::GlanceParts::default());
        let told = |g: &Glance| format!("{:?}", Glance { cost: (g.cost * 100.0).round(), ..g.clone() });
        let whole = xray::glance(&catalog, row, &pricing, now_ms(), &[], None);
        // The subagent's log first, then the main one: the glance comes after the last, and is
        // the one of the logs in their order.
        let costing = LogByLog::new(7, 3, &catalog, row, &pricing, &kept);
        assert!(costing.read(1, &[]).is_none(), "a log is left");
        let (g, _) = costing.read(0, &[]).expect("the last log gives the glance");
        assert_eq!(told(&g), told(&whole));
        assert_eq!((costing.i, costing.version, g.requests > 1), (7, 3, true));
        // A log whose reading panics: still one glance, of a session that could not be read.
        armed.store(true, std::sync::atomic::Ordering::SeqCst);
        let broken = rows.iter().find(|r| r.session_id == BROKEN).unwrap();
        let costing = LogByLog::new(0, 1, &catalog, broken, &pricing, &kept);
        let glances: Vec<Glance> = (0..costing.logs.logs()).filter_map(|k| costing.read(k, &[])).map(|(g, _)| g).collect();
        assert_eq!(glances.len(), 1);
        assert_eq!((glances[0].cold_at_ms, glances[0].requests), (i64::MAX, 0));
    }

    #[test]
    fn an_x_ray_starts_at_once_and_one_beside_another_once_the_selection_rested() {
        let (events, inbox) = mpsc::channel();
        let (started, starts) = mpsc::channel();
        let scheduler = std::thread::spawn(move || schedule_xrays(&inbox, |(i, _, _)| started.send(i).unwrap()));
        let job = |i: usize| (i, 0, row(i, "~/a", 1).file);
        let ask = |i: usize| events.send(XrayEvent::Asked(Box::new(job(i)), Instant::now())).unwrap();
        let next = || starts.recv_timeout(Duration::from_secs(5)).ok();
        let none_within = |d: Duration| starts.recv_timeout(d).is_err();
        ask(1);
        assert_eq!(next(), Some(1), "none was being computed: at once");
        // Rows passed while 1 is computed start nothing; the row the selection rests on starts
        // beside it.
        let asked = Instant::now();
        ask(2);
        ask(3);
        assert_eq!(next(), Some(3));
        assert!(asked.elapsed() >= XRAY_BESIDE_AFTER, "after the selection rested");
        // Two are being computed: the next waits until one ends, then starts at once.
        ask(4);
        assert!(none_within(XRAY_BESIDE_AFTER * 3));
        events.send(XrayEvent::Done).unwrap();
        assert_eq!(next(), Some(4));
        events.send(XrayEvent::Closed).unwrap();
        scheduler.join().unwrap();
    }

    #[test]
    fn a_worker_that_is_gone_fails_the_x_ray_instead_of_waiting() {
        let mut a = app(&["~/a"]);
        let (tx, rx) = mpsc::channel();
        drop(rx);
        a.xray_tx = Some(tx);
        a.tick();
        assert_eq!(shown(&a).as_deref(), Some("error: the worker that computes the X-rays stopped"));
        let (tx, rx) = mpsc::channel();
        drop(rx);
        a.day_tx = Some(tx);
        a.set_pane((80, 30));
        a.show_day(20_000);
        a.tick();
        assert!(matches!(a.day_pane(), Pane::Text(t) if t == "error: the worker that computes the days stopped"));
    }
}
