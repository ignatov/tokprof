//! The Sessions screen (desk-sessions): every listed session in one table, under a toolbar of
//! quick filters and over a footer that totals the filtered set, with a narrow inspector of the
//! selected session at the right. The table is the browser's list, in its order and with its
//! filters, as Day's list is; what is the screen's own is here: the mode, the folds of Projects,
//! the cursor on a project's row, the inspector being open, and the layout of the rows.

use std::borrow::Cow;
use std::cell::{Cell, RefCell};
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::Arc;

use rune::{Color, Cx, El, GrowthSpec, Key as RuneKey, KeyEvent, PopupMenu, ScrollSpec, Tx, col, el, row, spacer};

use crate::masked::Ink;
use crate::masked::text;
use tokprof_browse::browser::{Key, QuickFilters, Sort, now_ms};
use tokprof_core::calendar::{DaySum, SessionDays};
use tokprof_core::daystore::Store;
use tokprof_core::fmt::{human_duration, int, local_time, usd};
use tokprof_core::rhythm;

use crate::overlay::{self, PILL, R_ROW};
use crate::pal::{self, Pal};
use crate::reports::{self, Mode};
use crate::view::{self, dot, segments};
use crate::{Desk, plain};

/// The keys of the table's and the inspector's scroll viewports.
pub const TABLE: &str = "sessions-table";
pub const PANE: &str = "sessions-pane";
/// The height of a row of the table, a day's header and a project's row alike.
pub const ROW: f32 = 28.0;
/// The width of the inspector.
pub const INSPECTOR_W: f32 = 360.0;
const TOOL_H: f32 = 44.0;
const HEAD_H: f32 = 28.0;
const FOOT_H: f32 = 34.0;
/// The gap between cells, and the table's padding at each side.
const GAP: f32 = 6.0;
const PAD: f32 = view::PAGE_PAD;

/// The room around a row's fill and its keyboard frame, the same on its four sides, so that the
/// frame stays inside the row and inside the list.
const INSET: f32 = 3.0;

/// The width of the keyboard frame, drawn inside the row's fill.
const RING_W: f32 = 2.0;
/// The least width of the title, which takes the room the other columns leave.
const TITLE_MIN: f32 = 100.0;
/// The room before the model, which follows the right-set `Next`.
const MODEL_PAD: f32 = 10.0;

/// A slot of the table: a day's header, a group's label in waiting order, a project's row, or a
/// session's row, under a day's header with the date of that day (desk-sessions, Rows of a day).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Slot {
    Day(i64),
    Label(&'static str),
    Project(usize),
    Row(usize, Option<i64>),
}

/// A project of Projects mode: its sessions' rows in the table's order and their sums.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Group {
    pub project: String,
    pub rows: Vec<usize>,
    pub cost: f64,
    pub avoidable: f64,
    pub cold: u64,
    pub last_ms: i64,
}

/// A day's header: how many rows are under it, and that day's spend in the day store of the
/// sessions the filters keep, while the store is not there yet `None`.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Header {
    pub count: usize,
    pub spend: Option<f64>,
}

/// The table as the view last laid it out.
#[derive(Default)]
pub struct Layout {
    pub slots: Vec<Slot>,
    pub groups: Vec<Group>,
    pub headers: HashMap<i64, Header>,
    /// The `Last` and `Started` cells carry their day: the table is one list.
    pub flat: bool,
    /// Some time in the table is in another year than now, which its cells then name.
    pub years: bool,
    /// The columns shown, with their widths (0 for the title).
    pub cols: Vec<(Col, f32)>,
    /// The width of the table the columns were fitted to.
    pub width: f32,
    /// The days the rows are grouped by, and the day of now among them.
    pub days: Days,
    pub today: i64,
}

/// The days of the table, as Day's days run (work-rhythm, Start of the day): by the day store's
/// days once the store is there, so that a header's date, its spend and `Open in Day` agree; before
/// that by the local date five hours earlier, as Day finds a selected session's day.
#[derive(Clone, Default)]
pub struct Days(Option<Arc<SessionDays>>);

impl Days {
    /// The day store's days by session, once the store is there.
    pub fn store(&self) -> Option<&SessionDays> {
        self.0.as_deref()
    }

    /// The date of the day the moment `ms` belongs to.
    pub fn date_of(&self, ms: i64) -> i64 {
        let offset = &rhythm::local_offset;
        match &self.0 {
            Some(days) => days.date_of(ms, offset),
            None => rhythm::date_of(ms - 5 * 3_600_000, offset),
        }
    }
}

/// The days of the table as they are now.
pub fn days(s: &Desk) -> Days {
    Days(session_days(s))
}

/// The screen's state.
#[derive(Default)]
pub struct State {
    /// `Projects` instead of `Sessions`.
    pub projects: bool,
    /// The projects unfolded in Projects mode; they all start folded.
    pub open: HashSet<String>,
    /// The project whose row the cursor is on, in Projects mode; otherwise the cursor is on the
    /// browser's selected row.
    pub cursor: Option<String>,
    /// The day of the selected session's row in time order, when the user picked a row of a day;
    /// `None` is the row of its last activity.
    pub day: Option<i64>,
    /// The inspector shows the selected session; esc and its close button close it.
    pub inspector: bool,
    /// The inspector has the keyboard, not the table.
    pub keys_inspector: bool,
    /// How far the table and the inspector are scrolled, and the table's height.
    pub offset: Rc<Cell<f32>>,
    pub pane_offset: Rc<Cell<f32>>,
    pub height: f32,
    /// The first slot on the screen is a header, as the last poll found the table.
    pub separator_on_top: bool,
    /// The day of the first row on the screen, as the last poll found the table: a session of
    /// many days has a row under each of them.
    pub top_day: Option<i64>,
    /// The session of the first row on the screen while the table is scrolled down from its top:
    /// a session that comes above it moves the screen with that row, also the first session's.
    pub top_session: Option<String>,
    /// The rows of the table, as the view last laid them out.
    pub layout: RefCell<Layout>,
    /// The day store's spend by day and session, with the store and the date it was made for.
    days: RefCell<Option<(usize, i64, Arc<SessionDays>)>>,
    /// The window's flags leave sessions out, so that a day's header counts the listed ones even
    /// with no filter of the screen's set.
    pub narrowed: bool,
}

/// The table's columns, in their order (desk-sessions, Table columns).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Col {
    Last,
    Agent,
    Project,
    Title,
    Started,
    Duration,
    Requests,
    Cost,
    Avoidable,
    Cold,
    Next,
    Model,
}

impl Col {
    pub const ALL: [Col; 12] = [
        Col::Last,
        Col::Agent,
        Col::Project,
        Col::Title,
        Col::Started,
        Col::Duration,
        Col::Requests,
        Col::Cost,
        Col::Avoidable,
        Col::Cold,
        Col::Next,
        Col::Model,
    ];

    /// The columns a narrow table leaves out, first to last.
    pub const DROPPED: [Col; 3] = [Col::Model, Col::Started, Col::Requests];

    pub fn title(self) -> &'static str {
        match self {
            Col::Last => "Last",
            Col::Agent => "",
            Col::Project => "Project",
            Col::Title => "Title",
            Col::Started => "Started",
            Col::Duration => "Duration",
            Col::Requests => "Requests",
            Col::Cost => "Cost",
            Col::Avoidable => "Avoidable",
            Col::Cold => "Cold",
            Col::Next => "Next",
            Col::Model => "Model",
        }
    }

    /// The name its elements are keyed by: `col-<name>` in a row, `head-<name>` in the header,
    /// `foot-<name>` in the footer.
    pub fn name(self) -> &'static str {
        match self {
            Col::Last => "last",
            Col::Agent => "agent",
            Col::Project => "project",
            Col::Title => "title",
            Col::Started => "started",
            Col::Duration => "duration",
            Col::Requests => "requests",
            Col::Cost => "cost",
            Col::Avoidable => "avoidable",
            Col::Cold => "cold",
            Col::Next => "next",
            Col::Model => "model",
        }
    }

    /// The order a click on its header sorts by.
    pub fn sort(self) -> Sort {
        Sort::COLUMNS[Col::ALL.iter().position(|&c| c == self).unwrap_or(0)]
    }

    /// A project's row has nothing under it: its header is faint while every project is folded.
    pub fn empty_folded(self) -> bool {
        matches!(self, Col::Started | Col::Duration | Col::Requests | Col::Next | Col::Model)
    }

    /// Its cells are set right: times and numbers.
    fn right(self) -> bool {
        !matches!(self, Col::Last | Col::Agent | Col::Project | Col::Title | Col::Model)
    }

    /// Its width; 0 for the title, which takes the rest. `flat` for a table without day headers,
    /// whose times carry their day, `years` when some of them carry their year too, and
    /// `narrow` while the inspector takes its width.
    fn width(self, flat: bool, years: bool, narrow: bool) -> f32 {
        match self {
            Col::Last if !flat => 40.0,
            Col::Last | Col::Started if years => 104.0,
            Col::Last | Col::Started => 78.0,
            Col::Agent => 10.0,
            // `temporary folders`, the longest name the program gives, fits either way.
            Col::Project if narrow => 120.0,
            Col::Project => 132.0,
            Col::Title => 0.0,
            Col::Duration if narrow => 50.0,
            Col::Duration => 56.0,
            Col::Requests => 64.0,
            Col::Cost => 66.0,
            Col::Avoidable => 74.0,
            Col::Cold if narrow => 38.0,
            Col::Cold => 44.0,
            Col::Next => 68.0,
            Col::Model if narrow => 124.0,
            Col::Model => 140.0,
        }
    }
}

/// The columns that fit a table `width` points wide, with their widths: `Model`, then
/// `Started`, then `Requests` left out while the rest and the title's least width do not fit.
pub fn fit(width: f32, flat: bool, years: bool, narrow: bool) -> Vec<(Col, f32)> {
    let mut shown: Vec<Col> = Col::ALL.to_vec();
    let need = |shown: &[Col]| {
        shown.iter().map(|c| if *c == Col::Title { TITLE_MIN } else { c.width(flat, years, narrow) }).sum::<f32>()
            + GAP * (shown.len() as f32 - 1.0)
            + 2.0 * PAD
    };
    for drop in Col::DROPPED {
        if need(&shown) <= width {
            break;
        }
        shown.retain(|&c| c != drop);
    }
    // Room the title does not need lets a long project keep more of its name; with too little
    // room even without those columns, the project gives up some of its own, down to a limit.
    let spare = (width - need(&shown) - SPARE_TITLE).clamp(0.0, PROJECT_MORE);
    let short = (need(&shown) - width).clamp(0.0, PROJECT_LESS);
    shown.into_iter().map(|c| (c, c.width(flat, years, narrow) + if c == Col::Project { spare - short } else { 0.0 })).collect()
}

/// The room the title keeps before the project takes more, the most it takes, and the most it
/// gives up in a window too narrow.
const SPARE_TITLE: f32 = 240.0;
const PROJECT_MORE: f32 = 48.0;
const PROJECT_LESS: f32 = 30.0;
/// Under this window width the agents' pills fold into one picker, so a pill never loses its name.
const FOLD_W: f32 = 1240.0;
/// Under this window width the inspector starts closed and opens over the table's right part.
pub const NARROW_W: f32 = 1100.0;

/// Whether the window is narrower than `NARROW_W`.
pub fn narrow(s: &Desk) -> bool {
    s.window.0 > 0.0 && s.window.0 < NARROW_W
}

/// When Sessions shows: the table has the keyboard, the inspector shows the selected session,
/// and in Projects mode the cursor is on its project's row.
pub fn entered(s: &mut Desk) {
    let current = s.current();
    let project = current.map(|r| s.browser.cells(r, now_ms()).project.to_string());
    let narrow = narrow(s);
    let st = &mut s.sessions;
    // In a narrow window the inspector starts closed: a click on a row opens it over the table.
    st.inspector = current.is_some() && !narrow;
    st.keys_inspector = false;
    st.cursor = None;
    if st.projects
        && let Some(project) = project
        && !st.open.contains(&project)
    {
        st.cursor = Some(project);
    }
}

/// Whether the inspector shows: it is open, and the cursor is on a session's row.
pub fn inspector_shown(s: &Desk) -> bool {
    s.sessions.inspector && s.sessions.cursor.is_none() && s.current().is_some()
}

/// Whether the table has the keyboard: no filter is being typed, and the inspector does not.
pub fn table_has_keys(s: &Desk) -> bool {
    !s.browser.editing() && !(s.sessions.keys_inspector && inspector_shown(s))
}

/// The day store's spend by day and session, made once per store and date.
fn session_days(s: &Desk) -> Option<Arc<SessionDays>> {
    let store = s.calendar.data.get()?.store.clone()?;
    days_of(s, store)
}

/// While the store is being filled a first time, its spend by day and session once today's logs
/// are in it, with today's date, the one day whose numbers are final in it.
fn early_days(s: &Desk) -> Option<(Arc<SessionDays>, i64)> {
    let (store, today) = s.calendar.data.early()?;
    days_of(s, store).map(|d| (d, today))
}

fn days_of(s: &Desk, store: Arc<Store>) -> Option<Arc<SessionDays>> {
    let now = now_ms();
    let today = rhythm::date_of(now, &rhythm::local_offset);
    let key = Arc::as_ptr(&store) as usize;
    let mut kept = s.sessions.days.borrow_mut();
    if let Some((k, d, days)) = kept.as_ref()
        && *k == key
        && *d == today
    {
        return Some(days.clone());
    }
    let days = Arc::new(SessionDays::of(&store.entries, now, &rhythm::local_offset));
    *kept = Some((key, today, days.clone()));
    Some(days)
}

/// Lays the table out for the browser's list as it is now: in Projects mode a row per project
/// with its sessions under it while it is open; in waiting order the waiting sessions and the
/// others under their labels; in time order, newest first, the sessions under their days'
/// headers; else one list.
pub fn layout(s: &Desk) -> Layout {
    let b = &s.browser;
    let now = now_ms();
    let n = b.len();
    let year = year_start(now);
    let years = (0..n).any(|r| b.active_ms(r) < year || b.glance(r).and_then(|g| g.started_ms).is_some_and(|t| t < year));
    let days = days(s);
    let mut out = Layout { years, today: days.date_of(now), days, ..Layout::default() };
    if s.sessions.projects {
        out.flat = true;
        let mut at: HashMap<&str, usize> = HashMap::new();
        for r in 0..n {
            let c = b.cells(r, now);
            let i = *at.entry(c.project).or_insert_with(|| {
                out.groups.push(Group { project: c.project.to_string(), ..Group::default() });
                out.groups.len() - 1
            });
            let g = &mut out.groups[i];
            g.rows.push(r);
            g.last_ms = g.last_ms.max(c.active_ms);
            if let Some(gl) = b.glance(r) {
                g.cost += gl.cost;
                g.avoidable += gl.avoidable;
                g.cold += gl.cold_returns;
            }
        }
        out.groups.sort_by(|a, b| b.cost.total_cmp(&a.cost).then_with(|| b.last_ms.cmp(&a.last_ms)).then_with(|| a.project.cmp(&b.project)));
        for (i, g) in out.groups.iter().enumerate() {
            out.slots.push(Slot::Project(i));
            if s.sessions.open.contains(&g.project) {
                out.slots.extend(g.rows.iter().map(|&r| Slot::Row(r, None)));
            }
        }
        return out;
    }
    if b.sort_order() == Sort::Waiting {
        // No day headers over the rows: a row's time carries its day, as in one list.
        out.flat = true;
        let last = (0..n).rev().find(|&r| b.wait(r, now).is_some());
        out.slots.push(Slot::Label(if last.is_some() { "Waiting for you" } else { "Nobody waits for you" }));
        let others = last.map_or(0, |l| l + 1);
        for r in 0..n {
            if r == others {
                out.slots.push(Slot::Label("Others"));
            }
            out.slots.push(Slot::Row(r, None));
        }
        if others >= n && last.is_none() {
            out.slots.push(Slot::Label("Others"));
        }
        return out;
    }
    let by_day = b.sort_order() == Sort::Time && !b.sort_reversed();
    out.flat = !by_day;
    if !by_day {
        out.slots.extend((0..n).map(|r| Slot::Row(r, None)));
        return out;
    }
    let store = out.days.0.clone();
    let mut rows: Vec<(i64, i64, usize, Option<i64>)> = Vec::with_capacity(n);
    match &store {
        // Before the store comes, a row per session under the day of its last activity.
        None => rows.extend((0..n).map(|r| (out.days.date_of(b.active_ms(r)), b.active_ms(r), r, None))),
        Some(days) => {
            let offset = &rhythm::local_offset;
            let monday = b.quick_filters().this_week.then(|| rhythm::date_of(tokprof_browse::browser::week_start(now, offset), offset));
            for r in 0..n {
                let home = out.days.date_of(b.active_ms(r));
                rows.push((home, b.active_ms(r), r, Some(home)));
                let (agent, main) = b.store_key(r);
                for &(date, last) in days.life(agent, main).map_or(&[][..], |l| &l.dates) {
                    if date != home && monday.is_none_or(|m| date >= m) {
                        rows.push((date, last, r, Some(date)));
                    }
                }
            }
            // Newest day first, and in a day the latest first; a session's rows keep the
            // list's order among equals.
            rows.sort_by(|x, y| y.0.cmp(&x.0).then(y.1.cmp(&x.1)).then(x.2.cmp(&y.2)));
        }
    }
    let mut last = None;
    for (date, _, r, day) in rows {
        if last != Some(date) {
            out.slots.push(Slot::Day(date));
            last = Some(date);
        }
        out.headers.entry(date).or_default().count += 1;
        out.slots.push(Slot::Row(r, day));
    }
    // Before the store comes, today's header once today's logs are in it.
    if store.is_none()
        && let Some((days, today)) = early_days(s)
        && days.date_of(now, &rhythm::local_offset) == today
        && let Some(h) = out.headers.get_mut(&out.today).filter(|_| out.today == today)
    {
        let unfiltered = b.quick_filters().is_empty() && b.filter().is_empty() && !s.sessions.narrowed;
        let keys = (!unfiltered).then(|| b.store_keys());
        h.spend = Some(match &keys {
            None => days.total(today),
            Some(keys) => days.spend(today, |a, m| keys.contains(&(a, m))),
        });
    }
    if let Some(days) = store {
        let unfiltered = b.quick_filters().is_empty() && b.filter().is_empty() && !s.sessions.narrowed;
        let keys = (!unfiltered).then(|| b.store_keys());
        for (date, h) in out.headers.iter_mut() {
            h.spend = Some(match &keys {
                None => days.total(*date),
                Some(keys) => days.spend(*date, |a, m| keys.contains(&(a, m))),
            });
        }
        // The rows the store has nothing of yet add their own numbers, as they show them.
        for x in &out.slots {
            if let &Slot::Row(r, Some(date)) = x
                && let Some(u) = unstored_on(s, &days, r, date)
                && let Some(h) = out.headers.get_mut(&date)
            {
                h.spend = Some(h.spend.unwrap_or(0.0) + u.usd);
            }
        }
    }
    out
}

/// What a session's row of a day shows beside the session's own numbers: that day's numbers, and
/// the note of a session of many days.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct DayRow {
    pub sum: tokprof_core::calendar::DaySum,
    /// The start of the last minute with a request on that day; `None` without one.
    pub last_ms: Option<i64>,
    /// `day <k> of <n> · <cost> in all`, or `after day <n> · <cost> in all` on a day without a
    /// request; `None` for a session with one row.
    pub note: Option<String>,
    pub place: Option<usize>,
    pub days: usize,
    pub whole_usd: f64,
}

/// The day `date` of the session of row `r`, from the day store (desk-sessions, Rows of a day and
/// A session of many days).
pub fn day_row(s: &Desk, days: &Days, r: usize, date: i64) -> Option<DayRow> {
    let store = days.store()?;
    let (agent, main) = s.browser.store_key(r);
    let home = days.date_of(s.browser.active_ms(r));
    Some(day_of(store, agent, main, date, home, unstored(s, store, r)))
}

/// A day of a session that the day store has nothing of yet: its date, what the session did on
/// it, and the start of the minute of its last request.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Fresh {
    pub date: i64,
    pub sum: DaySum,
    pub last_ms: i64,
}

/// The day of the last request of the session of row `r`, while the day store has nothing of it
/// on that day yet: a new session, or the first request of a new day, until the store is read
/// again. Its glance's sums less what the store has of it, so that its row shows its numbers at
/// once; `None` when the store has that day, or the last request is not on the day of the last
/// activity, the day the session has a row on.
pub fn unstored(s: &Desk, store: &SessionDays, r: usize) -> Option<Fresh> {
    let g = s.browser.glance(r)?;
    let (agent, main) = s.browser.store_key(r);
    let ended = g.ended_ms?;
    let offset = &rhythm::local_offset;
    let date = store.date_of(ended, offset);
    if date != store.date_of(s.browser.active_ms(r), offset) || store.day(date, agent, main).is_some() {
        return None;
    }
    let had = store.whole(agent, main);
    let sum = DaySum {
        usd: (g.cost - had.usd).max(0.0),
        requests: g.requests.saturating_sub(had.requests),
        avoidable_usd: (g.avoidable - had.avoidable_usd).max(0.0),
        cold: g.cold_returns.saturating_sub(had.cold),
    };
    (sum.requests > 0).then_some(Fresh { date, sum, last_ms: ended - ended.rem_euclid(60_000) })
}

/// What the session of row `r` did on `date` that the day store has nothing of yet.
fn unstored_on(s: &Desk, store: &SessionDays, r: usize, date: i64) -> Option<DaySum> {
    unstored(s, store, r).filter(|f| f.date == date).map(|f| f.sum)
}

/// The day `date` of the main session `main` of `agent`, whose last activity is on `home`, with
/// its `fresh` day the store has nothing of yet among its days.
pub fn day_of(store: &SessionDays, agent: &str, main: &str, date: i64, home: i64, fresh: Option<Fresh>) -> DayRow {
    let sum = store.day(date, agent, main).or(fresh.filter(|f| f.date == date).map(|f| f.sum)).unwrap_or_default();
    let (mut dates, mut whole_usd) = store.life(agent, main).map_or((Vec::new(), 0.0), |l| (l.dates.clone(), l.usd));
    if let Some(f) = fresh {
        dates.push((f.date, f.last_ms));
        dates.sort_unstable();
        whole_usd += f.sum.usd;
    }
    let n = dates.len();
    let place = dates.iter().position(|d| d.0 == date).map(|i| i + 1);
    // A session has a row per day with a request, and one more on the day of its last activity
    // when it made none then.
    let rows = n + usize::from(n > 0 && !dates.iter().any(|d| d.0 == home));
    let note = (rows > 1).then(|| match place {
        Some(k) => format!("day {k} of {n} · {} in all", usd(whole_usd)),
        None => format!("after day {n} · {} in all", usd(whole_usd)),
    });
    DayRow { sum, last_ms: place.map(|k| dates[k - 1].1), note, place, days: n, whole_usd }
}

/// The note of a session of many days on a day, as Day's top sessions show it: `None` for a
/// session of one day or before the store comes.
pub fn note_on(s: &Desk, agent: &str, main: &str, date: i64) -> Option<String> {
    let days = days(s);
    let store = days.store()?;
    let home = s.browser.row_of(main).map_or(date, |r| days.date_of(s.browser.active_ms(r)));
    day_of(store, agent, main, date, home, None).note
}

/// 00:00 local time on the first of January of the year of `now`.
fn year_start(now: i64) -> i64 {
    let year = local_time(now, "%Y");
    tokprof_browse::filters::parse_date(&format!("{year}-01-01")).unwrap_or(i64::MIN)
}

/// A time of the table: `HH:MM` under a day's header, else its day and time, `11 Nov 23:12`,
/// with the year when it is not this year.
pub fn when(ms: i64, flat: bool, now: i64) -> String {
    if !flat {
        return local_time(ms, "%H:%M");
    }
    if ms < year_start(now) { local_time(ms, "%-d %b %Y %H:%M") } else { local_time(ms, "%-d %b %H:%M") }
}

/// The `Started` cell: `HH:MM` on the row's day `date`, else its day and time.
pub fn started(start: i64, date: i64, now: i64, days: &Days) -> String {
    if days.date_of(start) == date { local_time(start, "%H:%M") } else { when(start, true, now) }
}

/// The `Model` cell: the model of most of the requests, and how many others there are.
pub fn model_cell(model: Option<(&str, usize)>) -> String {
    match model {
        Some((m, 0)) => m.to_string(),
        Some((m, more)) => format!("{m} +{more}"),
        None => "—".to_string(),
    }
}

/// The `Sessions` button, apart from the switch, marked while Sessions shows.
pub fn bar_button(s: &Desk, p: &Pal) -> El {
    let on = s.reports.mode == Mode::Sessions;
    row()
        .key("sessions-button")
        .h(28.0)
        .px(12.0)
        .center_y()
        .radius(PILL)
        .fill(if on { p.accent } else { p.panel })
        .hover(if on { p.accent } else { p.hover })
        .role("button")
        .label("Sessions")
        .checked(on)
        .on_press_tx(|s: &mut Desk, tx| show(s, tx))
        .child(text("Sessions").font(pal::STRONG).ink(if on { p.on_accent } else { p.ink }).single_line())
}

/// Shows Sessions with the selected row on the screen, as ⌘0 and the button do.
pub fn show(s: &mut Desk, tx: &mut Tx) {
    reports::show(s, Mode::Sessions);
    reveal(s, tx);
}

/// Scrolls the table to the cursor's row.
fn reveal(s: &Desk, tx: &mut Tx) {
    match &s.sessions.cursor {
        Some(p) => tx.scroll_into_view(format!("proj-{p}")),
        None => {
            if let Some(r) = s.current() {
                let layout = s.sessions.layout.borrow();
                let day = selected_day(s, &layout, r);
                tx.scroll_into_view(row_key(s, &layout.days, r, day).into_owned());
            }
        }
    }
}

/// What the bar holds in Sessions in place of the day: `All sessions`, since when and how many
/// while the bar has room for it (`summary`), and Today.
pub fn bar_controls(s: &Desk, p: &Pal, summary: bool) -> Vec<El> {
    let mut out = vec![text("All sessions").key("all-sessions").font(pal::DAY).ink(p.ink).single_line().pl(4.0)];
    if summary {
        out.push(text(since_text(s)).key("all-since").font(pal::BODY).ink(p.ink2).single_line().truncate().shrink().min_w(0.0));
    }
    out.push(view::button("today", "Today", true, p.panel, p).on_press_tx(|s: &mut Desk, tx| today(s, tx)));
    out
}

/// The summary of Sessions in the bar: `since 3 Mar · 412 sessions`.
pub fn since_text(s: &Desk) -> String {
    let (n, first) = s.browser.all_sessions();
    let mut since = format!("{} {}", int(n as u64), if n == 1 { "session" } else { "sessions" });
    if let Some(first) = first {
        let fmt = if first < year_start(now_ms()) { "%-d %b %Y" } else { "%-d %b" };
        since = format!("since {} · {since}", local_time(first, fmt));
    }
    since
}

/// Today and `t`: time order, newest first, scrolled to its top.
pub fn today(s: &mut Desk, tx: &mut Tx) {
    if s.browser.sort_order() != Sort::Time || s.browser.sort_reversed() {
        s.browser.set_sort(Sort::Time, false);
    }
    tx.scroll_to_y(TABLE, 0.0);
}

/// The Sessions screen under the bar: the toolbar, the table with its footer, and the inspector.
pub fn view(s: &Desk, cx: &Cx<Desk>, p: &Pal) -> El {
    let shown = inspector_shown(s);
    let window_w = view::window_size(s, cx).0;
    // In a narrow window the inspector stands over the table, which keeps the window's width.
    let over = window_w < NARROW_W;
    let beside = shown && !over;
    let width = window_w - if beside { INSPECTOR_W + 1.0 } else { 0.0 };
    let mut layout = layout(s);
    layout.cols = fit(width, layout.flat, layout.years, beside);
    layout.width = width;
    *s.sessions.layout.borrow_mut() = layout;
    let table = table_box(s, p);
    let mut body = row().key("sessions-body").w_full().grow(1.0).min_h(0.0).child(table);
    if shown {
        let theme = s.theme.get().id.clone();
        let version = view::hash_of((
            crate::inspector::version(s, cx, &theme),
            s.sessions.keys_inspector,
            glance_version(s),
            cx.layout_size(PANE).map(|sz| sz[0].to_bits()),
            // The selected row's day, for its day line.
            s.current().and_then(|r| selected_day(s, &s.sessions.layout.borrow(), r)),
            s.sessions.layout.borrow().days.store().map(|d| std::ptr::from_ref(d) as usize),
        ));
        let inspector = rune::memo("sessions-inspector", crate::view::hash_of((version, s.prices_hidden())), || inspector(s, cx, p));
        body = if over {
            body.child(
                row()
                    .key("sessions-over")
                    .absolute(window_w - INSPECTOR_W - 1.0, 0.0)
                    .h_full()
                    .fill(p.bg)
                    .shadow(14.0, 30.0, rune::Color::BLACK.alpha(0.18))
                    .child(el().w(1.0).h_full().fill(p.line))
                    .child(inspector),
            )
        } else {
            body.child(el().w(1.0).h_full().fill(p.line)).child(inspector)
        };
    }
    col().key("sessions").w_full().grow(1.0).min_h(0.0).child(toolbar(s, p)).child(el().w_full().h(1.0).fill(p.line)).child(body)
}

/// What the inspector shows of the selected session's glance, for its memo.
fn glance_version(s: &Desk) -> Option<(u64, u64, u64)> {
    let g = s.current().and_then(|r| s.browser.glance(r))?;
    Some((g.cost.to_bits(), g.avoidable.to_bits(), g.cold_returns))
}

/// A pill of the toolbar: its label, the count it keeps, and its dot for an agent.
fn pill(key: String, label: &str, count: Option<usize>, agent: Option<Color>, on: bool, p: &Pal) -> El {
    let mut pill = row()
        .key(key)
        .h(24.0)
        .px(10.0)
        .gap(5.0)
        .center_y()
        .radius(PILL)
        // A chosen pill inside a screen is tinted, with the accent as its ink: the solid accent is the
        // bar's chosen screen and the primary buttons'.
        .fill(if on { p.sel } else { p.panel })
        .border(1.0, if on { p.accent } else { p.row_line })
        .hover(if on { p.sel } else { p.hover })
        .role("checkbox")
        .checked(on)
        .label(label.to_string());
    if let Some(c) = agent {
        pill = pill.child(dot(c, 7.0));
    }
    pill = pill
        .child(text(label.to_string()).key("pill-label").font(if on { pal::STRONG } else { pal::BODY }).ink(if on { p.accent } else { p.ink }).single_line());
    if let Some(n) = count {
        pill = pill.child(text(int(n as u64)).key("pill-count").font(pal::SMALL_NUM).ink(if on { p.accent } else { p.ink3 }).single_line());
    }
    pill
}

fn vsep(p: &Pal) -> El {
    el().w(1.0).h(18.0).fill(p.line)
}

/// Sets the quick filters as `change` changes them, and keeps the cursor's row on the screen.
fn quick(s: &mut Desk, tx: &mut Tx, change: impl FnOnce(&mut QuickFilters)) {
    let mut q = s.browser.quick_filters().clone();
    change(&mut q);
    s.browser.set_quick_filters(q);
    after_filter(s, tx);
}

/// After the set changed: a project row the cursor was on may be gone, and the selected row is
/// shown.
fn after_filter(s: &mut Desk, tx: &mut Tx) {
    if let Some(p) = &s.sessions.cursor
        && !(0..s.browser.len()).any(|r| s.browser.cells(r, now_ms()).project == p)
    {
        s.sessions.cursor = None;
    }
    tx.scroll_to_y(TABLE, 0.0);
    reveal(s, tx);
}

/// The toolbar: the mode, the quick filters with their counts, the project picker, `Waiting
/// first` with the setting on, and how the table is laid out.
fn toolbar(s: &Desk, p: &Pal) -> El {
    let b = &s.browser;
    let q = b.quick_filters();
    let now = now_ms();
    let st = &s.sessions;
    let count = |f: QuickFilters| Some(b.quick_count(&f, now));
    let mode = segments(
        "sessions-mode",
        vec![
            view::choice("mode-sessions".into(), "Sessions", !st.projects, p).on_press_tx(|s: &mut Desk, tx| set_projects(s, false, tx)),
            view::choice("mode-projects".into(), "Projects", st.projects, p).on_press_tx(|s: &mut Desk, tx| set_projects(s, true, tx)),
        ],
        p.panel,
    );
    let mut bar = row()
        .key("sessions-toolbar")
        .w_full()
        .min_h(TOOL_H)
        .px(view::PAGE_PAD)
        .py(8.0)
        // The last resort when the items do not fit: a second line, nothing cut.
        .flex_wrap()
        .gaps(8.0, 8.0)
        .center_y()
        .child(mode)
        .child(vsep(p))
        .child(pill("pill-all".into(), "All", None, None, q.is_empty(), p).on_press_tx(|s: &mut Desk, tx| quick(s, tx, |q| *q = QuickFilters::default())))
        .child(
            pill("pill-running".into(), "Running now", count(QuickFilters { running: true, ..Default::default() }), None, q.running, p)
                .on_press_tx(|s: &mut Desk, tx| quick(s, tx, |q| q.running = !q.running)),
        )
        .child(
            pill("pill-warm".into(), "Warm", count(QuickFilters { warm: true, ..Default::default() }), None, q.warm, p)
                .on_press_tx(|s: &mut Desk, tx| quick(s, tx, |q| q.warm = !q.warm)),
        )
        .child(
            pill("pill-week".into(), "This week", count(QuickFilters { this_week: true, ..Default::default() }), None, q.this_week, p)
                .on_press_tx(|s: &mut Desk, tx| quick(s, tx, |q| q.this_week = !q.this_week)),
        )
        .child(vsep(p));
    let folded = s.window.0 > 0.0 && s.window.0 < FOLD_W;
    let agents = if folded { Vec::new() } else { b.agents() };
    if folded {
        bar = bar.child(agent_picker(s, p));
    }
    for (agent, _) in agents {
        let on = q.agents.contains(&agent);
        let place = s.browser.agent_place(&agent).unwrap_or(0);
        let n = count(QuickFilters { agents: vec![agent.clone()], ..Default::default() });
        let name = agent.clone();
        let pill = pill(format!("pill-agent-{agent}"), &agent, n, Some(p.agents[place % p.agents.len()]), on, p);
        bar = bar.child(pill.on_press_tx(move |s: &mut Desk, tx| {
            let name = name.clone();
            quick(s, tx, move |q| match q.agents.iter().position(|a| *a == name) {
                Some(i) => {
                    q.agents.remove(i);
                }
                None => q.agents.push(name),
            })
        }));
    }
    bar = bar.child(vsep(p)).child(picker(s, p));
    if b.waiting() {
        let on = b.sort_order() == Sort::Waiting;
        bar = bar.child(pill("waiting-first".into(), "Waiting first", None, None, on, p).on_press_tx(move |s: &mut Desk, tx| {
            s.browser.sort_by(if on { Sort::Time } else { Sort::Waiting });
            tx.scroll_to_y(TABLE, 0.0);
        }));
    }
    let layout = st.layout.borrow();
    let what = if st.projects {
        "grouped by project".to_string()
    } else if b.sort_order() == Sort::Waiting {
        // The `Waiting first` pill says it.
        String::new()
    } else if !layout.flat {
        "grouped by day".to_string()
    } else {
        format!("one list, by {}", b.sort_order().name())
    };
    bar.child(spacer().grow(1.0)).child(text(what).key("sessions-note").font(pal::SMALL).ink(p.ink3).single_line().truncate().shrink().min_w(0.0))
}

/// The project picker: `Project: any`, or the project picked; a click opens the projects of the
/// listed sessions, the most sessions first, each with its count.
fn picker(s: &Desk, p: &Pal) -> El {
    let picked = s.browser.quick_filters().project.clone();
    let on = picked.is_some();
    let label = picked.as_deref().map_or_else(|| "Project: any".to_string(), |p| view::project_name(p).to_string());
    row()
        .key("project-picker")
        .h(24.0)
        .pl(10.0)
        .pr(8.0)
        .gap(5.0)
        .center_y()
        .max_w(220.0)
        .radius(PILL)
        .fill(if on { p.sel } else { p.panel })
        .border(1.0, if on { p.accent } else { p.row_line })
        .hover(if on { p.sel } else { p.hover })
        .role("button")
        .label(picked.clone().unwrap_or_else(|| label.clone()))
        .on_press_tx(|s: &mut Desk, tx| {
            let menu = project_menu(s);
            tx.popup_menu(menu, "project-picker", |s: &mut Desk, picked, tx| {
                if let Some(id) = picked {
                    pick_project(s, id, tx);
                }
            });
        })
        .child(
            text(label)
                .key("picker-label")
                .font(if on { pal::STRONG } else { pal::BODY })
                .ink(if on { p.accent } else { p.ink })
                .single_line()
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(text("▾").font(pal::SMALL).ink(if on { p.accent } else { p.ink3 }).single_line())
}

/// The agent picker of a narrow window: `Agent: any`, the agent picked, or the first one on and
/// how many others, as `claude +1`; a click opens `any` and each agent with its count.
fn agent_picker(s: &Desk, p: &Pal) -> El {
    let on = &s.browser.quick_filters().agents;
    let label = match on.as_slice() {
        [] => "Agent: any".to_string(),
        [one] => one.clone(),
        [first, rest @ ..] => format!("{first} +{}", rest.len()),
    };
    let picked = !on.is_empty();
    row()
        .key("agent-picker")
        .h(24.0)
        .pl(10.0)
        .pr(8.0)
        .gap(5.0)
        .center_y()
        .max_w(220.0)
        .radius(PILL)
        .fill(if picked { p.sel } else { p.panel })
        .border(1.0, if picked { p.accent } else { p.row_line })
        .hover(if picked { p.sel } else { p.hover })
        .role("button")
        .label(label.clone())
        .on_press_tx(|s: &mut Desk, tx| {
            let menu = agent_menu(s);
            tx.popup_menu(menu, "agent-picker", |s: &mut Desk, picked, tx| {
                if let Some(id) = picked {
                    pick_agent(s, id, tx);
                }
            });
        })
        .child(
            text(label)
                .key("agent-picker-label")
                .font(if picked { pal::STRONG } else { pal::BODY })
                .ink(if picked { p.accent } else { p.ink })
                .single_line()
                .truncate()
                .shrink()
                .min_w(0.0),
        )
        .child(text("▾").font(pal::SMALL).ink(if picked { p.accent } else { p.ink3 }).single_line())
}

/// The agent picker's menu: `any`, then each agent with the count it keeps, as its pill counts;
/// its ids are `any` and `a:<agent>`.
pub fn agent_menu(s: &Desk) -> PopupMenu {
    let b = &s.browser;
    let now = now_ms();
    let selected = match b.quick_filters().agents.as_slice() {
        [one] => format!("a:{one}"),
        _ => "any".to_string(),
    };
    let options = std::iter::once(("any".to_string(), "Agent: any".to_string())).chain(b.agents().into_iter().map(|(a, _)| {
        let n = b.quick_count(&QuickFilters { agents: vec![a.clone()], ..Default::default() }, now);
        (format!("a:{a}"), format!("{a} · {}", int(n as u64)))
    }));
    PopupMenu::picker(options, &selected)
}

/// Picks `any` or `a:<agent>` in the agent picker: that agent alone, or every agent.
pub fn pick_agent(s: &mut Desk, id: &str, tx: &mut Tx) {
    let agent = id.strip_prefix("a:").map(str::to_string);
    quick(s, tx, |q| q.agents = agent.into_iter().collect());
}

/// The picker's menu: `any`, then each project by its name with its count, by its path where
/// two projects have one name; its ids are `any` and `p:<project>`.
pub fn project_menu(s: &Desk) -> PopupMenu {
    let selected = s.browser.quick_filters().project.as_ref().map_or_else(|| "any".to_string(), |p| format!("p:{p}"));
    let projects = s.browser.projects();
    let names = view::ProjectNames::new(projects.iter().map(|(p, _)| p.as_str()));
    let options = std::iter::once(("any".to_string(), "Project: any".to_string()))
        .chain(projects.iter().map(|(p, n)| (format!("p:{p}"), format!("{} · {}", names.of(p), int(*n as u64)))));
    PopupMenu::picker(options, &selected)
}

/// Picks `any` or `p:<project>` in the picker.
pub fn pick_project(s: &mut Desk, id: &str, tx: &mut Tx) {
    let project = id.strip_prefix("p:").map(str::to_string);
    quick(s, tx, |q| q.project = project);
}

/// Switches between `Sessions` and `Projects`; the folds stay as they were.
pub fn set_projects(s: &mut Desk, on: bool, tx: &mut Tx) {
    if s.sessions.projects == on {
        return;
    }
    s.sessions.projects = on;
    s.sessions.cursor = None;
    if on && let Some(r) = s.current() {
        let project = s.browser.cells(r, now_ms()).project.to_string();
        if !s.sessions.open.contains(&project) {
            s.sessions.cursor = Some(project);
        }
    }
    tx.scroll_to_y(TABLE, 0.0);
    reveal(s, tx);
}

/// Folds or unfolds a project, with the cursor on its row.
pub fn toggle(s: &mut Desk, project: &str, tx: &mut Tx) {
    if !s.sessions.open.remove(project) {
        s.sessions.open.insert(project.to_string());
    }
    s.sessions.cursor = Some(project.to_string());
    tx.scroll_into_view(format!("proj-{project}"));
}

/// The table with its header row on top and its footer under it.
fn table_box(s: &Desk, p: &Pal) -> El {
    let layout = s.sessions.layout.borrow();
    let count = layout.slots.len();
    let offset = s.sessions.offset.clone();
    let rows = col().key("sessions-rows").w_full().growth(GrowthSpec::default()).virtual_rows(count, ROW, slot_key, slot_el);
    let table = col()
        .key(TABLE)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |at| offset.set(at.offset[1]))
        .on_layout(|s: &mut Desk, r| s.sessions.height = r[3])
        .child(rows);
    let b = &s.browser;
    let none = b.is_empty().then(|| {
        let what = if b.filter().is_empty() { "No session is kept by these filters".to_string() } else { format!("No session matches “{}”", b.filter()) };
        let hint =
            if b.filter().is_empty() { overlay::hint(&[], "click All to see every session", p) } else { overlay::hint(&["esc"], "clears the filter", p) };
        col().w_full().padding(12.0).child(overlay::empty("sessions-empty", what, Some(hint), p))
    });
    col()
        .key("sessions-box")
        .grow(1.0)
        .h_full()
        .min_w(0.0)
        .min_h(0.0)
        .child(header_row(s, &layout.cols, p))
        .child(el().w_full().h(1.0).fill(p.line))
        .children(none)
        .child(table)
        .child(el().w_full().h(1.0).fill(p.line))
        .child(footer(s, &layout.cols, layout.width, p))
}

/// The ink of a faint header: the third ink at half its strength.
pub fn faint(p: &Pal) -> Color {
    p.ink3.alpha(0.5)
}

/// How far a session row under a project sets its dot right, taken from its `Project` cell.
pub const UNDER_INDENT: f32 = 16.0;
/// The slot of a project row's share at the end of its bar.
pub const SHARE_W: f32 = 96.0;
/// The least length of a bar of a project above none.
pub const BAR_MIN: f32 = 2.0;

/// A cell of a column: as wide as the column, its content set right for times and numbers.
fn cell(c: Col, w: f32, content: El) -> El {
    let cell = if w == 0.0 { row().grow(1.0).min_w(0.0) } else { row().w(w).min_w(w) };
    let cell = cell.h_full().center_y();
    if c.right() { cell.justify_end().child(content) } else { cell.child(content) }
}

/// The header row: a title per column, a click sorts by it, and the sorted one is marked with
/// `↓` or `↑`.
fn header_row(s: &Desk, cols: &[(Col, f32)], p: &Pal) -> El {
    let b = &s.browser;
    let (sort, reversed) = (b.sort_order(), b.sort_reversed());
    let keys = table_has_keys(s);
    let all_folded = s.sessions.projects && !s.sessions.layout.borrow().slots.iter().any(|x| matches!(x, Slot::Row(..)));
    row().key("sessions-head").w_full().h(HEAD_H).px(PAD).gap(GAP).center_y().children(cols.iter().map(|&(c, w)| {
        if c == Col::Agent {
            return cell(c, w, el());
        }
        let on = c.sort() == sort;
        // Down for the greatest, the newest or Z first; up the other way.
        let down = sort.is_text() == reversed;
        let label = if on { format!("{} {}", c.title(), if down { "↓" } else { "↑" }) } else { c.title().to_string() };
        let color = if on { if keys { p.accent } else { p.ink } } else { p.ink3 };
        // With every project folded, the headers with nothing under them are faint.
        let color = if all_folded && c.empty_folded() { faint(p) } else { color };
        let head = row()
            .key(format!("head-{}", c.name()))
            .h(22.0)
            .center_y()
            .role("button")
            .label(format!("Sort by {}", c.title()))
            .on_press_tx(move |s: &mut Desk, tx| {
                s.browser.sort_by_column(c.sort());
                tx.scroll_to_y(TABLE, 0.0);
                reveal(s, tx);
            })
            .child(text(label).key("head-text").font(pal::SMALL_STRONG).ink(color).single_line().truncate().min_w(0.0));
        cell(c, w, if c == Col::Model { head.pl(MODEL_PAD) } else { head })
    }))
}

/// The key of slot `i`: a session's id, which names its row while rows come and go.
fn slot_key(s: &Desk, i: usize) -> Cow<'_, str> {
    let layout = s.sessions.layout.borrow();
    match layout.slots.get(i) {
        Some(&Slot::Row(r, day)) if r < s.browser.len() => row_key(s, &layout.days, r, day),
        Some(Slot::Day(d)) => Cow::Owned(format!("sday-{d}")),
        Some(Slot::Label(l)) => Cow::Owned(format!("label-{l}")),
        Some(Slot::Project(g)) => Cow::Owned(format!("proj-{}", layout.groups.get(*g).map_or("", |g| g.project.as_str()))),
        _ => Cow::Borrowed("gone"),
    }
}

/// The key of the row of session `r` on `day`: the session's id on the day of its last activity
/// and in one list, so that the browser and the palette find it; `<id>@<date>` on its other days.
fn row_key<'a>(s: &'a Desk, days: &Days, r: usize, day: Option<i64>) -> Cow<'a, str> {
    let id = s.browser.session(r);
    match day {
        Some(d) if d != days.date_of(s.browser.active_ms(r)) => Cow::Owned(format!("{id}@{d}")),
        _ => Cow::Borrowed(id),
    }
}

fn slot_el(s: &Desk, i: usize) -> El {
    let p = pal::pal(s.theme.get());
    // A row is built when the list mounts it, outside the pane's layers, and keyed by its slot:
    // a mask in its running text (a title with an amount) is drawn blurred over the row.
    let key = slot_key(s, i);
    let masks = crate::masked::layer(&key);
    // A session's row is built again only when what it shows changed, so that a key that moves
    // the selection builds two rows, not every row on the screen. With prices hidden its masks
    // are found while it is built, so it is built every time.
    let built = match row_version(s, i) {
        Some(version) if !s.prices_hidden() => rune::memo(key.into_owned(), version, || slot_built(s, i, &p)),
        _ => slot_built(s, i, &p),
    };
    masks.over(built, p.ink2)
}

/// What the row of slot `i` shows, when it is a session's: everything [`session_row`] reads, with
/// the times as the row writes them, so that the row changes when one of them does.
fn row_version(s: &Desk, i: usize) -> Option<u64> {
    let layout = s.sessions.layout.borrow();
    let Some(&Slot::Row(r, day)) = layout.slots.get(i) else { return None };
    let b = &s.browser;
    if r >= b.len() {
        return None;
    }
    let now = now_ms();
    let c = b.cells(r, now);
    let g = b.glance(r);
    let home = layout.days.date_of(c.active_ms);
    let part = day.filter(|_| g.is_some()).and_then(|d| day_row(s, &layout.days, r, d));
    let this = s.current() == Some(r) && s.sessions.cursor.is_none();
    let selected = this && selected_day(s, &layout, r) == day;
    let times = (
        when(c.active_ms, layout.flat, now),
        part.as_ref().and_then(|d| d.last_ms).map(|t| when(t, false, now)),
        g.and_then(|g| g.started_ms).map(|st| started(st, day.unwrap_or(home), now, &layout.days)),
        b.wait(r, now).map(rhythm::duration),
        g.is_some_and(|g| g.runs_at(now)),
    );
    let cells = (c.time.as_str(), c.agent, c.agent_place, c.project, c.cost.as_str(), c.title, c.active_ms, c.next.as_ref());
    let next = (c.warm_until.map(|until| view::countdown(until - now)), c.next_usd.map(f64::to_bits), c.usd.map(f64::to_bits));
    let glance = g.map(|g| (g.started_ms, g.ended_ms, g.requests, g.avoidable.to_bits(), g.cold_returns, g.model()));
    let cols: Vec<(Col, u32)> = layout.cols.iter().map(|&(c, w)| (c, w.to_bits())).collect();
    Some(view::hash_of((
        (b.session(r), day, home, layout.flat, layout.today, b.sort_order() == Sort::Waiting, s.sessions.projects, cols),
        (this, selected, table_has_keys(s), std::ptr::from_ref(s.theme.get()) as usize, s.prices_hidden()),
        (cells, next, glance, times, format!("{part:?}")),
    )))
}

/// The row of slot `i`, as [`slot_el`] shows it.
fn slot_built(s: &Desk, i: usize, p: &Pal) -> El {
    let layout = s.sessions.layout.borrow();
    match layout.slots.get(i).copied() {
        Some(Slot::Row(r, day)) if r < s.browser.len() => session_row(s, r, day, &layout, p),
        Some(Slot::Day(date)) => day_header(date, layout.today, layout.headers.get(&date).copied().unwrap_or_default(), p),
        Some(Slot::Label(label)) => {
            row().w_full().h(ROW).px(PAD).center_y().fill(p.bg).child(text(label).key("group-label").font(pal::SMALL_STRONG).ink(p.ink2).single_line())
        }
        Some(Slot::Project(g)) => match layout.groups.get(g) {
            Some(group) => project_row(s, group, &layout, p),
            None => el().h(ROW),
        },
        _ => el().h(ROW),
    }
}

/// A day's header: its name, its date beside the names that are not one, and its count and
/// spend; a click shows the day in Day.
fn day_header(date: i64, today: i64, h: Header, p: &Pal) -> El {
    let label = view::day_label(date, today);
    let noon = rhythm::midnight(date, &rhythm::local_offset) + 12 * 3_600_000;
    // Today and Yesterday carry their date after them; a weekday has it in its label already,
    // `Sunday, 29 Nov`, so that the weekday is not said twice.
    let near = today - date < 2;
    let spend = h.spend.map_or_else(|| "…".to_string(), usd);
    let total = format!("{} {} · {spend} spent", int(h.count as u64), if h.count == 1 { "session" } else { "sessions" });
    row()
        .key("day-row")
        .w_full()
        .h(ROW)
        .px(PAD)
        .gap(10.0)
        .center_y()
        .fill(p.bg)
        .hover(p.hover)
        .role("button")
        .label(format!("Show {label} in Day"))
        .on_press_tx(move |s: &mut Desk, tx| {
            // That date's lanes with no session selected.
            reports::open_day(s, date, tx);
            s.deselect(tx);
        })
        .child(text(label).key("day-label").font(pal::SMALL_STRONG).ink(p.ink2).single_line())
        .children(near.then(|| text(local_time(noon, "%-d %b")).key("day-date").font(pal::SMALL).ink(p.ink3).single_line()))
        .child(spacer().grow(1.0))
        .child(text(total).key("day-total").font(pal::SMALL_NUM).ink(p.ink3).single_line())
}

/// A project's cell: its name as the lanes label it, cut at its end where it does not fit.
fn project_text(project: &str, p: &Pal) -> El {
    t("col-project", view::project_name(project), pal::STRONG, p.ink)
}

/// A text of a cell: in `font` and `color`, cut at its end where it does not fit.
fn t(key: &'static str, s: impl Into<String>, font: rune::TextStyle, color: Color) -> El {
    text(s.into()).key(key).font(font).ink(color).single_line().truncate().min_w(0.0)
}

/// A session's row, on `day` under a day's header. Its handlers find the session by its id: the
/// row may hold another one by the time it is pressed.
fn session_row(s: &Desk, r: usize, day: Option<i64>, layout: &Layout, p: &Pal) -> El {
    let b = &s.browser;
    let now = now_ms();
    let c = b.cells(r, now);
    let g = b.glance(r);
    let home = layout.days.date_of(c.active_ms);
    // The row of another day than the last activity's shows that day (desk-sessions, Rows of a day).
    // Until the session is costed its numbers read `…`, on every row.
    let part = day.filter(|_| g.is_some()).and_then(|d| day_row(s, &layout.days, r, d));
    let other_day = day.is_some_and(|d| d != home);
    let this = s.current() == Some(r) && s.sessions.cursor.is_none();
    let selected = this && selected_day(s, layout, r) == day;
    // The other rows of the selected session carry a faint mark.
    let marked = this && !selected;
    let running = g.is_some_and(|g| g.runs_at(now));
    let pending = |v: Option<String>| v.unwrap_or_else(|| "…".to_string());
    let name = c.title.map_or_else(|| c.project.to_string(), str::to_string);
    let agent = p.agents[c.agent_place % p.agents.len()];
    let start = g.and_then(|gl| gl.started_ms);
    // A day without a request reads `—` in its numbers.
    let quiet = part.as_ref().is_some_and(|d| d.sum.requests == 0);
    let dash = |key: &'static str| t(key, "—", pal::BODY_NUM, p.ink3);
    // Under a project the row leaves `Project` blank and sets its dot right.
    let under = s.sessions.projects;
    let cells = layout.cols.iter().map(|&(col, w)| {
        let w = match col {
            Col::Agent if under => w + UNDER_INDENT,
            Col::Project if under => (w - UNDER_INDENT).max(0.0),
            _ => w,
        };
        let content = match col {
            Col::Last if other_day => t("col-last", when(part.as_ref().and_then(|d| d.last_ms).unwrap_or(c.active_ms), false, now), pal::SMALL_NUM, p.ink2),
            Col::Last => match b.wait(r, now) {
                Some(wait) => t("col-last", rhythm::duration(wait), pal::SMALL_NUM, p.wait),
                None if running => t("col-last", when(c.active_ms, layout.flat, now), pal::SMALL_STRONG, p.warm),
                // In the waiting order a row of today needs no date.
                None if b.sort_order() == Sort::Waiting && home == layout.today => t("col-last", when(c.active_ms, false, now), pal::SMALL_NUM, p.ink2),
                None => t("col-last", when(c.active_ms, layout.flat, now), pal::SMALL_NUM, p.ink2),
            },
            Col::Agent if under => row().w_full().pl(UNDER_INDENT).child(dot(agent, 7.0).key("col-agent")),
            Col::Agent => dot(agent, 7.0).key("col-agent"),
            Col::Project if under => el(),
            Col::Project => project_text(c.project, p),
            Col::Title => {
                let title = t("col-title", name.clone(), pal::BODY, if c.title.is_some() { p.ink } else { p.ink2 });
                match part.as_ref().and_then(|d| d.note.clone()) {
                    Some(note) => row()
                        .w_full()
                        .gap(8.0)
                        .center_y()
                        .child(title.shrink())
                        .child(text(note).key("col-note").font(pal::SMALL_NUM).ink(p.ink3).single_line()),
                    None => title,
                }
            }
            Col::Started => {
                t("col-started", start.map_or_else(|| "…".to_string(), |st| started(st, day.unwrap_or(home), now, &layout.days)), pal::SMALL_NUM, p.ink3)
            }
            Col::Duration => {
                let end = g.and_then(|g| g.ended_ms).unwrap_or(c.active_ms);
                t("col-duration", start.map_or_else(|| "…".to_string(), |st| human_duration((end - st).max(0) as f64 / 1000.0)), pal::BODY_NUM, p.ink)
            }
            Col::Requests if quiet => dash("col-requests"),
            Col::Requests => match &part {
                Some(d) => t("col-requests", int(d.sum.requests), pal::BODY_NUM, p.ink),
                None => t("col-requests", pending(g.map(|g| int(g.requests))), pal::BODY_NUM, p.ink),
            },
            Col::Cost if quiet => dash("col-cost"),
            Col::Cost => match &part {
                Some(d) => t("col-cost", usd(d.sum.usd), pal::STRONG_NUM, p.ink),
                None => t("col-cost", c.cost.clone(), pal::STRONG_NUM, p.ink),
            },
            Col::Avoidable => match (&part, g) {
                (Some(d), _) if d.sum.avoidable_usd >= 0.005 => t("col-avoidable", usd(d.sum.avoidable_usd), pal::BODY_NUM, p.cold),
                (Some(_), _) => dash("col-avoidable"),
                (None, None) => t("col-avoidable", "…", pal::BODY_NUM, p.ink3),
                (None, Some(g)) if g.avoidable >= 0.005 => t("col-avoidable", usd(g.avoidable), pal::BODY_NUM, p.cold),
                (None, Some(_)) => dash("col-avoidable"),
            },
            Col::Cold => match (&part, g) {
                (Some(d), _) if d.sum.cold > 0 => t("col-cold", int(d.sum.cold), pal::BODY_NUM, p.cold),
                (Some(_), _) => dash("col-cold"),
                (None, None) => t("col-cold", "…", pal::BODY_NUM, p.ink3),
                (None, Some(g)) if g.cold_returns > 0 => t("col-cold", int(g.cold_returns), pal::BODY_NUM, p.cold),
                (None, Some(_)) => dash("col-cold"),
            },
            Col::Next => view::next_cell(&c, now, p),
            Col::Model => t("col-model", pending(g.map(|g| model_cell(g.model()))), pal::SMALL, p.ink2).pl(MODEL_PAD),
        };
        cell(col, w, content)
    });
    let fill = if selected {
        p.sel
    } else if marked {
        p.sel.alpha(p.sel.a * 0.5)
    } else {
        Color::TRANSPARENT
    };
    let inner = row()
        .key("cells")
        .w_full()
        .h_full()
        .px(PAD - INSET)
        .gap(GAP)
        .center_y()
        .radius(R_ROW)
        .fill(fill)
        .hover(if selected { p.sel } else { p.hover })
        .children(cells);
    let inner = overlay::ring_at(inner, selected && table_has_keys(s), -RING_W, p);
    let (press, open) = (b.session(r).to_string(), b.session(r).to_string());
    let cost = match &part {
        Some(_) if quiet => "—".to_string(),
        Some(d) => usd(d.sum.usd),
        None => c.cost.clone(),
    };
    row()
        .w_full()
        .h(ROW)
        .padding(INSET)
        .role("option")
        .label(crate::masked::spoken(format!("{} {} {} {} {}", when(c.active_ms, layout.flat, now), c.agent, c.project, name, cost)))
        .checked(selected)
        .help_when_truncated(format!("{name}\n{}", c.project))
        .on_press_tx(move |s: &mut Desk, tx| select_on(s, &press, day, tx))
        .on_double_press_tx(move |s: &mut Desk, tx| {
            select_on(s, &open, day, tx);
            open_in_day(s, &open, tx);
        })
        .child(inner)
}

/// The day of the selected session's row: the day picked, while the session has a row on it,
/// else the day of its last activity; `None` in one list.
pub fn selected_day(s: &Desk, layout: &Layout, r: usize) -> Option<i64> {
    let rows = || layout.slots.iter().filter_map(move |x| if let Slot::Row(row, d) = *x { (row == r).then_some(d) } else { None });
    if let Some(d) = s.sessions.day
        && rows().any(|x| x == Some(d))
    {
        return Some(d);
    }
    let home = layout.days.date_of(s.browser.active_ms(r));
    rows().find(|x| *x == Some(home)).or_else(|| rows().next()).flatten()
}

/// A project's row: its newest session's last activity, its fold, its name, its sessions with
/// its share of the set's cost, and its sums.
fn project_row(s: &Desk, g: &Group, layout: &Layout, p: &Pal) -> El {
    let now = now_ms();
    let open = s.sessions.open.contains(&g.project);
    let on = s.sessions.cursor.as_deref() == Some(g.project.as_str());
    let total: f64 = layout.groups.iter().map(|g| g.cost).sum();
    let max = layout.groups.iter().map(|g| g.cost).fold(0.0, f64::max).max(1e-9);
    let n = g.rows.len();
    let count = |n: usize| format!("{} {}", int(n as u64), if n == 1 { "session" } else { "sessions" });
    // The counts end at one x: the widest count of the set, measured once for every row.
    let count_w = layout.groups.iter().map(|g| rune::text::advance(&count(g.rows.len()), pal::BODY_NUM)).fold(0.0, f32::max).ceil();
    // The bar runs through the columns from `Title` to the one before `Cost`: one cell in their
    // place, which the row's other cells leave as wide as those columns with their gaps.
    let spanned = |c: Col| matches!(c, Col::Title | Col::Started | Col::Duration | Col::Requests);
    let mut cells = Vec::new();
    for &(col, w) in &layout.cols {
        if spanned(col) && col != Col::Title {
            continue;
        }
        let content = match col {
            Col::Last => t("col-last", when(g.last_ms, true, now), pal::SMALL_NUM, p.ink2),
            Col::Agent => t("fold", if open { "▾" } else { "▸" }, pal::SMALL, p.ink2),
            Col::Project => project_text(&g.project, p).help(g.project.clone()),
            Col::Title => row()
                .key("project-span")
                .w_full()
                .gap(8.0)
                .center_y()
                .child(row().w(count_w).justify_end().child(t("project-sessions", count(n), pal::BODY_NUM, p.ink2)))
                .child(project_bar(g.cost / max, p))
                .child(row().w(SHARE_W).justify_end().child(t(
                    "project-share",
                    format!("{} of spend", percent(g.cost / total.max(1e-9))),
                    pal::SMALL_NUM,
                    p.ink2,
                ))),
            Col::Cost => t("col-cost", usd(g.cost), pal::STRONG_NUM, p.ink),
            Col::Avoidable if g.avoidable >= 0.005 => t("col-avoidable", usd(g.avoidable), pal::BODY_NUM, p.cold),
            Col::Avoidable => t("col-avoidable", "—", pal::BODY_NUM, p.ink3),
            Col::Cold if g.cold > 0 => t("col-cold", int(g.cold), pal::BODY_NUM, p.cold),
            Col::Cold => t("col-cold", "—", pal::BODY_NUM, p.ink3),
            _ => el(),
        };
        cells.push(cell(col, w, content));
    }
    let inner = row()
        .key("cells")
        .w_full()
        .h_full()
        .px(PAD - INSET)
        .gap(GAP)
        .center_y()
        .radius(R_ROW)
        .fill(if on { p.sel } else { p.bar })
        .hover(p.hover)
        .children(cells);
    let inner = overlay::ring_at(inner, on && table_has_keys(s), -RING_W, p);
    let project = g.project.clone();
    row()
        .w_full()
        .h(ROW)
        .padding(INSET)
        .role("treeitem")
        .label(crate::masked::spoken(format!("{} {} sessions {}", g.project, n, usd(g.cost))))
        .checked(open)
        .on_press_tx(move |s: &mut Desk, tx| {
            s.sessions.keys_inspector = false;
            toggle(s, &project, tx);
        })
        .child(inner)
}

/// A project's bar: `share` of its track, which shows the bar's whole room in the row line's
/// color; a share above none is at least 2 points long.
fn project_bar(share: f64, p: &Pal) -> El {
    let share = share.clamp(0.0, 1.0) as f32;
    row()
        .key("project-track")
        .grow(1.0)
        .min_w(0.0)
        .h(6.0)
        .radius(3.0)
        .fill(p.row_line)
        .child(if share > 0.0 {
            el().key("project-bar").h(6.0).radius(3.0).fill(p.bars).grow(share).min_w(BAR_MIN)
        } else {
            el().key("project-bar").w(0.0).h(6.0)
        })
        .child(el().h(6.0).grow((1.0 - share).max(1e-4)).min_w(0.0))
}

/// A share as a whole percent, `<1%` for a share above none that rounds to none.
pub fn percent(share: f64) -> String {
    if share > 0.0 && share < 0.005 { "<1%".to_string() } else { format!("{:.0}%", 100.0 * share) }
}

/// The footer: the count of the filtered set and what keeps it, and the sums of its whole-life
/// costs, avoidable dollars and cold returns, with the avoidable share; `costing <n>…` while some
/// are being costed.
/// The least room of the footer's sentence that holds the words after the avoidable share.
const SHARE_NOTE_W: f32 = 360.0;

fn footer(s: &Desk, cols: &[(Col, f32)], width: f32, p: &Pal) -> El {
    let t_ = totals(s);
    let share = if t_.cost > 0.0 { format!("{:.1}%", 100.0 * t_.avoidable / t_.cost) } else { "—".to_string() };
    let mut what = format!("{} {} · {}", int(t_.count as u64), if t_.count == 1 { "session" } else { "sessions" }, kept_by(s));
    if t_.pending > 0 {
        what += &format!(" · costing {}…", int(t_.pending as u64));
    }
    // The sentence has the room of the columns left of the numbers.
    let numbers: f32 = cols.iter().filter(|c| !matches!(c.0, Col::Last | Col::Agent | Col::Project | Col::Title)).map(|c| c.1 + GAP).sum();
    let room = width - 2.0 * PAD - numbers;
    row().key("sessions-foot").w_full().h(FOOT_H).px(PAD).gap(GAP).center_y().fill(p.bar).children(
        cols.iter().filter(|c| !matches!(c.0, Col::Last | Col::Agent | Col::Project)).map(|&(c, w)| {
            let content = match c {
                // `Total` and the set take the room of the columns left of the numbers.
                // The avoidable share ends the sentence of the set, not a column of other values.
                Col::Title => row()
                    .w_full()
                    .gap(10.0)
                    .center_y()
                    .child(text("Total").key("foot-label").font(pal::BODY).ink(p.ink3).single_line())
                    .child(t("foot-title", what.clone(), pal::STRONG, p.ink).shrink())
                    .child(
                        row()
                            .gap(4.0)
                            .center_y()
                            .help("the avoidable share of the cost")
                            .child(text(share.clone()).key("foot-share").font(pal::BODY_NUM).ink(p.ink2).single_line())
                            // In a narrow window the words give way to the count of the set; the
                            // share's help still names it.
                            .children(
                                (room >= SHARE_NOTE_W).then(|| text("of the cost avoidable").key("foot-share-note").font(pal::SMALL).ink(p.ink3).single_line()),
                            ),
                    ),
                Col::Cost => t("foot-cost", usd(t_.cost), pal::STRONG_NUM, p.ink),
                Col::Avoidable => t("foot-avoidable", usd(t_.avoidable), pal::STRONG_NUM, if t_.avoidable >= 0.005 { p.cold } else { p.ink3 }),
                Col::Cold => t("foot-cold", int(t_.cold), pal::STRONG_NUM, if t_.cold > 0 { p.cold } else { p.ink3 }),
                _ => el(),
            };
            cell(c, w, content)
        }),
    )
}

/// The sums of the filtered set.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Totals {
    pub count: usize,
    pub cost: f64,
    pub avoidable: f64,
    pub cold: u64,
    /// The sessions still being costed, whose numbers are not in the sums yet.
    pub pending: usize,
}

/// The sums of every session the filters keep, on the screen or not: in time order the sums of
/// the rows of each day, so the sum of the days' headers; else their whole-life amounts. Each
/// session counts once.
pub fn totals(s: &Desk) -> Totals {
    let b = &s.browser;
    let mut t = Totals { count: b.len(), ..Totals::default() };
    for r in 0..b.len() {
        if b.glance(r).is_none() {
            t.pending += 1;
        }
    }
    let layout = s.sessions.layout.borrow();
    if let Some(days) = layout.days.store()
        && layout.slots.iter().any(|x| matches!(x, Slot::Row(_, Some(_))))
    {
        for x in &layout.slots {
            if let &Slot::Row(r, Some(date)) = x
                && r < b.len()
            {
                let (agent, main) = b.store_key(r);
                let d = days.day(date, agent, main).or_else(|| unstored_on(s, days, r, date)).unwrap_or_default();
                t.cost += d.usd;
                t.avoidable += d.avoidable_usd;
                t.cold += d.cold;
            }
        }
        return t;
    }
    for r in 0..b.len() {
        if let Some(g) = b.glance(r) {
            t.cost += g.cost;
            t.avoidable += g.avoidable;
            t.cold += g.cold_returns;
        }
    }
    t
}

/// The inspector's line of a session of many days on the selected row's day:
/// `that day $900 of $4,229 · day 12 of 12` (desk-sessions, Sessions inspector).
pub fn day_line(s: &Desk, p: &Pal) -> Option<El> {
    if s.reports.mode != Mode::Sessions {
        return None;
    }
    let r = s.current()?;
    let layout = s.sessions.layout.borrow();
    let date = selected_day(s, &layout, r)?;
    let d = day_row(s, &layout.days, r, date)?;
    d.note.as_ref()?;
    let place = match d.place {
        Some(k) => format!("day {k} of {}", d.days),
        None => format!("after day {}", d.days),
    };
    let line = format!("that day {} of {} · {place}", usd(d.sum.usd), usd(d.whole_usd));
    Some(text(line).key("day-line").w_full().wrap().font(pal::STRONG).ink(p.ink2))
}

/// What keeps the set: `all time`, the pills' names, the project, and the bar's filter.
pub fn kept_by(s: &Desk) -> String {
    let b = &s.browser;
    let q = b.quick_filters();
    let mut parts: Vec<String> = Vec::new();
    if q.running {
        parts.push("running now".into());
    }
    if q.warm {
        parts.push("warm".into());
    }
    if q.this_week {
        parts.push("this week".into());
    }
    if !q.agents.is_empty() {
        parts.push(q.agents.join(" or "));
    }
    if let Some(p) = &q.project {
        parts.push(p.clone());
    }
    if !b.filter().is_empty() {
        parts.push(format!("“{}”", b.filter()));
    }
    if parts.is_empty() { "all time".to_string() } else { parts.join(" · ") }
}

/// The inspector: `Open in Day`, `Copy handoff line` and close on top, the selected session's
/// Summary in one column under them.
fn inspector(s: &Desk, cx: &Cx<Desk>, p: &Pal) -> El {
    // Masks in running text are drawn blurred by the scrolling pane, or by the inspector.
    let around = crate::masked::layer("sessions-inspector");
    let keys = s.sessions.keys_inspector && !s.browser.editing();
    let open = row()
        .key("open-in-day")
        .h(28.0)
        .pl(12.0)
        .pr(5.0)
        .gap(6.0)
        .center_y()
        .radius(PILL)
        .fill(p.accent)
        .hover(p.accent.alpha(0.88))
        .role("button")
        .label("Open in Day")
        .on_press_tx(|s: &mut Desk, tx| {
            if let Some(r) = s.current() {
                let id = s.browser.session(r).to_string();
                open_in_day(s, &id, tx);
            }
        })
        .child(text("Open in Day").font(pal::STRONG).ink(p.on_accent).single_line())
        .child(overlay::keycap_accent("⏎", p));
    let handoff = view::button("handoff", "Copy handoff line", true, p.bar, p).pr(5.0).child(overlay::keycap_on("c", p.panel, p)).on_press(|s: &mut Desk| {
        let view = s.viewport();
        s.browser.on_key(Key::Char('c'), view);
    });
    let close = row()
        .key("inspector-close")
        .w(28.0)
        .h(28.0)
        .center()
        .radius(PILL)
        .hover(p.hover)
        .role("button")
        .label("Close the inspector")
        .help("Close the inspector (esc)")
        .on_press(|s: &mut Desk| {
            s.sessions.inspector = false;
            s.sessions.keys_inspector = false;
        })
        .child(text("×").font(pal::DAY).ink(p.ink2).single_line());
    let head =
        row().key("inspector-head").w_full().h(view::HEAD_H).px(12.0).gap(8.0).center_y().child(open).child(handoff).child(spacer().grow(1.0)).child(close);
    let masks = crate::masked::layer("sessions-pane-body");
    let body = match s.browser.xray() {
        Some(x) => crate::inspector::summary_column(s, x, cx, p),
        None => vec![match s.browser.report() {
            tokprof_browse::browser::Pane::Text(t) => text(t.text.clone()).w_full().wrap().font(pal::BODY).ink(p.ink2),
            // While the X-ray is computed, what the row knows already, and the progress under it.
            tokprof_browse::browser::Pane::Computing(n) => match s.current() {
                Some(r) => {
                    let now = now_ms();
                    let c = s.browser.cells(r, now);
                    col()
                        .key("computing-known")
                        .w_full()
                        .gap(6.0)
                        .child(text(c.title.unwrap_or("Untitled session").to_string()).key("known-title").w_full().wrap().font(pal::DAY).ink(p.ink))
                        .child(text(format!("{} · {}", c.agent, c.project)).key("known-project").w_full().wrap().font(pal::SMALL).ink(p.ink2))
                        .child(
                            row()
                                .gap(10.0)
                                .center_y()
                                .child(text(c.cost.clone()).key("known-cost").font(pal::STRONG_NUM).ink(p.ink).single_line())
                                .child(view::next_cell(&c, now, p)),
                        )
                        .child(text(n).key("computing").w_full().wrap().pt(6.0).font(pal::SMALL).ink(p.ink3))
                }
                None => text(n).key("computing").w_full().wrap().font(pal::BODY).ink(p.ink2),
            },
            tokprof_browse::browser::Pane::Empty(n) => text(n).w_full().wrap().font(pal::BODY).ink(p.ink2),
        }]
        .into_iter()
        // What the row knows of its day, while the X-ray is not there yet.
        .chain(day_line(s, p))
        .collect(),
    };
    let offset = s.sessions.pane_offset.clone();
    let pane = col()
        .key(PANE)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .on_scroll_offset(move |at| offset.set(at.offset[1]))
        .child(masks.over(col().key("sessions-pane-body").w_full().px(14.0).pt(12.0).pb(24.0).gap(12.0).children(body), p.ink2));
    let pane = overlay::ring_at(pane, keys, -2.0, p);
    let inspector = col()
        .key("sessions-inspector")
        .w(INSPECTOR_W)
        .h_full()
        .min_h(0.0)
        .on_press(|s: &mut Desk| s.sessions.keys_inspector = true)
        .child(head)
        .child(el().w_full().h(1.0).fill(p.line))
        .child(pane);
    around.over(inspector, p.ink2)
}

/// Selects a session's row, as a click does: the inspector opens on its Summary from the top, and
/// the table has the keyboard. In time order it is the row of the session's last activity.
pub fn select(s: &mut Desk, id: &str, tx: &mut Tx) {
    select_on(s, id, None, tx);
}

/// Selects the row of a session on `day`, as a click on it does (desk-sessions, Selecting a day's
/// row); `None` is the row of its last activity.
pub fn select_on(s: &mut Desk, id: &str, day: Option<i64>, tx: &mut Tx) {
    s.select_session(id);
    let st = &mut s.sessions;
    st.day = day;
    st.cursor = None;
    st.inspector = true;
    st.keys_inspector = false;
    tx.scroll_to_y(PANE, 0.0);
}

/// Selects a listed session's row as the palette does while Sessions shows: its project unfolded
/// in Projects mode, the row scrolled to, and its Summary in the inspector.
pub fn pick(s: &mut Desk, id: &str, tx: &mut Tx) {
    let Some(r) = s.browser.row_of(id) else { return };
    if s.sessions.projects {
        let project = s.browser.cells(r, now_ms()).project.to_string();
        s.sessions.open.insert(project);
    }
    select(s, id, tx);
    tx.scroll_into_view(id.to_string());
}

/// After the order changed, as a header click changes it: the table from its top, with the
/// cursor's row on the screen.
pub fn sorted(s: &Desk, tx: &mut Tx) {
    tx.scroll_to_y(TABLE, 0.0);
    reveal(s, tx);
}

/// Shows Day on the day the session's row is listed under, with that session selected and its
/// Summary from the top (desk-sessions, Opening a session in Day).
pub fn open_in_day(s: &mut Desk, id: &str, tx: &mut Tx) {
    // The day of its selected row, else of its last activity, as the table's headers have them,
    // taken before the store or the list can change.
    let date = s.browser.row_of(id).map(|r| {
        let picked = (s.current() == Some(r)).then(|| selected_day(s, &s.sessions.layout.borrow(), r)).flatten();
        picked.unwrap_or_else(|| days(s).date_of(s.browser.active_ms(r)))
    });
    reports::show(s, Mode::Day);
    if s.browser.zoomed() {
        s.browser.on_key(Key::Backspace, s.viewport());
    }
    if s.pick(id, tx) {
        s.pane = crate::Focus::Lanes;
        // That day even when the day shown has its lane; without a lane on it, the lanes' header
        // says so (see `day::no_lane`).
        match date {
            Some(date) => s.browser.show_day(date),
            None => s.browser.show_selected_day(),
        }
    }
}

/// Lays the rows out again for the list as it is now, keeping the columns the view fitted.
fn relayout(s: &Desk) {
    let (cols, width) = {
        let mut l = s.sessions.layout.borrow_mut();
        (std::mem::take(&mut l.cols), l.width)
    };
    let fresh = layout(s);
    *s.sessions.layout.borrow_mut() = Layout { cols, width, ..fresh };
}

/// The slots the cursor stops at: the sessions' rows and the projects' rows.
fn stops(layout: &Layout) -> Vec<usize> {
    layout.slots.iter().enumerate().filter(|(_, s)| matches!(s, Slot::Row(..) | Slot::Project(_))).map(|(i, _)| i).collect()
}

/// The slot the cursor is on.
fn cursor_slot(s: &Desk, layout: &Layout) -> Option<usize> {
    match &s.sessions.cursor {
        Some(p) => layout.slots.iter().position(|x| matches!(x, Slot::Project(g) if layout.groups.get(*g).is_some_and(|g| g.project == *p))),
        None => {
            let r = s.current()?;
            let day = selected_day(s, layout, r);
            layout.slots.iter().position(|x| *x == Slot::Row(r, day))
        }
    }
}

/// Moves the cursor to the stop `step` stops from where it is, past the days' headers.
fn move_by(s: &mut Desk, step: isize, tx: &mut Tx) {
    relayout(s);
    let target = {
        let layout = s.sessions.layout.borrow();
        let stops = stops(&layout);
        if stops.is_empty() {
            return;
        }
        let at = cursor_slot(s, &layout).and_then(|slot| stops.iter().position(|&x| x == slot));
        let to = match at {
            Some(i) => (i as isize).saturating_add(step).clamp(0, stops.len() as isize - 1) as usize,
            None if step < 0 => stops.len() - 1,
            None => 0,
        };
        layout.slots[stops[to]]
    };
    go_to(s, target, tx);
}

/// Puts the cursor on a slot's row and shows it.
fn go_to(s: &mut Desk, slot: Slot, tx: &mut Tx) {
    match slot {
        Slot::Row(r, day) => {
            let id = s.browser.session(r).to_string();
            select_on(s, &id, day, tx);
            let key = row_key(s, &s.sessions.layout.borrow().days, r, day).into_owned();
            tx.scroll_into_view(key);
        }
        Slot::Project(g) => {
            let project = s.sessions.layout.borrow().groups.get(g).map(|g| g.project.clone());
            if let Some(project) = project {
                tx.scroll_into_view(format!("proj-{project}"));
                s.sessions.cursor = Some(project);
            }
        }
        _ => {}
    }
}

/// The project the cursor is on or in.
fn cursor_project(s: &Desk) -> Option<String> {
    s.sessions.cursor.clone().or_else(|| s.current().map(|r| s.browser.cells(r, now_ms()).project.to_string()))
}

/// The rows a page moves by.
fn page(s: &Desk) -> isize {
    ((s.sessions.height / ROW) as isize - 1).max(1)
}

/// The keys of Sessions. A filter being typed takes every key; the table, or the inspector, has
/// the others.
pub fn on_key(s: &mut Desk, e: &KeyEvent, tx: &mut Tx) -> bool {
    let Some(key) = crate::key_of(e) else {
        // Tab between the table and the inspector.
        if e.key == RuneKey::Tab && !s.browser.editing() && !e.mods.cmd && !e.mods.ctrl {
            if inspector_shown(s) {
                s.sessions.keys_inspector = !s.sessions.keys_inspector;
            }
            return true;
        }
        return false;
    };
    if s.browser.editing() || key == Key::Interrupt {
        let go_on = crate::browser_key(s, key, tx);
        if !go_on {
            tx.quit();
        }
        after_filter(s, tx);
        return true;
    }
    if !plain(e) {
        return false;
    }
    let inspector = s.sessions.keys_inspector && inspector_shown(s);
    match key {
        Key::Esc if inspector => s.sessions.keys_inspector = false,
        Key::Esc if inspector_shown(s) => s.sessions.inspector = false,
        Key::Esc if !s.browser.filter().is_empty() => {
            s.browser.clear_filter();
            after_filter(s, tx);
        }
        Key::Esc => {}
        Key::Up | Key::Char('k') if inspector => tx.scroll_to_y(PANE, (s.sessions.pane_offset.get() - 20.0).max(0.0)),
        Key::Down | Key::Char('j') if inspector => tx.scroll_to_y(PANE, s.sessions.pane_offset.get() + 20.0),
        Key::PageUp if inspector => tx.scroll_page(PANE, -1),
        Key::PageDown | Key::Char(' ') if inspector => tx.scroll_page(PANE, 1),
        Key::Home | Key::Char('g') if inspector => tx.scroll_to_y(PANE, 0.0),
        Key::End | Key::Char('G') if inspector => tx.scroll_page(PANE, 1000),
        Key::Up | Key::Char('k') => move_by(s, -1, tx),
        Key::Down | Key::Char('j') => move_by(s, 1, tx),
        Key::PageUp => move_by(s, -page(s), tx),
        Key::PageDown => move_by(s, page(s), tx),
        Key::Home | Key::Char('g') => move_by(s, isize::MIN / 2, tx),
        Key::End | Key::Char('G') => move_by(s, isize::MAX / 2, tx),
        Key::Enter => match &s.sessions.cursor {
            Some(p) => {
                let p = p.clone();
                toggle(s, &p, tx);
            }
            None => {
                if let Some(r) = s.current() {
                    let id = s.browser.session(r).to_string();
                    open_in_day(s, &id, tx);
                }
            }
        },
        Key::Right | Key::Char('l') if s.sessions.projects => {
            if let Some(p) = s.sessions.cursor.clone().filter(|p| !s.sessions.open.contains(p)) {
                toggle(s, &p, tx);
            }
        }
        Key::Left | Key::Char('h') if s.sessions.projects => {
            if let Some(p) = cursor_project(s) {
                s.sessions.open.remove(&p);
                tx.scroll_into_view(format!("proj-{p}"));
                s.sessions.cursor = Some(p);
            }
        }
        Key::Char('t') => today(s, tx),
        Key::Char('s' | 'r') => {
            crate::browser_key(s, key, tx);
            tx.scroll_to_y(TABLE, 0.0);
            reveal(s, tx);
        }
        Key::Char('/' | 'f' | 'o' | 'c') => {
            crate::browser_key(s, key, tx);
        }
        Key::Char('q') => tx.quit(),
        _ => {}
    }
    true
}

/// The row of the first session in slot `slot` or after it, with the day it is under.
pub fn row_at(s: &Desk, slot: usize) -> Option<(usize, Option<i64>)> {
    let layout = s.sessions.layout.borrow();
    layout.slots.iter().skip(slot).find_map(|x| if let Slot::Row(r, d) = x { Some((*r, *d)) } else { None })
}

/// Tells the browser which row is first on the screen, as the table is scrolled.
pub fn sync_top(s: &mut Desk) {
    let slot = (s.sessions.offset.get() / ROW).max(0.0) as usize;
    // A filter that shrank the list since the table was laid out leaves rows in the layout that
    // the list no longer has.
    let top = row_at(s, slot).filter(|&(r, _)| r < s.browser.len());
    s.sessions.separator_on_top = matches!(s.sessions.layout.borrow().slots.get(slot), Some(Slot::Day(_) | Slot::Label(_)));
    if let Some((top, day)) = top {
        s.browser.set_top(top);
        s.sessions.top_day = day;
        // At the table's top a session that comes first is on the screen, as the browser keeps it.
        s.sessions.top_session = (slot > 0).then(|| s.browser.session(top).to_string());
    } else if s.browser.is_empty() {
        // An empty list has no first row: a list that comes later shows from its first row.
        s.sessions.top_session = None;
        s.sessions.top_day = None;
    }
}

/// Scrolls the table so that its first row on the screen is the browser's, on the day it was
/// on, keeping how far into that row it was scrolled and the header above it, as the list in Day
/// does.
pub fn restore(s: &Desk, tx: &mut Tx) {
    relayout(s);
    let layout = s.sessions.layout.borrow();
    let into = s.sessions.offset.get().rem_euclid(ROW);
    let top = s.sessions.top_session.as_deref().and_then(|id| s.browser.row_of(id)).unwrap_or(s.browser.top());
    let on_day = layout.slots.iter().position(|x| *x == Slot::Row(top, s.sessions.top_day));
    let Some(mut slot) = on_day.or_else(|| layout.slots.iter().position(|x| matches!(x, Slot::Row(r, _) if *r == top))) else { return };
    if s.sessions.separator_on_top && slot > 0 && matches!(layout.slots.get(slot - 1), Some(Slot::Day(_) | Slot::Label(_))) {
        slot -= 1;
    }
    tx.scroll_to_y(TABLE, slot as f32 * ROW + into);
}

/// Whether a warm row on the screen counts down at `now`.
pub fn counting(s: &Desk, now: i64) -> bool {
    let layout = s.sessions.layout.borrow();
    let first = (s.sessions.offset.get() / ROW).max(0.0) as usize;
    let shown = (s.sessions.height / ROW) as usize + 2;
    layout.slots.iter().skip(first).take(shown).any(|x| matches!(x, Slot::Row(r, _) if *r < s.browser.len() && s.browser.cells(*r, now).warm_until.is_some()))
}

/// Waits up to `limit` for every listed session to be costed, for a frame without a window.
pub fn settle_costs(s: &mut Desk, limit: std::time::Duration) {
    let deadline = std::time::Instant::now() + limit;
    loop {
        s.browser.tick();
        if s.browser.known_total().1 == 0 || std::time::Instant::now() >= deadline {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(50));
    }
}

/// While Sessions or Day shows: takes in the day store the calendar's worker brings up to date,
/// for the days' headers and the day summary, and asks for it again when the logs changed and its
/// pause passed; on a past day in Day, the logs changing asks for nothing. Returns whether it
/// arrived.
pub fn poll(s: &mut Desk, tx: &mut Tx) -> bool {
    let changes = match s.reports.mode {
        Mode::Sessions => s.browser.changes(),
        Mode::Day if s.browser.day_is_latest() => s.browser.changes(),
        Mode::Day => s.calendar.data.get().map_or(s.browser.changes(), |c| c.changes),
        _ => return false,
    };
    let stored = s.calendar.data.tick(changes);
    if let Some(at) = s.calendar.data.next_due(changes) {
        tx.wake_after(at.saturating_duration_since(std::time::Instant::now()).max(std::time::Duration::from_millis(1)));
    }
    // While the store is being filled, the Spend card and the top sessions of Day count
    // the logs read: a frame when the count moves, none at rest.
    let progress = s.calendar.data.progress();
    let moved = progress != s.calendar.seen;
    s.calendar.seen = progress;
    stored || moved
}

/// A scene's Sessions: shown, every listed session costed and the day store read, waiting up to
/// 120 s for each.
pub fn scene(s: &mut Desk) {
    reports::show(s, Mode::Sessions);
    if s.browser.costs() {
        settle_costs(s, std::time::Duration::from_secs(120));
    }
    if s.calendar.data.computes() {
        let changes = s.browser.changes();
        s.calendar.data.settle(changes, std::time::Duration::from_secs(120));
    }
}

/// The scene of Projects: every project folded, the cursor on the costliest.
pub fn scene_projects(s: &mut Desk) {
    s.sessions.projects = true;
    s.sessions.open.clear();
    scene(s);
    s.sessions.cursor = layout(s).groups.first().map(|g| g.project.clone());
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Local time on a date of 2026, as `YYYY-MM-DD`, at `h:m`.
    fn at(date: &str, h: i64, m: i64) -> i64 {
        tokprof_browse::filters::parse_date(date).unwrap() + h * 3_600_000 + m * 60_000
    }

    #[test]
    fn times_carry_their_day_in_one_list_and_their_year_when_it_is_not_this_one() {
        let now = at("2026-11-12", 14, 20);
        assert_eq!(when(at("2026-11-11", 23, 12), false, now), "23:12", "under a day's header");
        assert_eq!(when(at("2026-11-11", 23, 12), true, now), "11 Nov 23:12", "in one list");
        assert_eq!(when(at("2025-12-30", 9, 5), true, now), "30 Dec 2025 09:05");
    }

    #[test]
    fn a_long_session_starts_on_its_own_day() {
        let now = at("2026-11-12", 14, 20);
        let (start, last) = (at("2026-11-09", 15, 20), at("2026-11-11", 22, 48));
        let days = Days::default();
        let day = |ms: i64| days.date_of(ms);
        assert_eq!(started(start, day(last), now, &days), "9 Nov 15:20");
        assert_eq!(started(at("2026-11-11", 8, 0), day(last), now, &days), "08:00", "on the row's day");
        assert_eq!(started(start, day(start), now, &days), "15:20", "on the row of its first day");
        assert_eq!(started(at("2026-11-10", 23, 0), day(at("2026-11-11", 2, 0)), now, &days), "23:00", "02:00 belongs to the day before");
        assert_eq!(human_duration((last - start) as f64 / 1000.0), "2.3d", "session-xray's span of 55.5 hours");
    }

    #[test]
    fn the_model_cell_names_the_others_by_count() {
        assert_eq!(model_cell(Some(("claude-opus-5-5", 1))), "claude-opus-5-5 +1");
        assert_eq!(model_cell(Some(("gpt-5.6-codex", 0))), "gpt-5.6-codex");
        assert_eq!(model_cell(None), "—");
    }

    #[test]
    fn narrow_tables_leave_out_model_then_started_then_requests() {
        let names = |w: f32, narrow: bool| fit(w, false, false, narrow).into_iter().map(|(c, _)| c).collect::<Vec<_>>();
        assert_eq!(names(1400.0 - 361.0, true).len(), 12, "every column at 1400 points with the inspector");
        let at_960 = names(960.0 - 361.0, true);
        for c in Col::DROPPED {
            assert!(!at_960.contains(&c), "{c:?} is left out at 960 points");
        }
        assert!(at_960.contains(&Col::Avoidable) && at_960.contains(&Col::Title));
        let project = |w: f32, narrow: bool| fit(w, false, false, narrow).into_iter().find(|c| c.0 == Col::Project).unwrap().1;
        let room = pal::text_w("temporary folders", pal::STRONG);
        assert!(project(1400.0 - 361.0, true) >= room && project(1400.0, false) >= room, "`temporary folders` fits at 1400 points");
        assert!(project(960.0 - 361.0, true) < room, "a narrow window cuts it at its end");
        let mid = names(850.0, true);
        assert!(!mid.contains(&Col::Model) && mid.contains(&Col::Requests), "the model goes first: {mid:?}");
        let cols = fit(2000.0, false, false, false);
        let project = cols.iter().find(|c| c.0 == Col::Project).unwrap().1;
        assert_eq!(project, Col::Project.width(false, false, false) + PROJECT_MORE, "spare room goes to the project, up to a limit");
    }

    #[test]
    fn shares_round_to_whole_percents() {
        assert_eq!(percent(0.461), "46%");
        assert_eq!(percent(0.001), "<1%");
        assert_eq!(percent(0.0), "0%");
    }

    #[test]
    fn every_column_sorts_by_its_own_order() {
        assert_eq!(Col::ALL.map(Col::sort), Sort::COLUMNS);
    }
}
