//! The key help: every key of the window, grouped by where it works, over the window as a card.
//! The groups are written from the code that handles the keys, `on_key` and the keys of the
//! panes, the settings, the palette and the browser, and the tests hold them to it.

use rune::{El, Key as RuneKey, KeyEvent, ScrollSpec, Tx, col, el, row, spacer};

use crate::masked::Ink;
use crate::masked::text;

use crate::Desk;
use crate::overlay::{self, R_CARD, R_GROUP};
use crate::pal::{self, Pal};

/// A row of the key help: the keys, any of which does it, and what it does.
pub struct Keys {
    pub keys: &'static [&'static str],
    pub what: &'static str,
}

const fn k(keys: &'static [&'static str], what: &'static str) -> Keys {
    Keys { keys, what }
}

/// The groups of the key help, in the order the card draws them in its two columns.
pub const GROUPS: &[(&str, &[Keys])] = &[
    (
        "Anywhere",
        &[
            k(&["⌘K"], "command palette"),
            k(&["⌘,"], "settings"),
            k(&["⌘0"], "Sessions"),
            k(&["⌘1", "⌘2", "⌘3", "⌘4", "⌘5"], "Day, Week, Month, Quarter, Year"),
            k(&["?"], "this key help"),
            k(&["Tab", "⇧Tab"], "keyboard to the next, previous pane"),
            k(&["/"], "filter by project, agent, id or title"),
            k(&["s"], "sort by time, cost, next request"),
            k(&["r"], "sort again"),
            k(&["c"], "copy the handoff line"),
            k(&["f"], "write the JFR for IntelliJ"),
            k(&["o"], "write the HTML flame graph, open it"),
            k(&["$"], "hide prices, show them again"),
            k(&["⌘W"], "close the window"),
            k(&["q", "⌘Q", "Ctrl+C"], "quit; esc never quits"),
        ],
    ),
    (
        "Lanes",
        &[
            k(&["↑", "↓", "k", "j"], "the lane above, below"),
            k(&["Home", "End"], "the first, the last lane"),
            k(&["←", "→", "h", "l"], "day before, day after"),
            k(&["[", "]"], "day before, day after"),
            k(&["t"], "the day of the latest action"),
            k(&["⏎"], "inspector full size"),
            k(&["esc"], "no session selected, then clear the filter"),
        ],
    ),
    (
        "The day",
        &[
            k(&["↑", "↓", "k", "j"], "row above, below"),
            k(&["Home", "End", "g", "G"], "the first, the last row"),
            k(&["PgUp", "PgDn", "Space"], "scroll a page"),
            k(&["⏎"], "select the row's session"),
            k(&["esc"], "keyboard back to the lanes"),
        ],
    ),
    (
        "Palette",
        &[
            k(&["↑", "↓"], "highlight before, after"),
            k(&["Ctrl+P", "Ctrl+N"], "highlight before, after"),
            k(&["⏎"], "run it"),
            k(&["⌫"], "delete a letter"),
            k(&["esc", "⌘K"], "close"),
        ],
    ),
    (
        "Settings",
        &[
            k(&["Tab", "⇧Tab"], "next, previous section"),
            k(&["←", "→", "h", "l"], "appearance, theme or menu bar Off, On"),
            k(&["↑", "↓", "k", "j"], "theme above, below"),
            k(&["Home", "End"], "the first, the last theme"),
            k(&["esc", "⏎", "⌘,"], "close"),
        ],
    ),
    (
        "Sessions",
        &[
            k(&["↑", "↓", "k", "j"], "session above, below"),
            k(&["PgUp", "PgDn"], "a page up, down"),
            k(&["Home", "End", "g", "G"], "the first, the last session"),
            k(&["⏎"], "open in Day; on a project, fold or unfold"),
            k(&["→", "←", "l", "h"], "unfold, fold the project"),
            k(&["t"], "time order, from the top"),
            k(&["Tab"], "keyboard to the inspector and back"),
            k(&["esc"], "close the inspector, then clear the filter"),
            k(&["⏎"], "while typing a filter: keep it"),
        ],
    ),
    (
        "Inspector",
        &[
            k(&["←", "→", "h", "l"], "tab before, after; in Flame, frame"),
            k(&["⇧←", "⇧→"], "tab before, after, in Flame too"),
            k(&["1–9"], "the tab of that place"),
            k(&["0"], "Flame"),
            k(&["↑", "↓", "k", "j"], "row above, below, or scroll"),
            k(&["PgUp", "PgDn"], "ten rows up, down"),
            k(&["Home", "End", "g", "G"], "the first, the last row"),
            k(&["Space"], "a page down"),
            k(&["←", "→", "h", "l"], "in Tools, the group card before, after"),
            k(&["⏎"], "in Tools, the request of the call"),
            k(&["esc"], "in Tools, clear the chosen card"),
            k(&["esc", "⌫"], "back from full size"),
            k(&["esc"], "keyboard back to the lanes"),
        ],
    ),
    (
        "Flame",
        &[
            k(&["←", "→", "h", "l"], "frame before, after"),
            k(&["↓", "j"], "its first child"),
            k(&["↑", "k"], "its parent"),
            k(&["⏎"], "zoom into the frame"),
            k(&["esc", "⌫"], "zoom out; at the top, as elsewhere"),
            k(&["⇧←", "⇧→"], "tab before, after"),
        ],
    ),
    (
        "Requests",
        &[
            k(&["←", "→", "↑", "↓"], "request before, after"),
            k(&["PgUp", "PgDn"], "ten requests back, on"),
            k(&["Home", "End"], "the first, the last request"),
            k(&["⇧↑", "⇧↓"], "a range of requests"),
            k(&["t"], "dollars or tokens"),
            k(&["esc"], "clear the range"),
        ],
    ),
    (
        "Week",
        &[
            k(&["↑", "↓", "k", "j"], "day above, below"),
            k(&["Home", "End"], "the first, the last day that opens"),
            k(&["⏎"], "open the day, a row's sessions or a session; filter by the project"),
            k(&["←", "→", "h", "l"], "week before, after"),
            k(&["[", "]"], "week before, after"),
            k(&["t"], "this week"),
            k(&["Tab", "⇧Tab"], "days, What to change, By project"),
            k(&["PgUp", "PgDn"], "ten rows up, down"),
            k(&["/"], "filter by agent, project or id"),
            k(&["esc"], "keyboard to the days, then clear the filter, then Day"),
        ],
    ),
    (
        "Month and Quarter",
        &[
            k(&["←", "→", "h", "l"], "period before, after; in a card, day or week"),
            k(&["[", "]"], "period before, after"),
            k(&["t"], "this month, this quarter"),
            k(&["Tab", "⇧Tab"], "next, previous card"),
            k(&["↑", "↓", "k", "j"], "row above, below"),
            k(&["Home", "End", "PgUp", "PgDn"], "the first, the last; ten rows"),
            k(&["⏎"], "open the day, week, month or session; filter by the project"),
            k(&["/"], "filter by agent, project or id"),
            k(&["r"], "in Month: month in review"),
            k(&["esc"], "keyboard to the page, then clear the filter, then Day"),
        ],
    ),
    (
        "Year",
        &[
            k(&["←", "→", "[", "]"], "year before, after; in the months, month"),
            k(&["t"], "this year"),
            k(&["Tab", "⇧Tab"], "grid, months, By project, What to change, records"),
            k(&["↑", "↓", "k", "j"], "in the grid: day before, after"),
            k(&["←", "→", "h", "l"], "in the grid: week before, after"),
            k(&["Home", "End"], "in the grid: first day with logs, last day"),
            k(&["m", "⇧M"], "next, previous metric"),
            k(&["⏎"], "open the day, month, week or session"),
            k(&["r"], "Year in review"),
            k(&["s"], "in Year in review: save the image"),
            k(&["esc"], "keyboard to the page, then clear the filter, then Day"),
        ],
    ),
];

/// The card's margin from each window edge, its widest, the window's width from which it has
/// three columns, and the least width of a column.
const EDGE: f32 = 24.0;
const CARD_MAX: f32 = 1240.0;
const THREE_FROM: f32 = 1200.0;
/// The card's padding at its sides and the gap between two columns of groups.
const SIDE: f32 = 24.0;
const COLUMN_GAP: f32 = 18.0;
/// The room between two groups of a column.
const GROUP_GAP: f32 = 14.0;
/// The parts of the card's height around its body: the head with its line, the body's padding,
/// and the line with the foot.
const HEAD_H: f32 = 20.0 + 26.0 + 16.0 + 1.0;
const BODY_PAD: f32 = 14.0;
const FOOT_H: f32 = 1.0 + 48.0;
/// A group's name over its soft group, and the soft group's padding.
const GROUP_HEAD: f32 = 16.0 + 10.0;
const GROUP_PAD: f32 = 10.0;
const GROUP_PX: f32 = 14.0;

/// The groups of the screen that is open, which follow `Anywhere` (desk-window, Key help).
fn screen_groups(mode: crate::reports::Mode) -> &'static [&'static str] {
    use crate::reports::Mode;
    match mode {
        Mode::Day => &["Lanes", "The day", "Inspector", "Requests", "Flame"],
        Mode::Sessions => &["Sessions", "Inspector"],
        Mode::Week => &["Week"],
        Mode::Month | Mode::Quarter => &["Month and Quarter"],
        Mode::Year => &["Year"],
    }
}

/// The groups in the order the card lays them out in `mode`: `Anywhere`, the open screen's, then
/// the rest in the order of [`GROUPS`].
pub fn ordered(mode: crate::reports::Mode) -> Vec<&'static (&'static str, &'static [Keys])> {
    let first = screen_groups(mode);
    let mut out: Vec<_> = GROUPS.iter().filter(|g| g.0 == "Anywhere").collect();
    out.extend(first.iter().filter_map(|n| GROUPS.iter().find(|g| g.0 == *n)));
    out.extend(GROUPS.iter().filter(|g| g.0 != "Anywhere" && !first.contains(&g.0)));
    out
}

/// How the card lays out in a window: its size, its columns of groups by name, the width of a
/// column, and whether its body scrolls.
#[derive(Clone, Debug, PartialEq)]
pub struct Layout {
    pub card: (f32, f32),
    pub column_w: f32,
    pub columns: Vec<Vec<&'static str>>,
    pub scrolls: bool,
}

/// The card in a window of `size` in `mode`: 24 points from each edge, at most 1,240 wide, three
/// columns from a window 1,200 wide and two under it; each group, whole, goes in the shortest
/// column so far, in the order of the open screen; the body scrolls only when the tallest column
/// is taller than its room.
pub fn layout(size: (f32, f32), mode: crate::reports::Mode) -> Layout {
    let card_w = (size.0 - 2.0 * EDGE).min(CARD_MAX);
    let n = if size.0 >= THREE_FROM { 3 } else { 2 };
    let column_w = (card_w - 2.0 * SIDE - COLUMN_GAP * (n - 1) as f32) / n as f32;
    let mut columns: Vec<(f32, Vec<&'static str>)> = vec![(0.0, Vec::new()); n];
    for (name, keys) in ordered(mode) {
        let h = group_h(keys, column_w);
        let shortest = (0..n).min_by(|&a, &b| columns[a].0.total_cmp(&columns[b].0)).unwrap_or(0);
        let c = &mut columns[shortest];
        c.0 += if c.1.is_empty() { h } else { GROUP_GAP + h };
        c.1.push(name);
    }
    let tallest = columns.iter().map(|c| c.0).fold(0.0, f32::max);
    let room = size.1 - 2.0 * EDGE - HEAD_H - FOOT_H - 2.0 * BODY_PAD;
    let needed = HEAD_H + FOOT_H + 2.0 * BODY_PAD + tallest;
    Layout { card: (card_w, needed.min(size.1 - 2.0 * EDGE)), column_w, columns: columns.into_iter().map(|c| c.1).collect(), scrolls: tallest > room + 0.5 }
}

/// The height of a group in a column `column_w` wide: its name, and its rows, each as tall as
/// what it does wraps to beside its keys, at least a row.
fn group_h(keys: &[Keys], column_w: f32) -> f32 {
    let caps = caps_w(keys);
    let room = what_w(caps, column_w);
    GROUP_HEAD + 2.0 * GROUP_PAD + keys.iter().map(|k| row_h(k.what, room)).sum::<f32>()
}

/// The room of what a key does, right of keys `caps_w` wide, in a column `column_w` wide.
fn what_w(caps_w: f32, column_w: f32) -> f32 {
    (column_w - 2.0 * GROUP_PX - caps_w).max(60.0)
}

/// A row's height: what it does wrapped to `room`, with its padding, at least a row.
fn row_h(what: &str, room: f32) -> f32 {
    (rune::text::measure(what, &[], pal::BODY, Some(room)).1 + 2.0 + 2.0).max(ROW_H)
}

/// The key of the card's scrolling body.
pub const BODY: &str = "keys-body";

impl Desk {
    /// Opens the key help unless another card is open.
    pub fn open_help(&mut self) {
        if self.panel.is_none() && self.palette.is_none() {
            self.help = true;
        }
    }

    /// The keys of the open key help: esc and `?` close it, the page keys scroll it, and no key
    /// goes on.
    pub fn help_key(&mut self, e: &KeyEvent, tx: &mut Tx) -> bool {
        match &e.key {
            RuneKey::Escape => self.help = false,
            RuneKey::Text(t) if t == "?" && !e.mods.cmd && !e.mods.ctrl => self.help = false,
            RuneKey::PageUp | RuneKey::Up => tx.scroll_page(BODY, -1),
            RuneKey::PageDown | RuneKey::Down => tx.scroll_page(BODY, 1),
            RuneKey::Text(t) if t == " " && crate::plain(e) => tx.scroll_page(BODY, 1),
            _ => {}
        }
        true
    }
}

/// The key help over the window: a card of the groups in columns, as [`layout`] lays them.
pub fn view(s: &Desk, p: &Pal, size: (f32, f32)) -> El {
    let l = layout(size, s.reports.mode);
    let column = |names: &[&'static str]| {
        col().w(l.column_w).gap(GROUP_GAP).children(names.iter().filter_map(|n| GROUPS.iter().find(|g| g.0 == *n)).map(|(name, keys)| group(name, keys, p)))
    };
    let head = row().w_full().px(SIDE).pt(20.0).pb(16.0).center_y().child(text("Keys").key("keys-title").font(pal::TITLE).ink(p.ink).single_line());
    let mut foot = row().key("keys-foot").w_full().px(SIDE).py(14.0).gap(14.0).center_y();
    if l.scrolls {
        foot = foot.child(overlay::hint(&["↑", "↓"], "scroll", p).key("keys-scroll"));
    }
    let foot = foot.child(spacer().grow(1.0)).child(overlay::hint(&["?", "esc"], "close", p));
    let columns = row().key("keys-columns").w_full().px(SIDE).py(BODY_PAD).gap(COLUMN_GAP).items_start().children(l.columns.iter().map(|c| column(c)));
    let body = col().key(BODY).w_full().grow(1.0).min_h(0.0);
    let body = if l.scrolls { body.scroll(ScrollSpec { stick_bottom: false }).child(columns) } else { body.child(columns) };
    let card = overlay::card("keys", "Keys", l.card.0, R_CARD, p)
        .h(l.card.1)
        .child(head)
        .child(el().w_full().h(1.0).fill(p.row_line))
        .child(if l.scrolls { overlay::faded(body, p.panel).grow(1.0) } else { body })
        .child(el().w_full().h(1.0).fill(p.row_line))
        .child(foot);
    overlay::scrim("keys-scrim", p, |s| s.help = false).center().child(card)
}

/// The height of a row of keys.
const ROW_H: f32 = 22.0;

/// A group of keys: its name over a soft group of rows, the keycaps left and what they do right.
fn group(name: &'static str, keys: &'static [Keys], p: &Pal) -> El {
    // The key column is as wide as the group's widest row of keys, and 12 points more.
    let caps_w = caps_w(keys);
    // What a key does wraps under itself, never cut: in a help sheet the words are the content.
    let rows = keys.iter().map(|k| {
        let caps = shown_caps(k.keys).into_iter().map(|c| match c {
            Cap::Key(c) => overlay::keycap_on(c, p.panel, p),
            Cap::Through => text("…").font(pal::SMALL).ink(p.ink2).single_line(),
        });
        row()
            .w_full()
            .min_h(ROW_H)
            .py(1.0)
            .items_start()
            .child(row().key("keys-caps").w(caps_w).min_w(caps_w).h(20.0).gap(3.0).center_y().children(caps))
            .child(text(k.what).key("keys-what").font(pal::BODY).ink(p.ink).wrap().pt(2.0).grow(1.0).shrink().min_w(0.0))
    });
    col()
        .key(format!("keys-{}", name.to_lowercase()))
        .w_full()
        .gap(10.0)
        .child(text(name).font(pal::HEAD).ink(p.ink2).single_line())
        .child(col().w_full().px(GROUP_PX).py(GROUP_PAD).radius(R_GROUP).fill(p.bar).children(rows))
}

/// A part of a row's keys as drawn: a keycap, or `…` between the ends of a run.
enum Cap {
    Key(&'static str),
    Through,
}

/// The keys of a row as drawn: a run of four or more, as `⌘1 ⌘2 ⌘3 ⌘4 ⌘5`, as its ends with
/// `…` between them, `⌘1 … ⌘5`; others as they are.
fn shown_caps(keys: &'static [&'static str]) -> Vec<Cap> {
    match keys {
        [first, .., last] if keys.len() >= 4 && keys.iter().all(|k| k.starts_with('⌘')) => vec![Cap::Key(first), Cap::Through, Cap::Key(last)],
        _ => keys.iter().map(|k| Cap::Key(k)).collect(),
    }
}

/// The width the widest row of keys of a group takes, and 12 points more, so that what they do
/// starts 12 points or more right of them.
pub fn caps_w(keys: &[Keys]) -> f32 {
    keys.iter()
        .map(|k| {
            let caps = shown_caps(k.keys);
            let gaps = 3.0 * (caps.len() as f32 - 1.0);
            caps.iter()
                .map(|c| match c {
                    Cap::Key(c) => keycap_w(c),
                    Cap::Through => rune::text::advance("…", pal::SMALL),
                })
                .sum::<f32>()
                + gaps
        })
        .fold(20.0, f32::max)
        .ceil()
        + 12.0
}

/// How wide a keycap of `k` is: its text and its padding, at least square.
fn keycap_w(k: &str) -> f32 {
    (rune::text::advance(k, pal::SMALL_STRONG) + 12.0 + 2.0).max(20.0)
}
