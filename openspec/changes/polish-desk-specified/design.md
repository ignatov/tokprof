# Design

## Context

See proposal.md for why. Each fix is small and stays in `crates/tokprof-desk`. Two other changes touch the same specs and are not archived: `add-hide-prices` (complete) and `redo-desk-layouts` (applied). This change builds on the code of both and archives after them; a simulated archive of the three in that order, in a copy of the repo, passes `openspec validate --all --strict`.

No log field is read in a new way, and no agent version matters: every fix is in how the window lays out numbers it already has. The parse of the full log corpus does not change, so its time does not change.

## Goals / Non-Goals

**Goals:** the eleven fixes as the review writes them, with the masks of hidden prices working on every changed text.

**Non-Goals:** any change of `tokprof-core`, `tokprof-browse`, the CLI or `tokprof ui`. The words of `tokprof calendar` (`Agent time`) and `compare::points` (`points`) stay as they are, because the CLI uses them.

## Decisions

1. **D2.** The caption function returns only the rest of the caption (the times, sittings, lanes and dollars), and the header draws it as plain text in the second ink, through the masked text so that the dollars blur. The summary's head loses its `day-date` text. Alternative: keep the date in a narrow form (`Mon`); rejected, the review asks to drop it.
2. **W4, M1.** The window formats the share's change itself as `↓ 5.3 pt`, next to the month card's own formatting, instead of changing the shared `compare::points`. M1 keeps the avoidable tile's change line to the dollars, and puts the share's and cold returns' changes in the tile's `help` tooltip, one per line. The tiles keep `items_stretch` in a row. In a row of seven, the avoidable tile takes the width its share line needs (at most a quarter of the row), so that the line does not wrap.
3. **M10.** The band's head skips the title text when Month shows a complete month and the filter is empty; the note keeps its place at the right. Quarter and Year keep the title.
4. **Y1.** The tinted box and its text are removed, and with them the quiet line's function and its constant.
5. **Y4.** The window's pill uses its own label for the agent metric, `Agent hours`, so that the shared metric title stays for the CLI.
6. **Y5.** The tooltip is an anchored overlay on the day's square: for Thursday to Sunday `Side::Top`, aligned to the square's start in the left half of the year and to its end in the right half; for Monday to Wednesday `Side::Right` in the left half and `Side::Left` in the right half, aligned to the square's top. It stays inside the card and over the grid's rows. Rune measures the tooltip's height, so the window need not guess how many lines wrap. Alternative: an absolute place computed from an estimated height; rejected, a wrapped line would make it overlap the square.
7. **S8.** Under 1,100 points the toolbar draws one picker in place of the agent pills, built as the project picker is (a popup menu of `any` and `<agent> · <count>`). Picking sets the agents filter to that one agent; `any` clears it.
8. **S9.** The toolbar row gets `flex_wrap`, a fixed row height per line instead of a fixed height, and the note at its end shrinks before anything wraps. The spacer before the note stays, so on one line nothing moves.
9. **S10.** Under 1,100 points the inspector is drawn over the table as an absolute column at the right edge of the body, with the window's background and a line at its left, and the table's columns are fitted to the full width. Entering Sessions closes it there; selecting a row opens it as now.
10. **ST4.** The panel's part order becomes Appearance, the three switches, then the two grids in the window's appearance's order. Tab follows the same order, as it already follows the drawn order.
11. **S12.** The shared `Next` cell draws `—` in the third ink for a session without requests, in Day's list and in Sessions.

## Risks / Trade-offs

- [An anchored tooltip draws in the window's frame, not the card's] → align it by the half of the year it is in, and check in the `year-day` snap that it ends inside the card.
- [A wrapped toolbar is taller, so the table starts lower] → it wraps only when the items do not fit; with the agent picker at 960 the row is expected to fit on one line, and the snap checks it.
- [An inspector over the table hides the right columns of the rows under it] → it is closed when Sessions shows, and esc closes it.
