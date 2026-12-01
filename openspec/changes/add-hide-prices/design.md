# Design

## Context

See proposal.md for the why, and the specs `hidden-prices`, `desk-window` and `session-browser` for the behavior.

What the code does now:

- **Money is written in a few places.** Most amounts go through `tokprof_core::fmt::usd`. Others: `tokprof_core::week::dollars` (whole dollars, calls `fmt::usd` below $1), `tokprof_core::timeline::money`, the `Unit::Usd` cell of `tokprof_browse::render_calendar`, and the desk's own chart labels in `crates/tokprof-desk/src/charts.rs` (`axis_label`, `short_usd`, `usd_whole`). The menu bar (`menubar.rs`) uses `fmt::usd`. The CLI-only formatters (`render_pool::usd`, `render_bench::money`) are out of scope.
- **Text is rendered once and kept.** `tokprof-browse` renders the X-ray text on a background thread (`browser.rs`, the job that calls `render_xray::text` with a `fmt::Style`) and keeps the text with an `Arc<XRay>`. The window draws that ANSI text through `ansi.rs`, which splits it into styled runs. `day.rs` already finds `$` words in card text to style them.
- **Settings.** The window keeps its settings in `prefs.json` through `rune::prefs::Prefs` (`settings.rs`). `tokprof ui` keeps no settings; its options are flags (`--waiting`). This change saves nothing in either.
- **Blur.** Rune at the pinned rev `781e2b6` has `El::blur(sigma)`, a Gaussian blur of an element's subtree (capped at 64 device pixels), and `El::backdrop_blur`, which the window already uses under the settings panel and the palette (`overlay.rs`).

No log field and no agent version is involved: this change reads nothing new from the logs.

## Goals / Non-Goals

**Goals:**
- One place that decides how a hidden amount looks, used by both front ends.
- No change at all to any output while the switch is off: the CLI golden tests stay as they are.

**Non-Goals:**
- Hiding money in files (JFR, HTML, share files, the handoff line) or in the plain CLI reports.
- Hiding the sizes of bars, or the order of a sort by cost.

## Decisions

### 1. One switch in `tokprof-core::fmt`, read by one mask function

`fmt` gets a process-wide switch (an atomic flag) and one function that turns a written amount into its mask. Every money formatter that a front end uses ends with it: `fmt::usd`, `week::dollars`, `timeline::money`, the calendar's `Usd` cell, and the desk's chart labels. The CLI never sets the switch.

The switch is process-wide, not per thread, because the X-ray text is rendered on a background thread.

Alternatives:
- **A flag in `fmt::Style`**, passed down to every formatter. `Style` already reaches `render_xray::text`, but `fmt::usd` takes no style and has about 150 callers in `tokprof-core`, `tokprof-browse` and `tokprof-desk`. Too wide for this change.
- **A pass over the finished text** that masks every `$` and digits. It cannot tell `$1` in a command line or an advice line from money, and it misses the desk's own labels that never become text.
- **Invisible marks around each amount**, stripped or masked at draw time. They would change the width of every line, and would leak into the CLI output.

### 2. The mask is `$` and `•`, the same width

The mask function writes `•` (U+2022, one column wide) for every digit of the amount, and keeps the `$`, a leading `-` or `+`, the `,` and `.` between digits and a unit letter (`k`, `M`). So a mask is a `$` followed by `•`, which nothing else in tokprof writes. That is how the window finds masks in text (`fmt::masks`).

### 3. The window blurs the mask, not the amount

Every text of the window is made through one module, `masked.rs`, in place of `rune::text` and `rune::rich`. A text that is all one mask (a cost cell, a tile's number) is blurred with `El::blur` at 3 points and read as `price hidden` by a screen reader.

Rune blurs whole elements only, and a child on a text element breaks its measure, so a mask inside running text (the author's decision 6) is blurred this way:

- The mask keeps its place in the text, so the words around it do not move, and its glyphs are not drawn.
- A keyed `TextHighlight` with no color covers the mask; the laid-out text gives its rect.
- The text was built inside a layer, opened where a pane scrolls or a memo keeps it (the lanes, the day's summary and its body, the inspector and its pane, the Sessions inspector and its pane, the bodies of Week and the periods, and each row of the Sessions list, which the list builds when it mounts the row), and at the root for the rest. The layer's element takes, over each mask's rect, an out-of-flow copy of the mask text in the size its line height gives, blurred at 3 points like a whole mask. A copy scrolls and clips with its pane. A mask whose rect is outside the layer's element (the pinned request timeline) goes to the layer around it.
- The copy has the color of the mask's own span, or else of its text: `masked::Ink::ink` sets a text's color and its copies'.
- Layout reads in a memo are tracked, so a pane builds again when a mask moves; a mask not laid out yet is drawn on the next frame.

The copy holds the mask, not the digits, so no blur can be undone into an amount. `El::backdrop_blur` would keep the text's color by itself, but Rune blurs only 4 of them in a frame. In the menu bar, which cannot blur, the mask is drawn plain: it holds no digit. Where no layer is open it would be drawn plain too; every screen is checked for that. Money axes in `charts.rs` draw no labels while hidden; the grid lines and bars are drawn as before. The memos of the window's panes hash the switch, so a toggle draws them again.

### 4. Kept text is masked when it is shown

The X-ray and day texts are written on background threads and kept. Those threads (the contained pools of `tokprof-browse`) always write prices: each has its own switch set to shown. The browser keeps each text as written and as shown; it masks the shown copy when it arrives while prices are hidden, and makes it again from the written one on each toggle. So no text written before a toggle can show real amounts after it, and no X-ray is computed again. Everything else (the list, the titles, the window's own views) is written each frame and reads the switch then.

### 5. The switch lasts one run

The author decided that nothing is saved. The window holds the switch in its state, next to the settings, but `Settings::read` and the writes to `prefs.json` do not know it. `tokprof ui` holds it in the browser. `--hide-prices` turns it on for a frame: `tokprof ui --dump` and the window's `--snap` and `--tree`. It is hidden from the help, a check aid only.

### 6. Tests and the shared switch

Tests run in parallel threads of one process, so a test that turned the process-wide switch on could mask the amounts of another test. The switch has a per-thread override: `fmt::with_prices(hidden, f)` runs `f` with this thread's own switch, and `set_prices_hidden` inside it turns that switch only. Every test that turns prices on or off runs inside it.

## Risks / Trade-offs

- [A money formatter is missed, and an amount shows through] → A test renders every view of a fixture with prices hidden (the ui at several sizes, the desk tree of Day, Sessions, Week, Month, Quarter, Year, Requests and Tools) and fails on any `$` followed by a digit.
- [Same width shows the size of an amount] → Accepted by default (the author's decision 1 in the proposal); the mask function is the only place to change if a fixed `$•••` is chosen.
- [Blur on many cells slows a frame] → A mask in running text blurs only its copy, the size of the mask; a `--snap` of Day and Requests is checked for its frame time.
- [A text outside every layer] → Its masks would be drawn plain, without the blur; they hold no digit. Every pane, every row of the Sessions list and the root are layers, and a `--snap` of every scene and tab found no mask outside them.
- [An overlay that animates in] → Its copies are drawn from its laid-out place, so they show once it has settled; while it moves in, the mask is not drawn at all.
- [A kept text shows real amounts after a toggle] → Decision 4: shown copies are made from the written text on every toggle and on arrival.
- [`$1` in a command line of an X-ray is masked too] → Accepted: it hides nothing that matters, and keeps the width.
- [The per-thread test override hides a real threading bug] → The production path reads only the process-wide flag; one test checks a background render with the process-wide flag.

## Effect on parse time

None. Parsing does not format money. Formatting reads one atomic flag per amount.

## Migration Plan

None. The switch is off by default; with it off, every output is as today. Rolling back removes the button, the key and the check flag; no file holds the switch.
