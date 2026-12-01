# Design

## Context

See proposal.md for why. The four layouts live in `crates/tokprof-desk`:

- The bar: `view.rs`, `bar` and `filter_field`. The field is `.w(210).shrink().min_w(150)`, so at 960 the row is wider than the window and the last item leaves it. The bar's padding is 16 at the left and 14 at the right. Week already drops its summary when short of room.
- Spend: `inspector.rs`, `spend_tab` returns the `Spend` box and the `By chain` box, stacked by the pane. `ROOM` already holds the pane's inner width. `By chain` takes `x.chains` in its stored order (by name).
- Projects: `sessions.rs`, `project_row`. The `Title` cell is the text `409 sessions`, then a bar that grows, then the share, so the bar starts where the text ends.
- Key help: `keys.rs`. `CARD_W = 860`, two fixed columns with a split index `LEFT`, rows of a fixed 22 points with `.single_line().truncate()`, and a card height capped at the window less 80.

The design depends on no log field and no agent version: it changes layout only. Parse time of the log corpus does not change; the work is a few more measurements of text per frame.

## Goals / Non-Goals

**Goals:** the four layouts of the proposal, each checked in headless snaps at 1400x900 and 960x900, light and dark.

**Non-Goals:** a shared page margin, new colors, new content (no `By model` card), a layout rule shared by Work, Waits and Context.

## Decisions

1. **The bar gives way in steps, computed before layout.** The bar measures what its items need with `pal::text_w` and the known widths of its buttons, against the window's width. Step 1: Day's name takes its short form (`Mon 30 Nov`, the form the lanes' caption already uses). Step 2: the summary (Week's, Month's, Quarter's, Year's extent, Sessions' `since … · n sessions`) goes. Step 3: the filter folds to a 28-point icon button with a `/` keycap. Alternative: let the layout engine shrink items. Rejected: shrinking cuts text in the middle of a name and gives no order.
2. **The open folded filter is an overlay of the bar, not a new row.** While it is open it covers the bar from the right of the `Sessions` button to the right padding, so the window's height and the lanes do not move. It folds on ⏎ or a click outside; esc clears it, as now. Alternative: a second bar row. Rejected: the lanes would jump down.
3. **The status takes the summary's slot.** The status is short-lived and the summary is the first thing to go, so they share one slot in a narrow bar.
4. **Spend uses a row of two top-aligned columns when `ROOM` ≥ 1,200 − pane padding.** Each column is `max_w(680)` and `items_start`, so each card keeps its own height. With one chain, the `Spend` card alone gets `max_w(680)`. `By chain` sorts by its value (dollars, or tokens without a price) before it builds its rows.
5. **Project rows use the columns' own x positions.** The row reads the left edge of `Title` and the right edge of the column before `Cost` from the same column layout the header uses, so the bar's span follows the columns that `Table columns` leaves out at 960. The count sits in a fixed right-aligned width of the widest count (`409 sessions`) measured once per frame; the share in a fixed 96-point slot at the end. The bar's track is drawn in `p.row_line`; a fill under 2 points is drawn 2 points wide.
6. **Faint headers use the third ink**, only in Projects with no project open. They keep their click target.
7. **Session rows under a project** pass a flag to the session row: the `Project` cell draws nothing, and the dot cell gets 16 points of left padding taken from `Project`'s width.
8. **The key help packs groups into columns at frame time.** Column count: 3 when the window is ≥ 1,200 wide, else 2. Card width: `min(window − 48, 1240)`; column width follows. Each group's height is computed from its wrapped rows (`pal::text_w` of the description against the description column), and groups go in the order of the open screen into the shortest column. The order is a fixed list per screen (proposal, decision 10). The key column of each group is the widest row of keycaps plus 12. `⌘1 … ⌘5` becomes one row of two keycaps with a `…` between them. Rows lose their fixed 22-point height: a row is as tall as its wrapped text, at least 22. Alternative: one fixed key column per card column, as now. Rejected: one wide row (`Home End PgUp PgDn`) pushes every description of the column right.
9. **The card's height is `window − 48`**, and the body scrolls only when the packed columns are taller than the body's room; the `↑ ↓ scroll` hint shows only then.

## Risks / Trade-offs

- [The key help still scrolls at 1400x900: about 1,000 points of groups in three columns against about 750 of body] → the scenario only asks that it scroll when needed; the snaps record the real height. Shorter rows (20 points) are a follow-up if the author wants no scroll.
- [Text measurement with `pal::text_w` differs from the drawn width by a point or two] → the steps of the bar keep 8 points of slack; the check is the element tree of the snaps at 960.
- [The other worker edits `sessions.rs` now] → apply this change after that work lands, and rebase the project row on it.
- [The folded filter hides what is typed when it folds] → the accent tint and the tooltip say a filter is set.

## Migration Plan

None. Layout only; no stored state changes.
