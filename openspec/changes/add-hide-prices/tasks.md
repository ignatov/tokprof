# Tasks

The author's decisions (2026-11-30), quoted from proposal.md:
1. The mask has the same width as the amount (`$2,065` → `$•,•••`).
2. `tokprof ui`: hide prices only during the run; a key toggles it; nothing is saved, no `ui.toml`; `--hide-prices` only as a check aid for `--dump`.
3. The window: only during the run; nothing goes to `prefs.json`; the Settings switch stays, not saved.
4. Key `$` in both front ends, plus a palette entry. No ⌘ shortcut.
5. The rest as proposed: eye icon button in the bar + Settings switch; menu bar masks as text; sort by cost stays; copied text holds the mask; files (`f`, `o`, `c`) keep real dollars; plain CLI reports unchanged.

## 1. The mask in tokprof-core

- [x] 1.1 Add the process-wide switch, the per-thread test switch (`with_prices`) and the mask function to `fmt`; unit tests in `fmt.rs` for `$2,065` → `$•,•••`, `-$1.83` → `-$•.••`, `$1.5k` → `$•.•k`, `$HOME` kept, and the same width for each; `cargo gc test -p tokprof-core` passes
- [x] 1.2 End `fmt::usd` and `week::dollars` with the mask function (`timeline::money` writes through `usd`); unit tests in `fmt.rs`, `week_tests.rs` and `timeline.rs` that check the masked form with the switch on and the old form with it off
- [x] 1.3 Check that no CLI output changes: `cargo gc test -p tokprof --test golden` passes without `TOKPROF_BLESS`

## 2. tokprof-browse and tokprof ui

- [x] 2.1 Mask the calendar's `Usd` cell in `render_calendar.rs`; a unit test next to it
- [x] 2.2 Add the `$` key to the browser; keep each X-ray and day text as written and as shown, write them with prices on the contained pools, mask the shown copy on arrival and make it again from the written one on each toggle (design.md Decision 4); a unit test in `browser.rs` for the key, the kept X-ray and day, an X-ray that arrives while hidden, and `$` while typing a filter
- [x] 2.3 Add `· prices hidden` to the list title and `$ prices` to the footer; the browser's footer test updated
- [x] 2.4 Add the hidden `--hide-prices` to `tokprof ui` for `--dump`, not listed in `--help`; checked in the golden test of 2.5
- [x] 2.5 A test (`golden.rs`, `a_dump_with_hidden_prices_masks_every_amount`) that renders the fixtures' ui frame at 160x45 with prices hidden, finds no `$` followed by a digit, finds the same line widths as with prices shown, and that `tokprof ui --help` does not name the flag
- [x] 2.6 Update README.md: the `$` key in `tokprof ui` and in the window

## 3. The window: switch, settings, keys

- [x] 3.1 Hold the switch in the browser's state, not in `Settings` and not in `prefs.json`, and add the `Hide prices` row last in the panel, after `Waiting order`, with Tab and ← →; tests in `tests.rs` for the default `Off`, Tab order, and that turning it writes no `prices` setting
- [x] 3.2 Add the eye / crossed-eye button to the title bar (`masked.rs`, placed by `view.rs`), right of the status and left of the filter, with the tooltips `Hide prices` / `Show prices`; the bar's summaries of Week and the periods give way before it; a test on the tree for each state
- [x] 3.3 Route `$` to the switch when no filter is being typed; add `Hide prices` / `Show prices` to the palette's Actions and `$` to the key help's `Anywhere`; the key-help test names `$`
- [x] 3.4 Add the hidden `--hide-prices` to the frames without a window (`--snap`, `--tree`); a test that it parses and the help does not name it

## 4. The window: drawing masked amounts

- [x] 4.1 Make every text of the window through `masked.rs` in place of `rune::text` and `rune::rich`: it masks text written with prices, moves rich spans to the masked text, blurs a text that is all one mask and draws a blurred copy over a mask in running text (decision 6); unit tests in `masked.rs`
- [x] 4.2 A whole mask is blurred with `El::blur` and labelled `price hidden`; money axes in `charts.rs` draw no numbers while hidden, `short_usd` masks; the menu bar title and menu mask through `usd`; the memos of the panes hash the switch; tests in `charts.rs` and `menubar.rs`
- [x] 4.3 Measure the frame time on the author's logs: Day with Summary, `--snap` frame cpu 22.2 ms with prices shown and 20.0 ms hidden, so no slowdown and no fallback needed; again with the blurred copies (decision 6), `--snap --frames 30`: Day p50 0.9 ms shown and 4.2 ms hidden, Requests of a 2871-request session p50 4.2 ms and 7.1 ms; at rest the window draws no frame in both, so the copies do not make it busy
- [x] 4.4 A tree check of Day (Summary, Requests, Spend, Tools), Sessions, Week, Month, Quarter, Year and the palette with prices hidden, on the author's logs in place of a fixture: no `$` followed by a digit in any (masks: 5732, 620, 2, 2, 154, 35, 224, 125, 445, 140)
- [x] 4.6 Blur a mask in running text (decision 6): keyed highlights find each mask's rect, layers at the root and at each pane draw a blurred copy of the mask over it in its text's color (`masked::Ink`), the glyphs of the mask keep their place and are not drawn; a unit test of the layers in `masked.rs`; `--snap --hide-prices` of Day and of Requests with the request track legend and a red miss sentence at 1400x900 and 960x900 checked by eye: no gray marks, the words do not move against the frame with prices shown
- [x] 4.7 Blur the masks of the Sessions list's rows, which the list builds when it mounts them, outside the pane's layers: each row is a layer of its own (the day headers' `· $•.•• spent`, a title with an amount); a test of a day header; a `--snap --hide-prices` of every scene and every inspector tab (35 frames) found no mask drawn plain, each frame looked at
- [x] 4.5 In `crates/tokprof-desk`: `cargo fmt && cargo test && cargo clippy --all-targets -- -D warnings` pass (264 tests)

## 5. Checks on the real logs

- [x] 5.1 `tokprof ui --dump 160x45 --hide-prices` on the author's logs: 45 lines as without the flag, every line the same width, 28 amounts without the flag, 0 with it and 28 masks; in a live `tokprof ui` in a pty, `$` turned 91 amounts into 91 masks and back
- [x] 5.2 `tokprof-desk --tree --hide-prices` for each screen as in 4.4; `--snap` frames of Day and Sessions with prices hidden checked by eye: cells and tiles blurred, amounts in sentences blurred in their text's color, the crossed eye in the bar
- [x] 5.3 In the root: `cargo fmt --all`, `cargo gc test --workspace`, `cargo gc clippy --workspace --all-targets -- -D warnings` pass; reinstalled with `cargo install --path crates/tokprof --root ~/.local`, bundled and installed the app as AGENTS.md says
- [x] 5.4 `openspec validate --all --strict` passes
