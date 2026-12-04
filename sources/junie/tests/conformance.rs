//! The source passes the checks every log source must pass, over its fixtures, and reads them as
//! the session-logs spec says.

use std::path::PathBuf;

use tokprof_core::model::{ChainKind, HandoffKind, Outcome, Session};
use tokprof_core::source::LogSource;
use tokprof_source_junie::Junie;

fn source() -> Junie {
    let root = PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("sessions");
    Junie::at(root, PathBuf::from("/Users/me"))
}

fn sessions() -> Vec<Session> {
    let source = source();
    let mut out: Vec<Session> = source
        .discover()
        .iter()
        .map(|log| {
            let mut d = source.decoder(log);
            source.open(log).unwrap().for_each(&mut |r| d.feed(r)).unwrap();
            d.finish()
        })
        .collect();
    out.sort_by(|a, b| a.id.cmp(&b.id));
    out
}

#[test]
fn the_fixtures_conform() {
    tokprof_core::testkit::conform(&source()).unwrap();
}

/// A 4231.4-style session with `summary.json`, `settings.json`, `ContextWindowReportEvent.snapshot`,
/// main/side/subagent chains, merged `stepId` tool blocks, MCP, failed bash, VCS commit and ask_user.
#[test]
fn a_session_with_snapshot_subagent_and_tools() {
    let s = &sessions()[0];
    assert_eq!((s.id.as_str(), s.project.as_str(), s.title.as_deref()), ("session-261102-110000-aa01", "~/src/app", Some("Fix parser edge case")));

    let chains: Vec<(&str, ChainKind, usize)> = s.chains.iter().map(|c| (c.name.as_str(), c.kind, c.requests.len())).collect();
    assert_eq!(chains, [("main", ChainKind::Main, 3), ("subagent: review", ChainKind::Subagent, 2), ("side", ChainKind::Side, 1)]);

    let main = &s.chains[0].requests;
    let models: Vec<&str> = main.iter().map(|r| r.model.as_str()).collect();
    assert_eq!(models, ["claude-sonnet-5-5", "claude-sonnet-5-5", "gpt-6-astra"]);
    assert_eq!(main.iter().map(|r| r.context_window).collect::<Vec<_>>(), [Some(500_000), Some(500_000), Some(400_000)]);
    assert_eq!(main[0].params.as_ref().and_then(|p| p.effort.as_deref()), Some("high"));
    assert_eq!(main[2].params.as_ref().and_then(|p| p.effort.as_deref()), Some("medium"));
    assert_eq!((main[0].sent_ms, main[0].ended_ms), (Some(1_793_617_201_500), Some(1_793_617_204_000)));
    assert_eq!(s.shapes.len(), 1, "one stable shape from snapshot categories");

    // Reported cost is the sum over all 6 LLM calls (main + subagent + side).
    assert!((s.reported_usd.unwrap() - 0.15955).abs() < 1e-9);

    // Tool blocks: ToolBlockUpdatedEvent + ViewFilesBlockUpdatedEvent share step-open-1 (1 call, not 2).
    // Total calls: open, search, skill, mcp docs/search, bash(fail), spawn_subagent, sub-open, ask_user, edit, create, bash(commit) = 11.
    assert_eq!(s.calls.len(), 11);
    assert_eq!(s.calls.iter().filter(|c| c.asks_user).count(), 1);
    let failed = s.call_ends.values().filter(|e| e.outcome == Outcome::Failed).count();
    assert_eq!(failed, 2, "failed bash marks both its ToolUse and ToolResult blocks");
    assert_eq!(s.vcs.len(), 1, "git commit recorded on the successful bash call");
    assert_eq!(s.typed.len(), 1);

    let handoffs: Vec<HandoffKind> = s.handoffs.iter().map(|h| h.kind).collect();
    assert_eq!(handoffs, [HandoffKind::Question, HandoffKind::Answer, HandoffKind::TurnEnd]);
}

/// An older 3813.9-style session without `summary.json`, with `session_metadata.json`, post-response
/// `ContextWindowReportEvent`, an unpriced model and a `TaskContinueStopped` interrupt.
#[test]
fn a_session_without_summary_and_post_response_cw() {
    let s = &sessions()[1];
    assert_eq!((s.id.as_str(), s.project.as_str(), s.title.as_deref()), ("session-261102-120000-bb02", "~/notes", Some("Check local model")));
    let chains: Vec<(&str, ChainKind, usize)> = s.chains.iter().map(|c| (c.name.as_str(), c.kind, c.requests.len())).collect();
    assert_eq!(chains, [("main", ChainKind::Main, 1), ("side", ChainKind::Side, 1)]);
    assert_eq!(s.chains[0].requests[0].context_window, Some(262_144));
    assert_eq!(s.chains[0].requests[0].model, "Qwen3.8-27B-Q6_K");
    assert!((s.reported_usd.unwrap() - 0.0013).abs() < 1e-9);
    assert_eq!(s.handoffs.iter().map(|h| h.kind).collect::<Vec<_>>(), [HandoffKind::Interrupt]);
}
