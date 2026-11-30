//! Hidden prices in the window (see hidden-prices): the text of the window is made here, so that
//! every mask of an amount in it is drawn hidden. A text that is all one mask, as a cost cell or a
//! tile's number, is blurred; a mask inside running text, which Rune cannot blur alone, is drawn
//! as a soft mark of its width. The mask holds no digit, so neither can be read back.

use rune::{Color, El, Icon, Span, icon, oklcha, row};
use tokprof_core::fmt;

use crate::Desk;
use crate::overlay::PILL;
use crate::pal::Pal;

/// How much a text that is all one mask is blurred, in points.
pub const BLUR: f32 = 3.0;

/// What a screen reader reads for a text that is all one mask.
pub const HIDDEN: &str = "price hidden";

/// The mark that stands for a mask inside running text: a soft rounded fill of its width, its
/// glyphs not drawn.
fn mark(at: std::ops::Range<usize>) -> Span {
    let mut s = Span::new(at.start, at.end);
    s.color = Some(Color::TRANSPARENT);
    s.bg = Some(oklcha(0.62, 0.0, 0.0, 0.38));
    s.bg_pad = 1.0;
    s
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

/// `rune::text`, with its masks hidden.
pub fn text(content: impl Into<String>) -> El {
    let content = shown(content.into());
    let masks = fmt::masks(&content);
    if masks.is_empty() {
        rune::text(content)
    } else if all_mask(&content, &masks) {
        rune::text(content).blur(BLUR).label(HIDDEN)
    } else {
        let spans: Vec<Span> = masks.into_iter().map(mark).collect();
        rune::text(content).spans(spans)
    }
}

/// `rune::rich`, with its masks hidden over its own spans.
pub fn rich(content: impl Into<String>, mut spans: Vec<Span>) -> El {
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
    spans.extend(masks.into_iter().map(mark));
    rune::rich(content, spans)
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
    fn a_mask_in_running_text_is_marked_over_the_other_spans() {
        let t = fmt::mask("≈ $2.62 once cold");
        let at = fmt::masks(&t)[0].clone();
        let s = mark(at.clone());
        assert_eq!((s.start as usize, s.end as usize), (at.start, at.end));
        assert_eq!(s.color, Some(Color::TRANSPARENT), "its glyphs are not drawn");
        assert!(s.bg.is_some());
    }
}
