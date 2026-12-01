## MODIFIED Requirements

### Requirement: Lanes header
Over the hours row, the lanes SHALL have a header line with the day's caption at its left and the zoom, `Fit` or `24 h`, at its right. The caption gives when the day's first action was, its end or `now`, its sittings, how many sessions have a lane, as `<n> in the lanes`, and the Spend card's dollars. It does not name the day, which the bar names; a day with no action has no caption.

#### Scenario: Today
- **WHEN** the current day is Thursday, its first action was at 09:24, and it had 7 sittings, 11 sessions with a lane and $146.00 of spend so far
- **THEN** the header reads `09:24 to now, 7 sittings, 11 in the lanes, $146.00`

#### Scenario: Another day
- **WHEN** the lanes show Tue 10 Nov, which ran from 08:12 to 23:40
- **THEN** the caption starts `08:12 to 23:40`, and the bar names Tue 10 Nov

#### Scenario: The zoom
- **WHEN** the user clicks `Fit` in the header
- **THEN** the lanes show the hours Now and zoom gives for `Fit`, and `Fit` is marked

### Requirement: Day summary
With no session selected, the details pane SHALL show `The day`, without the day's date, which the bar names. Six cards follow in a row: Spend, Sittings, Agents, Answers, Queue and Cache. Under them, `Top sessions of the day` takes the left column. The right column holds `Cold returns of the day` and, on the current day, `Waiting for you now`. When the window is narrower than 1,200 points, the cards go three in a row.

#### Scenario: The current day
- **WHEN** the window starts on the current day
- **THEN** the details pane shows the six cards, the top sessions, the cold returns and who waits now

#### Scenario: A past day
- **WHEN** the lanes show yesterday with no session selected
- **THEN** the summary shows yesterday's cards, top sessions and cold returns, and no `Waiting for you now`

### Requirement: Week tiles
The column SHALL start with six tiles:
- spend;
- agent hours, as Numbers of a day counts them;
- time at the keyboard;
- avoidable on cache misses, with its share of spend;
- cache hit, the share of prompt tokens read from the cache (see month-review);
- cold returns, with their avoidable dollars.

Under each is its change against the week before, colored as in Key numbers against the period before, or else its pace per day (`pt` for the avoidable share). Cache hit is green when it rises.

#### Scenario: A week with fewer misses
- **WHEN** Week shows 2–8 Nov 2026, with $1,843 spent and $89.89 avoidable (4.9%), against $2,507 and $487 (19.4%) in 26 Oct – 1 Nov
- **THEN** the spend tile reads `↓ $664 (−26%)` in the text's color, and the avoidable tile reads `↓ $397 (−82%) · ↓ 14.5 pt` in green, on one line

#### Scenario: Cold returns
- **WHEN** the week had 37 cold returns, against 61 the week before
- **THEN** the tile reads `37`, and under it `↓ 24 (−39%)` in green, comparing the count only; their avoidable dollars show once the week's logs are read

### Requirement: Key numbers
The key numbers SHALL be seven tiles, counted from the day store over the period as `tokprof month` counts a month: spend; agent hours, the calendar's `agent` metric, each minute some agent worked counted once; hours at the keyboard; sessions, the main sessions with a request; avoidable on cache misses, with its share of spend and the count of cold returns under it; saved by the cache; and the agents' commits. Under its number, a tile has at most two lines.

#### Scenario: Two agents
- **WHEN** the store holds 211 cold returns of Claude Code and 51 of Codex in October 2026, as `tokprof pauses` counts them for the same dates
- **THEN** the avoidable tile reads `$1,452` with `12.5% of spend · 262 cold returns` under it

### Requirement: Key numbers against the period before
Under each key number, Month and Quarter SHALL compare it with the same point of the period before (see The same point of the period before). The comparison reads `<arrow> <change> (<percent>)`, or `= <zero>` when the number did not change, and the band's title notes `against <first day> – <last day>`. The avoidable dollars are green when they fall and red when they rise, the others have no colour. The avoidable tile's tooltip has the changes of its share and cold returns.

#### Scenario: More spend
- **WHEN** Month shows November on Thu 12 Nov at 15:00 with $3,954 spent, and the same point of October spent $2,156
- **THEN** the spend reads `↑ $1,798 (+83%)` in the text's colour, and the band notes `against 1–12 Oct, to 15:00`

#### Scenario: Fewer misses
- **WHEN** the avoidable dollars fell from $640 to $597, and their share from 12.5% to 11.3% of spend
- **THEN** the line under them reads `↓ $43.00 (−7%)` in green, and the tile's tooltip reads `share of spend ↓ 1.2 pt`

#### Scenario: More cold returns
- **WHEN** the cold returns rose from 90 to 106
- **THEN** the avoidable tile's tooltip reads `cold returns ↑ 16 (+18%)`, comparing the count only

#### Scenario: No earlier data
- **WHEN** the store holds no request, miss, cold return or message in the period before
- **THEN** no number has a comparison, the band notes `no logs in September 2026`, and each tile shows its pace per day (see Pace per day)

#### Scenario: A client filter
- **WHEN** the window runs with `--client`
- **THEN** the key numbers count every client and keep their comparison, and one quiet line reads `the key numbers and charts count every client: the day store has no client` (see Sources of the period's cards)

### Requirement: Month and quarter periods
Month SHALL show one calendar month and Quarter one calendar quarter: from local midnight on the first day to local midnight on the next period's first day, or until now for the current period, which is titled `so far`. Month's band has a title only for the current month or with a filter. Both open on the current period. ‹ and › step one period, never past the current one nor before the period of the store's first day; Today goes back to the current one.

#### Scenario: Stepping back
- **WHEN** Month shows November 2026 so far and the user clicks ‹
- **THEN** Month shows October 2026, the band has no title, and the bar reads `Thu 1 – Sat 31 Oct · vs September`

#### Scenario: Never past now
- **WHEN** Quarter shows Q4 2026 on 12 November and the user clicks ›
- **THEN** Quarter stays on Q4 2026, whose bar reads `1 Oct – 12 Nov, 43 of 92 days`

#### Scenario: Never before the logs
- **WHEN** the store's first request is on 6 Aug 2026 and Month shows August 2026
- **THEN** ‹ does nothing

#### Scenario: Between scales
- **WHEN** Month shows October 2026 and the user presses ⌘4, then ⌘3
- **THEN** Quarter shows Q4 2026, and Month then shows October 2026 again; from Quarter alone, Month shows the quarter's last month that has begun

#### Scenario: The window's filters
- **WHEN** the window was started with `--since 2026-10-09`
- **THEN** October counts only from 9 October, the band notes `within --since 2026-10-09`, and no number has a comparison

### Requirement: Year grid in the window
The grid SHALL draw each day of the shown year as a rounded square, a column per week from the week of 1 January to the week of 31 December, and a row per weekday labeled `Mon`, `Wed` and `Fri`, with each month's short name above its first column. Levels 1 to 4 are the accent (the cold color for `Avoidable`) mixed into the card's background at 30%, 55%, 80% and 100%. Level none is the subtle stroke, or in a dark theme an empty square with a hairline of it.

#### Scenario: Squares that use the room
- **WHEN** Year is drawn in a window 1400 points wide, or 960
- **THEN** the year's 53 columns fill the card's width, with squares as large as that allows, at most 44 points and at least 11, and the numbers stand under the grid
- **AND** a year whose 1 January is a Sunday and that has 366 days, as 2040, has 54 columns, and the days of the first and last columns outside the year are blank

#### Scenario: A dark theme
- **WHEN** the window is drawn in Merino Dark
- **THEN** the squares go from the subtle stroke through the accent mixed into the dark card to the accent

#### Scenario: Metric pills
- **WHEN** Year opens
- **THEN** it shows one segmented group `Spend`, `Agent hours`, `At the keyboard`, `Messages`, `Commits` and `Avoidable`, as the bar's switch, with `Spend` picked

#### Scenario: Nothing and a little in a dark theme
- **WHEN** the window is drawn in Merino Dark, Neon Arcade or Cathode Amber
- **THEN** a day without the metric is an empty outlined square, never filled like a day of level 1

#### Scenario: Numbers of the metric
- **WHEN** Year shows commits for 2026, with logs from 6 Aug, on 12 Nov
- **THEN** the numbers under the grid read `Days with commits 50 of 99`, the streaks of days with commits, and the busiest day, Wed 11 Nov, with `175 commits`

#### Scenario: No number twice
- **WHEN** Year shows spend
- **THEN** the numbers under the grid are `Days with spend`, the streaks, `Busiest day` and `Kept by the store`, with no total, which the Spend tile shows, and no busiest weekday, which the Rhythm card shows

#### Scenario: Another metric
- **WHEN** the user clicks `Messages`
- **THEN** the grid, the legend, the numbers, the month bars and the punchcard show messages, without the store being read again

#### Scenario: Today
- **WHEN** the grid is drawn
- **THEN** the last day's square has a small dot in the theme's ink, and only the cursor is ringed

#### Scenario: Kept by the store
- **WHEN** the grid is drawn
- **THEN** the numbers under it end with `Kept by the store`: the days that come only from logs that are gone, or `no day yet`

#### Scenario: The legend
- **WHEN** the grid is drawn
- **THEN** the legend reads `less`, the squares, `more` and the cuts, then `no logs` with its outlined square and `to come` with its dot

### Requirement: Rhythm in Year
Beside the punchcard, Year SHALL show a Rhythm card with year-review's Rhythm of the year: the busiest hour with its share of agent time, the night share of agent time from 22:00 to 05:00, the busiest weekday with its spend, and the weekend share of spend. The punchcard is the punchcard of `tokprof calendar` for the picked metric, drawn in the grid's levels, with the hours from 22:00 to 05:00 in the question color and a legend that names them.

#### Scenario: The rhythm
- **WHEN** Year shows 2026 with logs from 6 Aug
- **THEN** the Rhythm card's busiest weekday reads `Wednesday` and `$4,335 on Wednesdays`, as `tokprof calendar` prints `weekday   Wednesdays, $4,335`

#### Scenario: The punchcard follows the pills
- **WHEN** the user clicks `Agent hours`
- **THEN** the punchcard shows agent hours, and the Rhythm card does not change

### Requirement: A day in the year
The pointer over a day's square SHALL show a tooltip with the day's date and weekday and every metric of that day: spend, avoidable, requests, sessions with a request, agent time, time at the keyboard with its sittings, messages, and commits, pushes and pull requests. It also says whether the day comes only or partly from logs that are gone. A click on a square shows Day with the lanes of that day. Days without logs and days to come have no tooltip and open nothing.

#### Scenario: Hovering a day
- **WHEN** the pointer rests over the square of 5 November
- **THEN** a tooltip reads like `Thu 5 Nov 2026`, `$214 spent, $31.00 of it avoidable`, `1,820 requests in 8 sessions, 5 you typed in`, `agents worked 6.2h`, `2.5h at the keyboard in 14 sittings, 47 messages`, `3 commits, 1 push, no pull request`
- **AND** `you typed in` counts the sessions the Day view counts, those with an action of the user

#### Scenario: Where the tooltip goes
- **WHEN** the pointer rests over a day of the grid's last column
- **THEN** the tooltip stands next to that day's square and ends inside the card

#### Scenario: A day in the grid's lower half
- **WHEN** the pointer rests over a Thursday, Friday, Saturday or Sunday
- **THEN** the tooltip opens above that day's square, and covers no month bar and not the numbers under the grid

#### Scenario: A day in the grid's upper half
- **WHEN** the pointer rests over a Monday, Tuesday or Wednesday
- **THEN** the tooltip opens beside that day's square, its top at the square's top, right of it in the year's left half and left of it in the right half, and covers no month bar

#### Scenario: A day longer than 24 hours
- **WHEN** the day of 20 September ran from Sun 05:10 to Mon 07:16
- **THEN** its tooltip adds `the day ran 26.1h, from Sun 05:10 to Mon 07:16`, so that 24.6h of agent time in it reads right

#### Scenario: A day whose logs are gone
- **WHEN** every log of 5 September is gone and the store keeps its numbers
- **THEN** its tooltip ends with `only from the store: its logs are gone`, and with `partly from the store: some of its logs are gone` when only some are

#### Scenario: Opening a day
- **WHEN** the user clicks the square of 5 November
- **THEN** the window shows Day with the lanes of 2026-11-05

### Requirement: Days without logs and days to come
In the year grid, a day before the logs begin (see year-review, When the logs begin) SHALL be drawn as a dashed outline in the subtle stroke with no fill, unlike a day of level none in any theme. A day after the last day is a small dot in the faint ink, with no square. Neither has a tooltip or opens anything. No box or line is drawn over the days without logs: the legend's `no logs` and the label under the month bars say when the logs begin.

#### Scenario: Logs from August
- **WHEN** Year shows 2026 on 12 Nov, with logs from Thu 6 Aug
- **THEN** 1 January to 5 August are dashed outlines with nothing over them, 13 November to 31 December are dots, and the label under the month bars reads `no logs from January to 5 August`

#### Scenario: A short gap
- **WHEN** the logs begin on 10 February
- **THEN** 1 January to 9 February are dashed outlines

#### Scenario: Not counted
- **WHEN** 2026 has 99 days of logs and 92 with spend
- **THEN** the numbers read `92 of 99 days with spend`, never `of 316`

### Requirement: Next-request countdown
The `Next` cell of a row SHALL show, while the session's cache is warm, the minutes and seconds it stays warm in green, counting down every second; once it is cold, the next request's cost in red; and `—` in the dim ink for a session without requests, as the other empty cells read.

#### Scenario: A warm session
- **WHEN** a listed session's cache stays warm for 24 minutes and 47 seconds more
- **THEN** its cell reads `24:47` in green, and a second later `24:46`

#### Scenario: A cache goes cold
- **WHEN** the cache of a listed session goes cold while the window is open
- **THEN** its cell switches to the cold cost in red at that moment, and its row stays where it is

#### Scenario: No requests
- **WHEN** a listed session has no request
- **THEN** its `Next` cell reads `—` in the dim ink

### Requirement: Menu bar countdown setting
The settings panel SHALL offer `Menu bar countdown`, `Off` or `On`, right after `Appearance` and before the theme grids, saved in the settings file as `menu_bar` (`off` or `on`). The default is `Off`; a value it does not know is `Off`. With `On`, the window shows a status item in the macOS menu bar at once; with `Off` it removes it at once. A frame without a window never shows the item. Tab reaches it after `Appearance`, and ← → pick it.

#### Scenario: Turning it on
- **WHEN** the user picks `On` in `Menu bar countdown`
- **THEN** the status item appears in the menu bar, and the settings file holds `"menu_bar": "on"`

#### Scenario: No settings yet
- **WHEN** the window starts and the settings file has no `menu_bar`
- **THEN** no status item appears

#### Scenario: A frame without a window
- **WHEN** the settings file holds `"menu_bar": "on"` and the user runs `tokprof-desk --snap out.png`
- **THEN** no status item appears

### Requirement: Hide prices setting
The settings panel SHALL offer `Hide prices`, `Off` or `On`, after `Waiting order` and before the theme grids. It is not saved: each run of the window starts with `Off`, and the settings file gets no value for it. It is the same switch as the button and `$`, and each shows the other's change at once. Tab reaches it after `Waiting order`, and ← → pick it. The key help lists `$` under `Anywhere`.

#### Scenario: Turning it on in Settings
- **WHEN** the user picks `On` in `Hide prices`
- **THEN** every amount behind the panel is masked at once, and the settings file is not written

#### Scenario: The next launch
- **WHEN** prices are hidden, the user quits the window and starts it again
- **THEN** the window opens with prices shown

#### Scenario: The switches first
- **WHEN** the user opens the settings in a window 1400 by 900 points
- **THEN** `Appearance`, `Menu bar countdown`, `Waiting order` and `Hide prices` show without a scroll, and the theme grids come after them

### Requirement: Keys in the settings
In the settings, Tab and Shift+Tab SHALL move the keyboard through `Appearance`, the switches and the theme grids in the panel's order, the window's appearance's grid first of the two, where the keyboard starts. It is ringed in the accent; ← and → pick the appearance; in a grid, ← → go to the card before and after, ↑ ↓ to the card above and below, Home and End to the first and last, each picking the theme it reaches, scrolled into view; ⏎ closes the panel. The foot names these keys.

#### Scenario: The next dark theme
- **WHEN** `Dark theme` has the keyboard on Merino Dark and the user presses →
- **THEN** the dark theme after Merino Dark is picked and the window takes it at once

#### Scenario: The card below
- **WHEN** `Light theme` has the keyboard on its first card and the user presses ↓
- **THEN** the first card of the grid's next row is picked

#### Scenario: Opening in a dark window
- **WHEN** the window is dark and the user opens the settings
- **THEN** `Dark theme` comes right after the switches, before `Light theme`, and has the keyboard, and picking `Light` keeps the grids where they are

