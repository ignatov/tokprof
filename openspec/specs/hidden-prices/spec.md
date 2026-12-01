# hidden-prices Specification

## Purpose
Lets the author show tokprof's screens to other people without showing money: one switch hides every money amount in the window and in `tokprof ui`, and keeps every other number and label readable.

## Requirements

### Requirement: Money amounts on screen
While prices are hidden, the window and `tokprof ui` SHALL hide every money amount they draw: costs, spend, avoidable and saved dollars, the next-request and cold-return prices, credits, dollar deltas and dollar axis numbers, in titles, rows, cells, cards, tooltips, the palette and the menu bar. Tokens, counts, times, percents, labels, the sign and arrow of a change, and the shapes of bars and charts SHALL stay as they are.

#### Scenario: A card with money and tokens
- **WHEN** prices are hidden and a card reads `3 cold returns, $4.60 in their first requests, $4.14 of it avoidable`
- **THEN** it reads `3 cold returns, $•.•• in their first requests, $•.•• of it avoidable`

#### Scenario: A change against the period before
- **WHEN** prices are hidden and a line reads `spend ↑ $216 (+4%)`
- **THEN** it reads `spend ↑ $••• (+4%)`

#### Scenario: Percents of spend
- **WHEN** prices are hidden and a line reads `$58.10, 21% of the session`
- **THEN** it reads `$••.••, 21% of the session`

### Requirement: The text mask
A hidden amount SHALL be written as a mask of the same number of characters: every digit after the `$` becomes `•`, and the `$`, a leading `-` or `+`, the `,` and `.` between digits and a unit letter (as `k` in `$1.2k`) stay. Text that holds no money amount is not changed, and a `$` that is not followed by a digit, as in `$HOME`, is kept.

#### Scenario: Widths
- **WHEN** prices are hidden
- **THEN** `$2,065` reads `$•,•••`, `-$1.83` reads `-$•.••` and `$1.5k` reads `$•.•k`

#### Scenario: The layout does not move
- **WHEN** a screen is drawn with prices shown and again with prices hidden, at the same size
- **THEN** every line has the same width in both, and every column starts at the same place

#### Scenario: Not money
- **WHEN** prices are hidden and an advice line names `$HOME`
- **THEN** `$HOME` is kept

### Requirement: The switch
Hide prices SHALL be one switch per front end, off by default. Turning it on or off changes every amount on the screen at once, without reading the logs again, and keeps the selected session, tab, day, scroll and sort. Copied text holds what the screen shows. Files the front ends write (profiles, the handoff line) and the plain CLI reports keep their dollars.

#### Scenario: Turning it on
- **WHEN** an X-ray with dollars is shown and the user turns Hide prices on
- **THEN** the same X-ray is shown, at the same scroll, with every amount masked, in the same frame

#### Scenario: Copying a masked line
- **WHEN** prices are hidden and the user copies a line that holds a cost
- **THEN** the copied text holds the mask, not the amount

#### Scenario: A profile written while hidden
- **WHEN** prices are hidden and the user presses `o`
- **THEN** the HTML profile holds the same dollars as with prices shown

#### Scenario: The plain reports
- **WHEN** the user runs `tokprof summary`
- **THEN** it prints dollars, whatever either front end's switch is
