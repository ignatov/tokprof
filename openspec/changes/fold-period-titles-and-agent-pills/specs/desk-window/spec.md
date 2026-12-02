## MODIFIED Requirements

### Requirement: Month and quarter periods
Month SHALL show one calendar month and Quarter one calendar quarter: from local midnight on the first day to local midnight on the next period's first day, or until now for the current period, which is titled `so far`. The band of Month, Quarter and Year has a title only for the current period or with a filter. Both open on the current period. ‹ and › step one period, never past the current one nor before the period of the store's first day; Today goes back to the current one.

#### Scenario: Stepping back
- **WHEN** Month shows November 2026 so far and the user clicks ‹
- **THEN** Month shows October 2026, the band has no title, and the bar reads `Thu 1 – Sat 31 Oct · vs September`

#### Scenario: A complete quarter and the current one
- **WHEN** Quarter shows Q4 2026 on 12 November and the user clicks ‹
- **THEN** the band of Q4 2026 was titled `Q4 2026 so far`, and the band of Q3 2026 has no title; with the filter `zebrafish` it reads `Q3 2026 · zebrafish`

#### Scenario: The current year
- **WHEN** Year shows 2026 on 12 November
- **THEN** the band is titled `2026 so far`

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
