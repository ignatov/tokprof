//! The lines of a Junie CLI session log (`events.jsonl`), and the session they give.
//!
//! Each line is one JSON object with `kind` and `timestampMs`. Agent events are wrapped in
//! `SessionA2uxEvent` (`event.agentEvent`, with `kind` and `agent`). Every LLM call logs a
//! `LlmResponseMetadataEvent` whose `modelUsage` carries `model`, `cost` (USD), `inputTokens`
//! (uncached prompt tokens), `cacheInputTokens` (cache reads), `cacheCreateTokens` (cache
//! writes) and `outputTokens`. Main conversation turns also log `ContextWindowReportEvent`
//! (`used`, `size`, and in newer builds `snapshot.categories`), which distinguishes main-chain
//! requests from one-shot auxiliary calls (routing, task naming, thought summaries) that belong
//! to side chains so they do not break the main cache lineage.
//!
//! Tool blocks (`ViewFilesBlockUpdatedEvent`, `FileChangesBlockUpdatedEvent`,
//! `TerminalBlockUpdatedEvent`, `ToolBlockUpdatedEvent`, `McpBlockUpdatedEvent`,
//! `AskAsyncRequestUpdatedEvent`, `ChoiceRequestUpdatedEvent`, `CustomAgentBlockUpdatedEvent`)
//! share a `stepId` across their lifecycle (`IN_PROGRESS` -> `COMPLETED`/`FAILED`) and across
//! block refinement (e.g. `ToolBlockUpdatedEvent` -> `ViewFilesBlockUpdatedEvent`).
//!
//! The decoder keeps compact parsed events and builds the `Session` on `snapshot()` / `finish()`,
//! so snapshots never mutate the decoder and incremental feeds match whole-log reads.

use std::path::PathBuf;
use std::sync::Arc;

use foldhash::{HashMap, HashMapExt};
use tokprof_core::api::ApiId;
use tokprof_core::labels::{command_head, display_path, exit_line, first_line, message_label};
use tokprof_core::model::{
    Block, BlockKind, CallEnd, CallRecord, Chain, ChainKind, Class, HandoffKind, Outcome, Params, PromptDelta, ReminderKind, Request, Session, Shape,
    ToolClass, TypedMessage, Usage, input_head,
};
use tokprof_core::source::{AgentId, Decoder};
use tokprof_core::trigger::{CallClass, Pending, Trigger, VcsActions, command_class, vcs_actions};
use tokprof_logio::json::{self, Arena, Json, str_at, u64_at};

/// Approximate characters per token used to turn `ContextWindowReportEvent.snapshot.categories`
/// token estimates into `Block.chars` on the same scale as logged message text.
const CHARS_PER_TOKEN: u64 = 4;

/// How many nearby main-agent LLM events to inspect on either side when pairing a
/// `ContextWindowReportEvent` with its `LlmResponseMetadataEvent`.
const CW_MATCH_WINDOW: usize = 12;

/// A model name as tokprof writes it: dots in a `claude-` id become dashes (`claude-sonnet-4.5`
/// -> `claude-sonnet-4-5`), matching the built-in price table.
pub fn model_name(id: &str) -> String {
    if id.starts_with("claude-") { id.replace('.', "-") } else { id.to_string() }
}

/// The API whose prompt-cache rules apply to `model`.
fn api_of(model: &str) -> ApiId {
    if model.starts_with("claude-") {
        ApiId::Anthropic
    } else if model.starts_with("gpt-")
        || model.starts_with("o1-")
        || model.starts_with("o3-")
        || model.starts_with("o4-")
        || matches!(model, "o1" | "o3" | "o4")
    {
        ApiId::OpenAi
    } else {
        ApiId::Unknown
    }
}

/// Which agent emitted an `agentEvent`.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum AgentRef {
    Main,
    Sub { id: String, name: String },
}

impl AgentRef {
    fn from_json(v: Option<Json<'_>>) -> AgentRef {
        let Some(a) = v else { return AgentRef::Main };
        let kind = str_at(a, "kind").unwrap_or("MainAgent");
        let id = str_at(a, "id").unwrap_or("main");
        if kind == "MainAgent" || id == "main" {
            AgentRef::Main
        } else {
            let name = str_at(a, "name").filter(|s| !s.is_empty()).unwrap_or(id).to_string();
            AgentRef::Sub { id: id.to_string(), name }
        }
    }

    fn is_main(&self) -> bool {
        matches!(self, AgentRef::Main)
    }
}

/// Normalized tool call data collected from one block event.
#[derive(Clone, Debug)]
struct StepEvent {
    ms: i64,
    agent: AgentRef,
    step_id: String,
    /// Priority of this block kind: specific blocks (ViewFiles, FileChanges, Terminal, Mcp,
    /// Ask/Choice, CustomAgent) outrank generic `ToolBlockUpdatedEvent` updates sharing `stepId`.
    specificity: u8,
    tool: String,
    class: ToolClass,
    target: Option<String>,
    input: Option<String>,
    args_chars: u64,
    result_chars: u64,
    done: bool,
    asks_user: bool,
    vcs: VcsActions,
    outcome: Option<(Outcome, Option<String>)>,
}

/// One parsed line of `events.jsonl`.
#[derive(Clone, Debug)]
enum Line {
    UserPrompt { ms: i64, chars: u64, label: String },
    UserResponse { ms: i64, is_choice: bool },
    UserAsyncResponse { ms: i64 },
    TaskStarted,
    TaskState { ms: i64, canceled: bool },
    Interrupt { ms: i64 },
    Effort { effort: String },
    Cwd { path: String },
    Title { name: String },
    LlmSending { ms: i64, agent: AgentRef },
    LlmRetry { ms: i64, agent: AgentRef, attempt: u32, retrying: bool, error: Option<String> },
    LlmUsage { ms: i64, agent: AgentRef, model: String, usage: Usage, cost: Option<f64> },
    ContextWindow { agent: AgentRef, used: u64, size: u64, model: Option<String>, categories: Vec<(String, u64)> },
    Thought { agent: AgentRef, chars: u64 },
    Text { ms: i64, agent: AgentRef, chars: u64, ends_turn: bool, canceled: bool },
    SubagentBrief { name: String, chars: u64 },
    Step(StepEvent),
}

/// The leading `"kind":"..."` of a raw JSON line, read directly from bytes before UTF-8
/// validation. Returns `None` when the line does not start with `{"kind":"..."`.
pub(crate) fn leading_kind_bytes(raw: &[u8]) -> Option<&[u8]> {
    let i = json::skip_ws(raw, 0);
    let rest = raw.get(i..)?.strip_prefix(b"{\"kind\":\"")?;
    let end = rest.iter().position(|&b| b == b'"' || b == b'\\')?;
    (rest[end] == b'"').then_some(&rest[..end])
}

/// Top-level Junie event kinds seen in `events.jsonl` (versions 3659.7–4231.4).
pub(crate) const KNOWN_TOP_KINDS: &[&[u8]] = &[
    b"SessionA2uxEvent",
    b"UserPromptEvent",
    b"UserResponseEvent",
    b"UserAsyncResponseEvent",
    b"UserMessagesCommittedToHistory",
    b"TaskStartedEvent",
    b"TaskState",
    b"TaskContinueStopped",
    b"AgentTaskFailedEvent",
    b"SessionModelEffortSetEvent",
    b"ContextWindowInvalidatedEvent",
    b"SkillsStatusEvent",
    b"SystemMessageEvent",
    b"SessionCostTrajectorySnapshotEvent",
];

/// Fast-path scan of the nested `agentEvent.kind` in a `SessionA2uxEvent` line without building
/// any DOM nodes. Returns `None` if the line does not match the standard layout (caller falls
/// back to full parsing).
fn peek_a2ux_agent_event_kind(raw: &[u8]) -> Option<&[u8]> {
    // Typical prefix: `{"kind":"SessionA2uxEvent","event":{"state":"...","agentEvent":{"kind":"..."`
    // Walk top-level fields up to `"event"`, then inside `"event"` up to `"agentEvent"`, then `"kind"`.
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        if key == b"event" {
            return peek_agent_event_kind_in_event(raw, i);
        }
        i = json::skip_value(raw, i)?;
        i = json::skip_ws(raw, i);
        if raw.get(i) != Some(&b',') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
    }
}

fn peek_agent_event_kind_in_event(raw: &[u8], start: usize) -> Option<&[u8]> {
    let mut i = start;
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        if key == b"agentEvent" {
            return peek_kind_field(raw, i);
        }
        i = json::skip_value(raw, i)?;
        i = json::skip_ws(raw, i);
        if raw.get(i) != Some(&b',') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
    }
}

fn peek_kind_field(raw: &[u8], start: usize) -> Option<&[u8]> {
    let mut i = start;
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        if key == b"kind" {
            let (val, _) = read_plain_key(raw, i)?;
            return Some(val);
        }
        i = json::skip_value(raw, i)?;
        i = json::skip_ws(raw, i);
        if raw.get(i) != Some(&b',') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
    }
}

/// Reads an unescaped JSON string starting at the opening `"` at `at`.
#[inline]
fn read_plain_key(src: &[u8], at: usize) -> Option<(&[u8], usize)> {
    if src.get(at) != Some(&b'"') {
        return None;
    }
    let rest = &src[at + 1..];
    let end = rest.iter().position(|&b| b == b'"' || b == b'\\' || b < 0x20)?;
    (rest[end] == b'"').then_some((&rest[..end], at + 1 + end + 1))
}

/// Reads a JSON integer (`i64`) starting at `at`, returning `(value, next_pos)`.
#[inline]
fn read_i64_fast(src: &[u8], at: usize) -> Option<(i64, usize)> {
    let mut i = at;
    let neg = if src.get(i) == Some(&b'-') {
        i += 1;
        true
    } else {
        false
    };
    let start = i;
    let mut n: i64 = 0;
    while let Some(&b) = src.get(i) {
        if !b.is_ascii_digit() {
            break;
        }
        n = n.checked_mul(10)?.checked_add(i64::from(b - b'0'))?;
        i += 1;
    }
    if i == start || matches!(src.get(i), Some(b'.' | b'e' | b'E')) {
        return None;
    }
    Some((if neg { -n } else { n }, i))
}

/// Reads a JSON boolean starting at `at`, returning `(value, next_pos)`.
#[inline]
fn read_bool_fast(src: &[u8], at: usize) -> Option<(bool, usize)> {
    if src[at..].starts_with(b"true") {
        Some((true, at + 4))
    } else if src[at..].starts_with(b"false") {
        Some((false, at + 5))
    } else {
        None
    }
}

/// Fast zero-DOM parser for `FileChangesBlockUpdatedEvent` (which holds ~59% of all bytes in real
/// Junie logs because of `beforeContent`/`afterContent`) and `ResultBlockUpdatedEvent` (~11% of
/// bytes because of `changes`). Validates the entire JSON line to its closing `}` so truncated or
/// malformed lines are rejected identically to the full parser.
fn try_parse_heavy_a2ux<'a>(arena: &'a Arena, raw: &'a [u8], ae_kind: &[u8]) -> Option<Option<Line>> {
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    let mut ts_ms: Option<i64> = None;
    let mut parsed_ae: Option<Option<Line>> = None;

    if raw.get(i) == Some(&b'}') {
        return None;
    }
    loop {
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"timestampMs" => {
                let (v, end) = read_i64_fast(raw, i)?;
                ts_ms = Some(v);
                i = end;
            }
            b"event" => {
                let (ae, end) = parse_heavy_event_wrapper(arena, raw, i, ae_kind)?;
                parsed_ae = Some(ae);
                i = end;
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match *raw.get(i)? {
            b',' => i = json::skip_ws(raw, i + 1),
            b'}' => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    if json::skip_ws(raw, i) != raw.len() {
        return None;
    }
    let ms = ts_ms.unwrap_or(0);
    let maybe_line = parsed_ae?;
    let Some(mut line) = maybe_line else { return Some(None) };
    match &mut line {
        Line::Step(st) => st.ms = ms,
        Line::Text { ms: m, .. } => *m = ms,
        _ => {}
    }
    Some(Some(line))
}

fn parse_heavy_event_wrapper<'a>(arena: &'a Arena, raw: &'a [u8], start: usize, ae_kind: &[u8]) -> Option<(Option<Line>, usize)> {
    let mut i = start;
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((None, i + 1));
    }
    let mut out = None;
    loop {
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        if key == b"agentEvent" {
            let (ae, end) = match ae_kind {
                b"FileChangesBlockUpdatedEvent" => parse_file_changes_ae(arena, raw, i)?,
                b"ResultBlockUpdatedEvent" => parse_result_block_ae(arena, raw, i)?,
                _ => return None,
            };
            out = ae;
            i = end;
        } else {
            i = json::skip_value(raw, i)?;
        }
        i = json::skip_ws(raw, i);
        match *raw.get(i)? {
            b',' => i = json::skip_ws(raw, i + 1),
            b'}' => return Some((out, i + 1)),
            _ => return None,
        }
    }
}

struct FirstChange {
    has_before: bool,
    has_after: bool,
    path: Option<String>,
}

fn parse_file_changes_ae<'a>(arena: &'a Arena, raw: &'a [u8], start: usize) -> Option<(Option<Line>, usize)> {
    let mut i = start;
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((None, i + 1));
    }
    let mut agent = AgentRef::Main;
    let mut step_id: Option<String> = None;
    let mut status: Option<&str> = None;
    let mut first_change: Option<FirstChange> = None;
    let mut diff_bytes: u64 = 0;
    let mut details_chars: u64 = 0;

    loop {
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"agent" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                agent = AgentRef::from_json(Some(v));
                i = end;
            }
            b"stepId" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                step_id = v.as_str().map(str::to_string);
                i = end;
            }
            b"status" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                status = v.as_str();
                i = end;
            }
            b"details" => {
                let val_start = i;
                i = json::skip_value(raw, i)?;
                details_chars = (i - val_start).saturating_sub(2) as u64;
            }
            b"changes" => {
                if raw.get(i) != Some(&b'[') {
                    i = json::skip_value(raw, i)?;
                } else {
                    let (fc, bytes, end) = parse_changes_array(arena, raw, i)?;
                    first_change = fc;
                    diff_bytes = bytes;
                    i = end;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match *raw.get(i)? {
            b',' => i = json::skip_ws(raw, i + 1),
            b'}' => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }

    let Some(step_id) = step_id.filter(|s| !s.is_empty()) else {
        return Some((None, i));
    };
    let (tool, class, path) = match first_change {
        Some(FirstChange { has_before: true, has_after: true, path }) => ("edit", ToolClass::Edit, path),
        Some(FirstChange { has_before: false, has_after: true, path }) => ("create", ToolClass::Write, path),
        Some(FirstChange { has_before: true, has_after: false, path }) => ("delete", ToolClass::Delete, path),
        Some(FirstChange { has_before: false, has_after: false, path }) => ("edit", ToolClass::Edit, path),
        None => ("edit", ToolClass::Edit, None),
    };
    let (done, outcome) = step_status(status, None);
    let line = Line::Step(StepEvent {
        ms: 0,
        agent,
        step_id,
        specificity: 2,
        tool: tool.to_string(),
        class,
        target: path.clone(),
        input: path,
        args_chars: diff_bytes.max(1),
        result_chars: details_chars,
        done,
        asks_user: false,
        vcs: VcsActions::default(),
        outcome,
    });
    Some((Some(line), i))
}

fn parse_changes_array<'a>(arena: &'a Arena, raw: &'a [u8], start: usize) -> Option<(Option<FirstChange>, u64, usize)> {
    let mut i = json::skip_ws(raw, start + 1);
    if raw.get(i) == Some(&b']') {
        return Some((None, 0, i + 1));
    }
    let mut first: Option<FirstChange> = None;
    let mut total_delta: u64 = 0;
    loop {
        if raw.get(i) != Some(&b'{') {
            i = json::skip_value(raw, i)?;
        } else {
            let mut j = json::skip_ws(raw, i + 1);
            let mut has_before = false;
            let mut has_after = false;
            let mut before_rel: Option<String> = None;
            let mut after_rel: Option<String> = None;
            let mut before_abs: Option<String> = None;
            let mut after_abs: Option<String> = None;
            let mut before_len: u64 = 0;
            let mut after_len: u64 = 0;
            if raw.get(j) == Some(&b'}') {
                j += 1;
            } else {
                loop {
                    let (key, next) = read_plain_key(raw, j)?;
                    j = json::skip_ws(raw, next);
                    if raw.get(j) != Some(&b':') {
                        return None;
                    }
                    j = json::skip_ws(raw, j + 1);
                    match key {
                        b"beforeContent" => {
                            let s = j;
                            let is_null = raw[j..].starts_with(b"null");
                            j = json::skip_value(raw, j)?;
                            if !is_null {
                                has_before = true;
                                before_len = (j - s) as u64;
                            }
                        }
                        b"afterContent" => {
                            let s = j;
                            let is_null = raw[j..].starts_with(b"null");
                            j = json::skip_value(raw, j)?;
                            if !is_null {
                                has_after = true;
                                after_len = (j - s) as u64;
                            }
                        }
                        b"beforeRelativePath" if first.is_none() => {
                            let (v, end) = json::parse_value_bytes_at(arena, raw, j, false)?;
                            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                                has_before = true;
                                before_rel = Some(s.to_string());
                            }
                            j = end;
                        }
                        b"afterRelativePath" if first.is_none() => {
                            let (v, end) = json::parse_value_bytes_at(arena, raw, j, false)?;
                            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                                has_after = true;
                                after_rel = Some(s.to_string());
                            }
                            j = end;
                        }
                        b"beforeAbsolutePath" if first.is_none() => {
                            let (v, end) = json::parse_value_bytes_at(arena, raw, j, false)?;
                            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                                has_before = true;
                                before_abs = Some(s.to_string());
                            }
                            j = end;
                        }
                        b"afterAbsolutePath" if first.is_none() => {
                            let (v, end) = json::parse_value_bytes_at(arena, raw, j, false)?;
                            if let Some(s) = v.as_str().filter(|s| !s.is_empty()) {
                                has_after = true;
                                after_abs = Some(s.to_string());
                            }
                            j = end;
                        }
                        _ => {
                            j = json::skip_value(raw, j)?;
                        }
                    }
                    j = json::skip_ws(raw, j);
                    match *raw.get(j)? {
                        b',' => j = json::skip_ws(raw, j + 1),
                        b'}' => {
                            j += 1;
                            break;
                        }
                        _ => return None,
                    }
                }
            }
            // Estimate edit size from the content length change (or after_len for new files),
            // clamped so whole-file snapshots do not dwarf real prompts.
            let delta = if has_before && has_after { after_len.abs_diff(before_len).max(64) } else { after_len.max(before_len) };
            total_delta = total_delta.saturating_add(delta);
            if first.is_none() {
                let path = after_rel.or(after_abs).or(before_rel).or(before_abs);
                first = Some(FirstChange { has_before, has_after, path });
            }
            i = j;
        }
        i = json::skip_ws(raw, i);
        match *raw.get(i)? {
            b',' => i = json::skip_ws(raw, i + 1),
            b']' => return Some((first, total_delta, i + 1)),
            _ => return None,
        }
    }
}

fn parse_result_block_ae<'a>(arena: &'a Arena, raw: &'a [u8], start: usize) -> Option<(Option<Line>, usize)> {
    let mut i = start;
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((None, i + 1));
    }
    let mut agent = AgentRef::Main;
    let mut cancelled = false;
    let mut chars: u64 = 0;

    loop {
        let (key, next) = read_plain_key(raw, i)?;
        i = json::skip_ws(raw, next);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"agent" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                agent = AgentRef::from_json(Some(v));
                i = end;
            }
            b"cancelled" => {
                if let Some((b, end)) = read_bool_fast(raw, i) {
                    cancelled = b;
                    i = end;
                } else {
                    i = json::skip_value(raw, i)?;
                }
            }
            b"result" => {
                let s = i;
                i = json::skip_value(raw, i)?;
                if raw.get(s) == Some(&b'"') {
                    chars = (i - s).saturating_sub(2) as u64;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match *raw.get(i)? {
            b',' => i = json::skip_ws(raw, i + 1),
            b'}' => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    Some((Some(Line::Text { ms: 0, agent, chars, ends_turn: true, canceled: cancelled }), i))
}

fn step_status(status: Option<&str>, error_hint: Option<String>) -> (bool, Option<(Outcome, Option<String>)>) {
    match status {
        Some("COMPLETED" | "FINISHED") => (true, Some((Outcome::Worked, None))),
        Some("FAILED") => (true, Some((Outcome::Failed, error_hint))),
        Some("CANCELED" | "CANCELLED" | "REJECTED") => (true, Some((Outcome::Refused, None))),
        Some("DENIED") => (true, Some((Outcome::Denied, None))),
        _ => (false, None),
    }
}

/// Parses a single JSON line from raw bytes into a compact [`Line`].
fn parse_raw_line(arena: &Arena, raw: &[u8]) -> Option<Line> {
    if let Some(kind) = leading_kind_bytes(raw) {
        match kind {
            // Ignored top-level kinds: drop in nanoseconds before UTF-8 or JSON DOM.
            b"UserMessagesCommittedToHistory"
            | b"SkillsStatusEvent"
            | b"SessionCostTrajectorySnapshotEvent"
            | b"AgentTaskFailedEvent"
            | b"ContextWindowInvalidatedEvent"
            | b"SystemMessageEvent" => return None,
            b"SessionA2uxEvent" => {
                if let Some(ae_kind) = peek_a2ux_agent_event_kind(raw) {
                    match ae_kind {
                        b"EnvironmentVariablesUpdatedEvent"
                        | b"AgentPatchCreatedEvent"
                        | b"TipSuggestionCreatedEvent"
                        | b"NextPromptSuggestionEvent"
                        | b"AgentPlanUpdatedEvent"
                        | b"AgentFailureEvent"
                        | b"SubagentFinishedEvent" => return None,
                        b"AgentCurrentStatusUpdatedEvent" => {
                            // 70%+ of status events are empty or "Initializing MCP clients".
                            // Only send and retry statuses carry request timing and retry metadata.
                            if !contains_subslice(raw, b"LLM request") && !contains_subslice(raw, b"Retry ") && !contains_subslice(raw, b"Retrying ") {
                                return None;
                            }
                        }
                        b"FileChangesBlockUpdatedEvent" | b"ResultBlockUpdatedEvent" => {
                            if let Some(res) = try_parse_heavy_a2ux(arena, raw, ae_kind) {
                                return res;
                            }
                        }
                        _ => {}
                    }
                }
            }
            _ => {}
        }
    }

    let v = json::parse_unsorted_bytes(arena, raw)?;
    parse_json_line(v)
}

#[inline]
fn contains_subslice(haystack: &[u8], needle: &[u8]) -> bool {
    haystack.windows(needle.len()).any(|w| w == needle)
}

fn parse_json_line(v: Json<'_>) -> Option<Line> {
    let kind = str_at(v, "kind")?;
    let ms = v.get("timestampMs").and_then(|t| t.as_i64()).unwrap_or(0);
    match kind {
        "UserPromptEvent" => {
            let prompt = str_at(v, "prompt").or_else(|| str_at(v, "presentablePrompt"))?;
            let trimmed = prompt.trim();
            if trimmed.is_empty() {
                return None;
            }
            let label = message_label(trimmed);
            Some(Line::UserPrompt { ms, chars: prompt.chars().count() as u64, label })
        }
        "UserResponseEvent" => Some(Line::UserResponse { ms, is_choice: v.get("isChoice").and_then(|b| b.as_bool()).unwrap_or(false) }),
        "UserAsyncResponseEvent" => Some(Line::UserAsyncResponse { ms }),
        "TaskStartedEvent" => Some(Line::TaskStarted),
        "TaskState" => {
            let state = str_at(v, "state")?;
            let canceled = matches!(state, "CANCELED" | "CANCELLED");
            if canceled || state == "COMPLETED" { Some(Line::TaskState { ms, canceled }) } else { None }
        }
        "TaskContinueStopped" => Some(Line::Interrupt { ms }),
        "SessionModelEffortSetEvent" => {
            let effort = str_at(v, "effortWireId").filter(|s| !s.is_empty())?;
            Some(Line::Effort { effort: effort.to_string() })
        }
        "SessionA2uxEvent" => parse_a2ux(v, ms),
        _ => None,
    }
}

fn parse_a2ux(v: Json<'_>, ms: i64) -> Option<Line> {
    let ae = v.get("event")?.get("agentEvent")?;
    let kind = str_at(ae, "kind")?;
    let agent = AgentRef::from_json(ae.get("agent"));
    match kind {
        "CurrentDirectoryUpdatedEvent" => {
            let path = str_at(ae, "currentDirectory").filter(|s| !s.is_empty())?;
            Some(Line::Cwd { path: path.to_string() })
        }
        "AgentTaskNameUpdatedEvent" => {
            let name = str_at(ae, "name").map(str::trim).filter(|s| !s.is_empty())?;
            Some(Line::Title { name: name.to_string() })
        }
        "AgentCurrentStatusUpdatedEvent" => {
            let status = str_at(ae, "status")?;
            if status.starts_with("Sending ") && status.contains("LLM request") {
                Some(Line::LlmSending { ms, agent })
            } else if let Some((attempt, retrying, error)) = parse_retry_status(status) {
                Some(Line::LlmRetry { ms, agent, attempt, retrying, error })
            } else {
                None
            }
        }
        "LlmResponseMetadataEvent" => {
            let arr = ae.get("modelUsage")?.as_array()?;
            let m = arr.first().copied()?;
            let model = str_at(m, "model").filter(|s| !s.is_empty()).map(model_name)?;
            let usage = Usage {
                uncached: u64_at(m, "inputTokens"),
                cache_read: u64_at(m, "cacheInputTokens"),
                write_short: u64_at(m, "cacheCreateTokens"),
                write_long: 0,
                output: u64_at(m, "outputTokens"),
                reasoning: 0,
            };
            if usage.prompt() == 0 && usage.output == 0 {
                return None;
            }
            let cost = m.get("cost").and_then(|c| c.as_f64()).filter(|c| c.is_finite() && *c >= 0.0);
            Some(Line::LlmUsage { ms, agent, model, usage, cost })
        }
        "ContextWindowReportEvent" => {
            let used = u64_at(ae, "used");
            let size = u64_at(ae, "size");
            let snap = ae.get("snapshot");
            let model = snap.and_then(|s| str_at(s, "model")).filter(|s| !s.is_empty()).map(model_name);
            let mut categories = Vec::new();
            if let Some(cats) = snap.and_then(|s| s.get("categories")).and_then(|c| c.as_array()) {
                for c in cats {
                    if let Some(name) = str_at(*c, "category") {
                        let est = u64_at(*c, "estimatedTokens");
                        if est > 0 {
                            categories.push((name.to_string(), est));
                        }
                    }
                }
            }
            Some(Line::ContextWindow { agent, used, size, model, categories })
        }
        "AgentThoughtBlockUpdatedEvent" => {
            let chars = ae.get("text").and_then(|t| t.str_len()).unwrap_or(0) as u64;
            (chars > 0).then_some(Line::Thought { agent, chars })
        }
        "MarkdownBlockUpdatedEvent" => {
            let chars = ae.get("text").and_then(|t| t.str_len()).unwrap_or(0) as u64;
            (chars > 0).then_some(Line::Text { ms, agent, chars, ends_turn: false, canceled: false })
        }
        "ResultBlockUpdatedEvent" => {
            let chars = ae.get("result").and_then(|t| t.str_len()).unwrap_or(0) as u64;
            let canceled = ae.get("cancelled").and_then(|b| b.as_bool()).unwrap_or(false);
            Some(Line::Text { ms, agent, chars, ends_turn: true, canceled })
        }
        "SubagentSpawnedEvent" => {
            let name = str_at(ae, "name").filter(|s| !s.is_empty())?.to_string();
            let chars = ae.get("task").and_then(|t| t.str_len()).unwrap_or(0) as u64;
            Some(Line::SubagentBrief { name, chars })
        }
        "ViewFilesBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let path = ae
                .get("files")
                .and_then(|f| f.as_array())
                .and_then(|arr| arr.first())
                .and_then(|f| str_at(*f, "relativePath").or_else(|| str_at(*f, "absolutePath")))
                .filter(|s| !s.is_empty())
                .map(str::to_string);
            let details_chars = ae.get("details").and_then(|d| d.str_len()).unwrap_or(0) as u64;
            let (done, outcome) = step_status(str_at(ae, "status"), None);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity: 2,
                tool: "open".to_string(),
                class: ToolClass::Read,
                target: path.clone(),
                input: path,
                args_chars: 32,
                result_chars: details_chars,
                done,
                asks_user: false,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        "FileChangesBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let first = ae.get("changes").and_then(|c| c.as_array()).and_then(|a| a.first()).copied();
            let (tool, class, path) = match first {
                Some(ch) => {
                    let has_before = ch.get("beforeContent").is_some_and(|v| !v.is_null())
                        || str_at(ch, "beforeRelativePath").is_some()
                        || str_at(ch, "beforeAbsolutePath").is_some();
                    let has_after = ch.get("afterContent").is_some_and(|v| !v.is_null())
                        || str_at(ch, "afterRelativePath").is_some()
                        || str_at(ch, "afterAbsolutePath").is_some();
                    let p = str_at(ch, "afterRelativePath")
                        .or_else(|| str_at(ch, "afterAbsolutePath"))
                        .or_else(|| str_at(ch, "beforeRelativePath"))
                        .or_else(|| str_at(ch, "beforeAbsolutePath"))
                        .filter(|s| !s.is_empty())
                        .map(str::to_string);
                    match (has_before, has_after) {
                        (false, true) => ("create", ToolClass::Write, p),
                        (true, false) => ("delete", ToolClass::Delete, p),
                        _ => ("edit", ToolClass::Edit, p),
                    }
                }
                None => ("edit", ToolClass::Edit, None),
            };
            let details_chars = ae.get("details").and_then(|d| d.str_len()).unwrap_or(0) as u64;
            let (done, outcome) = step_status(str_at(ae, "status"), None);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity: 2,
                tool: tool.to_string(),
                class,
                target: path.clone(),
                input: path,
                args_chars: 64,
                result_chars: details_chars,
                done,
                asks_user: false,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        "TerminalBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let cmd = str_at(ae, "command").unwrap_or("");
            let exit = ae.get("exitCode").and_then(|e| e.as_i64());
            let status = str_at(ae, "status");
            let out_str = str_at(ae, "presentableOutput").or_else(|| str_at(ae, "output"));
            let err_hint = exit.filter(|&c| c != 0).map(|c| exit_line(c, out_str.unwrap_or(""))).or_else(|| out_str.and_then(first_line));
            let (done, mut outcome) = step_status(status, err_hint.clone());
            if done
                && let Some(code) = exit.filter(|&c| c != 0)
                && matches!(outcome, Some((Outcome::Worked, _)) | None)
            {
                outcome = Some((Outcome::Failed, err_hint.or_else(|| Some(exit_line(code, out_str.unwrap_or(""))))));
            }
            let result_chars = ae.get("output").and_then(|v| v.str_len()).or_else(|| ae.get("presentableOutput").and_then(|v| v.str_len())).unwrap_or(0) as u64;
            let head = command_head(cmd);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity: 2,
                tool: "bash".to_string(),
                class: ToolClass::Execute,
                target: (!head.is_empty()).then_some(head),
                input: input_head(cmd),
                args_chars: cmd.chars().count() as u64,
                result_chars,
                done,
                asks_user: false,
                vcs: vcs_actions(cmd),
                outcome,
            }))
        }
        "ToolBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let tool_type = str_at(ae, "toolType");
            let text = str_at(ae, "text").unwrap_or("");
            let (tool, class, target, input, specificity) = match tool_type {
                Some("Search") => {
                    let pat = quoted_pattern(text).or_else(|| input_head(text));
                    ("search", ToolClass::Search, pat, input_head(text), 2)
                }
                Some("Skill") => {
                    let name = str_at(ae, "skillName").or_else(|| str_at(ae, "details")).filter(|s| !s.is_empty()).map(str::to_string);
                    ("skill", ToolClass::Manage, name.clone(), name, 2)
                }
                _ => {
                    let (t, c) = infer_tool_from_text(text);
                    let tgt = str_at(ae, "details").and_then(input_head).or_else(|| input_head(text));
                    (t, c, tgt, input_head(text), 1)
                }
            };
            let result_chars = ae.get("output").and_then(|v| v.str_len()).or_else(|| ae.get("details").and_then(|v| v.str_len())).unwrap_or(0) as u64;
            let (done, outcome) = step_status(str_at(ae, "status"), None);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity,
                tool: tool.to_string(),
                class,
                target,
                input,
                args_chars: text.chars().count() as u64,
                result_chars,
                done,
                asks_user: false,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        "McpBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let raw_name = str_at(ae, "toolName").filter(|s| !s.is_empty()).unwrap_or("mcp");
            let target = raw_name.split_once('/').filter(|(s, _)| !s.is_empty()).map(|(s, _)| format!("mcp:{s}"));
            let raw_input = str_at(ae, "input").unwrap_or("");
            let head = first_json_string(raw_input).or_else(|| input_head(raw_input));
            let result_chars = ae.get("details").and_then(|v| v.str_len()).unwrap_or(0) as u64;
            let err_hint = str_at(ae, "details").and_then(first_line);
            let (done, outcome) = step_status(str_at(ae, "status"), err_hint);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity: 2,
                tool: raw_name.to_string(),
                class: ToolClass::Other,
                target,
                input: head,
                args_chars: raw_input.chars().count() as u64,
                result_chars,
                done,
                asks_user: false,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        "AskAsyncRequestUpdatedEvent" | "ChoiceRequestUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let title = str_at(ae, "title").unwrap_or("");
            let (done, outcome) = step_status(str_at(ae, "status"), None);
            Some(Line::Step(StepEvent {
                ms,
                agent,
                step_id,
                specificity: 2,
                tool: "ask_user".to_string(),
                class: ToolClass::Manage,
                target: None,
                input: input_head(title),
                args_chars: title.chars().count() as u64,
                result_chars: 0,
                done,
                asks_user: true,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        "CustomAgentBlockUpdatedEvent" => {
            let step_id = str_at(ae, "stepId").filter(|s| !s.is_empty())?.to_string();
            let name = str_at(ae, "name").filter(|s| !s.is_empty()).map(str::to_string);
            let result_chars = ae.get("details").and_then(|v| v.str_len()).unwrap_or(0) as u64;
            let err_hint = str_at(ae, "details").and_then(first_line);
            let (done, outcome) = step_status(str_at(ae, "status"), err_hint);
            // Spawned by the main conversation; the event's `agent` field names the subagent.
            Some(Line::Step(StepEvent {
                ms,
                agent: AgentRef::Main,
                step_id,
                specificity: 2,
                tool: "spawn_subagent".to_string(),
                class: ToolClass::Subagent,
                target: name.clone(),
                input: name,
                args_chars: 64,
                result_chars,
                done,
                asks_user: false,
                vcs: VcsActions::default(),
                outcome,
            }))
        }
        _ => None,
    }
}

/// Parses a Junie retry status such as
/// `"Connection to the model service failed. Retry 1/3 scheduled in 372 ms."` or
/// `"Connection to the model service failed. Retrying 1/3…"`.
/// Returns `(attempt, is_retrying_now, error_text)`.
fn parse_retry_status(status: &str) -> Option<(u32, bool, Option<String>)> {
    let (before, after, retrying) = if let Some((b, a)) = status.split_once(" Retrying ") {
        (b, a, true)
    } else if let Some(a) = status.strip_prefix("Retrying ") {
        ("", a, true)
    } else if let Some((b, a)) = status.split_once(" Retry ") {
        (b, a, false)
    } else {
        ("", status.strip_prefix("Retry ")?, false)
    };
    let digits = after.split(|c: char| !c.is_ascii_digit()).next()?;
    let attempt: u32 = digits.parse().ok().filter(|&n| n > 0)?;
    let err = before.trim();
    Some((attempt, retrying, (!err.is_empty()).then(|| err.to_string())))
}

/// Extracts `"<pattern>"` from a Search block label such as `Found "**/*" in crates`.
fn quoted_pattern(text: &str) -> Option<String> {
    let rest = text.split_once('"')?.1;
    let pat = rest.split_once('"')?.0;
    (!pat.is_empty()).then(|| input_head(pat)).flatten()
}

fn infer_tool_from_text(text: &str) -> (&'static str, ToolClass) {
    if text.starts_with("Open ") || text.starts_with("Read ") {
        ("open", ToolClass::Read)
    } else if text.starts_with("Create ") {
        ("create", ToolClass::Write)
    } else if text.starts_with("Edit ") || text.starts_with("Modify ") {
        ("edit", ToolClass::Edit)
    } else if text.starts_with("Delete ") {
        ("delete", ToolClass::Delete)
    } else if text.starts_with("Search") || text.starts_with("Find") || text.starts_with("Found ") {
        ("search", ToolClass::Search)
    } else if text.starts_with("Web") || text.starts_with("Fetch") {
        ("web_fetch", ToolClass::Fetch)
    } else {
        ("tool", ToolClass::Other)
    }
}

/// Extracts the first string value from a JSON object string (used for MCP tool inputs).
fn first_json_string(raw: &str) -> Option<String> {
    let arena = Arena::new();
    let v = json::parse_unsorted(&arena, raw)?;
    for (_, val) in v.as_object()? {
        if let Some(s) = val.as_str().and_then(input_head) {
            return Some(s);
        }
    }
    None
}

/// Sidecar facts read from files beside `events.jsonl` (`summary.json`, `session_metadata.json`,
/// `settings.json`).
#[derive(Clone, Debug, Default)]
pub(crate) struct Sidecars {
    pub project_dir: Option<String>,
    pub explicit_title: Option<String>,
    pub summary_title: Option<String>,
    pub initial_effort: Option<String>,
}

/// The decoder of one Junie session log.
pub struct Parser {
    agent: AgentId,
    id: String,
    home: PathBuf,
    sidecars: Sidecars,
    lines: Vec<Line>,
    arena: Arena,
}

impl Parser {
    pub(crate) fn new(agent: AgentId, id: String, home: PathBuf, sidecars: Sidecars) -> Parser {
        Parser { agent, id, home, sidecars, lines: Vec::new(), arena: Arena::new() }
    }

    pub(crate) fn feed_raw(&mut self, raw: &[u8]) {
        self.arena.reset();
        if let Some(line) = parse_raw_line(&self.arena, raw) {
            self.lines.push(line);
        }
        self.arena.reset();
    }
}

impl Decoder for Parser {
    fn feed(&mut self, record: &str) {
        self.feed_raw(record.as_bytes());
    }

    fn snapshot(&self) -> Session {
        Build::new(self).run(&self.lines)
    }

    fn finish(self: Box<Self>) -> Session {
        Build::new(&self).run(&self.lines)
    }
}

/// Merged state of one tool step across its `IN_PROGRESS` / `COMPLETED` updates.
struct MergedStep {
    agent: AgentRef,
    /// Index in `lines` of the first update that created this step.
    first_line: usize,
    /// Index in `lines` of the update that finished this step (or `first_line` if still running).
    end_line: usize,
    start_ms: i64,
    end_ms: Option<i64>,
    specificity: u8,
    tool: String,
    class: ToolClass,
    target: Option<String>,
    input: Option<String>,
    args_chars: u64,
    result_chars: u64,
    done: bool,
    asks_user: bool,
    vcs: VcsActions,
    outcome: Option<(Outcome, Option<String>)>,
}

impl MergedStep {
    fn from_event(line_idx: usize, ev: &StepEvent) -> MergedStep {
        MergedStep {
            agent: ev.agent.clone(),
            first_line: line_idx,
            end_line: line_idx,
            start_ms: ev.ms,
            end_ms: ev.done.then_some(ev.ms),
            specificity: ev.specificity,
            tool: ev.tool.clone(),
            class: ev.class,
            target: ev.target.clone(),
            input: ev.input.clone(),
            args_chars: ev.args_chars,
            result_chars: ev.result_chars,
            done: ev.done,
            asks_user: ev.asks_user,
            vcs: ev.vcs,
            outcome: ev.outcome.clone(),
        }
    }

    fn merge(&mut self, line_idx: usize, ev: &StepEvent) {
        if ev.specificity > self.specificity || (ev.specificity == self.specificity && (!self.done || ev.done)) {
            self.specificity = ev.specificity;
            self.tool = ev.tool.clone();
            self.class = ev.class;
            if ev.target.is_some() {
                self.target = ev.target.clone();
            }
            if ev.input.is_some() {
                self.input = ev.input.clone();
            }
            if ev.args_chars > self.args_chars {
                self.args_chars = ev.args_chars;
            }
            if ev.vcs.any() {
                self.vcs = ev.vcs;
            }
            self.asks_user |= ev.asks_user;
        }
        if ev.result_chars > self.result_chars {
            self.result_chars = ev.result_chars;
        }
        if ev.done && !self.done {
            self.done = true;
            self.end_line = line_idx;
            self.end_ms = Some(ev.ms.max(self.start_ms));
            self.outcome = ev.outcome.clone();
        } else if ev.done && ev.outcome.as_ref().is_some_and(|(o, _)| *o != Outcome::Worked) {
            self.outcome = ev.outcome.clone();
        }
    }
}

/// Which chain a `Line::LlmUsage` belongs to, plus its paired context-window report when any.
#[derive(Clone, Copy)]
struct LlmPlan {
    is_side: bool,
    cw_line: Option<usize>,
}

struct ChainState {
    name: String,
    kind: ChainKind,
    requests: Vec<Request>,
    held: usize,
    tail: Vec<usize>,
    pending: Pending,
    in_flight: bool,
    first_send_ms: Option<i64>,
    last_send_ms: Option<i64>,
    retries: u32,
    retry_started_attempt: u32,
    retry_error: Option<String>,
    shape_sent: bool,
}

impl ChainState {
    fn new(name: String, kind: ChainKind) -> ChainState {
        ChainState {
            name,
            kind,
            requests: Vec::new(),
            held: 0,
            tail: Vec::new(),
            pending: Pending::default(),
            in_flight: false,
            first_send_ms: None,
            last_send_ms: None,
            retries: 0,
            retry_started_attempt: 0,
            retry_error: None,
            shape_sent: false,
        }
    }

    fn clear_send(&mut self) {
        self.in_flight = false;
        self.first_send_ms = None;
        self.last_send_ms = None;
        self.retries = 0;
        self.retry_started_attempt = 0;
        self.retry_error = None;
    }
}

struct PendingCall {
    rec_idx: usize,
    blocks: Vec<usize>,
    outcome: Option<(Outcome, Option<String>)>,
    vcs: VcsActions,
}

struct Build<'a> {
    p: &'a Parser,
    s: Session,
    chains: Vec<ChainState>,
    side_chains: Vec<Chain>,
    by_subagent: HashMap<String, usize>,
    reported_usd: Option<f64>,
    shape_idx: Option<usize>,
    effort: Option<String>,
    /// Whether the main agent is currently executing a task (between TaskStarted and TurnEnd/TaskState).
    working: bool,
    /// Open `ask_user` question waiting for an answer.
    asking: bool,
    /// Subagent briefs keyed by subagent name (FIFO consumed when a subagent chain starts).
    briefs: HashMap<String, Vec<u64>>,
    /// Per-call metadata recorded during build and written into `Session` at the end.
    records: Vec<CallRecord>,
    call_blocks: Vec<PendingCall>,
}

impl<'a> Build<'a> {
    fn new(p: &'a Parser) -> Build<'a> {
        let mut s = Session::new(p.agent.clone(), p.id.clone());
        if let Some(dir) = &p.sidecars.project_dir {
            s.project = display_path(dir, None, &p.home);
            s.cwd = Some(dir.clone());
        }
        s.title = p.sidecars.explicit_title.clone().or_else(|| p.sidecars.summary_title.clone());
        Build {
            p,
            s,
            chains: vec![ChainState::new("main".to_string(), ChainKind::Main)],
            side_chains: Vec::new(),
            by_subagent: HashMap::new(),
            reported_usd: None,
            shape_idx: None,
            effort: p.sidecars.initial_effort.clone(),
            working: false,
            asking: false,
            briefs: HashMap::new(),
            records: Vec::new(),
            call_blocks: Vec::new(),
        }
    }

    fn run(mut self, lines: &[Line]) -> Session {
        // Pass 1a: pair MainAgent ContextWindowReportEvent lines with MainAgent LlmUsage lines.
        let llm_plan = pair_context_windows(lines);

        // Pass 1b: merge tool block updates sharing `(agent, stepId)`.
        let mut steps: Vec<MergedStep> = Vec::new();
        let mut step_by_key: HashMap<(AgentRef, &str), usize> = HashMap::new();
        for (idx, line) in lines.iter().enumerate() {
            if let Line::Step(ev) = line {
                let key = (ev.agent.clone(), ev.step_id.as_str());
                if let Some(&pos) = step_by_key.get(&key) {
                    steps[pos].merge(idx, ev);
                } else {
                    let pos = steps.len();
                    steps.push(MergedStep::from_event(idx, ev));
                    step_by_key.insert(key, pos);
                }
            }
        }

        // Index steps by their first_line and end_line, and associate each step with the latest
        // non-side LLM request of its agent before `first_line` (to attach ToolUse to `produced`).
        let mut produced_steps: HashMap<usize, Vec<usize>> = HashMap::new();
        let mut produced_thinking: HashMap<usize, u64> = HashMap::new();
        let mut produced_text: HashMap<usize, u64> = HashMap::new();
        let mut platform_steps: Vec<usize> = Vec::new();
        let mut step_ends_at: HashMap<usize, Vec<usize>> = HashMap::new();

        // Find the last non-side LLM line index for each agent as we walk lines once.
        let mut last_llm_by_agent: HashMap<AgentRef, usize> = HashMap::new();
        let mut first_line_to_step: HashMap<usize, Vec<usize>> = HashMap::new();
        for (si, st) in steps.iter().enumerate() {
            first_line_to_step.entry(st.first_line).or_default().push(si);
            if st.done {
                step_ends_at.entry(st.end_line).or_default().push(si);
            }
        }
        for (idx, line) in lines.iter().enumerate() {
            match line {
                Line::LlmUsage { agent, .. } => {
                    let is_side = llm_plan.get(&idx).is_some_and(|p| p.is_side);
                    if !is_side {
                        last_llm_by_agent.insert(agent.clone(), idx);
                    }
                }
                Line::Thought { agent, chars } => {
                    if let Some(&llm_idx) = last_llm_by_agent.get(agent) {
                        *produced_thinking.entry(llm_idx).or_default() += *chars;
                    }
                }
                Line::Text { agent, chars, .. } => {
                    if let Some(&llm_idx) = last_llm_by_agent.get(agent) {
                        *produced_text.entry(llm_idx).or_default() += *chars;
                    }
                }
                _ => {}
            }
            if let Some(sis) = first_line_to_step.get(&idx) {
                for &si in sis {
                    let agent = &steps[si].agent;
                    if let Some(&llm_idx) = last_llm_by_agent.get(agent) {
                        produced_steps.entry(llm_idx).or_default().push(si);
                    } else {
                        platform_steps.push(si);
                    }
                }
            }
        }

        // Build `Shape` once from the first `ContextWindowReportEvent` that carries snapshot
        // categories so the fingerprint stays stable across requests.
        for line in lines {
            if let Line::ContextWindow { agent, categories, .. } = line
                && agent.is_main()
                && !categories.is_empty()
            {
                self.shape_idx = self.build_shape(categories);
                if self.shape_idx.is_some() {
                    break;
                }
            }
        }

        // Map step index -> index in `self.call_blocks` so finished steps can attach their
        // `ToolResult` block to the same `CallRecord`.
        let mut call_slot: Vec<Option<usize>> = vec![None; steps.len()];
        let mut is_platform: Vec<bool> = vec![false; steps.len()];
        for &si in &platform_steps {
            is_platform[si] = true;
        }

        // Pass 2: replay lines in order to build messages, requests, calls and handoffs.
        for (idx, line) in lines.iter().enumerate() {
            match line {
                Line::Cwd { path } => {
                    if self.p.sidecars.project_dir.is_none() && self.s.project.is_empty() {
                        self.s.project = display_path(path, None, &self.p.home);
                    }
                    self.s.cwd = Some(path.clone());
                }
                Line::Title { name } => {
                    if self.p.sidecars.explicit_title.is_none() {
                        self.s.title = Some(name.clone());
                    }
                }
                Line::Effort { effort } => {
                    self.effort = Some(effort.clone());
                }
                Line::SubagentBrief { name, chars } => {
                    self.briefs.entry(name.clone()).or_default().push(*chars);
                }
                Line::TaskStarted => {
                    self.working = true;
                    self.chains[0].clear_send();
                }
                Line::UserPrompt { ms, chars, label } => {
                    self.s.typed.push(TypedMessage { ts_ms: *ms, label: label.clone() });
                    if self.working {
                        self.s.push_handoff(*ms, HandoffKind::TypedWhileWorking);
                    }
                    self.push_msg(0, vec![Block { kind: BlockKind::Prompt, class: Class::None, chars: *chars, tool: None, target: None }], true);
                    self.chains[0].pending.event(Trigger::Prompt);
                }
                Line::UserAsyncResponse { ms } => {
                    if self.asking {
                        self.asking = false;
                        self.s.push_handoff(*ms, HandoffKind::Answer);
                    }
                }
                Line::UserResponse { ms, is_choice } => {
                    if self.asking && *is_choice {
                        self.asking = false;
                        self.s.push_handoff(*ms, HandoffKind::Answer);
                    }
                }
                Line::TaskState { ms, canceled } => {
                    self.working = false;
                    self.asking = false;
                    self.chains[0].clear_send();
                    if *canceled {
                        self.s.push_handoff(*ms, HandoffKind::Interrupt);
                    }
                }
                Line::Interrupt { ms } => {
                    self.working = false;
                    self.asking = false;
                    self.chains[0].clear_send();
                    self.s.push_handoff(*ms, HandoffKind::Interrupt);
                }
                Line::LlmSending { ms, agent } => {
                    let ci = self.chain_of(agent);
                    let st = &mut self.chains[ci];
                    st.in_flight = true;
                    if st.retries == 0 {
                        st.first_send_ms = Some(*ms);
                        st.last_send_ms = Some(*ms);
                    }
                }
                Line::LlmRetry { ms, agent, attempt, retrying, error } => {
                    let ci = self.chain_of(agent);
                    let st = &mut self.chains[ci];
                    if st.in_flight {
                        st.first_send_ms.get_or_insert(*ms);
                        st.retries = st.retries.max(*attempt);
                        if let Some(err) = error {
                            st.retry_error = Some(err.clone());
                        }
                        if *retrying && *attempt > st.retry_started_attempt {
                            st.retry_started_attempt = *attempt;
                            st.last_send_ms = Some(*ms);
                        }
                    }
                }
                Line::Text { ms, agent, ends_turn, canceled, .. } => {
                    if agent.is_main() && *ends_turn {
                        self.working = false;
                        self.asking = false;
                        let kind = if *canceled { HandoffKind::Interrupt } else { HandoffKind::TurnEnd };
                        self.s.push_handoff(*ms, kind);
                    }
                }
                Line::LlmUsage { ms, agent, model, usage, cost } => {
                    if let Some(c) = cost {
                        *self.reported_usd.get_or_insert(0.0) += *c;
                    }
                    let plan = llm_plan.get(&idx).copied().unwrap_or(LlmPlan { is_side: false, cw_line: None });
                    if plan.is_side {
                        let req = Request {
                            ts_ms: *ms,
                            api: api_of(model),
                            model: model.clone(),
                            usage: *usage,
                            first_sent_ms: Some(*ms),
                            sent_ms: Some(*ms),
                            ended_ms: Some(*ms),
                            ..Request::default()
                        };
                        self.side_chains.push(Chain { name: "side".to_string(), kind: ChainKind::Side, requests: vec![req] });
                    } else {
                        let ci = self.chain_of(agent);
                        let context_window = plan.cw_line.and_then(|cwi| match &lines[cwi] {
                            Line::ContextWindow { size, .. } if *size > 0 => Some(*size),
                            _ => None,
                        });
                        let step_list = produced_steps.get(&idx).map(Vec::as_slice).unwrap_or(&[]);
                        let think = produced_thinking.get(&idx).copied().unwrap_or(0);
                        let text = produced_text.get(&idx).copied().unwrap_or(0);
                        self.push_request(ci, *ms, model, *usage, context_window, think, text, step_list, &steps, &mut call_slot);
                    }
                }
                Line::Step(_) => {
                    // Check if any platform step starts at this line.
                    if let Some(sis) = first_line_to_step.get(&idx) {
                        for &si in sis {
                            if is_platform[si] && call_slot[si].is_none() {
                                self.push_platform_step(si, &steps[si], &mut call_slot);
                            }
                            if steps[si].asks_user && steps[si].agent.is_main() && !self.asking {
                                self.asking = true;
                                self.s.push_handoff(steps[si].start_ms, HandoffKind::Question);
                            }
                        }
                    }
                    // Emit ToolResult blocks when steps finish at this line.
                    if let Some(sis) = step_ends_at.get(&idx) {
                        for &si in sis {
                            self.finish_step(si, &steps[si], &call_slot);
                        }
                    }
                }
                Line::ContextWindow { .. } | Line::Thought { .. } => {}
            }
        }

        // Write accumulated call metadata into Session.
        for PendingCall { rec_idx, blocks, outcome, vcs } in self.call_blocks {
            for &b in &blocks {
                self.s.call_of_block.insert(b, rec_idx as u32);
                if let Some((o, err)) = outcome.as_ref().filter(|(o, _)| *o != Outcome::Worked) {
                    self.s.call_ends.insert(b, CallEnd { outcome: *o, error: err.clone() });
                }
            }
            if vcs.any() && !blocks.is_empty() && outcome.as_ref().is_none_or(|(o, _)| *o == Outcome::Worked) {
                self.s.vcs.insert(blocks[0], vcs);
            }
        }
        self.s.calls = self.records;
        self.s.reported_usd = self.reported_usd;
        self.s.chains = self.chains.into_iter().map(|c| Chain { name: c.name, kind: c.kind, requests: c.requests }).collect();
        self.s.chains.extend(self.side_chains);
        self.s
    }

    fn build_shape(&mut self, categories: &[(String, u64)]) -> Option<usize> {
        let start = self.s.blocks.len();
        let mut system_chars = 0u64;
        for (cat, est_tokens) in categories {
            let chars = est_tokens.saturating_mul(CHARS_PER_TOKEN);
            if chars == 0 || cat == "messages_and_tool_results" {
                continue;
            }
            let block = match cat.as_str() {
                "system_instructions" => {
                    system_chars += chars;
                    Block { kind: BlockKind::System, class: Class::None, chars, tool: None, target: None }
                }
                "built_in_tools" => Block { kind: BlockKind::Tools, class: Class::None, chars, tool: None, target: None },
                "project_context" => Block {
                    kind: BlockKind::Reminder,
                    class: Class::Reminder(ReminderKind::Instructions),
                    chars,
                    tool: None,
                    target: Some("instructions".into()),
                },
                "skill_listings" => {
                    Block { kind: BlockKind::Reminder, class: Class::Reminder(ReminderKind::Skills), chars, tool: None, target: Some("skills".into()) }
                }
                "custom_agent_listings" => {
                    Block { kind: BlockKind::Reminder, class: Class::Reminder(ReminderKind::Other), chars, tool: None, target: Some("agents".into()) }
                }
                other => Block { kind: BlockKind::Reminder, class: Class::Reminder(ReminderKind::Other), chars, tool: None, target: Some(other.to_string()) },
            };
            self.s.blocks.push(block);
        }
        let end = self.s.blocks.len();
        if end == start {
            return None;
        }
        let idx = self.s.shapes.len();
        self.s.shapes.push(Shape { blocks: start..end, fingerprint: 1, tool_names: Vec::new(), system_chars });
        Some(idx)
    }

    fn chain_of(&mut self, agent: &AgentRef) -> usize {
        match agent {
            AgentRef::Main => 0,
            AgentRef::Sub { id, name } => {
                if let Some(&ci) = self.by_subagent.get(id) {
                    return ci;
                }
                let ci = self.chains.len();
                self.chains.push(ChainState::new(format!("subagent: {name}"), ChainKind::Subagent));
                self.by_subagent.insert(id.clone(), ci);
                // Attach the brief logged by `SubagentSpawnedEvent` when present.
                if let Some(q) = self.briefs.get_mut(name)
                    && !q.is_empty()
                {
                    let chars = q.remove(0);
                    if chars > 0 {
                        self.push_msg(ci, vec![Block { kind: BlockKind::Prompt, class: Class::None, chars, tool: None, target: None }], true);
                        self.chains[ci].pending.event(Trigger::Prompt);
                    }
                }
                ci
            }
        }
    }

    fn push_msg(&mut self, chain: usize, blocks: Vec<Block>, starts_turn: bool) {
        let m = self.s.push_message(blocks, starts_turn);
        self.chains[chain].tail.push(m);
    }

    #[allow(clippy::too_many_arguments)]
    fn push_request(
        &mut self,
        chain: usize,
        ended: i64,
        model: &str,
        usage: Usage,
        context_window: Option<u64>,
        think_chars: u64,
        text_chars: u64,
        step_indices: &[usize],
        steps: &[MergedStep],
        call_slot: &mut [Option<usize>],
    ) {
        let mut prod_blocks = Vec::new();
        if think_chars > 0 {
            prod_blocks.push(Block { kind: BlockKind::Thinking, class: Class::None, chars: think_chars, tool: None, target: None });
        }
        if text_chars > 0 {
            prod_blocks.push(Block { kind: BlockKind::Text, class: Class::None, chars: text_chars, tool: None, target: None });
        }
        let first_tool_block = self.s.blocks.len() + prod_blocks.len();
        let mut made: Vec<(usize, usize)> = Vec::new();
        for (offset, &si) in step_indices.iter().enumerate() {
            let st = &steps[si];
            let target = self.format_target(st);
            prod_blocks.push(Block { kind: BlockKind::ToolUse, class: Class::Tool(st.class), chars: st.args_chars, tool: Some(st.tool.clone()), target });
            made.push((si, first_tool_block + offset));
        }

        let produced = (!prod_blocks.is_empty()).then(|| self.s.push_message(prod_blocks, false));
        let st = &mut self.chains[chain];
        let ts_ms = st.requests.last().map_or(ended, |r| r.ts_ms.max(ended));
        let sent = st.last_send_ms.filter(|&s| s <= ts_ms).unwrap_or(ts_ms);
        let first_sent = st.first_send_ms.filter(|&f| f <= sent).unwrap_or(sent);
        let retries = st.retries;
        let retry_error = st.retry_error.take().map(Arc::from);
        st.clear_send();
        let tail = std::mem::take(&mut st.tail);
        let keep = st.held;
        st.held += tail.len();
        let shape = if chain == 0 && !st.shape_sent && self.shape_idx.is_some() {
            st.shape_sent = true;
            self.shape_idx
        } else {
            None
        };
        let trigger = st.pending.trigger().or((!st.requests.is_empty()).then_some(Trigger::Continuation));
        let activity = st.pending.activity();
        st.pending = Pending::default();
        let params = if chain == 0 { self.effort.as_ref().map(|e| Params { effort: Some(e.clone()), settings: Vec::new() }) } else { None };
        st.tail.extend(produced);
        st.requests.push(Request {
            ts_ms,
            api: api_of(model),
            model: model.to_string(),
            usage,
            params,
            prompt: Some(PromptDelta { shape, keep, tail }),
            produced,
            context_window,
            trigger,
            activity,
            first_sent_ms: Some(first_sent),
            sent_ms: Some(sent),
            ended_ms: Some(ts_ms),
            retries,
            retry_error,
            ..Request::default()
        });

        // Register CallRecords for the tool calls this request produced.
        for (si, b) in made {
            let step = &steps[si];
            let call_class = call_class_of(step);
            self.chains[chain].pending.call(call_class);
            let input = self.format_input(step);
            let rec_idx = self.records.len();
            self.records.push(CallRecord {
                start_ms: Some(step.start_ms),
                end_ms: step.end_ms,
                done: step.done,
                background: false,
                asks_user: step.asks_user,
                input,
            });
            let slot = self.call_blocks.len();
            self.call_blocks.push(PendingCall { rec_idx, blocks: vec![b], outcome: step.outcome.clone(), vcs: step.vcs });
            call_slot[si] = Some(slot);
        }
    }

    fn push_platform_step(&mut self, si: usize, step: &MergedStep, call_slot: &mut [Option<usize>]) {
        let target = self.format_target(step);
        let input = self.format_input(step);
        let block = Block { kind: BlockKind::ToolUse, class: Class::Tool(step.class), chars: step.args_chars, tool: Some(step.tool.clone()), target };
        let m = self.s.push_message(vec![block], false);
        let b = self.s.messages[m].blocks.start;
        self.s.platform_calls.push(b);
        let rec_idx = self.records.len();
        self.records.push(CallRecord {
            start_ms: Some(step.start_ms),
            end_ms: step.end_ms,
            done: step.done,
            background: false,
            asks_user: step.asks_user,
            input,
        });
        let slot = self.call_blocks.len();
        self.call_blocks.push(PendingCall { rec_idx, blocks: vec![b], outcome: step.outcome.clone(), vcs: step.vcs });
        call_slot[si] = Some(slot);
    }

    fn finish_step(&mut self, si: usize, step: &MergedStep, call_slot: &[Option<usize>]) {
        if step.asks_user && step.agent.is_main() && self.asking {
            self.asking = false;
            if let Some(end) = step.end_ms
                && step.outcome.as_ref().is_none_or(|(o, _)| *o == Outcome::Worked)
            {
                self.s.push_handoff(end, HandoffKind::Answer);
            }
        }
        let Some(slot) = call_slot[si] else { return };
        // Platform calls do not add a ToolResult into any model prompt.
        let block0 = self.call_blocks[slot].blocks[0];
        if self.s.platform_calls.contains(&block0) {
            return;
        }
        let target = self.format_target(step);
        let b = self.s.blocks.len();
        let ci = self.chain_of(&step.agent);
        self.push_msg(
            ci,
            vec![Block { kind: BlockKind::ToolResult, class: Class::Tool(step.class), chars: step.result_chars, tool: Some(step.tool.clone()), target }],
            false,
        );
        self.call_blocks[slot].blocks.push(b);
    }

    fn format_target(&self, step: &MergedStep) -> Option<String> {
        let raw = step.target.as_deref()?;
        match step.class {
            ToolClass::Read | ToolClass::Edit | ToolClass::Write | ToolClass::Delete | ToolClass::Move => {
                Some(display_path(raw, self.s.cwd.as_deref(), &self.p.home))
            }
            _ => Some(raw.to_string()),
        }
    }

    fn format_input(&self, step: &MergedStep) -> Option<String> {
        match step.class {
            ToolClass::Read | ToolClass::Edit | ToolClass::Write | ToolClass::Delete | ToolClass::Move => self.format_target(step),
            _ => step.input.clone(),
        }
    }
}

fn call_class_of(step: &MergedStep) -> CallClass {
    match step.class {
        ToolClass::Read | ToolClass::Search => CallClass::Reading,
        ToolClass::Edit | ToolClass::Write | ToolClass::Delete | ToolClass::Move => CallClass::Editing,
        ToolClass::Execute | ToolClass::ExecuteOutput => step.input.as_deref().map_or(CallClass::System, command_class),
        ToolClass::Fetch => CallClass::Web,
        ToolClass::Subagent => CallClass::Subagents,
        _ => CallClass::OtherTools,
    }
}

/// Pairs `ContextWindowReportEvent` lines of `MainAgent` with their `LlmResponseMetadataEvent`
/// lines. Newer Junie builds emit the report right before the LLM usage line; older builds emit it
/// right after (sometimes separated by 1–3 auxiliary calls). When at least one context-window
/// report exists for `MainAgent`, unpaired `MainAgent` LLM calls are marked as side calls so they
/// do not disrupt the main conversation's cache lineage.
fn pair_context_windows(lines: &[Line]) -> HashMap<usize, LlmPlan> {
    let mut main_llms: Vec<(usize, u64, &str)> = Vec::new();
    let mut main_cws: Vec<(usize, u64, Option<&str>)> = Vec::new();
    for (idx, line) in lines.iter().enumerate() {
        match line {
            Line::LlmUsage { agent, model, usage, .. } if agent.is_main() => {
                main_llms.push((idx, usage.prompt(), model.as_str()));
            }
            Line::ContextWindow { agent, used, model, .. } if agent.is_main() => {
                main_cws.push((idx, *used, model.as_deref()));
            }
            _ => {}
        }
    }

    let mut plan: HashMap<usize, LlmPlan> = HashMap::with_capacity(main_llms.len());
    if main_cws.is_empty() {
        for &(llm_idx, _, _) in &main_llms {
            plan.insert(llm_idx, LlmPlan { is_side: false, cw_line: None });
        }
        return plan;
    }

    let mut used_llm = vec![false; main_llms.len()];
    for &(cw_idx, cw_used, cw_model) in &main_cws {
        // Position of first main LLM after `cw_idx`.
        let split = main_llms.partition_point(|&(li, _, _)| li < cw_idx);
        let mut matched: Option<usize> = None;
        for dist in 0..CW_MATCH_WINDOW {
            // Check after `cw_idx` first (current Junie 4231+ emits CW right before LLM).
            if let Some(pos) = split.checked_add(dist).filter(|&p| p < main_llms.len())
                && !used_llm[pos]
            {
                let (_, pt, m) = main_llms[pos];
                if pt == cw_used && cw_model.is_none_or(|cm| cm == m) {
                    matched = Some(pos);
                    break;
                }
            }
            // Then check before `cw_idx` (older Junie 3659–3959 emits CW after LLM).
            if let Some(pos) = split.checked_sub(dist + 1)
                && !used_llm[pos]
            {
                let (_, pt, m) = main_llms[pos];
                if pt == cw_used && cw_model.is_none_or(|cm| cm == m) {
                    matched = Some(pos);
                    break;
                }
            }
        }
        if let Some(pos) = matched {
            used_llm[pos] = true;
            plan.insert(main_llms[pos].0, LlmPlan { is_side: false, cw_line: Some(cw_idx) });
        }
    }

    for (pos, &(llm_idx, _, _)) in main_llms.iter().enumerate() {
        if !used_llm[pos] {
            plan.insert(llm_idx, LlmPlan { is_side: true, cw_line: None });
        }
    }
    plan
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn model_and_api_rules() {
        assert_eq!(model_name("claude-sonnet-5.5"), "claude-sonnet-5-5");
        assert_eq!(model_name("gpt-6-luna"), "gpt-6-luna");
        assert_eq!(model_name("gemini-4-neon"), "gemini-4-neon");
        assert_eq!(api_of("claude-sonnet-5-5"), ApiId::Anthropic);
        assert_eq!(api_of("gpt-6-luna"), ApiId::OpenAi);
        assert_eq!(api_of("o3-mini"), ApiId::OpenAi);
        assert_eq!(api_of("gemini-4-neon"), ApiId::Unknown);
        assert_eq!(api_of("Qwen/Qwen3.6-27B-FP8"), ApiId::Unknown);
    }

    #[test]
    fn heavy_file_changes_fast_path_matches_full_and_rejects_truncated() {
        let line = concat!(
            r#"{"kind":"SessionA2uxEvent","event":{"state":"IN_PROGRESS","agentEvent":{"kind":"FileChangesBlockUpdatedEvent","#,
            r#""agent":{"kind":"MainAgent","id":"main","name":"main","type":"LINEAR"},"stepId":"s1","status":"COMPLETED","#,
            r#""changes":[{"beforeContent":{"kind":"TextFileContent","text":"old line\n"},"afterContent":{"kind":"TextFileContent","text":"new line\n"},"#,
            r#""beforeRelativePath":"src/a.rs","afterRelativePath":"src/a.rs"}],"details":"Updated src/a.rs"}},"timestampMs":1793617205000}"#,
        );
        let arena = Arena::new();
        let parsed = parse_raw_line(&arena, line.as_bytes()).expect("valid line");
        match parsed {
            Line::Step(st) => {
                assert_eq!(
                    (st.ms, st.tool.as_str(), st.class, st.target.as_deref(), st.done),
                    (1793617205000, "edit", ToolClass::Edit, Some("src/a.rs"), true)
                );
            }
            other => panic!("unexpected {other:?}"),
        }
        // Truncated line must be rejected completely.
        assert!(parse_raw_line(&arena, &line.as_bytes()[..line.len() / 2]).is_none());
    }

    #[test]
    fn search_pattern_extraction() {
        assert_eq!(quoted_pattern(r#"Found "**/*" in crates"#).as_deref(), Some("**/*"));
        assert_eq!(quoted_pattern("no quotes"), None);
    }

    #[test]
    fn pair_context_windows_handles_before_and_after() {
        let main_u = |ms, pt| Line::LlmUsage {
            ms,
            agent: AgentRef::Main,
            model: "gemini-4-neon".into(),
            usage: Usage { uncached: pt, ..Usage::default() },
            cost: Some(0.01),
        };
        let side_u = |ms, pt| Line::LlmUsage {
            ms,
            agent: AgentRef::Main,
            model: "gpt-6-luna".into(),
            usage: Usage { uncached: pt, ..Usage::default() },
            cost: Some(0.0001),
        };
        let cw = |used, model: Option<&str>| Line::ContextWindow {
            agent: AgentRef::Main,
            used,
            size: 500_000,
            model: model.map(str::to_string),
            categories: Vec::new(),
        };
        // New layout (CW before LLM) + side call + old layout (CW after LLM with side call in between).
        let lines = vec![side_u(1, 500), cw(10_000, Some("gemini-4-neon")), main_u(2, 10_000), main_u(3, 15_000), side_u(4, 300), cw(15_000, None)];
        let plan = pair_context_windows(&lines);
        assert!(plan[&0].is_side);
        assert!(!plan[&2].is_side && plan[&2].cw_line == Some(1));
        assert!(!plan[&3].is_side && plan[&3].cw_line == Some(5));
        assert!(plan[&4].is_side);
    }

    #[test]
    fn retries_captured_and_trailing_echo_ignored() {
        assert_eq!(
            parse_retry_status("Connection to the model service failed. Retry 1/3 scheduled in 372 ms."),
            Some((1, false, Some("Connection to the model service failed.".to_string())))
        );
        assert_eq!(
            parse_retry_status("Connection to the model service failed. Retrying 2/3… (2 LLM requests recovering)"),
            Some((2, true, Some("Connection to the model service failed.".to_string())))
        );
        assert_eq!(parse_retry_status("Sending LLM request"), None);

        let status = |ms: i64, text: &str| {
            format!(
                r#"{{"kind":"SessionA2uxEvent","event":{{"state":"IN_PROGRESS","agentEvent":{{"kind":"AgentCurrentStatusUpdatedEvent","agent":{{"kind":"MainAgent","id":"main","name":"main"}},"status":"{text}"}}}},"timestampMs":{ms}}}"#
            )
        };
        let llm = |ms: i64, in_t: u64| {
            format!(
                r#"{{"kind":"SessionA2uxEvent","event":{{"state":"IN_PROGRESS","agentEvent":{{"kind":"LlmResponseMetadataEvent","agent":{{"kind":"MainAgent","id":"main","name":"main"}},"modelUsage":[{{"model":"gemini-4-neon","cost":0.05,"inputTokens":{in_t},"cacheInputTokens":0,"cacheCreateTokens":0,"outputTokens":100}}]}}}},"timestampMs":{ms}}}"#
            )
        };
        let mut p = Parser::new(AgentId::unknown("junie"), "s1".into(), PathBuf::from("/Users/u"), Sidecars::default());
        for line in [
            status(1_000, "Sending LLM request"),
            status(5_000, "Connection to the model service failed. Retry 1/3 scheduled in 372 ms."),
            status(5_375, "Connection to the model service failed. Retrying 1/3…"),
            status(5_376, "Connection to the model service failed. Retrying 1/3…"),
            llm(9_000, 10_000),
            // Trailing status echo right after the response must not leak into the next request.
            status(9_001, "Connection to the model service failed. Retrying 1/3…"),
            status(10_000, "Sending LLM request"),
            llm(12_000, 11_000),
        ] {
            p.feed(&line);
        }
        let s = Box::new(p).finish();
        assert_eq!(s.chains.len(), 1);
        assert_eq!(s.chains[0].requests.len(), 2);
        let r0 = &s.chains[0].requests[0];
        assert_eq!((r0.first_sent_ms, r0.sent_ms, r0.ended_ms, r0.retries), (Some(1_000), Some(5_375), Some(9_000), 1));
        assert_eq!(r0.retry_error.as_deref(), Some("Connection to the model service failed."));
        let r1 = &s.chains[0].requests[1];
        assert_eq!((r1.first_sent_ms, r1.sent_ms, r1.ended_ms, r1.retries), (Some(10_000), Some(10_000), Some(12_000), 0));
        assert_eq!(r1.retry_error, None);
    }
}
