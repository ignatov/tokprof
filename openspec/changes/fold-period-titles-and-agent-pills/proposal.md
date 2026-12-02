# Proposal

## Why

The design review of 2026-12-01 found two small things the polish change left. Quarter and Year still draw a band title that repeats the period name of the bar, which Month stopped doing (review item M10). And between 1,100 and 1,240 points the agent pills of the Sessions toolbar show only their dots and counts, so the user cannot tell the agents apart without hovering (review item S8).

## What Changes

- Quarter and Year draw the band title only when it adds something to the bar, as Month does: for the current period (`Q4 2026 so far`, `2026 so far`) or with a filter (`Q3 2026 · zebrafish`). A complete quarter or year without a filter has no title. The note of what the period compares with keeps its place at the right.
- The Sessions toolbar folds the agent pills into the `Agent: any ▾` picker under 1,240 points instead of under 1,100. A pill always shows its agent's name; no pill shows only a dot and a count.
- The inspector of Sessions still starts closed and opens over the table under 1,100 points; that width does not change.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `desk-window`: Month and quarter periods: the rule for the band title covers Quarter and Year, not Month only.
- `desk-sessions`: Quick filters: the agent pills fold into the picker under 1,240 points.

## Impact

- Code: `crates/tokprof-desk` only: `reports.rs` (the band title), `sessions.rs` (the toolbar), and their tests.
- No change to the CLI, the log reading or the parse time.

How it is checked: snaps of the window on the author's real logs. Quarter and Year at 1400x900: the current period keeps `Q4 2026 so far` and `2026 so far`; Q3 2026 at 1400x900 has no title. Sessions at 1200x900 shows the `Agent: any` picker and no pills; at 1400x900 it shows the named pills. Unit tests in `period_tests.rs`, `year_tests.rs` and `sessions_tests.rs`.

## Out of scope

- The layouts, the hidden prices and the other polish fixes.
- The inspector's width rule and the other width rules of the window.
- The comparison note and the titles of the cards.
