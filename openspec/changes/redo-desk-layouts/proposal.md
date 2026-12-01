# Proposal

## Why

The design review of 1 December 2026 (`~/tokprof/plans/design-review-2026-12-01/review.md`) gave four screens of the window the verdict "redo the layout". At 960 points the bar's filter leaves the window. The Spend tab stretches its rows over 1,364 points and leaves 60% of the pane blank. The Projects table opens on empty headers and bars that start at a different place in each row. The key help cuts about 20 of its 110 descriptions and scrolls in 600 points while the window has room. The author agreed in advance to redo the layouts the designer did not like, on the designer's mockups.

## What Changes

- **The bar at a narrow width** (review B1). When the bar's items do not fit, they give way in one order: the day's name takes its short form (`Mon 30 Nov`), then the period's summary text goes, then the filter folds to a search icon. A click on the icon, or `/`, opens the filter over the bar at its full width. Every item of the bar ends inside the window on every screen, down to 960 points.
- **Day → Spend** (review SP1, SP2). From a pane of 1,200 points the tab has two columns: the `Spend` card at the left and `By chain` at the right, each at most 680 points wide. Under 1,200 the cards stack, as now. `By chain` lists the largest chain first.
- **Sessions → Projects** (review SPJ1 to SPJ4). A project's row is a group header in the table's columns: the count is a right-aligned number at one place, the bar starts at one place in every row and runs through the columns from `Title` to the column before `Cost`, on one scale, with the share at its end. With every project folded, the headers that have nothing under them are faint. The session rows under an open project leave `Project` blank and indent the agent's dot by 16 points. A bar is never shorter than 2 points.
- **Key help** (review K1 to K3). The card is as tall as the window less 48 points and wide enough for three columns of groups from a window of 1,200 points, two under it. A description wraps and is never cut. The key column of a group is as wide as its widest keys plus 12 points, and `⌘1 … ⌘5` is one range. `Anywhere` comes first, then the groups of the screen that is open, then the rest.

The views are `tokprof-desk` in Day (the bar, the `Spend` tab), in Week, Month, Quarter and Year (the bar), in Sessions with `Projects` on, and the key help (`?`). The `tokprof ui` terminal view does not change.

## Decisions to confirm

1. The filter, once folded, shows a search icon with `/` on it; while a filter is set the icon is tinted with the accent and its tooltip names the filter.
2. While the filter is being typed in a folded bar, it covers the bar from the right of the `Sessions` button to the right edge; ⏎ or a click elsewhere folds it back, and esc clears it as now.
3. Week, Month, Quarter and Year keep their period's full name (`26 Oct – 1 Nov 2026`, `November 2026`); only Day's name has a short form.
4. The status message, while it shows, takes the place of the summary text in a narrow bar and is cut at its end when it does not fit.
5. The Spend tab does not get the mockup's `By model` card: the X-ray holds no dollars per model, so it would be new content, not layout. The right column holds `By chain` only; with one chain the `Spend` card stands alone at 680 points.
6. Work, Waits and Context keep their stretched rows in this change, though the review says the same rule would fix them (WK1). A follow-up can apply it.
7. In a project's row the share reads `44% of spend` right-aligned at the end of the bar, in a fixed width of 96 points.
8. The faint headers are `Started`, `Duration`, `Requests`, `Next` and `Model`, drawn in the third ink while no project is open. They stay clickable for sorting.
9. The key help card is at most 1,240 points wide and keeps 24 points from each window edge; each column is at least 360 points wide.
10. "The groups of the screen that is open" are: Day: `Lanes`, `The day`, `Inspector`, `Requests`, `Flame`; Sessions: `Sessions`, `Inspector`; Week: `Week`; Month and Quarter: `Month and Quarter`; Year: `Year`. The other groups keep today's order.
11. Groups are laid into the columns in that order, top to bottom, a group never split, each into the shortest column so far.
12. The key help still scrolls when its groups do not fit (12 groups and 110 rows need about 1,000 points in three columns), but only then.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `desk-window`: Day controls (the order in which the bar's items give way), Week in the bar (its narrow scenario: the filter folds instead of keeping its width), Other tabs (the Spend tab's columns and the order of `By chain`), Key help (the layout, wrapping, the order of groups; also names the `Requests` group the spec left out).
- `desk-sessions`: Project rows (the group header, the bar's place and scale, faint headers, the session rows under a project).

## How it is checked

Headless snaps of the author's real logs, made with the review's `capture.sh` at 1400x900 and 960x900, light and dark, and looked at by eye. The review's `tree.py` measures them against these numbers from the review:

- The bar: the filter ends at x = 1008, 966 and 963 in a 960 window (Day, Week, Month). After: every item of the bar ends at or before x = 946, inside the bar's right padding of 14 points, on every screen.
- Spend at 1400: one card 1,364 points wide. After: two cards, each at most 680 points.
- Projects at 1400: the bars start between x = 515 and 548. After: every bar starts at the same x.
- Key help at 1400: about 20 descriptions end in `…`, the card is 860 points wide and about 600 high. After: no description ends in `…` at 1400 or 960, and the card is 852 points high in a 900 window.

## Out of scope

- The other flaws of the review: the shared page margin (G1), the gray text (G6), the date and number formats (G7), the bar colors (G8), the accent roles (G9), and every flaw of the screens with the verdict "polish".
- Work, Waits and Context (decision 6), and a `By model` card (decision 5).
- `tokprof ui` in the terminal, and the Sessions screen outside `Projects`.
- The placeholder text of the filter (B2), which differs between Day and the periods.

## Impact

- Code: `crates/tokprof-desk` only: `view.rs` (the bar and the filter field), `inspector.rs` (the Spend tab), `sessions.rs` (the project row and the session rows under it), `keys.rs` (the key help). Another change edits `sessions.rs` and `masked.rs` now; the apply waits for it or rebases on it.
- The order of archives: `add-hide-prices` adds the bar's eye button, which the narrow bar keeps; archive it first.
- No change to log reading, costs or parse time.
