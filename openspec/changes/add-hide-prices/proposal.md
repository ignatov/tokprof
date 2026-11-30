# Proposal

## Why

The author shows tokprof to other people: screen shares, screenshots, demos. The money on the screen is private, but the rest of the screen (tokens, cache misses, times, advice) is what the author wants to show. Today the only way is to crop or paint over every amount by hand.

## What Changes

- A new switch, **Hide prices**, in the window (`tokprof-desk`) and in `tokprof ui`. It is off by default.
- While it is on, every money amount on the screen is hidden; the labels and every other number stay readable. For example, `Total spent: $2,065` reads `Total spent: $•,•••`.
- Hidden: dollars of every kind (cost, spend, avoidable, saved, next request, cold return, credits, cost shares written as dollars, money deltas such as `↑ $216`), money in titles, cells, cards, tooltips, the palette and the macOS menu bar.
- Kept: tokens, counts, times, percents, labels, the signs and arrows of a change, and the shapes of the charts. A chart whose axis is money keeps its bars and hides its axis numbers.
- The window: a button in the title bar with an eye icon (`Hide prices`) or a crossed-eye icon (`Show prices`), the same switch in Settings, a `$` key, and an entry in the command palette. A hidden amount is drawn blurred. The window never draws the real digits under the blur, so a screenshot cannot be sharpened back.
- `tokprof ui`: the `$` key turns the switch on and off. A terminal cannot blur, so each amount is replaced by a mask of the same width: `$` stays, each digit and separator becomes `•`. The layout does not move. The footer names the key, and the list title says `prices hidden` while it is on.
- The switch lasts for one run of each front end. Nothing is saved: each run starts with prices shown.
- `tokprof ui --dump` and the window's frames without a window (`--snap`, `--tree`) take `--hide-prices`, an aid to check the mask without a screen. It is not listed in the help.

## Decisions

The author's decisions of 2026-11-30:

1. The mask has the same width as the amount (`$2,065` → `$•,•••`).
2. `tokprof ui`: hide prices works only during the run. A key toggles it; nothing is saved, and there is no `ui.toml`. `--hide-prices` stays only as a check aid for `--dump`.
3. The window: also only during the run. Nothing goes to `prefs.json`. The Settings switch stays, but it is not saved. `--hide-prices` is a check aid for `--snap` and `--tree`.
4. The key is `$` in both the window and `tokprof ui`, plus a palette entry. No ⌘ shortcut.
5. The rest as proposed: an icon button with an eye in the title bar and a Settings switch; the menu bar countdown masks as text; sort by cost stays; copied text holds the mask; saved files (`f`, `o`, `c`) keep real dollars; the plain CLI reports are unchanged.
6. An amount inside a sentence is blurred too, as an amount alone in a cell is, not covered with a gray mark. The blur is of a placeholder, never of the real digits.

Also as proposed: hidden is every money amount; tokens, counts, times, percents (also `21% of the session`), labels and chart shapes are kept. The window blurs a placeholder of the amount's width, never the real digits (Rune can blur: it already blurs the window under the settings panel). A `--hide-prices` for the plain CLI reports is a possible follow-up.

## Capabilities

### New Capabilities
- `hidden-prices`: what counts as a money amount on screen, how it is masked in text and blurred in the window, and how the switch acts in both front ends.

### Modified Capabilities
- `desk-window`: the title bar button, the `$` key, the palette entry, the Settings switch (not saved), the menu bar countdown under the switch; `--hide-prices` in a frame without a window.
- `session-browser`: the `$` key, the footer and title marks, and `--dump --hide-prices`.

## How it is checked

- `tokprof ui --dump 160x45 --hide-prices` on the author's logs prints no `$` followed by a digit (`rg '\$[0-9]'` finds nothing), and has the same line widths as `tokprof ui --dump 160x45` without it.
- `tokprof-desk --tree` with `--hide-prices` holds no `$` followed by a digit, for Day, Sessions, Week, Month, Quarter, Year and the Requests and Tools tabs; `--snap` frames of each are checked by eye for the blur.
- Without the switch the frames are the same as today: the golden tests of the CLI do not change.

## Impact

- `crates/tokprof-core`: the money formatters get one shared mask switch. CLI reports never turn it on.
- `crates/tokprof-browse`: the `$` key, the switch state, the re-render of the shown X-ray text when it changes.
- `crates/tokprof`: `tokprof ui --dump --hide-prices`, the footer and the title.
- `crates/tokprof-desk`: the button, the blur of masked text, Settings, the palette, the menu bar, the money axes of its own charts, `--hide-prices` for frames.
- No new dependency. No effect on the parse time.
