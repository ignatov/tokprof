# Spec Delta

## ADDED Requirements

### Requirement: Hide prices key
In `tokprof ui`, `$` SHALL turn Hide prices (see hidden-prices) on and off when no filter is being typed, in the list, the full-screen X-ray and the day. Every amount is written as its text mask: in the list rows and the list title, the X-ray, the day and the status line. While prices are hidden, the list title ends with `· prices hidden`, and the footer names the key as `$ prices`.

#### Scenario: Hiding in the list
- **WHEN** the list title reads ` 756 sessions · $2,065 · by time · …` and the user presses `$`
- **THEN** it reads ` 756 sessions · $•,••• · by time · … · prices hidden`, each row's cost and next-request cell are masked, and the X-ray's amounts too

#### Scenario: Showing again
- **WHEN** prices are hidden and the user presses `$`
- **THEN** every amount shows again, and the title has no `prices hidden`

#### Scenario: Typing a filter
- **WHEN** a filter is being typed and the user presses `$`
- **THEN** `$` is added to the filter

### Requirement: Hide prices for one run
In `tokprof ui`, Hide prices SHALL last for one run: every run starts with prices shown, and the switch is saved nowhere. The hidden option `--hide-prices`, not listed in `tokprof ui --help`, hides prices in the frame of `--dump`, to check the mask without a terminal.

#### Scenario: The next start
- **WHEN** the user presses `$` to hide prices, quits, and runs `tokprof ui` again
- **THEN** it starts with prices shown

#### Scenario: A frame as text
- **WHEN** the user runs `tokprof ui --dump 160x45 --hide-prices`
- **THEN** no `$` in its output is followed by a digit, and its lines are as wide as those of `tokprof ui --dump 160x45`

#### Scenario: Not in the help
- **WHEN** the user runs `tokprof ui --help`
- **THEN** `--hide-prices` is not listed
