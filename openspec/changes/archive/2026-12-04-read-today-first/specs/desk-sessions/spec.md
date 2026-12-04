## MODIFIED Requirements

### Requirement: Day groups
In time order, newest first, the table SHALL put the rows (see Rows of a day) under a header row per day, as Day's days run (work-rhythm, Start of the day), by the nights of every store entry. The header names the day (`Today`, `Yesterday`, the weekday, the date), its row count, and that day's spend in the day store of the sessions the filters keep. With no filter, it is Day's Spend card of that date. Sorted any other way, it is one list without headers. A header's click shows that day in Day.

#### Scenario: Time order
- **WHEN** the table is in time order, yesterday holds 52 rows, and Day's Spend card of yesterday reads $818
- **THEN** a header row reads `Yesterday` and `52 sessions · $818 spent`, and the 52 rows follow it, their `Cost` cells adding up to $818

#### Scenario: A header is the sum of its rows
- **WHEN** a session spent $90 on Monday and $28 today, and was last active today
- **THEN** today's header counts its row of $28, and Monday's header its row of $90

#### Scenario: The same number as Day and Week
- **WHEN** the table shows the header of Tue 3 Nov 2026 and no filter is set
- **THEN** it reads `$675 spent`, as Day's Spend card of that date and Tuesday's row of Week on 2–8 Nov 2026 read

#### Scenario: A header is not the sum of its rows
- **WHEN** the day store is being filled, and a session spent $90 on Monday and $28 today
- **THEN** its one row sits under `Today` and reads `$118`, its whole-life cost, while the headers read `…`, but for `Today`'s once today's logs are in the store; once the store is filled, it has its two rows and each header is the sum of its rows

#### Scenario: The nights of every entry
- **WHEN** a session's own actions would start Thursday at 07:40, and the actions of every session start it at 04:21
- **THEN** its rows split its spend at 04:21, as the headers and Day's Spend card do

#### Scenario: A project picked
- **WHEN** the picker reads `~/src/zebrafish`, and its sessions spent $212 on Tue 10 Nov, $40 of it in a session last active today
- **THEN** the header of Tue 10 Nov reads `$212 spent`, the $40 included in that session's row under it, and counts only the zebrafish rows under it

#### Scenario: Quick filters and the bar's filter
- **WHEN** `Warm` and `codex` are on, or the bar's filter is set
- **THEN** each header reads that day's spend of the sessions the filters keep, by their session, project and agent in the store, and changes when a session goes cold and leaves the set

#### Scenario: This week
- **WHEN** `This week` is on, and a session last active today also spent on the Friday before
- **THEN** it has its rows from Monday on and no row under that Friday

#### Scenario: A title match
- **WHEN** the bar's filter is `python` and it keeps 2 sessions by their titles only
- **THEN** the headers count the store's spend of those 2 sessions' ids, their subagents included

#### Scenario: Last active at 02:00
- **WHEN** a session made its last request at 02:00 on Thu 12 Nov, before the night's middle that starts that day at 04:21
- **THEN** its row is under the header of Wed 11 Nov and reads `02:00`, Wednesday's header counts it and its spend before 04:21, and `Open in Day` shows Wed 11 Nov

#### Scenario: The store being filled
- **WHEN** the day store is being filled
- **THEN** each header gives its count and reads `…` for the day's spend until the store is filled, except `Today`'s, which reads its spend once today's logs are in the store (desk-window, Day summary computation), and the rows go by the local date of their last activity five hours earlier, as desk-window's The selected session's day finds a day

#### Scenario: Sorted by cost
- **WHEN** the user sorts the table by `Cost`
- **THEN** no header row shows, and each `Last` cell carries its day

#### Scenario: Opening a day
- **WHEN** the user clicks the header of Tue 10 Nov
- **THEN** the window shows Day with the lanes of 2026-11-10 and no session selected
