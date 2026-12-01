# Tasks

All checks run on the author's real logs. "Done" means the snap or the test was looked at on that case; otherwise the task says "not checked" and why. Snaps go to a new folder, for example `~/tokprof/plans/redo-desk-layouts/`, made with the review's `capture.sh` (pointed at the new binary) and measured with its `tree.py`. Every snap set is 1400x900 and 960x900, light and dark, looked at by eye.

## 1. Before you start

- [ ] 1.1 Wait until the other work on `crates/tokprof-desk` (`sessions.rs`, `masked.rs`) has landed on main, then start from it. Check: `git log` shows that work, and `cargo test` in `crates/tokprof-desk` passes before any edit.

## 2. The bar at a narrow width

- [ ] 2.1 In `view.rs`, measure the bar's items against the window's width and give way in the order of Day controls: Day's short name, then the summary, then the filter folds to an icon with `/`. Check: unit tests next to the bar's code for Day, Sessions, Week, Month, Quarter and Year at 960 and 1400, that the last item ends at or before width − 14, with and without a filter set.
- [ ] 2.2 Open the folded filter over the bar on a click or `/`; fold it on ⏎ or a click outside; esc clears it as now; tint the icon and set the tooltip `Filter: <text>` while a filter is set. Check: unit tests of the keys, and a snap with the filter typed at 960 (`day-filter-empty-960-light` of the review).
- [ ] 2.3 Let the status message take the summary's slot in a narrow bar. Check: a unit test of the slot.
- [ ] 2.4 Snaps of Day, Week, Month, Quarter, Year and Sessions at 1400x900 and 960x900, light and dark. Check by eye and with `tree.py lint`: nothing past the window; record the filter's right edge on each (it was 1008, 966 and 963 at 960 in Day, Week and Month).

## 3. Day → Spend

- [ ] 3.1 In `inspector.rs`, sort `By chain` by its value, largest first. Check: a unit test with three chains in name order.
- [ ] 3.2 Put `Spend` and `By chain` side by side, top-aligned, each at most 680 points, when the pane is 1,200 points wide or wider; stack them under it; a single `Spend` card is at most 680 too. Check: unit tests of the layout at 1400 and 960 widths and with one chain.
- [ ] 3.3 Snaps `--tab spend` at 1400x900 and 960x900, light and dark. Check by eye; record the two cards' widths at 1400 (it was one card of 1,364).

## 4. Sessions → Projects

- [ ] 4.1 In `sessions.rs`, lay out the project row: the count right-aligned in a fixed width, the bar from one x through the shown columns from `Title` to the one before `Cost`, the share in a 96-point slot at its end, a bar at least 2 points on a track in the row line color. Check: unit tests that the bars of three projects start at one x at 1400 and at 960, and that a 0.1% project's bar is 2 points.
- [ ] 4.2 Draw the headers `Started`, `Duration`, `Requests`, `Next` and `Model` faint while no project is open; keep their clicks. Check: a unit test of the header's colors folded and unfolded, and a test that a click still sorts.
- [ ] 4.3 Under an open project, leave the `Project` cell blank and indent the dot by 16 points. Check: a unit test on the tree of an open project.
- [ ] 4.4 Snaps `--scene sessions-projects`, folded and unfolded (the review's `scripts/unfold.json`), at 1400x900 and 960x900, light and dark, and with `--hide-prices` at 1400 light. Check by eye; record the bars' start x (it was 515 to 548 at 1400).

## 5. Key help

- [ ] 5.1 In `keys.rs`, size the card from the window (24 points from each edge, at most 1,240 wide), use three columns from 1,200 points and two under, and pack the groups into the shortest column in the order of the open screen. Check: unit tests of the card's size at 1400x900 and 960x900 and of the group order in Day, Sessions, Week, Quarter and Year.
- [ ] 5.2 Wrap descriptions, size each group's key column to its widest keycap row plus 12, and show `⌘1 … ⌘5` as a range. Check: a unit test that no description of any group is cut at either width, and that every description starts 12 points or more right of its group's widest keycaps.
- [ ] 5.3 Scroll the body only when the groups are taller than its room, and show `↑ ↓ scroll` only then. Check: a unit test at 1400x2600, where it does not scroll, and at 960x640, where it does.
- [ ] 5.4 Snaps `--scene keys` at 1400x900 and 960x900, light and dark, and at 1400x2600 light. Check by eye; record the count of descriptions that end in `…` (it was about 20) and the card's size (it was 860 wide and about 600 high).
- [ ] 5.5 Fix the spec's list of groups if the code's groups differ from `Anywhere` … `Year` with `Requests`. Check: `openspec validate --all --strict`.

## 6. Finish

- [ ] 6.1 In `crates/tokprof-desk`: `cargo fmt && cargo test && cargo clippy --all-targets -- -D warnings`. Check: all pass.
- [ ] 6.2 At the root: `cargo fmt --all`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings`. Check: all pass (the root does not build the window, so this shows nothing else broke).
- [ ] 6.3 Update README.md where it describes the bar's filter, the Spend tab, Projects or the key help. Check: the README's text matches the new snaps.
- [ ] 6.4 Rebuild the app the author runs: `./bundle.sh && ditto target/aarch64-apple-darwin/bundle/tokprof.app ~/Applications/tokprof.app`. Check: the installed app opens and shows the new bar at 960.
- [ ] 6.5 Record the before and after numbers of 2.4, 3.3, 4.4 and 5.4 in a short note beside the snaps, with the snap names.

## Workflow follow-up

- Archive `add-hide-prices` before this change: the narrow bar keeps its eye button.
- Archive this change with `/opsx:archive`, then run `openspec validate --all --strict`.
