//! What the window draws: its own title bar with the day's controls, and in Day the lanes of the
//! day across the window's width, the border that moves, and the details pane under them: the
//! day summary, or the inspector of the selected session (desk-window, Day layout A).

use rune::{Color, Cursor, Cx, Drag, El, Phase, col, el, row, spacer};

use crate::masked::Ink;
use crate::masked::text;
use tokprof_browse::browser::{Key, now_ms};
use tokprof_core::fmt::{local_time, usd};
use tokprof_core::rhythm;

use crate::Desk;
use crate::overlay::{self, PILL};
use crate::pal::{self, Pal};

/// The page margin: every screen's content, the bar, the lanes, the details pane, the reports and
/// Sessions, starts this far from the window's left edge and ends this far from its right one.
pub const PAGE_PAD: f32 = 16.0;
/// The height of the title bar.
pub const BAR_H: f32 = 46.0;
/// The height of the heads of the panes, so that the lines under them meet.
pub const HEAD_H: f32 = 44.0;
/// The key of the details pane's scroll viewport, the inspector's or the day summary's.
pub const PANE: &str = "pane";
/// The height of the border between the lanes and the details, which a drag moves.
pub const BORDER_H: f32 = 6.0;
/// The least room the details pane keeps under a dragged border, and the shares of the height
/// under the bar the lanes take at least and at most.
pub const DETAILS_MIN: f32 = 200.0;
pub const SHARE_MIN: f32 = 0.25;
pub const SHARE_MAX: f32 = 0.75;
/// The size, in characters, the browser lays the day's text out for; the window draws the lanes
/// itself and keeps only the text around them.
pub const DAY_PANE: (u16, u16) = (200, 400);
/// The share of the window's height the lanes may take.
const LANES_SHARE: f32 = 0.45;
/// How long the bar shows a status message.
pub const STATUS_SECS: u64 = 6;

pub fn view(s: &Desk, cx: &mut Cx<Desk>) -> El {
    let theme = s.settings.theme(cx.system_dark());
    s.theme.set(theme);
    let p = pal::pal(theme);
    let height = window_size(s, cx).1;
    // A mask in running text outside the layers of the panes is drawn blurred over the root.
    let masks = crate::masked::layer("root");
    // The image of a month in review: the card alone, filling the frame.
    if s.month.alone
        && let Some(card) = &s.month.card
    {
        return masks.over(col().key("root").w_full().h_full().fill(p.bg).child(crate::month::card_el(&card.month, &p, false)), p.ink2);
    }
    // The image of a year in review.
    if s.year.alone
        && let Some(y) = crate::year::card_year(s)
    {
        return masks.over(col().key("root").w_full().h_full().fill(p.bg).child(crate::month::year_card_el(y, &p, false)), p.ink2);
    }
    let mut root = col()
        .key("root")
        .w_full()
        .h_full()
        .fill(p.bg)
        .on_layout(|s: &mut Desk, r| s.window = (r[2], r[3]))
        .child(bar(s, cx, &p))
        .child(el().w_full().h(1.0).fill(p.line));
    // The lanes and the inspector change when what they show does, and with the minute; the
    // list's countdowns tick every second, so the view runs every second while one is on the
    // screen and builds the two again only when they changed.
    let inspector = |cx: &Cx<Desk>| {
        rune::memo("inspector", hash_of((crate::inspector::version(s, cx, &theme.id), s.prices_hidden())), || crate::inspector::inspector(s, cx, &p))
    };
    if s.reports.mode == crate::reports::Mode::Week {
        root = root.child(crate::week::view(s, cx, &p));
    } else if s.reports.mode.period() {
        root = root.child(crate::reports::view(s, cx, &p));
    } else if s.reports.mode == crate::reports::Mode::Sessions {
        root = root.child(crate::sessions::view(s, cx, &p));
    } else if s.browser.zoomed() && s.current().is_some() {
        root = root.child(inspector(cx));
    } else {
        // The lanes take the room Room for the lanes gives them, up to it, or the dragged
        // border's place exactly.
        let fixed = s.lanes_share.map(|share| border_h(share, height - BAR_H - 1.0));
        let max_h = fixed.unwrap_or_else(|| lanes_max_h(height));
        let lanes = rune::memo("lanes", hash_of((crate::day::version(s, cx, max_h, &theme.id), s.prices_hidden())), || crate::day::lanes(s, cx, &p, max_h));
        let lanes = col().key("lanes-block").w_full().fill(p.track).on_layout(|s: &mut Desk, r| s.lanes_h = r[3]).child(lanes);
        let lanes = match fixed {
            Some(h) => lanes.h(h),
            None => lanes,
        };
        let details = match s.current() {
            Some(_) => inspector(cx),
            None => rune::memo("day-summary", hash_of((crate::details::version(s, cx, &theme.id), s.prices_hidden())), || crate::details::summary(s, cx, &p)),
        };
        let details = col().key("details").w_full().grow(1.0).min_h(0.0).child(details);
        root = root.child(lanes).child(border(&p)).child(details);
    }
    if let Some(panel) = s.panel {
        root = root.child(crate::settings::panel(s, panel, &p, height));
    }
    if let Some(palette) = &s.palette {
        root = root.child(crate::palette::view(s, palette, &p));
    }
    if s.help {
        root = root.child(crate::keys::view(s, &p, window_size(s, cx)));
    }
    if let Some(card) = s.month.card.as_ref().filter(|_| matches!(s.reports.mode, crate::reports::Mode::Month | crate::reports::Mode::Quarter)) {
        root = root.child(crate::month::view(card, &p));
    }
    if s.year.card.is_some() && s.reports.mode == crate::reports::Mode::Year {
        root = root.child(crate::year::view(s, &p));
    }
    if let Some(open) = open_filter(s, cx, &p) {
        root = root.children(open);
    }
    masks.over(root, p.ink2)
}

/// The window's height: as the root was last laid out, else as the window was opened (`--size`
/// in a frame without a window).
pub fn window_size(s: &Desk, cx: &Cx<Desk>) -> (f32, f32) {
    match cx.layout_size("root").filter(|sz| sz[1] > 0.0) {
        Some(sz) => (sz[0], sz[1]),
        None if s.window.1 > 0.0 => s.window,
        None => WINDOW,
    }
}

/// The height of the lanes, their header and what is under them, for a border dragged to `share`
/// of the `room` under the bar: from 25% to 75% of it, the details pane keeping 200 points.
pub fn border_h(share: f32, room: f32) -> f32 {
    (share.clamp(SHARE_MIN, SHARE_MAX) * room).min(room - DETAILS_MIN - BORDER_H).max(0.0)
}

/// The border between the lanes and the details: a drag moves it and saves its place when it
/// ends, a double click gives back the room Room for the lanes gives.
fn border(p: &Pal) -> El {
    row()
        .key("border")
        .w_full()
        .h(BORDER_H)
        .center()
        .fill(p.bg)
        .hover(p.hover)
        .cursor(Cursor::ResizeRow)
        .role("separator")
        .label("The border between the lanes and the details")
        .on_drag(|s: &mut Desk, d: &mut Drag, _| drag_border(s, d))
        .on_double_press(|s: &mut Desk| s.save_lanes_share(None))
        .child(el().key("border-grip").w(36.0).h(3.0).radius(1.5).fill(p.line))
}

/// A press, drag or release on the border: the lanes take the height they had and what the
/// pointer moved, within the places the drag allows; the place is saved when the drag ends.
pub fn drag_border(s: &mut Desk, d: &Drag) {
    let room = s.window.1 - BAR_H - 1.0;
    match d.phase {
        Phase::Down => s.border_from = Some(s.lanes_h),
        Phase::Move => {
            if let Some(from) = s.border_from
                && room > 0.0
                && d.dy != 0.0
            {
                let h = border_h((from + d.dy) / room, room);
                s.lanes_share = Some(h / room);
            }
        }
        Phase::Up => {
            let Some(from) = s.border_from.take() else { return };
            if d.cancelled() {
                s.lanes_share = crate::settings::lanes_share(&s.prefs);
                return;
            }
            if d.dy != 0.0 && room > 0.0 {
                let share = border_h((from + d.dy) / room, room) / room;
                s.save_lanes_share(Some(share));
            }
        }
    }
}

/// The most the lanes take with what is under them, in a window `height` points high.
pub fn lanes_max_h(height: f32) -> f32 {
    // 45% of the room under the bar, or more, up to 55%, to show 8 session lanes at 900 points
    // high and 3 at 640, and in between as many as a straight line between them gives.
    let room = height - BAR_H - 1.0;
    let sessions = (3.0 + (height - 640.0) / 260.0 * 5.0).floor().clamp(3.0, 8.0) as usize;
    (room * LANES_SHARE).max(crate::day::height_for(sessions)).min(room * 0.55)
}

/// The window's size when it opens, in points.
pub const WINDOW: (f32, f32) = (1400.0, 900.0);

/// A hash of what a part of the view shows, for `memo`.
pub fn hash_of(parts: impl std::hash::Hash) -> u64 {
    use std::hash::{BuildHasher, BuildHasherDefault};
    BuildHasherDefault::<std::collections::hash_map::DefaultHasher>::default().hash_one(parts)
}

/// The minute of now, which the parts that show time are drawn again at.
pub fn minute() -> i64 {
    now_ms() / 60_000
}

/// A control in the bar: a label in a pill that does something when pressed, on `fill`.
pub fn button(key: &'static str, label: &str, enabled: bool, fill: Color, p: &Pal) -> El {
    row()
        .key(key)
        .h(28.0)
        .px(12.0)
        .gap(6.0)
        .center_y()
        .radius(PILL)
        .fill(fill)
        .hover(p.hover)
        .role("button")
        .label(label.to_string())
        .disabled(!enabled)
        .child(text(label.to_string()).font(pal::STRONG).ink(if enabled { p.ink } else { p.ink3 }).single_line())
}

/// A step in the bar: a sign in a circle.
pub fn step_button(key: &'static str, sign: &str, label: &str, enabled: bool, p: &Pal) -> El {
    row()
        .key(key)
        .w(28.0)
        .h(28.0)
        .center()
        .radius(PILL)
        .fill(p.panel)
        .hover(p.hover)
        .role("button")
        .label(label.to_string())
        .disabled(!enabled)
        .child(text(sign.to_string()).font(pal::DAY).ink(if enabled { p.ink } else { p.ink3 }).single_line())
}

/// One segment of a segmented control: a pill, the chosen one in the accent.
pub fn segment(key: String, label: &str, on: bool, p: &Pal) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(12.0)
        .center_y()
        .radius(PILL)
        .fill(if on { p.accent } else { Color::TRANSPARENT })
        .hover(if on { p.accent } else { p.hover })
        .role("radio")
        .checked(on)
        .label(label.to_string())
        .child(text(label.to_string()).font(pal::STRONG).ink(if on { p.on_accent } else { p.ink2 }).single_line())
}

/// One segment of a control inside a screen: the chosen one tinted with the accent as its ink, so
/// that only the bar's chosen screen and the primary buttons are solid accent.
pub fn choice(key: String, label: &str, on: bool, p: &Pal) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(12.0)
        .center_y()
        .radius(PILL)
        .fill(if on { p.sel } else { Color::TRANSPARENT })
        .hover(if on { p.sel } else { p.hover })
        .role("radio")
        .checked(on)
        .label(label.to_string())
        .child(text(label.to_string()).font(pal::STRONG).ink(if on { p.accent } else { p.ink2 }).single_line())
}

/// The `Off` of an off and on switch: chosen, a neutral fill, so that it does not read as on.
pub fn off_choice(key: String, on: bool, p: &Pal) -> El {
    row()
        .key(key)
        .h(24.0)
        .px(12.0)
        .center_y()
        .radius(PILL)
        .fill(if on { p.hover } else { Color::TRANSPARENT })
        .hover(p.hover)
        .role("radio")
        .checked(on)
        .label("Off")
        .child(text("Off").font(pal::STRONG).ink(if on { p.ink } else { p.ink2 }).single_line())
}

/// Segments in a pill of `fill`: the bar's on the raised surface, the others on the bar's color.
pub fn segments(key: &'static str, parts: Vec<El>, fill: Color) -> El {
    row().key(key).h(28.0).px(2.0).gap(2.0).center_y().radius(PILL).fill(fill).role("radiogroup").children(parts)
}

/// A dot of a color, as a status or an agent shows.
pub fn dot(c: Color, size: f32) -> El {
    el().w(size).h(size).radius(size / 2.0).fill(c)
}

/// The window's own title bar: the room for the window's buttons, the switch and `Sessions`, the
/// day's name with the steps to the days before and after, Today, the status, the filter and the
/// live mark. Dragging it where it has no control moves the window. Short of room its items give
/// way in one order (see [`bar_fit`]).
fn bar(s: &Desk, cx: &Cx<Desk>, p: &Pal) -> El {
    let b = &s.browser;
    let inset = cx.titlebar_inset();
    let latest = b.day_is_latest();
    let fit = bar_fit(window_size(s, cx).0, &bar_needs(s, inset));
    let mut bar = row()
        .key("bar")
        .w_full()
        .h(BAR_H)
        .fill(p.bar)
        .window_drag()
        .pl(if inset > 0.0 { inset + PAGE_PAD } else { PAGE_PAD })
        .pr(PAGE_PAD)
        .gap(BAR_GAP)
        .center_y()
        .child(crate::reports::switch(s, p))
        .child(crate::sessions::bar_button(s, p));
    let day = s.reports.mode == crate::reports::Mode::Day;
    let sessions = s.reports.mode == crate::reports::Mode::Sessions;
    let week = s.reports.mode == crate::reports::Mode::Week;
    let period = s.reports.mode.period();
    if sessions {
        bar = bar.children(crate::sessions::bar_controls(s, p, fit.summary));
    }
    if week {
        bar = bar.children(crate::week::bar_controls(s, cx, p, fit.summary));
    }
    if period {
        bar = bar.children(crate::reports::bar_controls(s, cx, p, fit.summary));
    }
    if day {
        bar = bar
            .child(step_button("day-back", "‹", "The day before", true, p).on_press(|s: &mut Desk| s.step_day(-1)))
            .child(text(local_time(b.day_noon(), if fit.short_name { DAY_SHORT } else { DAY_LONG })).key("day-name").font(pal::DAY).ink(p.ink).single_line())
            .child(step_button("day-on", "›", "The day after", !latest, p).on_press(|s: &mut Desk| s.step_day(1)))
            .child(button("today", "Today", !latest, p.panel, p).on_press(|s: &mut Desk| s.show_latest()));
    }
    // The status takes the summary's slot when the summary has given way.
    let status = s.status_shown().then(|| text(s.status.0.clone()).key("status").font(pal::BODY).ink(p.ink2).single_line().truncate().shrink().min_w(0.0));
    let (early, late) = if fit.summary || !(sessions || week || period || day) { (None, status) } else { (status, None) };
    bar = bar.children(early).child(spacer().grow(1.0)).children(late);
    bar = bar.child(crate::masked::button(s, p));
    if day || sessions || week || period {
        bar = bar.child(if fit.folded { folded_filter(s, p) } else { filter_field(s, p, None) });
    }
    if s.live {
        bar =
            bar.child(row().key("live").gap(5.0).center_y().child(dot(p.warm_dot, 7.0)).child(text("Live").font(pal::SMALL_STRONG).ink(p.warm).single_line()));
    }
    bar
}

/// The gap between the bar's items.
const BAR_GAP: f32 = 10.0;
/// The day's name in the bar, and its short form for a narrow bar.
pub const DAY_LONG: &str = "%A, %-d %B";
pub const DAY_SHORT: &str = "%a %-d %b";
/// The filter field's width in the bar, and the width of its folded icon.
pub const FILTER_W: f32 = 210.0;
pub const FOLDED_W: f32 = 54.0;
/// The points the bar keeps spare when it measures, as text measured and drawn differ a little.
const SLACK: f32 = 8.0;

/// What the bar shows of the parts that give way: Day's long name, the summary and the filter's
/// field, each while there is room.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct BarFit {
    pub short_name: bool,
    pub summary: bool,
    pub folded: bool,
}

/// What the bar's items need, in points: all but the parts that give way, with the bar's padding
/// and gaps; Day's long and short names; the summary at its shortest (none for Day).
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct BarNeeds {
    pub fixed: f32,
    pub name: (f32, f32),
    pub summary: f32,
}

/// What the bar shows in a window `width` points wide: in the order of Day controls, Day's name
/// goes short, then the summary goes, then the filter folds to its icon.
pub fn bar_fit(width: f32, n: &BarNeeds) -> BarFit {
    let summary = if n.summary > 0.0 { n.summary + BAR_GAP } else { 0.0 };
    let fits = |name: f32, summary: f32, filter: f32| n.fixed + name + summary + filter + SLACK <= width;
    let steps = [
        (n.name.0, summary, FILTER_W, BarFit { short_name: false, summary: true, folded: false }),
        (n.name.1, summary, FILTER_W, BarFit { short_name: true, summary: true, folded: false }),
        (n.name.1, 0.0, FILTER_W, BarFit { short_name: true, summary: false, folded: false }),
    ];
    // A size not known yet is a wide window.
    if width <= 0.0 {
        return steps[0].3;
    }
    steps.into_iter().find(|&(a, b, c, _)| fits(a, b, c)).map(|t| t.3).unwrap_or(BarFit { short_name: true, summary: false, folded: true })
}

/// The width of a pill button with `label`.
fn button_w(label: &str) -> f32 {
    rune::text::advance(label, pal::STRONG) + 24.0
}

/// The width of the switch: five segments in a pill.
fn switch_w() -> f32 {
    4.0 + ["Day", "Week", "Month", "Quarter", "Year"].iter().map(|l| button_w(l)).sum::<f32>() + 4.0 * 2.0
}

/// What the bar's items need in the mode shown, for [`bar_fit`]. The status is left out: it is
/// short-lived and cut to the room it has.
pub fn bar_needs(s: &Desk, inset: f32) -> BarNeeds {
    use crate::reports::Mode;
    let mode = s.reports.mode;
    let adv = rune::text::advance;
    let switch = switch_w();
    // The switch, `Sessions`, the spacer and the eye, with the gaps after each.
    let mut items = vec![switch, button_w("Sessions"), 0.0, 28.0];
    let mut needs = BarNeeds::default();
    let updating = |on: bool| if on { 6.0 + adv("updating…", pal::SMALL) } else { 0.0 };
    match mode {
        Mode::Day => {
            let noon = s.browser.day_noon();
            needs.name = (adv(&local_time(noon, DAY_LONG), pal::DAY), adv(&local_time(noon, DAY_SHORT), pal::DAY));
            items.extend([28.0, 28.0, button_w("Today")]);
        }
        Mode::Sessions => {
            items.extend([4.0 + adv("All sessions", pal::DAY), button_w("Today")]);
            needs.summary = adv(&crate::sessions::since_text(s), pal::BODY);
        }
        Mode::Week => {
            let (name, again) = crate::week::bar_name(s);
            items.extend([28.0, adv(&name, pal::DAY) + updating(again), 28.0, button_w("Today")]);
            needs.summary = crate::week::shortest_summary(s).map_or(0.0, |t| adv(&t, pal::BODY));
        }
        _ => {
            let (name, again) = crate::reports::bar_name(s);
            items.extend([28.0, adv(&name, pal::DAY) + updating(again), 28.0, button_w("Today")]);
            needs.summary = crate::reports::shortest_span(s).map_or(0.0, |t| adv(&t, pal::BODY));
        }
    }
    if s.live {
        items.push(12.0 + adv("Live", pal::SMALL_STRONG));
    }
    let pad = if inset > 0.0 { inset + PAGE_PAD } else { PAGE_PAD } + PAGE_PAD;
    // The filter's and the name's gaps; the parts that give way add theirs in `bar_fit`.
    let gaps = BAR_GAP * (items.len() + usize::from(mode == Mode::Day)) as f32;
    needs.fixed = pad + items.iter().sum::<f32>() + gaps;
    needs
}

/// The left edge of the folded filter's field while it is typed: right of `Sessions`.
fn open_filter_x(inset: f32) -> f32 {
    let left = if inset > 0.0 { inset + PAGE_PAD } else { PAGE_PAD };
    left + switch_w() + BAR_GAP + button_w("Sessions") + BAR_GAP
}

/// The search glyph of the folded filter.
static SEARCH: rune::Icon = rune::Icon {
    name: "tokprof-search",
    view: 16.0,
    body: r#"<circle cx="7" cy="7" r="4.6" stroke="currentColor" stroke-width="1.4" fill="none"/><path d="M10.4 10.4l3.6 3.6" stroke="currentColor" stroke-width="1.6" stroke-linecap="round"/>"#,
};

/// The filter folded in a narrow bar: a search icon with `/` on it, tinted with the accent and
/// naming the filter in its tooltip while one is set; a click opens the field over the bar.
fn folded_filter(s: &Desk, p: &Pal) -> El {
    let f = s.browser.filter();
    let set = !f.is_empty();
    let help = if set { format!("Filter: {f}") } else { "Filter".to_string() };
    let e = row()
        .key("filter")
        .w(FOLDED_W)
        .h(28.0)
        .pl(9.0)
        .pr(4.0)
        .gap(5.0)
        .center_y()
        .radius(PILL)
        .fill(if set { p.sel } else { p.panel })
        .hover(if set { p.sel } else { p.hover })
        .role("searchbox")
        .label(help.clone())
        .help(help)
        .on_press(|s: &mut Desk| {
            if !s.browser.editing() {
                let view = s.viewport();
                s.browser.on_key(Key::Char('/'), view);
            }
        })
        .child(rune::icon(&SEARCH, 15.0).color(if set { p.accent } else { p.ink2 }).key("filter-icon"))
        .child(overlay::keycap_on("/", p.bar, p).key("filter-key"));
    overlay::ring(e, s.browser.editing(), p)
}

/// The folded filter while it is typed: the field over the bar from the right of `Sessions` to
/// the bar's right padding, and under it a clear cover of the window that folds it on a click.
/// None while the filter is not folded or not typed.
pub fn open_filter(s: &Desk, cx: &Cx<Desk>, p: &Pal) -> Option<[El; 2]> {
    if !s.browser.editing()
        || !matches!(s.reports.mode, crate::reports::Mode::Day | crate::reports::Mode::Sessions | crate::reports::Mode::Week) && !s.reports.mode.period()
    {
        return None;
    }
    let inset = cx.titlebar_inset();
    let width = window_size(s, cx).0;
    if !bar_fit(width, &bar_needs(s, inset)).folded {
        return None;
    }
    let x = open_filter_x(inset);
    let cover = el().key("filter-cover").absolute(0.0, 0.0).w_full().h_full().on_press_tx(|s: &mut Desk, tx| {
        crate::browser_key(s, Key::Enter, tx);
    });
    let field = filter_field(s, p, Some((width - x - PAGE_PAD).max(FILTER_W))).key("filter-open").absolute(x, (BAR_H - 28.0) / 2.0);
    Some([cover, field])
}

/// The filter: what is typed, or what it filters while nothing is; a click starts typing. `open`
/// is its width when it lies over a narrow bar.
fn filter_field(s: &Desk, p: &Pal, open: Option<f32>) -> El {
    let b = &s.browser;
    let editing = b.editing();
    let empty = b.filter().is_empty();
    let mut field = row()
        .key("filter")
        .w(open.unwrap_or(FILTER_W))
        .h(28.0)
        .pl(12.0)
        .pr(5.0)
        .gap(1.0)
        .center_y()
        .radius(PILL)
        .fill(p.panel)
        .role("searchbox")
        .label("Filter")
        .on_press(|s: &mut Desk| {
            if !s.browser.editing() {
                let view = s.viewport();
                s.browser.on_key(Key::Char('/'), view);
            }
        });
    if open.is_some() {
        field = field.border(1.0, p.row_line).shadow(8.0, 24.0, Color::BLACK.alpha(0.18));
    }
    field = overlay::ring(field, editing, p);
    // The placeholder, or what is typed; while typing, it ends at the caret, its start cut when long.
    if !(empty && editing) {
        // The filter of Week, Month, Quarter and Year has no titles: the day store holds none.
        let store = s.reports.mode == crate::reports::Mode::Week || s.reports.mode.period();
        let hint = if store { "Filter by agent, project or id" } else { "Filter by project, id or title" };
        let (shown, color) = if empty { (hint, p.ink3) } else { (b.filter(), p.ink) };
        let t = text(shown.to_string()).key("filter-text").font(pal::BODY).ink(color).single_line().min_w(0.0);
        field = field.child(if editing { t.truncate_head().shrink() } else { t.truncate().grow(1.0) });
    }
    if editing {
        field = field.child(el().key("caret").w(1.5).h(15.0).radius(0.75).fill(p.ink)).child(spacer().grow(1.0));
    }
    if empty && !editing {
        field = field.child(overlay::keycap_on("/", p.bar, p).key("filter-key"));
    }
    if !empty {
        let clear = row()
            .key("filter-clear")
            .w(18.0)
            .h(18.0)
            .radius(9.0)
            .center()
            .fill(p.hover)
            .role("button")
            .label("Clear the filter")
            .on_press(|s: &mut Desk| s.browser.clear_filter())
            .child(text("×").font(pal::SMALL_STRONG).ink(p.ink2).single_line());
        field = field.child(clear);
    }
    field
}

/// A project's name as the lanes label it: the last folder of its path (`app` of `~/src/app`), or
/// a group's name as it is (`temporary folders`). The full path is in the inspector.
pub fn project_name(project: &str) -> &str {
    project.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().filter(|n| !n.is_empty()).unwrap_or(project)
}

/// The names of a list of projects, as the project picker shows them: each by its name (see
/// [`project_name`]), by its path where two projects of the list have one name.
pub struct ProjectNames(std::collections::HashMap<String, usize>);

impl ProjectNames {
    pub fn new<'a>(all: impl IntoIterator<Item = &'a str>) -> Self {
        let mut names = std::collections::HashMap::new();
        let mut seen = std::collections::HashSet::new();
        for p in all {
            if seen.insert(p) {
                *names.entry(project_name(p).to_string()).or_default() += 1;
            }
        }
        Self(names)
    }

    /// The name `project` is shown by: its path when it shares its name, else its name.
    pub fn of(&self, project: &str) -> String {
        let name = project_name(project);
        if self.0.get(name).copied().unwrap_or(0) > 1 { project.to_string() } else { name.to_string() }
    }
}

/// A day's name in the list: Today, Yesterday, the weekday with its date within the week
/// (`Sunday, 29 Nov`), the date before.
pub fn day_label(date: i64, today: i64) -> String {
    let noon = rhythm::midnight(date, &rhythm::local_offset) + 12 * 3_600_000;
    match today - date {
        0 => "Today".to_string(),
        1 => "Yesterday".to_string(),
        2..=6 => local_time(noon, "%A, %-d %b"),
        _ => local_time(noon, "%a %-d %b %Y"),
    }
}

/// The time a cache stays warm, as the list counts it down: `24:47`, `1:02:03` past an hour.
pub fn countdown(ms: i64) -> String {
    let secs = (ms.max(0) + 999) / 1000;
    let (h, m, s) = (secs / 3600, secs / 60 % 60, secs % 60);
    if h > 0 { format!("{h}:{m:02}:{s:02}") } else { format!("{m}:{s:02}") }
}

/// The next-request cell of a row at `now`: `…` while it is being costed, the countdown in green
/// while its cache is warm, the next request's cost in red once it is cold, `none` without one.
pub fn next_cell(c: &tokprof_browse::browser::Cells, now: i64, p: &Pal) -> El {
    match (c.warm_until, c.next_usd) {
        // Still being costed.
        _ if c.usd.is_none() => row().key("next").child(text("…").key("next-text").font(pal::SMALL).ink(p.ink3).single_line()),
        (Some(until), _) => row()
            .key("next")
            .gap(5.0)
            .center_y()
            .child(dot(p.warm_dot, 7.0))
            .child(text(countdown(until - now)).key("next-text").font(pal::SMALL_NUM).ink(p.warm).single_line()),
        (None, Some(usd_next)) => row()
            .key("next")
            .gap(5.0)
            .center_y()
            .child(dot(p.cold_dot, 7.0))
            .child(text(usd(usd_next)).key("next-text").font(pal::SMALL_NUM).ink(p.cold).single_line()),
        // No request: `—` in the dim ink, as the other empty cells read.
        (None, None) => row().key("next").child(text("—").key("next-text").font(pal::SMALL).ink(p.ink3).single_line()),
    }
}

/// `1 miss`, `32,606 requests`: a count with the word for it, its thousands grouped as every
/// count of the window is.
pub fn count(n: impl Into<u64>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{} {}", tokprof_core::fmt::int(n), if n == 1 { one } else { many })
}

/// The window's date and time, as its other dates read: `21 Nov 12:31`.
pub const DATE_TIME: &str = "%-d %b %H:%M";
/// With its seconds: `25 Nov 09:17:45`.
pub const DATE_TIME_SECS: &str = "%-d %b %H:%M:%S";

/// A span of time: `21 Nov 12:31 to 07:14` within a day, `21 Nov 12:31 to 1 Dec 07:14` across
/// days.
pub fn span_text(a: i64, b: i64) -> String {
    let same = local_time(a, "%Y-%m-%d") == local_time(b, "%Y-%m-%d");
    format!("{} to {}", local_time(a, DATE_TIME), local_time(b, if same { "%H:%M" } else { DATE_TIME }))
}
