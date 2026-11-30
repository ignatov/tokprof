//! How numbers, durations, times and text are written in every report: token counts, dollars,
//! counts with their word, wrapped and clipped text, tables and terminal styles.

use std::cell::Cell;
use std::fmt::Write as _;
use std::sync::atomic::{AtomicBool, Ordering};

pub fn tokens(n: f64) -> String {
    let a = n.abs();
    if a >= 1e9 {
        format!("{:.2}B", n / 1e9)
    } else if a >= 1e6 {
        format!("{:.1}M", n / 1e6)
    } else if a >= 1e3 {
        format!("{:.1}k", n / 1e3)
    } else {
        format!("{n:.0}")
    }
}

/// A whole number with its thousands apart: `1,021`.
pub fn int(n: u64) -> String {
    let digits = n.to_string();
    let mut out = String::new();
    for (i, ch) in digits.chars().enumerate() {
        if i > 0 && (digits.len() - i).is_multiple_of(3) {
            out.push(',');
        }
        out.push(ch);
    }
    out
}

/// `1 miss`, `2 misses`: a count with the word for it.
pub fn count(n: impl Into<u64>, one: &str, many: &str) -> String {
    let n = n.into();
    format!("{n} {}", if n == 1 { one } else { many })
}

pub fn usd(n: f64) -> String {
    money(usd_shown(n))
}

/// Dollars as `usd` writes them while prices show.
fn usd_shown(n: f64) -> String {
    let n = n + 0.0; // no "-0.00"
    if n.abs() >= 100.0 {
        let whole = format!("{:.0}", n.abs());
        let mut out = String::new();
        for (i, ch) in whole.chars().enumerate() {
            if i > 0 && (whole.len() - i) % 3 == 0 {
                out.push(',');
            }
            out.push(ch);
        }
        format!("{}${out}", if n < 0.0 { "-" } else { "" })
    } else {
        let cents = format!("{:.2}", n.abs());
        format!("{}${cents}", if n < 0.0 && cents != "0.00" { "-" } else { "" })
    }
}

/// Whether the front ends hide prices now (see hidden-prices): one switch for the process, so
/// that text rendered on a background thread follows it too. The CLI never turns it on.
static PRICES_HIDDEN: AtomicBool = AtomicBool::new(false);

thread_local! {
    /// A test's own switch, which wins over the process's while it is set.
    static PRICES_HIDDEN_HERE: Cell<Option<bool>> = const { Cell::new(None) };
}

/// Hides prices or shows them: for the process, or for this thread alone while it has a switch
/// of its own (a test's, see `with_prices`).
pub fn set_prices_hidden(hidden: bool) {
    let own = PRICES_HIDDEN_HERE.with(|h| {
        let own = h.get().is_some();
        if own {
            h.set(Some(hidden));
        }
        own
    });
    if !own {
        PRICES_HIDDEN.store(hidden, Ordering::Relaxed);
    }
}

pub fn prices_hidden() -> bool {
    PRICES_HIDDEN_HERE.with(Cell::get).unwrap_or_else(|| PRICES_HIDDEN.load(Ordering::Relaxed))
}

/// Sets this thread's own switch, which wins over the process's, or clears it with `None`. A
/// worker whose text is kept and masked when shown (see `mask`) writes prices: `Some(false)`.
pub fn set_prices_hidden_here(hidden: Option<bool>) {
    PRICES_HIDDEN_HERE.with(|h| h.set(hidden));
}

/// Runs `f` with this thread's own switch, prices hidden or not, whatever the process's switch
/// is; `set_prices_hidden` inside it turns this thread's switch only. For tests, which run side
/// by side in one process.
pub fn with_prices<T>(hidden: bool, f: impl FnOnce() -> T) -> T {
    let before = PRICES_HIDDEN_HERE.with(|h| h.replace(Some(hidden)));
    struct Restore(Option<bool>);
    impl Drop for Restore {
        fn drop(&mut self) {
            PRICES_HIDDEN_HERE.with(|h| h.set(self.0));
        }
    }
    let _restore = Restore(before);
    f()
}

/// `with_prices(true, f)`.
pub fn with_prices_hidden<T>(f: impl FnOnce() -> T) -> T {
    with_prices(true, f)
}

/// A written amount as the screen shows it: its mask while prices are hidden, else as it is.
pub fn money(written: String) -> String {
    if prices_hidden() { mask(&written) } else { written }
}

/// The mask of every amount in `text`: after a `$` that a digit follows, each digit becomes `•`;
/// the `,` and `.` between digits and a unit letter `k` or `M` right after them stay, so the text
/// keeps its width and its look (`$2,065` is `$•,•••`). Text without such a `$` is returned as
/// it is.
pub fn mask(text: &str) -> String {
    let chars: Vec<char> = text.chars().collect();
    let mut out = String::with_capacity(text.len() + 8);
    let mut i = 0;
    while i < chars.len() {
        let c = chars[i];
        out.push(c);
        i += 1;
        if c != '$' || !chars.get(i).is_some_and(char::is_ascii_digit) {
            continue;
        }
        while let Some(&d) = chars.get(i) {
            if d.is_ascii_digit() {
                out.push(MASK);
            } else if matches!(d, ',' | '.') && chars.get(i + 1).is_some_and(char::is_ascii_digit) {
                out.push(d);
            } else if matches!(d, 'k' | 'M') && !chars.get(i + 1).is_some_and(|n| n.is_alphanumeric()) {
                out.push(d);
                i += 1;
                break;
            } else {
                break;
            }
            i += 1;
        }
    }
    out
}

/// The character that stands for each hidden character of an amount.
pub const MASK: char = '•';

/// The byte ranges of the masks in `text`: a `$`, a `•`, and the `•`, `,`, `.`, `k` and `M`
/// after it.
pub fn masks(text: &str) -> Vec<std::ops::Range<usize>> {
    let mut out = Vec::new();
    let mut it = text.char_indices().peekable();
    while let Some((at, c)) = it.next() {
        if c != '$' || it.peek().is_none_or(|&(_, n)| n != MASK) {
            continue;
        }
        let mut end = at + 1;
        while let Some(&(j, n)) = it.peek() {
            let tail = &text[j + n.len_utf8()..];
            let ok = n == MASK || (matches!(n, ',' | '.') && tail.starts_with(MASK)) || (matches!(n, 'k' | 'M') && end > at + 1);
            if !ok {
                break;
            }
            end = j + n.len_utf8();
            it.next();
            if matches!(n, 'k' | 'M') {
                break;
            }
        }
        out.push(at..end);
    }
    out
}

pub fn human_duration(s: f64) -> String {
    if s >= 86_400.0 {
        format!("{:.1}d", s / 86_400.0)
    } else if s >= 3_600.0 {
        format!("{:.1}h", s / 3_600.0)
    } else if s >= 60.0 {
        format!("{:.0}m", s / 60.0)
    } else {
        format!("{s:.0}s")
    }
}

/// How long a tool call took (see tool-breakdown, Format of a duration): one decimal under
/// 10 s, whole seconds under a minute, minutes with one decimal up to 10 minutes, whole minutes up
/// to an hour, then hours and days with one decimal. Halves round up.
pub fn call_time(ms: f64) -> String {
    let s = ms.max(0.0) / 1000.0;
    let one = |x: f64| (x * 10.0).round() / 10.0;
    let (m, h) = (s / 60.0, s / 3_600.0);
    if one(s) < 10.0 {
        format!("{:.1}s", one(s))
    } else if s.round() < 60.0 {
        format!("{:.0}s", s.round())
    } else if one(m) < 10.0 {
        format!("{:.1}m", one(m))
    } else if m.round() < 60.0 {
        format!("{:.0}m", m.round())
    } else if one(h) < 24.0 {
        format!("{:.1}h", one(h))
    } else {
        format!("{:.1}d", one(s / 86_400.0))
    }
}

/// The text cut to `width` characters, with an ellipsis where it was cut.
pub fn clip_end(s: &str, width: usize) -> String {
    let s = s.split_whitespace().collect::<Vec<_>>().join(" ");
    if s.chars().count() <= width {
        return s;
    }
    let head: String = s.chars().take(width - 1).collect();
    format!("{}…", head.trim_end())
}

/// Splits text into lines of at most `width` characters at spaces. `≈` stays with the amount
/// after it.
pub fn wrap(text: &str, width: usize) -> Vec<String> {
    let mut words: Vec<String> = Vec::new();
    for word in text.split(' ') {
        match words.last_mut() {
            Some(last) if last.ends_with('≈') => {
                last.push(' ');
                last.push_str(word);
            }
            _ => words.push(word.to_string()),
        }
    }
    let mut lines = vec![String::new()];
    for word in &words {
        let line = lines.last_mut().expect("never empty");
        if !line.is_empty() && line.chars().count() + 1 + word.chars().count() > width {
            lines.push(word.to_string());
        } else {
            if !line.is_empty() {
                line.push(' ');
            }
            line.push_str(word);
        }
    }
    lines
}

pub fn table(rows: &[Vec<String>], right_from: usize) -> String {
    let cols = rows.iter().map(Vec::len).max().unwrap_or(0);
    let widths: Vec<usize> = (0..cols).map(|c| rows.iter().filter_map(|r| r.get(c)).map(|s| s.chars().count()).max().unwrap_or(0)).collect();
    let mut out = String::new();
    for row in rows {
        let mut line = String::new();
        for (c, cell) in row.iter().enumerate() {
            let pad = widths[c] - cell.chars().count();
            if c >= right_from {
                let _ = write!(line, "{}{cell}  ", " ".repeat(pad));
            } else {
                let _ = write!(line, "{cell}{}  ", " ".repeat(pad));
            }
        }
        out.push_str(line.trim_end());
        out.push('\n');
    }
    out
}

pub fn local_time(ts_ms: i64, format: &str) -> String {
    chrono::DateTime::from_timestamp_millis(ts_ms).map(|t| t.with_timezone(&chrono::Local).format(format).to_string()).unwrap_or_default()
}

pub struct Style {
    color: bool,
}

impl Style {
    pub fn with_color(color: bool) -> Style {
        Style { color }
    }

    pub fn paint(&self, code: &str, s: &str) -> String {
        if self.color { format!("\x1b[{code}m{s}\x1b[0m") } else { s.to_string() }
    }

    pub fn dim(&self, s: &str) -> String {
        self.paint("2", s)
    }

    pub fn bold(&self, s: &str) -> String {
        self.paint("1", s)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn call_times_show_one_decimal_under_ten_seconds() {
        let shown: Vec<String> = [80.0, 400.0, 23_000.0, 210_000.0, 1_680_000.0, 13_320_000.0].into_iter().map(call_time).collect();
        assert_eq!(shown, ["0.1s", "0.4s", "23s", "3.5m", "28m", "3.7h"]);
        assert_eq!((call_time(9_960.0), call_time(151_000.0)), ("10s".into(), "2.5m".into()));
        let edges: Vec<String> = [59_700.0, 75_000.0, 599_000.0, 3_590_000.0, 30_960_000.0].into_iter().map(call_time).collect();
        assert_eq!(edges, ["1.0m", "1.3m", "10m", "1.0h", "8.6h"]);
    }

    #[test]
    fn a_count_of_one_takes_the_singular() {
        assert_eq!(
            (count(1u64, "miss", "misses"), count(0u64, "miss", "misses"), count(2u64, "miss", "misses")),
            ("1 miss".into(), "0 misses".into(), "2 misses".into())
        );
    }

    #[test]
    fn negative_amounts_put_the_sign_first() {
        assert_eq!(
            (usd(-1.83), usd(-1234.0), usd(1.83), usd(-0.001), usd(0.0)),
            ("-$1.83".into(), "-$1,234".into(), "$1.83".into(), "$0.00".into(), "$0.00".into())
        );
    }

    #[test]
    fn long_text_is_cut_at_the_end() {
        assert_eq!(clip_end("Квартальные отчёты отдела", 12), "Квартальные…");
        assert_eq!(clip_end("a  b\nc", 10), "a b c");
    }

    #[test]
    fn the_wrap_keeps_an_estimate_with_its_amount() {
        let line = "The context fills 27% of the window. At 4 requests per prompt, each prompt costs ≈ $0.22 in reads alone.";
        assert_eq!(wrap(line, 82), ["The context fills 27% of the window. At 4 requests per prompt, each prompt costs", "≈ $0.22 in reads alone."]);
    }
    #[test]
    fn a_mask_keeps_the_width_of_the_amount() {
        assert_eq!(mask("$2,065"), "$•,•••");
        assert_eq!(mask("-$1.83 and +$216"), "-$•.•• and +$•••");
        assert_eq!(mask("$1.5k a day"), "$•.•k a day");
        assert_eq!(mask("cost $4.60."), "cost $•.••.");
        for s in ["$2,065", "-$1.83", "$1.5k", "spend ↑ $216 (+4%)"] {
            assert_eq!(mask(s).chars().count(), s.chars().count(), "{s}");
        }
    }

    #[test]
    fn a_mask_leaves_what_is_not_money() {
        assert_eq!(mask("echo $HOME and $(pwd), 21% of $"), "echo $HOME and $(pwd), 21% of $");
        assert_eq!(mask("$5 kept, $3kb"), "$• kept, $•kb");
    }

    #[test]
    fn usd_is_masked_only_while_prices_are_hidden() {
        assert_eq!(usd(2065.0), "$2,065");
        assert_eq!(with_prices_hidden(|| usd(2065.0)), "$•,•••");
        assert_eq!(with_prices_hidden(|| usd(-1.83)), "-$•.••");
        assert_eq!(usd(-1.83), "-$1.83", "the switch is back off after the scope");
    }

    #[test]
    fn a_thread_s_own_switch_takes_the_turns() {
        with_prices(false, || {
            set_prices_hidden(true);
            assert_eq!(usd(4.6), "$•.••");
            set_prices_hidden(false);
            assert_eq!(usd(4.6), "$4.60");
        });
        assert!(!PRICES_HIDDEN.load(Ordering::Relaxed), "the process's switch is untouched");
    }

    #[test]
    fn masks_are_found_by_their_bytes() {
        let t = mask("a $4.60, b $12 and $1.5k.");
        let found: Vec<&str> = masks(&t).into_iter().map(|r| &t[r]).collect();
        assert_eq!(found, ["$•.••", "$••", "$•.•k"]);
        assert!(masks("$HOME $").is_empty());
    }
}
