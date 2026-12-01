## MODIFIED Requirements

### Requirement: Project rows
A project's row SHALL show, in the table's columns, the last activity of its newest session, a fold mark (`▸` folded, `▾` open) and the project, `<n> sessions` right-aligned, a bar of its cost's share of the costliest project's, `<p>% of spend` of the set's cost, and the sums of its sessions' costs, avoidable dollars and cold returns. Every bar starts at one x and runs from `Title` to the column before `Cost`. A session row under a project leaves `Project` blank.

#### Scenario: A project's subtotals
- **WHEN** `~/src/zebrafish` has 24 listed sessions that cost $11,320 of $24,527, with $862 avoidable and 77 cold returns
- **THEN** its row reads `24 sessions`, `46% of spend`, `$11,320`, `$862` and `77`

#### Scenario: Bars at one place
- **WHEN** Projects shows `~/src/zebrafish` with 409 sessions, `~/src/okapi` with 65 and `~/src/quokka` with 11, all folded
- **THEN** the three counts end at the same x, the three bars start at the same x, and each row's `<p>% of spend` is right-aligned at the bar's end, at the same x in every row

#### Scenario: Bars in a narrow window
- **WHEN** the window is 960 points wide and `Started` and `Requests` are left out
- **THEN** the bars run from `Title` through `Duration`, and still start at one x in every row

#### Scenario: A very small share
- **WHEN** a project's cost is 0.1% of the costliest project's
- **THEN** its bar is 2 points long, on a track that shows the bar's full room

#### Scenario: All folded
- **WHEN** every project is folded
- **THEN** the headers `Started`, `Duration`, `Requests`, `Next` and `Model` are drawn faint, stay where they are and still sort on a click

#### Scenario: An open project
- **WHEN** the user unfolds `~/src/quokka` with 11 sessions
- **THEN** the headers are drawn as usual, and each of the 11 rows under it has a blank `Project` cell, its dot 16 points right of a session row's dot outside Projects, and its title, times and amounts in their columns
