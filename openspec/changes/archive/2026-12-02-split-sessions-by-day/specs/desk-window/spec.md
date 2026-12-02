## MODIFIED Requirements

### Requirement: Top sessions of the day
`Top sessions of the day` SHALL list the 5 sessions with the most spend inside the day's bounds, most first. Each row has the agent's dot, the project and the title, a bar as long as its share of the first, its spend that day, its subagents' included, and its `Next` cell. A session of more than one day ends its title with the note of desk-sessions, A session of many days. `<n> more sessions` follows with the spend of the rest. A click on a row selects its session.

#### Scenario: A session from yesterday
- **WHEN** a session cost $90 yesterday and $28 today
- **THEN** its row on today's summary reads `$28.00` and ends its title with `day 2 of 2 · $118 in all`

#### Scenario: The last day of twelve
- **WHEN** a session made requests on 12 days, spent $900 today and $4,229 in all
- **THEN** its row on today's summary ends its title with `day 12 of 12 · $4,229 in all`, dim, and the amount is masked and blurred while prices are hidden

#### Scenario: The rest
- **WHEN** the day had 16 sessions with spend
- **THEN** 5 rows show, then `11 more sessions` with their spend, and the rows and the rest add up to the Spend card's dollars
