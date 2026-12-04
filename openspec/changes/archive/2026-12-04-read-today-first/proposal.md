## Why

The user wants to see at once, when the window starts, that today is ready: "start reading the sessions from today, then you see that all is ready". Before this change, the window read today's logs among the last:

- The costing of every session ran as one parallel loop over the list. The list is newest first, but the loop gave the first sessions of the list to one worker, one after another. So today's small sessions waited behind the largest session of today, and the other workers costed old sessions.
- The day store's refresh ran on the same pool as that costing. It waited behind it. Today's header in Sessions and Day's Spend card waited for the whole store.

## What Changes

- Sessions are costed in this order, each one started as soon as a worker is free: first the sessions active since 18:00 two days before today, the latest first; then the others, the largest logs first. This is in `tokprof ui` too.
- The day store's refresh runs on a pool of its own, so it does not wait behind the costing.
- The refresh reads first the logs written since 18:00 two days before today, then the others, each part largest first. When older logs are left to read, today's header in Sessions and Day's Spend card and top sessions of today show from the store as it is then. The other days still read `…` and `reading the logs into the store…` until the store is filled.
- The store at the end is the same, entry for entry and in the same order. No number changes.

## How it is checked

On the author's logs (1,597 sessions, 9 of them active today), with the window's start timed without a window (`TOKPROF_START_BENCH=1`), old and new run in turn on a loaded machine:

- With the store up to date: 8 of today's 9 rows are costed 0.1 to 1.5 s after the list shows, instead of 7 to 10 s. Today's store numbers show at 2.5 to 9.5 s instead of 13 to 17 s. The largest session of today (44,000 requests) takes as long as before, 10 to 30 s, as its own log is read.
- With no store on disk: today's numbers show at 1.7 to 9 s instead of 28 to 44 s; the whole store comes at 11 to 21 s instead of 28 to 44 s; every session is costed at 11 to 22 s instead of 22 to 34 s.
- Day's Spend card of today and today's header read the same amount from the early store and from the full store ($390.87).

## Out of scope

- The time to list the log folders, which is most of the store's refresh when the file system is busy.
- The other days' headers and the periods (Week, Month, Quarter, Year): they still wait for the whole store.
