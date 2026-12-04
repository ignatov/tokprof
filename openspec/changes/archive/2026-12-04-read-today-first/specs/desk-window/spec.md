## MODIFIED Requirements

### Requirement: Day summary computation
The day summary SHALL come from the day the lanes show and from the day store (activity-calendar). Day refreshes the store on a worker when a day is shown, and on the current day again when the logs change, once 4 times its last refresh and at least 20 seconds have passed. No frame waits for it. While the store is being filled, the Spend card and the top sessions read `reading the logs into the store… <n> of <m> logs`; on today's day they show once the first logs are read.

#### Scenario: No store yet
- **WHEN** the window starts with no store on disk
- **THEN** the lanes and the rhythm cards show as soon as the day is computed; on today's day the Spend card and the top sessions show once today's logs are in the store, before the older logs are read, with the numbers they keep once the store is filled; on another day they show once the store is filled

#### Scenario: Recent logs first
- **WHEN** the store is refreshed
- **THEN** the refresh reads first the logs written since 18:00 two days before today, then the older ones

#### Scenario: At rest
- **WHEN** the summary has arrived and the logs do not change
- **THEN** the window draws no more frames for it, except the countdowns and waits on the screen

#### Scenario: The day before
- **WHEN** the summary of a day has been computed once
- **THEN** stepping to another day and back shows it at once, from the same store

#### Scenario: A client filter
- **WHEN** the window runs with `--client`
- **THEN** the Spend card and the top sessions count every client, and one quiet line on the Spend card reads `every client: the day store has no client`
