## MODIFIED Requirements

### Requirement: Background work
`tokprof ui` SHALL stay responsive while it parses logs: it costs every listed session in the background, in parallel, each started in turn as a worker gets free: first the sessions active since 18:00 two days before today, the latest first, then the others, the largest logs first; and it computes X-rays one at a time for the session selected last, keeping each finished X-ray to show again when its session is selected.

#### Scenario: Costs fill in
- **WHEN** the ui starts
- **THEN** cost cells read `…` and the list title counts `costing <n>…` until every cost is known

#### Scenario: Today's costs first
- **WHEN** the ui starts with 9 sessions active today among 1,597
- **THEN** today's sessions are costed before the older ones, each as soon as its own logs are read

#### Scenario: An X-ray being computed
- **WHEN** the selected session's X-ray is not ready
- **THEN** the right pane reads `computing the X-ray of <id> (<size> MB)…`

#### Scenario: Moving fast
- **WHEN** the selection moves past several sessions while an X-ray is being computed
- **THEN** only the X-ray of the session selected last is computed next

#### Scenario: Coming back
- **WHEN** a session whose X-ray was computed is selected again
- **THEN** its X-ray shows at once

#### Scenario: A failing X-ray
- **WHEN** the X-ray cannot be computed
- **THEN** the right pane shows `error: <reason>`
