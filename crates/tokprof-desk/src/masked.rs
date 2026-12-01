//! Hidden prices in the window (see hidden-prices): the text of the window is made here, so that
//! every mask of an amount in it is drawn blurred. A text that is all one mask, as a cost cell or
//! a tile's number, is blurred whole. Rune blurs only whole elements, so a mask inside running
//! text keeps its place with its glyphs not drawn, and the layer the text is in draws a blurred
//! copy of the mask over that place, where the laid-out text put it. The mask holds no digit, so
//! no blur can be undone into an amount.

use std::cell::RefCell;

use rune::text::TextHighlight;
use rune::{Color, El, Icon, Span, TextStyle, icon, row};
use tokprof_core::fmt;

use crate::Desk;
use crate::overlay::PILL;
use crate::pal::Pal;

/// How much a text that is all one mask is blurred, in points.
pub const BLUR: f32 = 3.0;

/// What a screen reader reads for a text that is all one mask.
pub const HIDDEN: &str = "price hidden";

/// A mask inside running text: its glyphs keep their place and are not drawn.
fn unseen(at: std::ops::Range<usize>) -> Span {
    let mut s = Span::new(at.start, at.end);
    s.color = Some(Color::TRANSPARENT);
    s
}

/// The open layers, innermost last, and the masks of running text each took: the highlight key
/// that finds the mask's place, the mask, and the color its own span gives it, if any. `taken`
/// counts the masks the layer's own texts took, which name their keys: the masks an inner layer
/// passes on (a part built in a memo that is kept in one frame and built in the next) do not
/// count, so that a mask's key is the same from frame to frame and finds its own place.
struct Open {
    key: String,
    masks: Vec<(String, String, Option<Color>)>,
    taken: usize,
}

thread_local! {
    static OPEN: RefCell<Vec<Open>> = const { RefCell::new(Vec::new()) };
    /// The masks the last text made took: its layer's depth and their indices there.
    static LAST: std::cell::Cell<Option<(usize, std::ops::Range<usize>)>> = const { std::cell::Cell::new(None) };
}

/// `El::color` for the window's text: a text's masks in running text are drawn blurred in its
/// color too. Call it right on the text, before another text is made.
pub trait Ink {
    fn ink(self, color: Color) -> El;
}

impl Ink for El {
    fn ink(self, color: Color) -> El {
        if let Some((depth, at)) = LAST.take() {
            OPEN.with_borrow_mut(|open| {
                if open.len() == depth
                    && let Some(top) = open.last_mut()
                {
                    for m in top.masks.get_mut(at).into_iter().flatten() {
                        m.2.get_or_insert(color);
                    }
                }
            });
        }
        self.color(color)
    }
}

/// A layer over a part of the window, open while that part is built: the masks in running text
/// built meanwhile are drawn blurred by [`Layer::over`]. Open one where the part scrolls or is
/// kept by a memo, so that the blurred copies scroll, clip and are kept with their text.
#[must_use]
pub struct Layer(usize);

/// Opens a layer whose element will have `key`.
pub fn layer(key: &str) -> Layer {
    OPEN.with_borrow_mut(|open| {
        open.push(Open { key: key.to_string(), masks: Vec::new(), taken: 0 });
        Layer(open.len())
    })
}

/// The key of the next mask of running text in the innermost layer, which takes it; none outside
/// every layer.
fn take(mask: &str, color: Option<Color>) -> Option<String> {
    OPEN.with_borrow_mut(|open| {
        let top = open.last_mut()?;
        let key = format!("{}/$mask{}", top.key, top.taken);
        top.taken += 1;
        top.masks.push((key.clone(), mask.to_string(), color));
        Some(key)
    })
}

impl Layer {
    /// Closes the layer: `el`, which has the layer's key and is no text, takes a blurred copy of
    /// each of the layer's masks over its place, read from the last layout, in its span's color
    /// or else in `ink`. A mask whose place is outside `el` (a part built with the pane but shown
    /// above it) goes to the layer around this one. A mask not laid out yet is not drawn until
    /// the next frame, which its read asks for.
    pub fn over(self, el: El, ink: Color) -> El {
        let Open { key, masks, .. } = OPEN.with_borrow_mut(|open| {
            debug_assert_eq!(open.len(), self.0, "layers close innermost first");
            open.pop().expect("an open layer")
        });
        let at = rune::memo::layout(&key);
        let mut copies = Vec::new();
        let mut outside = Vec::new();
        for (k, mask, color) in masks {
            match (rune::memo::layout(&k), at) {
                (Some(r), Some(at)) if inside(r, at) => copies.push(copy(&mask, r[2], r[3], color.unwrap_or(ink)).absolute(r[0] - at[0], r[1] - at[1])),
                (Some(_), _) => outside.push((k, mask, color)),
                (None, _) => {}
            }
        }
        OPEN.with_borrow_mut(|open| {
            if let Some(around) = open.last_mut() {
                around.masks.extend(outside);
            }
        });
        el.children(copies)
    }
}

/// Whether the rect `r` is within `at`, both `[x, y, w, h]`.
fn inside(r: [f32; 4], at: [f32; 4]) -> bool {
    const SLACK: f32 = 0.5;
    r[0] >= at[0] - SLACK && r[1] >= at[1] - SLACK && r[0] + r[2] <= at[0] + at[2] + SLACK && r[1] + r[3] <= at[1] + at[3] + SLACK
}

/// The blurred copy of a mask, `w` by `h`, in the text's size its line height gives.
fn copy(mask: &str, w: f32, h: f32, ink: Color) -> El {
    let style = TextStyle::new((h / 1.25).max(1.0), 500.0);
    rune::text(mask).font(style).color(ink).single_line().w(w).h(h).blur(BLUR).label(HIDDEN).inert()
}

/// Each mask of running text: its glyphs not drawn, and its place taken by the innermost layer,
/// which draws it blurred; the spans to add, and the highlights that find each place. Outside
/// every layer its glyphs are drawn, which hold no digit.
fn hide_in_running_text(content: &str, masks: Vec<std::ops::Range<usize>>, colored: &[Span]) -> (Vec<Span>, Vec<TextHighlight>) {
    let mut spans = Vec::new();
    let mut places = Vec::new();
    let (depth, first) = OPEN.with_borrow(|open| (open.len(), open.last().map_or(0, |top| top.masks.len())));
    for at in masks {
        let color = colored.iter().rev().find(|s| (s.start as usize..s.end as usize).contains(&at.start)).and_then(|s| s.color);
        if let Some(key) = take(&content[at.clone()], color) {
            places.push(TextHighlight::new(at.clone(), Color::TRANSPARENT).key(key));
            spans.push(unseen(at));
        }
    }
    if !places.is_empty() {
        LAST.set(Some((depth, first..first + places.len())));
    }
    (spans, places)
}

/// Whether the text is one mask and nothing else but spaces.
fn all_mask(content: &str, masks: &[std::ops::Range<usize>]) -> bool {
    let trimmed = content.trim();
    let start = content.len() - content.trim_start().len();
    masks.len() == 1 && masks[0] == (start..start + trimmed.len())
}

/// The text as the window shows it: masked while prices are hidden, also when it was written on
/// a thread that writes prices (an X-ray's advice, say).
fn shown(content: String) -> String {
    if fmt::prices_hidden() { fmt::mask(&content) } else { content }
}

/// Where each byte offset of `before` is in `after`, its mask: the two have the same characters
/// but a digit's `•` takes three bytes.
fn moved(before: &str, after: &str, at: u32) -> u32 {
    let mut b = before.char_indices().map(|(i, _)| i).chain([before.len()]);
    let mut a = after.char_indices().map(|(i, _)| i).chain([after.len()]);
    loop {
        match (b.next(), a.next()) {
            (Some(x), Some(y)) if x >= at as usize => return y as u32,
            (Some(_), Some(_)) => {}
            _ => return after.len() as u32,
        }
    }
}

/// A label for a screen reader: each amount reads `price hidden` while prices are hidden, as a
/// cell that is all one mask reads.
pub fn spoken(content: impl Into<String>) -> String {
    let content = shown(content.into());
    let masks = fmt::masks(&content);
    let mut out = String::with_capacity(content.len());
    let mut from = 0;
    for at in masks {
        out.push_str(&content[from..at.start]);
        out.push_str(HIDDEN);
        from = at.end;
    }
    out.push_str(&content[from..]);
    out
}

/// `rune::text`, with its masks hidden.
pub fn text(content: impl Into<String>) -> El {
    LAST.set(None);
    let content = shown(content.into());
    let masks = fmt::masks(&content);
    if masks.is_empty() {
        rune::text(content)
    } else if all_mask(&content, &masks) {
        rune::text(content).blur(BLUR).label(HIDDEN)
    } else {
        let (spans, places) = hide_in_running_text(&content, masks, &[]);
        rune::text(content).spans(spans).text_highlights(places)
    }
}

/// `rune::rich`, with its masks hidden over its own spans.
pub fn rich(content: impl Into<String>, mut spans: Vec<Span>) -> El {
    LAST.set(None);
    let written = content.into();
    let content = shown(written.clone());
    if content != written {
        for span in &mut spans {
            (span.start, span.end) = (moved(&written, &content, span.start), moved(&written, &content, span.end));
        }
    }
    let masks = fmt::masks(&content);
    if masks.is_empty() {
        return rune::rich(content, spans);
    }
    if all_mask(&content, &masks) {
        return rune::rich(content, spans).blur(BLUR).label(HIDDEN);
    }
    let (more, places) = hide_in_running_text(&content, masks, &spans);
    spans.extend(more);
    rune::rich(content, spans).text_highlights(places)
}

/// The eye of the bar's button while prices show.
static EYE: Icon = Icon {
    name: "tokprof-eye",
    view: 16.0,
    body: r#"<path d="M1.2 8s2.5-4.6 6.8-4.6S14.8 8 14.8 8s-2.5 4.6-6.8 4.6S1.2 8 1.2 8Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/><circle cx="8" cy="8" r="2.1" stroke="currentColor" stroke-width="1.2" fill="none"/>"#,
};

/// The crossed eye of the bar's button while prices are hidden.
static EYE_CROSSED: Icon = Icon {
    name: "tokprof-eye-crossed",
    view: 16.0,
    body: r#"<path d="M1.2 8s2.5-4.6 6.8-4.6S14.8 8 14.8 8s-2.5 4.6-6.8 4.6S1.2 8 1.2 8Z" stroke="currentColor" stroke-width="1.2" stroke-linejoin="round" fill="none"/><circle cx="8" cy="8" r="2.1" stroke="currentColor" stroke-width="1.2" fill="none"/><path d="M2.5 2.5l11 11" stroke="currentColor" stroke-width="1.4" stroke-linecap="round"/>"#,
};

impl Desk {
    /// Whether prices are hidden now; each run starts with them shown, and nothing keeps it.
    pub fn prices_hidden(&self) -> bool {
        self.browser.prices_hidden()
    }

    /// Hides prices, or shows them again: the button, `$`, the palette and Settings.
    pub fn toggle_prices(&mut self) {
        let hidden = !self.prices_hidden();
        self.browser.set_prices_hidden(hidden);
    }
}

/// What the button does now, as its tooltip and the palette say it.
pub fn action(s: &Desk) -> &'static str {
    if s.prices_hidden() { "Show prices" } else { "Hide prices" }
}

/// The bar's button: an eye while prices show, a crossed eye while they are hidden.
pub fn button(s: &Desk, p: &Pal) -> El {
    let glyph = if s.prices_hidden() { &EYE_CROSSED } else { &EYE };
    row()
        .key("prices")
        .w(28.0)
        .h(28.0)
        .center()
        .radius(PILL)
        .fill(p.panel)
        .hover(p.hover)
        .role("button")
        .label(action(s))
        .help(action(s))
        .child(icon(glyph, 16.0).color(p.ink))
        .on_press(|s: &mut Desk| s.toggle_prices())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_label_reads_price_hidden_for_each_amount() {
        let row = "2h ago Claude Code ~/a fix the bar $12.40";
        fmt::with_prices(false, || assert_eq!(spoken(row), row));
        fmt::with_prices_hidden(|| {
            assert_eq!(spoken(row), "2h ago Claude Code ~/a fix the bar price hidden");
            assert_eq!(spoken("~/a 3 sessions $1,204.50 and $0.20"), "~/a 3 sessions price hidden and price hidden");
            assert_eq!(spoken(fmt::mask("~/a $5")), "~/a price hidden", "a text masked already");
        });
    }

    #[test]
    fn a_whole_mask_is_found_with_its_spaces() {
        let t = fmt::mask("  $12.40 ");
        assert!(all_mask(&t, &fmt::masks(&t)));
        let t = fmt::mask("$12.40 spent");
        assert!(!all_mask(&t, &fmt::masks(&t)));
    }

    #[test]
    fn text_written_with_prices_is_masked_and_its_spans_follow() {
        let written = "cost $4.89, 36% · bold";
        fmt::with_prices_hidden(|| assert_eq!(shown(written.to_string()), "cost $•.••, 36% · bold"));
        let after = fmt::mask(written);
        let bold = written.find("bold").unwrap() as u32;
        assert_eq!(&after[moved(written, &after, bold) as usize..], "bold");
        assert_eq!(moved(written, &after, 0), 0);
        assert_eq!(moved(written, &after, written.len() as u32), after.len() as u32);
    }

    #[test]
    fn a_mask_in_running_text_is_taken_by_the_innermost_layer() {
        let t = fmt::mask("≈ $2.62 once cold");
        let at = fmt::masks(&t)[0].clone();
        let s = unseen(at.clone());
        assert_eq!((s.start as usize, s.end as usize), (at.start, at.end));
        assert_eq!(s.color, Some(Color::TRANSPARENT), "its glyphs are not drawn");
        assert_eq!(take("$•", None), None, "outside every layer");
        let outer = layer("outer");
        let inner = layer("inner");
        assert_eq!(take("$•", None).as_deref(), Some("inner/$mask0"));
        assert_eq!(take("$•", None).as_deref(), Some("inner/$mask1"));
        let _ = inner.over(rune::col(), Color::BLACK);
        assert_eq!(take("$•", None).as_deref(), Some("outer/$mask0"));
        let _ = outer.over(rune::col(), Color::BLACK);
        assert_eq!(take("$•", None), None);
    }

    #[test]
    fn a_mask_passed_on_by_an_inner_layer_does_not_move_the_keys_of_the_outer() {
        // The month card over Month: Month's body, kept by its memo in one frame and built in
        // the next, passes masks on to the root in one frame only. The card's masks must keep
        // their keys, or each finds the place of the one before it and the last none.
        let outer = layer("outer");
        OPEN.with_borrow_mut(|open| open.last_mut().unwrap().masks.push(("body/$mask0".into(), "$•".into(), None)));
        assert_eq!(take("$•", None).as_deref(), Some("outer/$mask0"));
        assert_eq!(take("$•", None).as_deref(), Some("outer/$mask1"));
        let _ = outer.over(rune::col(), Color::BLACK);
    }
}
