## User decisions (2026-12-02)

1. Rule: each request's cost goes to the day of its timestamp (unchanged).
2. Sessions, grouped by day: a row under every day the session has requests.
3. `Cost` on a day row = that day's amount. The whole-life amount goes in the note after the title. Requests, Avoidable and Cold on a day row are that day's numbers too.
4. A day of last activity with no request: yes, a row with `—` amounts and the note `after day n`.
5. All other picks as written in proposal.md (1–15).

## 1. Per-day record of the store

- [x] 1.1 Grow the per-day spend by main session into a record of dollars, requests, avoidable dollars and cold returns per day, by every entry's nights; keep the headers' dollars as they are. Unit tests next to it: a session over two days splits its amounts, and the sum over sessions of a date is the date's calendar cell.
- [x] 1.2 Give each main session its ordered days with requests, for `day <k> of <n>` and `after day <n>`. Unit test: a 3-day session, and a session whose last activity has no request.

## 2. Sessions rows

- [x] 2.1 In time order, newest first, lay out a row per (session, day) under the headers, with that day's `Requests`, `Cost`, `Avoidable` and `Cold`, and `Last` as the last request of that day; one row per session while the store is filled. Desk tests: the rows of a day add up to its header; the two-day session; the store being filled.
- [x] 2.2 The dim note `day <k> of <n> · <cost> in all` after the title, and `after day <n> · …`; masked and blurred while prices are hidden. Desk tests for the note, and for the mask.
- [x] 2.3 `This week` leaves out the rows before Monday. Desk test.
- [x] 2.4 Footer: in time order, the sums of the rows; sessions counted once. Desk test against the headers.
- [x] 2.5 `Duration` from the first request to the last request. Desk test with a timed record after the last request.

## 3. Selection, keys and the inspector

- [x] 3.1 Selection keeps (session, day); the other rows of the selected session get the faint mark; ↑/↓, PgUp/PgDn, Home/End move row by row. Desk tests.
- [x] 3.2 ⏎, a double click and `Open in Day` open the row's day. Desk test on a row of an earlier day.
- [x] 3.3 The inspector line `that day <amount> of <cost> · day <k> of <n>`, masked when prices are hidden. Desk test.

## 4. Day's Top sessions

- [x] 4.1 The same note on a Top session with more than one day. Desk test, with prices hidden too.

## 5. Checks

- [x] 5.1 `cargo fmt --all`, `cargo test --workspace`, `cargo clippy --workspace --all-targets -- -D warnings` at the root; `cargo fmt`, `cargo test`, `cargo clippy --all-targets -- -D warnings` in `crates/tokprof-desk`.
- [x] 5.2 On the real logs, with the app built by `./bundle.sh`: today's and 28 Nov's rows add up to their headers to the cent; the headers of 20 and 21 Nov still read $623.93 and $1,068.36; the 12-day session has 12 rows that add up to its cost; its `Duration` and the session with a record after its last request read the X-ray's span. Record the numbers in this task.
  - 2026-12-02, snaps and trees in ~/tokprof/plans/split-sessions-2026-12-02: today header $351.38 = rows $351.38; 28 Nov header $1,049.27 = rows $1,049.27, the 12-day session's row $900 with `day 8 of 12 · $4,234 in all`, and Day's Spend card of 28 Nov $1,049; 23 Nov header $677.73 = rows, with the 7–9 Nov session's row `—` and `after day 3 · $65.23 in all`, Duration 1.8d; 20 and 21 Nov headers $623.93 and $1,068.36 = rows; the footer $38,831.09 against the sum of the 112 headers $38,831.10 (the $0.02 of 4 deleted logs no row lists); 1,594 sessions listed.
- [x] 5.3 Update README.md where it describes the Sessions screen.
