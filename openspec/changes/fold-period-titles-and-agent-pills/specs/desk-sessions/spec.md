## MODIFIED Requirements

### Requirement: Quick filters
The toolbar SHALL hold the pills `All`, `Running now`, `Warm`, `This week`, one per agent with listed sessions, and a project picker. A click turns a pill on or off. The agent pills keep any of their agents; the rest and the bar's filter narrow the set. `All` turns every pill and the picker off. Each pill counts the listed sessions the bar's filter and it alone keep. Under 1,240 points the agent pills fold into one `Agent: any` picker. A toolbar that does not fit takes a second line.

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

#### Scenario: Pills keep their names
- **WHEN** the window is 1,200 points wide
- **THEN** the toolbar has the picker `Agent: any ▾` and no agent pills; at 1,400 points it has one pill per agent, each with its dot, its name and its count

#### Scenario: Two agents on in a narrow window
- **WHEN** `claude` and `codex` were turned on in a wide window and the window narrows to 960 points
- **THEN** both stay on, and the picker reads `claude +1`

#### Scenario: A toolbar that does not fit
- **WHEN** the window is 960 points wide, `Waiting order` is `On`, and the toolbar's items do not fit on one line
- **THEN** the toolbar takes a second line, and `Waiting first` and every other item end inside the window with their labels whole
