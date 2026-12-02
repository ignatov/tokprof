## Context

See proposal.md, Why. Today the Sessions table is a list of slots: day headers and one row per listed session (`crates/tokprof-desk/src/sessions.rs`, `layout`). In time order a row goes under the day of the session's last activity, and its cells come from the session's glance (whole-life cost, requests, avoidable dollars, cold returns). The headers read the day store through its per-day spend by main session, with the nights of every entry. The day store already keeps, per log, the minutes with their requests, dollars and avoidable dollars, and the times of the cold returns. So every per-day number of this change is in the store; no log is read again.

## Goals / Non-Goals

**Goals:**
- A row per (session, day) in time order, whose amounts add up to the header.
- The same nights for headers, rows and Day's Top sessions.

**Non-Goals:**
- No change to how the store is filled, to its file or its format.
- No change to the waiting order, Projects, or the one list: they keep one row per session.

## Decisions

1. **Per-day amounts come from the store.** The per-day spend by main session grows into a per-day record by main session: dollars, requests, avoidable dollars and cold returns, all by the rule of every entry's nights. The headers keep reading its dollars, so they do not change. Other: read per-day amounts from the logs at costing time; rejected, it reads the logs again and could find other nights.
2. **A slot names a row and a day.** In time order, the row slot carries the date. The selection keeps (session, date). Other slots (one list, Projects, waiting order) carry no date, and their cells stay the glance's.
3. **The session's days are found once per store.** The days of each main session with requests, in order, are built with the per-day record; `day <k> of <n>` is the place of the date in that list. A day without requests but with the last activity gets the `after day <n>` note.
4. **Duration from requests.** The glance's start is the first request; the end becomes the last request, which the glance already reads for the X-ray's span. Sessions without a request keep the first and last timed records.
5. **This week clips days.** With `This week` on, rows of dates before Monday's date are left out; the session still counts once in the footer.
6. **Top sessions reuse the note.** Day's Top sessions read the same per-day record for `<k>`, `<n>` and the whole-life cost (the glance's cost, else the sum of the record over days).

Log fields: none new. The numbers come from the request records every source already gives (session-logs); no agent version is involved.

## Risks / Trade-offs

- [The list gets longer: on the author's store, 791 rows for 695 sessions in 30 days, 1,731 for 1,444 in all] → The table already draws only the rows on screen; the layout grows by the same share.
- [A session's rows are far apart, and the user may lose it] → The faint mark on the other rows of the selected session; the inspector line names the day.
- [The whole-life cost in the note and the glance's cost can differ while a log is being written] → The note reads the glance's cost when it is known, else `…`.
- [Mixed meaning of `Cost` between time order and the one list] → The footer and the scenarios say which; the note carries the whole life on per-day rows.

Parse time of the full corpus: no change, since no log is read again; the per-day record is built from the store in memory, as the per-day spend is today (well under 100 ms on the author's 4,300 logs).

## Migration Plan

None: the store's file does not change. Rollback is a revert of the desk commits.
