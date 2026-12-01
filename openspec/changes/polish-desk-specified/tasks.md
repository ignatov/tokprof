# Tasks

All checks run on the author's real logs. "Done" means the snap or the test was looked at on that case; otherwise the task says "not checked" and why. Snaps go to `~/tokprof/plans/design-review-2026-12-01/spec-fixes/`, made with its `snap.sh` (before: the binary of 3b71f97; after: the binary of this change), at 1400x900 and 960x900, light and dark, each looked at by eye.

## 1. Day (D2)

- [ ] 1.1 In `day.rs`, drop the day's name from the lanes' caption; a day with no action has an empty caption. In `details.rs`, drop the date from the day summary's head. Check: the tests in `details_tests.rs` expect `09:00 to …` and `… to now, …` without a name, and no `day-date`.
- [ ] 1.2 Snaps `day-busy`: the date shows once, in the bar; with `--hide-prices` the caption's dollars are blurred.

## 2. Week (W4)

- [ ] 2.1 In `week.rs`, write the avoidable tile's share change as `↓ 5.3 pt`. Check: a unit test of the tile's line.
- [ ] 2.2 Snaps `week`: the avoidable tile's change is one line, and the tiles' rows are even.

## 3. Key numbers and Month's title (M1, M10)

- [ ] 3.1 In `deltas.rs` and `reports.rs`, keep one change line (the dollars) under the avoidable tile, and give the tile a tooltip `share of spend ↓ 1.2 pt` / `cold returns ↑ 16 (+18%)`. Check: a unit test of the lines and the tooltip, with and without a comparison.
- [ ] 3.2 In `reports.rs`, draw Month's band title only for the current month or with a filter. Check: `period_tests.rs` expects no `rep-title` for a complete month without a filter, `November 2026 so far` for the current one, and the title with a filter.
- [ ] 3.3 Snaps `month`, `month-now`, `quarter` and `year`: every tile has at most three lines under its name; November has no title, December reads `December 2026 so far`.

## 4. Year (Y1, Y4, Y5)

- [ ] 4.1 In `year.rs`, remove the quiet box over the days without logs. Check: `year_tests.rs` expects no `year-quiet`, and `year-months-nologs` still reads `no logs from January to …`.
- [ ] 4.2 Name the agent metric's pill `Agent hours`. Check: a unit test reads the pill's label.
- [ ] 4.3 Anchor the day's tooltip above the square for Thursday to Sunday and under it for Monday to Wednesday, kept inside the card. Check: a unit test of the tooltip's rect against the square's and the card's, for both halves.
- [ ] 4.4 Snaps `year` and `year-day`: no box over the grid, the pill `Agent hours`, the tooltip clear of the month bars and `Kept by the store`.

## 5. Sessions (S8, S9, S10, S12)

- [ ] 5.1 In `sessions.rs`, under 1,100 points draw one `Agent: any ▾` picker in place of the agent pills; picking sets one agent, `any` clears; two agents on read `claude +1`. Check: unit tests at 960 and 1400.
- [ ] 5.2 Let the toolbar wrap to a second line when its items do not fit. Check: a unit test at 960 with `Waiting order` on, that every toolbar item ends inside the window.
- [ ] 5.3 Under 1,100 points close the inspector when Sessions shows, and draw it over the table's right part when a row is clicked, the table fitted to the full width. Check: `sessions_tests.rs` at 960 (no inspector on entry, a click opens it over the table, the table 960 wide, only `Model` left out).
- [ ] 5.4 In `view.rs`, draw `—` in the third ink for a `Next` cell without requests. Check: a unit test of the cell.
- [ ] 5.5 Snaps `sessions` and `sessions-waiting`: agent picker at 960, no item past the window, no inspector at 960 on entry, no `none` in the table.

## 6. Settings (ST4)

- [ ] 6.1 In `settings.rs`, put the three switches after `Appearance` and the grids after them, Tab in the same order. Check: the tests of the panel's order and keys.
- [ ] 6.2 Snaps `settings`: the switches show without a scroll at 1400x900.

## 7. Wrap up

- [ ] 7.1 In `crates/tokprof-desk`: `cargo fmt && cargo gc test && cargo gc clippy --all-targets -- -D warnings` pass. The root is not touched, so its goldens do not change.
- [ ] 7.2 README.md: update the lines that name the changed views, if any do (the README names screens, not these details; check and record).
- [ ] 7.3 `openspec validate --all --strict` passes, and a simulated archive of `add-hide-prices`, `redo-desk-layouts` and this change, in that order, in a copy of the repo, passes it too.
- [ ] 7.4 Bundle and install the app: `./bundle.sh && ditto target/aarch64-apple-darwin/bundle/tokprof.app ~/Applications/tokprof.app`.

## Workflow follow-up

- Archive after `add-hide-prices` and `redo-desk-layouts`.
