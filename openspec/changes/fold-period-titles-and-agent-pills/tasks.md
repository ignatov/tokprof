# Tasks

## 1. Band title of Quarter and Year

- [ ] 1.1 In `reports.rs`, draw the band title of Month, Quarter and Year only for the current period or with a filter. Check: `period_tests.rs` expects no `rep-title` for Q3 2026 without a filter, `Q3 2026 · zebrafish` with the filter, and `Q4 2026 so far` for the current quarter; `year_tests.rs` keeps `2026 so far`.
- [ ] 1.2 Snaps on the real logs: Quarter (current) and Year at 1400x900 keep `Q4 2026 so far` and `2026 so far`; Q3 2026 at 1400x900 has no title, and the comparison note stays at the right.

## 2. Agent pills of the Sessions toolbar

- [ ] 2.1 In `sessions.rs`, fold the agent pills into the `Agent: any` picker under 1,240 points, remove the pill form with only a dot and a count, and keep the inspector's rule at 1,100 points. Check: `sessions_tests.rs` expects the picker and no agent pills at 1200, the named pills at 1400, and the inspector beside the table at 1200.
- [ ] 2.2 Snaps on the real logs: Sessions at 1200x900 shows `Agent: any ▾` and no agent pills; at 1400x900 every agent pill has its name.

## 3. Checks

- [ ] 3.1 In `crates/tokprof-desk`: `cargo fmt`, `cargo gc test`, `cargo gc clippy --all-targets -- -D warnings` pass. README.md names neither the band title nor the toolbar widths, so it needs no change; check with `rg` and record it.

## Workflow follow-up

- Archive the change and run `openspec validate --all --strict`.
- Reinstall the app with `./bundle.sh` and `ditto` in `crates/tokprof-desk`.
