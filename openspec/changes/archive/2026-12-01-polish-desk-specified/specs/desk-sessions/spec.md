## MODIFIED Requirements

### Requirement: Quick filters
The toolbar SHALL hold the pills `All`, `Running now`, `Warm`, `This week`, one per agent with listed sessions, and a project picker. A click turns a pill on or off. The agent pills keep any of their agents; the rest and the bar's filter narrow the set. `All` turns every pill and the picker off. Each pill counts the listed sessions the bar's filter and it alone keep. Under 1,100 points the agent pills fold into one `Agent: any` picker. A toolbar that does not fit takes a second line.

#### Scenario: Two pills
- **WHEN** the user turns on `Warm` and `codex`
- **THEN** the table holds only the Codex sessions whose cache is warm, and the footer totals them

#### Scenario: Two agents
- **WHEN** the user turns on `claude` and `codex`
- **THEN** the table holds the sessions of either agent

#### Scenario: All
- **WHEN** pills are on and the user clicks `All`
- **THEN** every listed session that the bar's filter keeps is in the table again, and `All` is marked

#### Scenario: A narrow window
- **WHEN** the window is 960 points wide
- **THEN** the toolbar has no agent pills and one picker `Agent: any ▾`, which offers `any` and each agent with its count; picking `codex · 635` in it keeps only the Codex sessions, and the picker reads `codex`

#### Scenario: Two agents on in a narrow window
- **WHEN** `claude` and `codex` were turned on in a wide window and the window narrows to 960 points
- **THEN** both stay on, and the picker reads `claude +1`

#### Scenario: A toolbar that does not fit
- **WHEN** the window is 960 points wide, `Waiting order` is `On`, and the toolbar's items do not fit on one line
- **THEN** the toolbar takes a second line, and `Waiting first` and every other item end inside the window with their labels whole

### Requirement: Table columns
The table SHALL have the columns `Last`, the agent's dot (no title), `Project`, `Title`, `Started`, `Duration`, `Requests`, `Cost`, `Avoidable`, `Cold`, `Next` and `Model`, in this order, under a header row that stays on top while the rows scroll. `Title` takes the room the others leave. When the columns do not fit, `Model`, then `Started`, then `Requests` are left out, in that order.

#### Scenario: A wide window
- **WHEN** the window is 1400 points wide and the inspector is open
- **THEN** every column shows

#### Scenario: A narrow window
- **WHEN** the window is 960 points wide
- **THEN** the table is as wide as the window, also while the inspector is open over it, `Model` is left out, and `Title` keeps the room that is left, more than 200 points

### Requirement: Sessions inspector
While a session is selected, a 360-point column at the right SHALL show its `Summary` (see desk-window, Summary tab) in one column. On top are `Open in Day` with ⏎ as its keycap, `Copy handoff line` with `c`, and a close button. After the spend comes the cache: its cold returns and avoidable dollars with their share of its cost. Then a line says `Requests, Spend, Work, Waits, Prompts, Tools, Context, Cache and Flame open in Day.` Under 1,100 points it starts closed, and opens over the table.

#### Scenario: Selecting a row
- **WHEN** the user clicks a row
- **THEN** the inspector shows that session's Summary from its top, with the same numbers as Day's Summary of it

#### Scenario: Closing it
- **WHEN** the inspector is open and the user presses esc or clicks the close button
- **THEN** the inspector closes, the row stays selected, and the table takes the width

#### Scenario: A narrow window
- **WHEN** the window is 960 points wide, a session is selected in Day, and the user presses ⌘0
- **THEN** Sessions shows with that row selected and no inspector; a click on a row opens the inspector, 360 points wide, over the table's right part, and the table keeps 960 points
