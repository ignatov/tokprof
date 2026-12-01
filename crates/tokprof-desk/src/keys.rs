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

/// The groups in the left column; the rest go in the right one.
const LEFT: usize = 6;

/// The card's width and the width of a column of groups in it.
const CARD_W: f32 = 860.0;
const COLUMN_W: f32 = (CARD_W - 2.0 * 24.0 - 18.0) / 2.0;
/// The room between two groups of a column.
const GROUP_GAP: f32 = 14.0;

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

/// The key help over the window: a card of the groups in two columns.
pub fn view(p: &Pal, height: f32) -> El {
    // One key column for all the groups of a card column, so that what the keys do lines up.
    let column = |groups: &[(&'static str, &'static [Keys])]| {
        let caps_w = groups.iter().map(|(_, keys)| caps_w(keys)).fold(0.0, f32::max);
        col().w(COLUMN_W).gap(GROUP_GAP).children(groups.iter().map(|(name, keys)| group(name, keys, caps_w, p)))
    };
    let head = row().w_full().px(24.0).pt(20.0).pb(16.0).center_y().child(text("Keys").key("keys-title").font(pal::TITLE).ink(p.ink).single_line());
    let foot = row()
        .key("keys-foot")
        .w_full()
        .px(24.0)
        .py(14.0)
        .gap(14.0)
        .center_y()
        .child(overlay::hint(&["↑", "↓"], "scroll", p))
        .child(spacer().grow(1.0))
        .child(overlay::hint(&["?", "esc"], "close", p));
    let body = col()
        .key(BODY)
        .w_full()
        .grow(1.0)
        .min_h(0.0)
        .scroll(ScrollSpec { stick_bottom: false })
        .child(row().w_full().px(24.0).py(14.0).gap(18.0).child(column(&GROUPS[..LEFT])).child(column(&GROUPS[LEFT..])));
    let card = overlay::card("keys", "Keys", CARD_W, R_CARD, p)
        .h(card_height().min(height - 80.0).max(320.0))
        .child(head)
        .child(el().w_full().h(1.0).fill(p.row_line))
        .child(if card_height() > height - 80.0 { overlay::faded(body, p.panel).grow(1.0) } else { body })
        .child(el().w_full().h(1.0).fill(p.row_line))
        .child(foot);
    overlay::scrim("keys-scrim", p, |s| s.help = false).center().child(card)
}

/// The height the card needs to show every group without scrolling: its head and line, and the
/// taller column.
fn card_height() -> f32 {
    // A row of one line is ROW_H high; each line more of what it does adds a line of text.
    let group_h = |keys: &[Keys], caps: f32| 16.0 + 10.0 + 20.0 + keys.iter().map(|k| ROW_H + (lines_of(k.what, caps) - 1.0) * 16.0).sum::<f32>();
    let column_h = |groups: &[(&str, &[Keys])]| {
        let caps = groups.iter().map(|(_, keys)| caps_w(keys)).fold(0.0, f32::max);
        groups.iter().map(|(_, keys)| group_h(keys, caps)).sum::<f32>() + GROUP_GAP * (groups.len() as f32 - 1.0)
    };
    let body = column_h(&GROUPS[..LEFT]).max(column_h(&GROUPS[LEFT..])) + 28.0;
    // The head, its line, the body, the line and the foot.
    20.0 + 16.0 + 26.0 + 1.0 + body + 1.0 + 48.0
}

/// The height of a row of keys.
const ROW_H: f32 = 22.0;

/// A group of keys: its name over a soft group of rows, the keycaps left and what they do right.
fn group(name: &'static str, keys: &'static [Keys], caps_w: f32, p: &Pal) -> El {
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
            .gap(12.0)
            .items_start()
            .child(row().w(caps_w).h(20.0).gap(3.0).center_y().children(caps))
            .child(text(k.what).font(pal::BODY).ink(p.ink).wrap().pt(2.0).grow(1.0).shrink().min_w(0.0))
    });
    col()
        .key(format!("keys-{}", name.to_lowercase()))
        .w_full()
        .gap(10.0)
        .child(text(name).font(pal::HEAD).ink(p.ink2).single_line())
        .child(col().w_full().px(14.0).py(10.0).radius(R_GROUP).fill(p.bar).children(rows))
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

/// The width the widest keys of a group take, and 12 points more, so that what they do starts
/// near them and never touches them.
fn caps_w(keys: &[Keys]) -> f32 {
    keys.iter()
        .map(|k| {
            shown_caps(k.keys)
                .iter()
                .map(|c| match c {
                    Cap::Key(c) => keycap_w(c) + 3.0,
                    Cap::Through => 12.0 + 3.0,
                })
                .sum::<f32>()
        })
        .fold(40.0, f32::max)
        + 12.0
}

/// About how wide a keycap of `k` is: its text and its padding, at least square.
fn keycap_w(k: &str) -> f32 {
    (pal::text_w(k, pal::SMALL_STRONG) + 12.0).max(20.0)
}

/// About how many lines what a key does takes beside keys `caps_w` wide in a column.
fn lines_of(what: &str, caps_w: f32) -> f32 {
    let room = (COLUMN_W - 28.0 - caps_w - 12.0).max(60.0);
    (pal::text_w(what, pal::BODY) / room).ceil().max(1.0)
}
