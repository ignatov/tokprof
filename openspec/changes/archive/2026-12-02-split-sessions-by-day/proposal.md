## Why

In Sessions, in time order, a session sits under one day, the day of its last activity, and its `Cost` cell is its whole-life cost. The day header counts that day's spend by request time. So a header and its rows do not agree. On the author's logs on 2026-12-02: the header of `Today` read $324, but its 8 rows cost $4,911 in all. The header of 28 Nov read $1,049, but its rows cost $22.89, because a 12-day session put its $900 of that day under `Today`.

The author decided (2026-12-02):
1. Keep the rule that each request's cost goes to the day of its time. The day store and every period total stay as they are.
2. In Sessions grouped by day, a session shows a row under every day on which it has requests, with that day's amount and its whole-life cost. The rows of a day then add up to its header. Accepted risk: a long session shows many times, and the list gets longer.

## What Changes

- Sessions in time order: a session has a row under each day with its requests (and under the day of its last activity if it has none there). The row's money columns are that day's. A session with more than one day says so after its title: `day 3 of 12 · $4,229 in all`.
- The rows of a day add up to its header, and the header is still Day's Spend card of that date.
- `Last` on a day's row is the session's last request of that day; the rows of a day go newest first by it.
- The footer, in time order, sums the rows: the spend of the days shown. It still counts each session once.
- Sorted by any other column, and in `Projects`, each session has one row with its whole-life values, as now.
- Each row is a stop for the keys and the mouse. Selecting a row selects its session, and the inspector shows the whole session, with a line for that day. `Open in Day` opens the day of the row.
- `Duration` reads from the first request to the last request, as session-xray's span. Today it runs to the last timed record, which can be a record without a request (16.2 days against 1.8 days on one session of the author).
- Day's `Top sessions of the day` marks a session with more than one day: `day 12 of 12 · $4,229 in all`.
- Hidden prices mask and blur every new amount.

## Decisions to confirm

Confirmed by the author on 2026-12-02: every pick below, as written.

Each line: my pick, then the other options.

1. What a day's row shows in `Cost`: that day's amount; the whole-life amount is in the note after the title. Other: both in `Cost` (`$900 / $4,229`); a new `In all` column.
2. Which amount is sorted and summed: in time order the footer sums the day amounts, so it equals the sum of the headers; sorted by `Cost` the one list sorts and sums whole-life costs. Other: the footer sums whole-life costs in time order too, as now.
3. `Requests`, `Avoidable` and `Cold` on a day's row: that day's, as `Cost`. Other: only `Cost` is per day, the rest stays whole-life.
4. Marking the other days: every row of a session with more than one day has `day <k> of <n> · <whole-life cost> in all` after the title, `<n>` the days with its requests. Other: mark only the rows that are not the last day; no mark.
5. A day with no request: the session also has a row under the day of its last activity when it made no request that day, with `—` money and the note `after day <n> · <whole-life cost> in all`. Other: only days with requests get rows.
6. One list and `Projects`: they keep one row per session with whole-life values. Other: per-day rows everywhere.
7. Nights of the day rows (mismatch 2): the nights of all entries, as the headers, Day and the calendar with no filter use; so a row is its session's share of the header and of Day's Top sessions. Other: the session's own nights, as the calendar, Week, Month and Year use with `--session`; then rows would not add up to the header. The `--session` views stay as they are (out of scope).
8. `Duration` (mismatch 3): from the first request to the last request, the whole session on every row; `Started` stays the first request, else the first timed record. Other: the day's span on each row; keep the last timed record as the end.
9. `This week`: it keeps the rows of days from Monday on, so the footer is the week's spend. Other: it keeps sessions, and shows all their days, older ones too.
10. Selection: the clicked row is selected; the other rows of the same session get a faint mark. ↑ and ↓ move row by row, also within one session. Other: no mark; ↓ skips the other rows of the same session.
11. `Open in Day` and ⏎: open the day of the selected row. Other: always the day of the last activity, as now.
12. The inspector: the whole session's Summary, as now, plus a line `that day $900 of $4,229 · day 12 of 12`. Other: no new line.
13. Day's Top sessions: the note `day 12 of 12 · $4,229 in all` after the title, dim, for a session with more than one day. Other: no note.
14. While the day store is being filled: one row per session under the day of its last activity with its whole-life cost, as now, until the store is filled. Other: show `…` rows.
15. Hidden prices: each new amount (the day's money, `in all`, the inspector's line) is masked and blurred as the others.

## Capabilities

### New Capabilities

None.

### Modified Capabilities

- `desk-sessions`: Day groups, Values of the columns, Times in the table, Sort by a column, Footer, Projects mode, Sessions inspector, Opening a session in Day and Keys in Sessions change; new requirements say what a day's row is and how it is selected.
- `desk-window`: Top sessions of the day marks a session with more than one day.

## Check on the real logs

- Today (2026-12-02) and 28 Nov: the rows of each day add up to the header, to the cent. Before: $324 against $4,911, and $1,049 against $22.89.
- 20 Nov and 21 Nov: the header still reads Day's Spend card ($623.93 and $1,068.36 after the fix of 2026-12-02).
- The 12-day session: 12 rows, whose day amounts add up to its whole-life cost.
- The row count: on the store of 2026-12-02, the last 30 days have 695 sessions with requests and 791 day rows (65 sessions span more than one day, the longest 12 days); all time has 1,444 sessions and 1,731 rows.
- The session with a record after its last request: `Duration` reads 1.8 days, as the X-ray's span.

## Out of scope

- The day store, the calendar, Week, Month, Quarter, Year and every period total.
- The nights of the views with `--session` (mismatch 2 on their side).
- The terminal `tokprof ui` and `tokprof sessions`.

## Impact

- `crates/tokprof-desk`: the Sessions table, its layout, footer, keys, inspector, and Day's Top sessions.
- `crates/tokprof-core`: the day store's per-day amounts by session gain requests, avoidable dollars and cold returns per day (read from the store's minutes; no new log reading).
