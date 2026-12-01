# Proposal

## Why

The design review of 1 December 2026 (`~/tokprof/plans/design-review-2026-12-01/review.md`) found eleven flaws whose fixes change what the specs say, so the polish commits skipped them (`fixed.md` there says why for each). The author decided on 1 December 2026: "All, as proposed". This change makes the eleven fixes as the review writes them.

## What Changes

- **D2, Day.** The date shows three times in 300 points. The lanes' caption drops the day's name and starts with the times: `07:13 to 01:51, 9 sittings, 14 in the lanes, $620`. The day summary's head keeps `The day` and drops the date. The bar keeps the date.
- **W4, Week.** The avoidable tile writes its share's change as `↓ 5.3 pt`, as the month card writes it, so that its change stays on one line: `↓ $315 (−37%) · ↓ 5.3 pt`.
- **M1, Month, Quarter and Year.** Every key number tile has three lines. The avoidable tile reads its dollars, `11.4% of spend · 289 cold returns`, and one change line, `↑ $505 (+35%)`. The change of its share and of the cold returns go to the tile's tooltip.
- **M10, Month.** The band's title shows only when it adds to the bar: `December 2026 so far`, or with a filter `November 2026 · zebrafish`. A complete month without a filter has no title; the note of what it compares with stays.
- **Y1, Year.** The tinted box inside the days without logs goes. The dashed squares, the legend's `no logs` and the label under the month bars (`no logs from January to 5 August`) already say it.
- **Y4, Year.** The metric pill `Agent time` is named `Agent hours`, as the tile is.
- **Y5, Year.** A day's tooltip opens above the day's square when the square is in the grid's lower half (Thursday to Sunday), and beside the square in the upper half. It no longer stands under the grid over the month bars.
- **S8, Sessions.** In a window narrower than 1,100 points, the agent pills fold into one `Agent: any ▾` picker, as `Project: any ▾`.
- **S9, Sessions.** When the toolbar's items do not fit in the window, the toolbar takes a second line. No item is cut.
- **S10, Sessions.** In a window narrower than 1,100 points, the inspector starts closed when Sessions shows. A click on a row opens it over the right part of the table, which keeps the window's width.
- **ST4, Settings.** The three switches (`Menu bar countdown`, `Waiting order`, `Hide prices`) come right after `Appearance`; the two theme grids come after them. Tab follows the new order.
- **S12 (`none` only), Day and Sessions.** A `Next` cell of a session without requests reads `—` in the dim ink, as the other empty cells do, not `none`.

The views are `tokprof-desk`: Day (the lanes' header, the day summary), Week, Month, Quarter and Year (the key numbers), Month (the band's title), Year (the grid), Sessions (the toolbar, the inspector, the `Next` cell), and the settings panel. `tokprof ui` in the terminal and the CLI do not change.

## Choices made

1. **M10:** the first of the review's two options: keep the title only when it adds something. The other option, the comparison note as the title at the left, is not made.
2. **S10:** the first of the review's two options: under 1,100 points the inspector starts closed and opens over the table's right part. The other option, an inspector of 300 points beside the table, is not made.
3. **Y4:** the one name is `Agent hours`, the tile's name, which Week, Month and Quarter use too. The CLI's `tokprof calendar` keeps its own word.
4. **Y5:** the review names only the lower half. In the upper half (Monday to Wednesday) the tooltip opens beside the square, its top at the square's top, toward the middle of the year. Under the square it still covered the label of a month bar in the snap at 1400; beside it, it stays over the grid. The tooltip stays inside the card from left to right.
5. **M1:** the tooltip of the avoidable tile reads `share of spend ↓ 1.2 pt` and `cold returns ↑ 16 (+18%)`, one per line, in the text's color (a tooltip has no colors).
6. **M10** is for Month only, as the review writes it. Quarter and Year keep their titles.
7. **S8:** the folded picker offers `any` and each agent with its count, by the same rule as the pills. Picking an agent keeps only its sessions. While two or more agents are on from the wide window, the picker reads the first one and `+1` (or more), as the `Model` cell counts the others. Between 1,100 and 1,240 points the pills keep their dots and counts without names, as now.
8. **S10:** a session selected before Sessions shows stays selected, but its inspector starts closed. Esc and the close button close it as now.
9. **D2:** on the current day the caption also drops the weekday: `09:24 to now, …`. A day with no action has no caption.
10. **M1:** in a row of seven tiles (from 1,000 points), the avoidable tile is as wide as its line `11.4% of spend · 289 cold returns` needs, at most a quarter of the row, and the other six share the rest. Without it the line wrapped at 1400 and the tile had five lines again. Under 1,000 points the tile already spans two columns.
11. **W4:** only the avoidable tile's share changes to `pt`. The cache hit tile keeps `points`, as the review names no flaw there.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `desk-window`: Lanes header (D2), Day summary (D2), Week tiles (W4), Key numbers (M1), Key numbers against the period before (M1), Month and quarter periods (M10), Year grid in the window (Y4), Rhythm in Year (Y4), A day in the year (Y5), Days without logs and days to come (Y1), Next-request countdown (S12), Menu bar countdown setting, Hide prices setting and Keys in the settings (ST4).
- `desk-sessions`: Quick filters (S8, S9), Table columns (S10), Sessions inspector (S10).

`Hide prices setting` comes from `add-hide-prices`, and `redo-desk-layouts` modifies other requirements of the same two specs; both are not archived yet. This change archives after them, in that order.

## How it is checked

Headless snaps of the author's real logs at 1400x900 and 960x900, light and dark, before and after, in `~/tokprof/plans/design-review-2026-12-01/spec-fixes/`, made with the review's `snap.sh` and `capture.sh` and looked at by eye. The numbers to compare, from the review:

- D2: the date shows once on Day (it showed three times in `day-busy-1400-light`).
- W4: the avoidable tile's change is one line, and the middle row of Week's tiles is as tall as the other two.
- M1: the key number tiles are at most 3 lines each; they were 150 points high with 5 lines in Month and 4 in Quarter and Year.
- M10: Month of November 2026 has no band title; Month of December 2026 reads `December 2026 so far`.
- Y1: no box over the grid at 1400 or 960 (it covered three rows at 960).
- Y4: the pill reads `Agent hours`.
- Y5: in `year-day`, the tooltip covers no month bar and not `Kept by the store`.
- S8, S9: at 960 the toolbar shows `Agent: any ▾` and every item ends inside the window, also with `Waiting order` on (`Waiting first` ended at x = 1008).
- S10: at 960 the table is 960 points wide with every column but `Model`, and the title gets more than 95 points.
- ST4: the switches are seen in the settings panel without a scroll, at 1400x900.
- S12: no `none` in the Sessions table.

## Out of scope

- Every other flaw of the review, and the other parts of S12 (the pill `Waiting first` and the note).
- `tokprof ui`, the CLI's output and the goldens.
- Quarter's and Year's band titles (choice 6), and the pills between 1,100 and 1,240 points (choice 7).

## Impact

- Code: `crates/tokprof-desk` only: `day.rs` and `details.rs` (D2), `week.rs` (W4), `reports.rs` and `deltas.rs` (M1, M10), `year.rs` (Y1, Y4, Y5), `sessions.rs` (S8, S9, S10), `view.rs` (S12), `settings.rs` (ST4), and their tests.
- No change to the day store, the parse or the costs; parse time is not touched.
