## MODIFIED Requirements

### Requirement: Day controls
In Day, the bar SHALL hold the day's name with buttons to the day before and after, Today, the filter, and `Live` while the window follows the logs; the caption and the zoom are in the lanes' header. In Sessions it holds `All sessions` with the first log's date and the count of listed sessions instead; in Week, Month, Quarter and Year, the period's name, its buttons, Today, its extent and the filter. Short of room, Day's name goes short, then the summary goes, then the filter folds to an icon.

#### Scenario: Other days
- **WHEN** the user clicks the button before the day's name
- **THEN** the lanes show the day before, and Today goes back to the day of the latest action

#### Scenario: Never past the latest day
- **WHEN** the lanes show the day of the latest action and the user clicks the button after its name
- **THEN** the lanes stay on that day

#### Scenario: In Reports
- **WHEN** Month, which took Reports' place, is shown on 12 November 2026
- **THEN** the bar holds the switch, `Sessions`, `‹ November 2026 ›`, Today, `1–12 Nov so far · vs 1–12 Oct`, the filter, the status and `Live`, and no day controls

#### Scenario: In Calendar
- **WHEN** Year, which took Calendar's place, is shown on 12 Nov 2026
- **THEN** the bar holds the switch, `Sessions`, `‹ 2026 ›`, Today, `logs since 6 Aug · 99 days`, the filter, the status and `Live` (see The year in the bar)

#### Scenario: In Sessions
- **WHEN** Sessions is shown on logs that start on 3 Mar with 412 listed sessions
- **THEN** the bar reads `All sessions` and `since 3 Mar · 412 sessions`, then Today, the filter and `Live`

#### Scenario: In Week
- **WHEN** Week is shown
- **THEN** the bar holds the switch, the `Sessions` button, the week's name with its buttons, `Today`, the week's summary, the filter, the status and `Live`, and no day controls and no zoom

#### Scenario: The short day's name
- **WHEN** Day shows Monday 30 November 2026 in a window whose bar cannot hold `Monday, 30 November` and the filter field at its width of 210 points
- **THEN** the name reads `Mon 30 Nov`, with its buttons on both sides

#### Scenario: The order of giving way
- **WHEN** Month shows November 2026 in a window 960 points wide
- **THEN** `‹ November 2026 ›` keeps its full name, the period's summary is not shown, and the filter is folded to a search icon with `/` on it, the icon's right edge 14 points from the window's

#### Scenario: Nothing past the window
- **WHEN** Day, Sessions, Week, Month, Quarter or Year is shown in a window 960 points wide, with or without a filter set
- **THEN** every item of the bar ends at or before 14 points from the window's right edge

#### Scenario: Opening the folded filter
- **WHEN** the filter is folded and the user clicks its icon or presses `/`
- **THEN** the filter field opens over the bar from the right of the `Sessions` button to the bar's right padding, with the caret in it, and the items it covers come back when it folds again on ⏎ or a click outside it

#### Scenario: A filter set while folded
- **WHEN** the filter `zebra` is set and the bar folds the filter
- **THEN** the icon is tinted with the accent and its tooltip reads `Filter: zebra`

#### Scenario: The status in a narrow bar
- **WHEN** the bar has no room for the summary and a status message shows
- **THEN** the status takes the summary's place for its 6 seconds, cut at its end with `…` when it does not fit, and the filter keeps its state

### Requirement: Week in the bar
In Week, the bar SHALL hold the switch, the `Sessions` button, the week's name with buttons to the week before and after, `Today`, the week's summary, the filter (see The filter in Week), the status and `Live`, and no zoom. The name reads like `9–15 Nov 2026`, `26 Oct – 1 Nov 2026` or `28 Dec 2026 – 3 Jan 2027`. The summary reads like `Mon–Thu so far · 39 sittings`, or `82 sittings` for another week; short of room, it drops the sittings, then goes, then the filter folds, as Day controls say.

#### Scenario: The week before
- **WHEN** Week shows this week and the user clicks the button before its name
- **THEN** Week shows last week, and `Today` goes back to this week

#### Scenario: Never past this week
- **WHEN** Week shows this week and the user clicks the button after its name
- **THEN** Week stays on this week

#### Scenario: Not before the logs
- **WHEN** Week shows the week that holds the store's first day with data, and the user clicks the button before its name
- **THEN** Week stays on that week

#### Scenario: A narrow bar
- **WHEN** Week shows this week on a Thursday in a window 1100 points wide, and then 960 points wide
- **THEN** at 1100 the summary reads `Mon–Thu so far` and the filter keeps its width; at 960 the bar has no summary, the filter is folded to its icon, and the `/` keycap ends inside the window

### Requirement: Other tabs
The tabs from `Spend` to `Cache` SHALL show session-xray's blocks of those names: spend by component and by chain, work by origin and by activity, waits and slow requests, the prompts, the tool table, what the context holds and what cost most to keep, and the cache misses. `Requests` shows the request timeline, and `Tools` adds group cards and the call log (see Tools tab). A click on a tab shows it. From a 1,200-point pane, `Spend` puts its cards side by side, each at most 680 points.

#### Scenario: Prompts
- **WHEN** the user clicks `Prompts`
- **THEN** the inspector lists each typed message with its cost, its requests and its two costliest activities, as the X-ray's prompts block does

#### Scenario: Spend in a wide pane
- **WHEN** the window is 1400 points wide and `Spend` shows a session with a main conversation, subagents and an advisor
- **THEN** the `Spend` card is at the left and `By chain` at its right, both at the top of the pane, each at most 680 points wide and each as tall as its own content

#### Scenario: Spend in a narrow pane
- **WHEN** the window is 960 points wide
- **THEN** `By chain` stands under the `Spend` card, both across the pane's width

#### Scenario: One chain
- **WHEN** the session has only its main conversation
- **THEN** `Spend` shows the `Spend` card alone, at most 680 points wide, at the left

#### Scenario: The order of chains
- **WHEN** subagents cost $2,842, the advisor $331 and the main conversation $304
- **THEN** `By chain` lists `subagents`, then `advisor`, then `main`

### Requirement: Key help
`?` SHALL open the key help when no filter is being typed and no overlay is open: a rounded card over the dimmed, blurred window that lists every key in groups (`Anywhere`, `Lanes`, `The day`, `Palette`, `Settings`, `Sessions`, `Inspector`, `Flame`, `Requests`, `Week`, `Month and Quarter`, `Year`), each key as a keycap with what it does. esc or `?` close it; no other key reaches the window, but ⌘Q quits. The palette's `Key help` opens it too. A description wraps and is never cut.

#### Scenario: Opening the key help
- **WHEN** the lanes have the keyboard and the user presses `?`
- **THEN** the key help opens, and it names ⌘K, ⌘,, ⌘0, `/`, `s`, `r`, `f`, `o`, `c` and `q`

#### Scenario: A filter being typed
- **WHEN** a filter is being typed and the user presses `?`
- **THEN** `?` is added to the filter

#### Scenario: Closing the key help
- **WHEN** the key help is open and the user presses `?`
- **THEN** it closes, and the same session, tab and day are shown

#### Scenario: The keys of Week
- **WHEN** the key help is open
- **THEN** its `Week` group names ↑ ↓, ⏎, ← →, `t`, Tab, `/` and esc with what they do in Week

#### Scenario: The keys of a period
- **WHEN** the key help is opened in Quarter
- **THEN** `Month and Quarter` names ← →, `[` `]`, `t`, Tab, ⏎, `/`, `r` and esc

#### Scenario: The keys of Year
- **WHEN** the key help is open
- **THEN** its `Year` group names ↑ ↓ ← → in the grid, Home and End, `m` and ⇧M, `r`, `s` in Year in review, and ⏎; and no group is named `Calendar` or `Reports`

#### Scenario: The size of the card
- **WHEN** the key help opens in a window of 1400 by 900 points, and then of 960 by 900
- **THEN** the card keeps 24 points from each window edge and is at most 1,240 points wide, so at 1400 it is 1,240 by 852 with three columns of groups, and at 960 it is 912 by 852 with two; a window 1,200 points wide or wider gets three columns

#### Scenario: No cut description
- **WHEN** the key help is open at 1400 or at 960 points
- **THEN** no description ends in `…`; a description longer than its column goes on a second line under its own start, and its keycaps stay on the first line

#### Scenario: The key column
- **WHEN** a group shows a row of several keycaps, such as `Home End PgUp PgDn`
- **THEN** every description of that group starts at least 12 points right of the widest row of keycaps of the group

#### Scenario: The view keys as a range
- **WHEN** the key help is open
- **THEN** `Anywhere` shows ⌘1 and ⌘5 with `…` between them, and the text `Day, Week, Month, Quarter, Year`

#### Scenario: The open screen first
- **WHEN** the key help is opened in Sessions
- **THEN** `Anywhere` comes first, then the groups of the open screen, `Sessions` and `Inspector`, then the others in the order of the first paragraph, each group whole in one column

#### Scenario: Scrolling only when needed
- **WHEN** the groups are taller than the card's room
- **THEN** the card's body scrolls with ↑, ↓, the page keys and space, and the foot shows `↑ ↓ scroll`; when they fit, it does not scroll and the foot shows only `? esc close`
