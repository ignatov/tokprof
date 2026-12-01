# Spec Delta

## ADDED Requirements

### Requirement: Hide prices in the window
The window SHALL apply Hide prices (see hidden-prices) to everything it draws: the lanes, the details pane, the inspector and its tabs, Sessions, Week, Month, Quarter and Year, the tooltips, the palette and the menu bar countdown. Each amount is drawn as its mask, blurred, in its place and color; inside running text the words around it do not move. The real digits are never drawn. A money axis of a chart shows no numbers, and its bars, grid lines and labels stay.

#### Scenario: A masked amount
- **WHEN** prices are hidden and the day summary shows `$12.40 spent`
- **THEN** a blurred `$••.••` stands where the amount was, and `spent` reads as before

#### Scenario: An amount inside a sentence
- **WHEN** prices are hidden and Requests shows `This request wrote 533.3k again ($4.27) because the cache had expired` in red
- **THEN** a blurred red `$•.••` stands where `$4.27` was, the words around it stay where they were, and no gray mark is drawn

#### Scenario: A money axis
- **WHEN** prices are hidden and Requests is in `$`
- **THEN** the chart draws its bars as before, and its axis has no numbers

#### Scenario: The text a screen reader gets
- **WHEN** prices are hidden and a screen reader reads a session row
- **THEN** it reads `price hidden` in place of the cost

### Requirement: Hide prices button
The title bar SHALL hold a button right of the status and left of the filter, on every screen. While prices show, it has an eye icon and the tooltip `Hide prices`; while they are hidden, a crossed-eye icon and the tooltip `Show prices`. A click turns the switch, as `$` does when no filter is being typed, and the palette's `Hide prices` or `Show prices`.

#### Scenario: Hiding by click
- **WHEN** prices show and the user clicks the eye button
- **THEN** every amount in the window is masked at once, and the button shows the crossed eye with the tooltip `Show prices`

#### Scenario: The key
- **WHEN** the lanes have the keyboard, no filter is being typed, and the user presses `$`
- **THEN** the switch turns, as a click on the button does

#### Scenario: Typing a filter
- **WHEN** a filter is being typed and the user presses `$`
- **THEN** `$` is added to the filter and the switch stays as it was

#### Scenario: The palette
- **WHEN** prices show and the user picks `Hide prices` in the palette
- **THEN** the palette closes and every amount is masked

### Requirement: Hide prices setting
The settings panel SHALL offer `Hide prices`, `Off` or `On`, last, after `Waiting order`. It is not saved: each run of the window starts with `Off`, and the settings file gets no value for it. It is the same switch as the button and `$`, and each shows the other's change at once. Tab reaches it after `Waiting order`, and ← → pick it. The key help lists `$` under `Anywhere`.

#### Scenario: Turning it on in Settings
- **WHEN** the user picks `On` in `Hide prices`
- **THEN** every amount behind the panel is masked at once, and the settings file is not written

#### Scenario: The next launch
- **WHEN** prices are hidden, the user quits the window and starts it again
- **THEN** the window opens with prices shown

### Requirement: Menu bar countdown with hidden prices
While prices are hidden, the menu bar countdown's title and its menu SHALL write each amount as its text mask (see hidden-prices), since the menu bar cannot blur; the countdowns stay.

#### Scenario: The menu
- **WHEN** prices are hidden and the menu shows `Session A  12m · $3.40 cold`
- **THEN** it reads `Session A  12m · $•.•• cold`

## MODIFIED Requirements

### Requirement: Waiting order setting
The settings panel SHALL offer `Waiting order`, `Off` or `On`, after `Menu bar countdown`, saved in the settings file as `waiting` (`off` or `on`). The default is `Off`; a value it does not know is `Off`. Picking `Off` while the Sessions table is sorted by waiting sorts it by time. Tab reaches it after `Menu bar countdown`, and ← → pick it.

#### Scenario: Turning it on
- **WHEN** the user picks `On` in `Waiting order`
- **THEN** the Sessions toolbar offers `Waiting first` at once, and the settings file holds `"waiting": "on"`

#### Scenario: Turning it off in waiting order
- **WHEN** the Sessions table is sorted by waiting and the user picks `Off`
- **THEN** the table is sorted by time and `Waiting first` leaves the toolbar

#### Scenario: No settings yet
- **WHEN** the window starts and the settings file has no `waiting`
- **THEN** the Sessions toolbar has no `Waiting first`

### Requirement: Settings in a frame without a window
A frame without a window (`--snap`, `--tree`) SHALL NOT read or write the saved settings: its appearance comes from `--theme`, or from the system without it, and its theme from `--colors`, or the default themes without it; its prices are hidden with `--hide-prices`, a check aid not listed in the help, and shown without it. `--scene settings` draws the frame with the settings panel open on the default choices.

#### Scenario: A saved dark choice
- **WHEN** the saved appearance is `Dark` and the user runs `tokprof-desk --snap out.png --theme light`
- **THEN** `out.png` is drawn in Merino Light

#### Scenario: The panel in a frame
- **WHEN** the user runs `tokprof-desk --snap out.png --scene settings`
- **THEN** `out.png` shows the settings panel over the window, with `As in system`, `Merino Light` and `Merino Dark` marked

#### Scenario: Hidden prices in a frame
- **WHEN** the user runs `tokprof-desk --tree --hide-prices`
- **THEN** the tree shows only masks where amounts were, and no `$` in it is followed by a digit; without `--hide-prices` it shows the amounts
