//! Claude Code transcripts: `~/.claude/projects/<project>/<session>.jsonl`, with subagents in
//! `<session>/subagents/agent-<id>.jsonl`.
//!
//! Since 2.1.300 Claude Code also writes request-audit records into the transcript:
//! - `api-request-shape`: tools and system prompt, keyed by `shapeHash`;
//! - `api-request-blob`: messages that cannot be derived from transcript lines, keyed by the
//!   SHA-256 of their canonical JSON;
//! - `api-request`: per request, `keep` messages of the previous request of the same
//!   (agentId, querySource) stream plus the `tail` message hashes, the shape and parameters.
//!
//! Assistant lines point at their request with `requestRef`. Messages without a blob are found
//! by hashing transcript `user` messages and `assistant` messages merged by message id. Older
//! transcripts have no request records; their requests keep `prompt: None`.

use std::collections::BTreeSet;
use std::hash::{DefaultHasher, Hash, Hasher};
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock};

use anyhow::Result;
use foldhash::{HashMap, HashMapExt, HashSet, HashSetExt};
#[cfg(unix)]
use rayon::prelude::*;
#[cfg(test)]
use serde_json::{Value, json};
use tokprof_core::api::ApiId;
use tokprof_core::labels::{display_path, message_label};
use tokprof_core::model::{
    Block, BlockKind, CallEnd, CallRecord, Chain, ChainKind, Class, Compaction, CompactionTrigger, HandoffKind, Origin, Params, PromptDelta, ReminderKind,
    Request, Session, Shape, ToolClass, TypedMessage, Usage, WakeSource,
};
use tokprof_core::source::{AgentId, Decoder};
use tokprof_core::trigger::{CallClass, Pending, Trigger};
use tokprof_logio::Needle;
use tokprof_logio::json::{self, Arena, CanonicalHash, Json, Sink, canonical_string, canonical_string_without, json_len, len_at, str_at, ts_ms, u64_at};
#[cfg(test)]
use tokprof_logio::{canonical_hash, parse_ts_ms};

use crate::tools::{self, asks_the_user, call_class, tool_target};

/// Size an image is counted as, in characters (roughly 1,400 tokens).
const IMAGE_CHARS: u64 = 5_000;

/// How Claude Code's notices after an idle compaction start. The terminal compacts during the
/// break and writes "Compacted while idle, before the prompt cache expired · turn off with …"
/// (seen in 2.1.302–2.1.310). A session without the terminal UI swaps in a summary written during
/// the break at the next turn and writes "Compacted using a summary written while you were away ·
/// turn off with …" (found in the 2.1.316 binary, not yet seen in a log).
const IDLE_NOTICES: [&str; 2] = ["Compacted while idle", "Compacted using a summary written while you were away"];

/// What tells that a line is worth reading, before it is read.
struct Marks {
    /// The start of a `type` field; `KINDS` are the values that count.
    kind: Needle,
    compact_boundary: Needle,
    idle_notices: [Needle; 2],
    /// A message the user typed while the agent worked.
    queued_command: Needle,
    /// Tools that became available, among them MCP servers' tools.
    deferred_tools: Needle,
    /// An attempt of a request that failed and is sent again.
    api_error: Needle,
}

/// The values of `type` of the lines read: `assistant`, `user`, the request-audit lines, which
/// start with `api-request`, `cost-state`, `ai-title` and `custom-title`.
const KINDS_BYTES: &[&[u8]] = &[b"assistant\"", b"user\"", b"api-request", b"cost-state\"", b"ai-title\"", b"custom-title\""];

/// Compact hash key for message and shape digests: 32 raw bytes on the stack for all 64-char hex
/// SHA-256 digests (zero heap allocation, zero hex formatting), falling back to an owned string
/// for synthetic test keys.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
enum MsgHash {
    Sha([u8; 32]),
    Other(String),
}

impl MsgHash {
    #[inline]
    fn from_str(s: &str) -> MsgHash {
        match json::parse_hex32(s.as_bytes()) {
            Some(bytes) => MsgHash::Sha(bytes),
            None => MsgHash::Other(s.to_string()),
        }
    }

    #[inline]
    fn from_bytes(b: &[u8]) -> MsgHash {
        match json::parse_hex32(b) {
            Some(bytes) => MsgHash::Sha(bytes),
            None => MsgHash::Other(tokprof_logio::from_utf8_or_lossy(b).into_owned()),
        }
    }
}

static MARKS: LazyLock<Marks> = LazyLock::new(|| Marks {
    kind: Needle::new("\"type\":\""),
    compact_boundary: Needle::new("\"compact_boundary\""),
    idle_notices: IDLE_NOTICES.map(Needle::new),
    queued_command: Needle::new("\"queued_command\""),
    deferred_tools: Needle::new("\"deferred_tools_delta\""),
    api_error: Needle::new("\"api_error\""),
});

/// How the canonical form of an `assistant` message starts and ends around its content items:
/// its keys sorted, `content` before `role`.
const MESSAGE_START: &str = "{\"content\":[";
const MESSAGE_END: &str = "],\"role\":\"assistant\"}";

/// What `subagents/agent-<id>.meta.json` tells about a subagent.
#[derive(Clone, Debug, Default)]
pub(crate) struct AgentMeta {
    pub(crate) agent_type: Option<String>,
    /// The few words the parent agent described the task with.
    pub(crate) description: Option<String>,
    /// The parent's tool call that started the subagent.
    pub(crate) tool_use_id: Option<String>,
}

#[derive(Clone)]
struct ApiRequest {
    id: String,
    stream: (String, String),
    ts_ms: i64,
    version: Option<String>,
    keep: usize,
    tail: Vec<MsgHash>,
    shape: Option<MsgHash>,
    params: Params,
    /// An `api_error` line followed the attempt, with the error's text: Claude Code sends the
    /// request again.
    failed: Option<Option<String>>,
}

/// The attempts of a stream that failed with an API error since its latest other request: the
/// first one's send, how many, the last error, and where the latest one is (chain, request).
struct FailedAttempts {
    first_ms: i64,
    count: u32,
    error: Option<String>,
    latest: (usize, usize),
}

/// An `api_error` line of a chain without request-audit lines: its time, the delay before the
/// next attempt, and the error's text.
#[derive(Clone)]
struct ApiError {
    ts_ms: i64,
    retry_in_ms: i64,
    error: Option<String>,
}

/// What the `usage` of a response says: its own counts, and its `iterations` when it has several,
/// as a response that consulted the advisor does.
#[derive(Clone, Default)]
struct LoggedUsage {
    total: Usage,
    iterations: Vec<Iteration>,
}

/// One of the `iterations` of a `usage`: whether its `type` is `advisor_message`, its `model`,
/// and its counts.
#[derive(Clone)]
struct Iteration {
    advisor: bool,
    model: Option<String>,
    usage: Usage,
}

#[derive(Clone)]
struct Response {
    ts_ms: i64,
    model: String,
    usage: LoggedUsage,
    message_id: Option<String>,
    version: Option<String>,
    agent_id: String,
    sidechain: bool,
    request_ref: Option<String>,
    /// The skill, MCP server or plugin Claude Code attributes the response to, or for the main
    /// conversation the origin of the turn it answers.
    origin: Option<String>,
    /// What the chain logged since its previous response.
    trigger: Option<Trigger>,
    activity: Option<CallClass>,
    /// The `entrypoint` of the response's line: the program that ran Claude Code.
    client: Option<Arc<str>>,
    /// The latest `user` line of its chain before the response's first line: its send when the
    /// transcript has no `api-request` lines.
    input_ms: Option<i64>,
    /// The latest `timestamp` of the response's lines.
    ended_ms: i64,
    /// The `api_error` lines of its chain between its input and its first line.
    errors: Vec<ApiError>,
}

/// The response whose lines are being read: Claude Code writes a response one content block per
/// line, and requests send it back merged.
#[derive(Clone)]
struct Partial {
    /// Its `message.id`.
    id: String,
    /// The message index of the first non-empty line, so single-line responses avoid cloning
    /// blocks; multi-line responses materialize `blocks` and append subsequent lines directly
    /// without keeping raw JSON lines or re-parsing them.
    first_msg: Option<usize>,
    /// Extracted blocks once more than one non-empty line has been seen.
    blocks: Vec<Block>,
    /// `(relative_block_idx, call_id)` for blocks in the merged message.
    block_calls: Vec<(usize, String)>,
    /// The hash of the merged message, up to its content items so far, and how many they are.
    hash: CanonicalHash,
    items: usize,
    /// The hash of the merged message while all its items are of one line: that line's hash.
    single: Option<MsgHash>,
}

/// Reads a Claude Code transcript, one line at a time.
#[derive(Clone)]
pub(crate) struct Parser {
    session: Session,
    home: PathBuf,
    subagent_file: bool,
    /// For a subagent transcript: what its meta file says, and the file, which is read again
    /// when it said nothing, as when it was not written yet.
    pub(crate) agent: Option<AgentMeta>,
    pub(crate) meta_file: Option<PathBuf>,
    /// For a main transcript: what its subagents' meta files say, by agent id, and their
    /// directory, where the file of an agent started later is read when it is asked about. So a
    /// parser that is kept and fed a growing transcript gives what a new one gives.
    pub(crate) metas: HashMap<String, AgentMeta>,
    pub(crate) metas_dir: Option<PathBuf>,
    /// Tool calls that started a subagent, with what their response was attributed to.
    launched_by: HashMap<String, String>,
    agent_origins: HashMap<String, Option<String>>,
    /// Origin of the work the latest user message of the main conversation started.
    turn: Option<String>,
    /// The latest title, and whether the user gave it; the user's own wins.
    title: Option<(String, bool)>,
    msg_by_hash: HashMap<MsgHash, usize>,
    msg_by_assistant_id: HashMap<String, usize>,
    tools_by_id: HashMap<String, (String, Option<String>)>,
    shapes_by_hash: HashMap<MsgHash, usize>,
    requests: Vec<ApiRequest>,
    responses: Vec<Response>,
    response_by_key: HashMap<String, usize>,
    assistant: Option<Partial>,
    /// `compact_boundary` lines: time and `compactMetadata.trigger`.
    compactions: Vec<(i64, Option<String>)>,
    /// Times of the notices Claude Code writes after an idle compaction, in either mode.
    idle_notices: Vec<i64>,
    /// Between a `compact_boundary` and the next response, where an idle notice can come.
    after_boundary: bool,
    /// Per chain (agent id, sidechain): what it logged since its latest response.
    pending: HashMap<(String, bool), Pending>,
    /// The trigger and activity each response's message id was first seen with.
    trigger_by_message: HashMap<String, (Option<Trigger>, Option<CallClass>)>,
    /// The highest `totalCostUSD` of each run of Claude Code's counter, keyed by `startTime`. A resumed
    /// process restores the counter with its `startTime`; a new `startTime` is a count from zero.
    counter_runs: Vec<(Option<i64>, f64)>,
    /// The latest `entrypoint` value, shared by the responses that repeat it.
    client: Option<Arc<str>>,
    /// Whether a line has named an `entrypoint` yet: the first one tells whether a program ran
    /// the session.
    entrypoint_seen: bool,
    /// The `message.id` of the response that ended the main conversation's latest turn, and where
    /// that end is in the session's hand-offs: a later line of the response moves the end.
    last_end: Option<(String, usize)>,
    /// The questions the main conversation asked the user, by tool call id, until the answer.
    questions: HashSet<String>,
    /// Per chain (agent id, sidechain): the time of its latest `user` line.
    last_input: HashMap<(String, bool), i64>,
    /// Per chain: the `api_error` lines since its latest `user` line or response.
    api_errors: HashMap<(String, bool), Vec<ApiError>>,
    /// The calls that did not work, by tool call id.
    call_ends: HashMap<String, CallEnd>,
    /// The call and result blocks of each tool call id, in every message that holds them.
    blocks_by_call: HashMap<String, Vec<usize>>,
    /// The calls whose shell command committed, pushed or opened a pull request, by call id.
    vcs_by_call: HashMap<String, tokprof_core::trigger::VcsActions>,
    /// The times and flags of each tool call, and its place in that list by call id.
    calls: Vec<CallRecord>,
    call_by_id: HashMap<String, usize>,
    /// The MCP servers of the tool lists and deferred-tool lines.
    mcp_servers: BTreeSet<String>,
    /// Where the values of the line being read live; it holds nothing between lines.
    arena: Arena,
    /// The canonical form of the content items of a line, while it is hashed twice.
    items: String,
}

impl Parser {
    pub(crate) fn new(agent: AgentId, fallback_id: String, subagent_file: bool, home: PathBuf) -> Parser {
        Parser {
            session: Session::new(agent, fallback_id),
            home,
            subagent_file,
            agent: None,
            meta_file: None,
            metas: HashMap::new(),
            metas_dir: None,
            launched_by: HashMap::new(),
            agent_origins: HashMap::new(),
            turn: None,
            title: None,
            msg_by_hash: HashMap::new(),
            msg_by_assistant_id: HashMap::new(),
            tools_by_id: HashMap::new(),
            shapes_by_hash: HashMap::new(),
            requests: Vec::new(),
            responses: Vec::new(),
            response_by_key: HashMap::new(),
            assistant: None,
            compactions: Vec::new(),
            idle_notices: Vec::new(),
            after_boundary: false,
            pending: HashMap::new(),
            trigger_by_message: HashMap::new(),
            counter_runs: Vec::new(),
            client: None,
            entrypoint_seen: false,
            last_end: None,
            questions: HashSet::new(),
            last_input: HashMap::new(),
            api_errors: HashMap::new(),
            call_ends: HashMap::new(),
            blocks_by_call: HashMap::new(),
            vcs_by_call: HashMap::new(),
            calls: Vec::new(),
            call_by_id: HashMap::new(),
            mcp_servers: BTreeSet::new(),
            arena: Arena::new(),
            items: String::new(),
        }
    }

    /// Reads a whole transcript file into a [`Session`]. Large files (`>= 32 MiB` on Unix) are
    /// split on newline boundaries and parsed/hashed across Rayon worker threads via `read_at`
    /// before deterministic sequential state assembly, producing the exact same `Session` as
    /// line-by-line decoding.
    pub(crate) fn read_whole_file(mut self, path: &Path) -> Result<Session> {
        #[cfg(unix)]
        {
            const PARALLEL_THRESHOLD: u64 = 32 * 1024 * 1024;
            const CHUNK_SIZE: u64 = 2 * 1024 * 1024;
            if let Ok(meta) = std::fs::metadata(path)
                && meta.len() >= PARALLEL_THRESHOLD
                && let Some(session) = self.try_read_whole_parallel(path, meta.len(), CHUNK_SIZE)?
            {
                return Ok(session);
            }
        }
        tokprof_logio::for_each_raw_line(path, |raw| self.feed_raw(raw))?;
        Ok(self.into_session())
    }

    #[cfg(unix)]
    fn try_read_whole_parallel(&mut self, path: &Path, file_len: u64, chunk_size: u64) -> Result<Option<Session>> {
        let file = std::fs::File::open(path)?;
        let n_chunks = file_len.div_ceil(chunk_size) as usize;
        if n_chunks <= 1 {
            return Ok(None);
        }
        let ranges: Vec<(u64, u64)> = (0..n_chunks)
            .map(|k| {
                let start = (k as u64) * chunk_size;
                let end = (start + chunk_size).min(file_len);
                (start, end)
            })
            .collect();

        // Parse each chunk in parallel: every worker reads its own byte window via `read_at`,
        // adjusts to exact newline boundaries so every line belongs to exactly one chunk, runs
        // zero-DOM skipping and SHA-256 hashing in parallel, and emits compact `ChunkEvent`s.
        let subagent_file = self.subagent_file;
        let parsed_chunks: Vec<Option<Vec<ChunkEvent>>> =
            ranges.into_par_iter().map(|(start, end)| parse_chunk_at(&file, file_len, start, end, subagent_file)).collect();

        // If any chunk observed a concurrent file truncation, fall back cleanly to streaming read.
        if parsed_chunks.iter().any(Option::is_none) {
            return Ok(None);
        }

        for chunk in parsed_chunks.into_iter().flatten() {
            for ev in chunk {
                self.apply_chunk_event(ev);
            }
        }
        // Take ownership via `into_session` on a replaced self so caller gets the exact Session.
        let placeholder = Parser::new(self.session.agent.clone(), String::new(), self.subagent_file, self.home.clone());
        let finished = std::mem::replace(self, placeholder);
        Ok(Some(finished.into_session()))
    }

    #[cfg(unix)]
    fn apply_chunk_event(&mut self, ev: ChunkEvent) {
        match ev {
            ChunkEvent::User(u) => self.apply_pre_user(u),
            ChunkEvent::Blob(b) => {
                if !self.entrypoint_seen
                    && let Some(ep) = b.entrypoint.as_deref().filter(|e| !e.is_empty())
                {
                    self.entrypoint_seen = true;
                    self.session.scripted = ep == "sdk-cli";
                }
                if !self.msg_by_hash.contains_key(&b.hash) {
                    let mut blocks = b.blocks;
                    let base = self.session.blocks.len();
                    for (rel, id) in b.block_calls {
                        if blocks[rel].kind == BlockKind::ToolResult
                            && let Some((tool, target)) = self.tools_by_id.get(&id)
                        {
                            blocks[rel].tool = Some(tool.clone());
                            blocks[rel].target = target.clone();
                        }
                        self.blocks_by_call.entry(id).or_default().push(base + rel);
                    }
                    let idx = self.session.push_message(blocks, b.is_prompt);
                    self.msg_by_hash.insert(b.hash, idx);
                }
            }
            ChunkEvent::ApiRequest { entrypoint, req } => {
                if !self.entrypoint_seen
                    && let Some(ep) = entrypoint.as_deref().filter(|e| !e.is_empty())
                {
                    self.entrypoint_seen = true;
                    self.session.scripted = ep == "sdk-cli";
                }
                if let Some(req) = req {
                    self.requests.push(req);
                }
            }
            ChunkEvent::Shape { entrypoint, hash, raw } => {
                if !self.entrypoint_seen
                    && let Some(ep) = entrypoint.as_deref().filter(|e| !e.is_empty())
                {
                    self.entrypoint_seen = true;
                    self.session.scripted = ep == "sdk-cli";
                }
                if !self.shapes_by_hash.contains_key(&hash) {
                    self.feed_raw(&raw);
                }
            }
            ChunkEvent::Raw(raw) => self.feed_raw(&raw),
        }
    }

    #[cfg(unix)]
    fn apply_pre_user(&mut self, u: PreUser) {
        if !self.entrypoint_seen
            && let Some(ep) = u.entrypoint.as_deref().filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        if let Some(id) = u.session_id.as_deref()
            && self.session.id != id
            && self.responses.is_empty()
            && self.requests.is_empty()
        {
            self.session.id = id.to_string();
        }
        if self.session.cwd.is_none()
            && let Some(c) = u.cwd.as_deref()
        {
            self.session.cwd = Some(c.to_string());
            self.session.project = display_path(c, None, &self.home);
        }
        let chain_key = |subagent_file: bool| {
            if subagent_file { (String::new(), false) } else { (u.agent_id.clone().unwrap_or_default(), u.sidechain) }
        };
        if let Some(ts) = u.ts {
            let chain = chain_key(self.subagent_file);
            self.api_errors.remove(&chain);
            self.last_input.insert(chain, ts);
        }
        let Some(msg) = u.msg else { return };
        for (id, end) in msg.call_ends {
            self.call_ends.insert(id, end);
        }
        for id in &msg.tool_result_ids {
            let Some(&at) = self.call_by_id.get(id.as_str()) else { continue };
            let tool = self.tools_by_id.get(id.as_str()).map(|(t, _)| t.as_str()).unwrap_or_default();
            let call = &mut self.calls[at];
            if call.done {
                continue;
            }
            call.done = true;
            call.end_ms = u.ts;
            call.background = (u.background_task && tool == "Bash") || (u.async_agent && matches!(tool, "Agent" | "Task"));
        }
        if !self.msg_by_hash.contains_key(&msg.hash) {
            let mut blocks = msg.blocks;
            let base = self.session.blocks.len();
            for (rel, id) in msg.block_calls {
                if blocks[rel].kind == BlockKind::ToolResult
                    && let Some((tool, target)) = self.tools_by_id.get(&id)
                {
                    blocks[rel].tool = Some(tool.clone());
                    blocks[rel].target = target.clone();
                }
                self.blocks_by_call.entry(id).or_default().push(base + rel);
            }
            let idx = self.session.push_message(blocks, msg.is_prompt);
            self.msg_by_hash.insert(msg.hash, idx);
        }
        let prompt = msg.prompt_text.as_deref();
        let event = prompt.and_then(user_event);
        if let Some(event) = event {
            let chain = chain_key(self.subagent_file);
            self.pending.entry(chain).or_default().event(event);
        }
        if !u.meta
            && !u.sidechain
            && !self.subagent_file
            && let Some(origin) = prompt.and_then(|t| self.turn_origin(t))
        {
            self.turn = Some(origin);
        }
        let main = !u.meta && !self.subagent_file && !u.sidechain && u.agent_id.as_deref().is_none_or(str::is_empty);
        if main
            && event == Some(Trigger::Prompt)
            && let Some(text) = prompt
        {
            let ts_ms = u.ts.unwrap_or(0);
            let label = typed_label(text);
            if self.session.typed.last().is_none_or(|m| m.ts_ms != ts_ms || m.label != label) {
                self.session.typed.push(TypedMessage { ts_ms, label });
            }
        }
        if main {
            let kind = prompt.and_then(user_handoff);
            let mut answered = false;
            if !self.questions.is_empty() {
                for id in &msg.tool_result_ids {
                    answered |= self.questions.remove(id.as_str());
                }
            }
            if let Some(kind) = kind.or(answered.then_some(HandoffKind::Answer))
                && let Some(ts_ms) = u.ts
            {
                self.session.push_handoff(ts_ms, kind);
            }
        }
    }

    #[cfg(test)]
    fn line(&mut self, line: &str) {
        self.feed_raw(line.as_bytes());
    }

    /// Processes a raw JSONL line directly from bytes, filtering irrelevant lines before UTF-8
    /// validation and using zero-DOM selective paths for `user`, `api-request-blob`,
    /// `api-request-shape`, `api-request`, and `assistant`.
    pub(crate) fn feed_raw(&mut self, raw: &[u8]) {
        let hint = classify_raw(raw, self.after_boundary);
        match hint {
            LineHint::Skip => return,
            LineHint::Blob => {
                let mut arena = std::mem::take(&mut self.arena);
                let handled = self.try_blob_raw(raw, &arena);
                arena.reset();
                self.arena = arena;
                if handled {
                    return;
                }
            }
            LineHint::User => {
                let mut arena = std::mem::take(&mut self.arena);
                let handled = self.try_user_raw(raw, &arena);
                arena.reset();
                self.arena = arena;
                if handled {
                    return;
                }
            }
            LineHint::Shape => {
                let mut arena = std::mem::take(&mut self.arena);
                let handled = self.try_shape_raw(raw, &arena);
                arena.reset();
                self.arena = arena;
                if handled {
                    return;
                }
            }
            LineHint::ApiRequest => {
                let mut arena = std::mem::take(&mut self.arena);
                let handled = self.try_api_request_raw(raw, &arena);
                arena.reset();
                self.arena = arena;
                if handled {
                    return;
                }
            }
            LineHint::Assistant => {
                let mut arena = std::mem::take(&mut self.arena);
                let handled = self.try_assistant_raw(raw, &arena);
                arena.reset();
                self.arena = arena;
                if handled {
                    return;
                }
            }
            LineHint::Full => {}
        }
        let mut arena = std::mem::take(&mut self.arena);
        if let Some(v) = json::parse_bytes(&arena, raw) {
            self.record(v);
        }
        arena.reset();
        self.arena = arena;
    }

    /// Takes a line that was read.
    fn record(&mut self, v: Json<'_>) {
        if !self.entrypoint_seen
            && let Some(entrypoint) = str_at(v, "entrypoint").filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            // `claude -p` runs as `sdk-cli`.
            self.session.scripted = entrypoint == "sdk-cli";
        }
        match str_at(v, "type") {
            Some("user") => self.user(v),
            Some("attachment") => self.attachment(v),
            Some("assistant") => {
                self.after_boundary = false;
                self.assistant(v)
            }
            Some("api-request") => self.api_request(v),
            Some("api-request-blob") => {
                if let (Some(hash), Some(msg)) = (str_at(v, "hash"), v.get("message")) {
                    let key = MsgHash::from_str(hash);
                    if !self.msg_by_hash.contains_key(&key) {
                        let idx = self.add_message_of(msg, false);
                        self.msg_by_hash.insert(key, idx);
                    }
                }
            }
            Some("api-request-shape") => {
                if let (Some(hash), Some(shape)) = (str_at(v, "shapeHash"), v.get("shape")) {
                    let key = MsgHash::from_str(hash);
                    if !self.shapes_by_hash.contains_key(&key) {
                        let idx = self.add_shape(shape);
                        self.shapes_by_hash.insert(key, idx);
                    }
                }
            }
            Some("system") if str_at(v, "subtype") == Some("compact_boundary") => {
                if let Some(ts) = ts_ms(v.get("timestamp")) {
                    let trigger = v.get("compactMetadata").and_then(|m| str_at(m, "trigger")).map(str::to_string);
                    self.compactions.push((ts, trigger));
                    self.after_boundary = true;
                }
            }
            Some("system") if str_at(v, "subtype") == Some("api_error") => self.api_error(v),
            Some("system")
                if str_at(v, "subtype") == Some("informational") && str_at(v, "content").is_some_and(|c| IDLE_NOTICES.iter().any(|n| c.starts_with(n))) =>
            {
                if let Some(ts) = ts_ms(v.get("timestamp")) {
                    self.idle_notices.push(ts);
                }
            }
            Some("cost-state") => {
                if let Some(usd) = v.get("totalCostUSD").and_then(|n| n.as_f64()) {
                    let start = v.get("startTime").and_then(|n| n.as_i64());
                    match self.counter_runs.iter_mut().find(|(s, _)| *s == start) {
                        Some((_, top)) => *top = top.max(usd),
                        None => self.counter_runs.push((start, usd)),
                    }
                    self.session.reported_usd = Some(self.counter_runs.iter().map(|(_, usd)| usd).sum());
                }
            }
            Some("ai-title") => self.note_title(str_at(v, "aiTitle"), false),
            Some("custom-title") => self.note_title(str_at(v, "customTitle"), true),
            _ => {}
        }
    }

    fn note_title(&mut self, title: Option<&str>, custom: bool) {
        let Some(title) = title.map(|t| t.trim().trim_start_matches("[archived]").trim()).filter(|t| !t.is_empty()) else { return };
        if custom || !self.title.as_ref().is_some_and(|(_, c)| *c) {
            self.title = Some((title.to_string(), custom));
        }
    }

    fn note_meta(&mut self, v: Json<'_>) {
        if let Some(id) = str_at(v, "sessionId")
            && self.session.id != id
            && self.responses.is_empty()
            && self.requests.is_empty()
        {
            self.session.id = id.to_string();
        }
        if self.session.cwd.is_none()
            && let Some(cwd) = str_at(v, "cwd")
        {
            self.session.cwd = Some(cwd.to_string());
            self.session.project = display_path(cwd, None, &self.home);
        }
    }

    fn user(&mut self, v: Json<'_>) {
        self.note_meta(v);
        let ts = ts_ms(v.get("timestamp"));
        let agent_id = str_at(v, "agentId");
        let sidechain = flag(v, "isSidechain");
        let meta = flag(v, "isMeta");
        let rejected = v.get("permissionDecision").and_then(|d| str_at(d, "decision")) == Some("reject");
        let result = v.get("toolUseResult").filter(|r| r.is_object());
        let background_task = result.and_then(|r| str_at(r, "backgroundTaskId")).is_some_and(|t| !t.is_empty());
        let async_agent = result.is_some_and(|r| r.get("isAsync").and_then(|b| b.as_bool()) == Some(true) && str_at(r, "status") == Some("async_launched"));
        self.apply_user_fields(ts, agent_id, sidechain, meta, rejected, background_task, async_agent, v.get("message"));
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_user_fields(
        &mut self,
        ts: Option<i64>,
        agent_id: Option<&str>,
        sidechain: bool,
        meta: bool,
        rejected: bool,
        background_task: bool,
        async_agent: bool,
        msg: Option<Json<'_>>,
    ) {
        let chain_key = |subagent_file: bool| {
            if subagent_file { (String::new(), false) } else { (agent_id.unwrap_or_default().to_string(), sidechain) }
        };
        if let Some(ts) = ts {
            let chain = chain_key(self.subagent_file);
            self.api_errors.remove(&chain);
            self.last_input.insert(chain, ts);
        }
        let Some(msg) = msg else { return };
        self.note_call_ends_with(rejected, msg);
        self.note_results_with(ts, background_task, async_agent, msg);
        let mut h = CanonicalHash::new();
        h.value(msg);
        let hash = MsgHash::Sha(h.finish_bytes());
        if !self.msg_by_hash.contains_key(&hash) {
            let idx = self.add_message_of(msg, meta);
            self.msg_by_hash.insert(hash, idx);
        }
        let prompt = if !meta { prompt_text(msg) } else { None };
        let event = prompt.and_then(user_event);
        if let Some(event) = event {
            let chain = chain_key(self.subagent_file);
            self.pending.entry(chain).or_default().event(event);
        }
        if !meta
            && !sidechain
            && !self.subagent_file
            && let Some(origin) = prompt.and_then(|t| self.turn_origin(t))
        {
            self.turn = Some(origin);
        }
        let main = !meta && !self.subagent_file && !sidechain && agent_id.is_none_or(str::is_empty);
        if main
            && event == Some(Trigger::Prompt)
            && let Some(text) = prompt
        {
            let ts_ms = ts.unwrap_or(0);
            let label = typed_label(text);
            if self.session.typed.last().is_none_or(|m| m.ts_ms != ts_ms || m.label != label) {
                self.session.typed.push(TypedMessage { ts_ms, label });
            }
        }
        if main {
            self.note_user_handoffs_with(ts, prompt, msg);
        }
    }

    /// Selective zero-DOM top-level reader for `user` lines: skips `toolUseResult` body (~35% of
    /// Claude log bytes) and unrelated metadata via NEON `skip_value`, parsing only `"message"`.
    /// Returns `true` if handled completely (or rejected cleanly), `false` to fall back to full
    /// `json::parse_bytes`.
    fn try_user_raw(&mut self, raw: &[u8], arena: &Arena) -> bool {
        let mut i = json::skip_ws(raw, 0);
        if raw.get(i) != Some(&b'{') {
            return false;
        }
        i = json::skip_ws(raw, i + 1);
        if raw.get(i) == Some(&b'}') {
            return false;
        }
        let mut is_user = false;
        let mut entrypoint: Option<&str> = None;
        let mut session_id: Option<&str> = None;
        let mut cwd: Option<&str> = None;
        let mut ts: Option<i64> = None;
        let mut agent_id: Option<&str> = None;
        let mut is_sidechain = false;
        let mut is_meta = false;
        let mut rejected = false;
        let mut background_task = false;
        let mut async_agent = false;
        let mut msg: Option<Json<'_>> = None;

        let need_entrypoint = !self.entrypoint_seen;
        let need_session_id = self.responses.is_empty() && self.requests.is_empty();
        let need_cwd = self.session.cwd.is_none();

        loop {
            if raw.get(i) != Some(&b'"') {
                return false;
            }
            let k_start = i + 1;
            let Some((k_end, _, k_esc, _)) = json::scan_string_bytes(raw, k_start) else { return false };
            if k_esc {
                return false;
            }
            let key = &raw[k_start..k_end - 1];
            i = json::skip_ws(raw, k_end);
            if raw.get(i) != Some(&b':') {
                return false;
            }
            i = json::skip_ws(raw, i + 1);
            match key {
                b"type" => {
                    let Some((end, s)) = read_plain_ascii_str(raw, i) else { return false };
                    is_user = s == "user";
                    if !is_user {
                        return false;
                    }
                    i = end;
                }
                b"entrypoint" if need_entrypoint => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    entrypoint = v.as_str();
                    i = end;
                }
                b"sessionId" if need_session_id => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    session_id = v.as_str();
                    i = end;
                }
                b"cwd" if need_cwd => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    cwd = v.as_str();
                    i = end;
                }
                b"timestamp" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        ts = json::parse_rfc3339_ms(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        ts = ts_ms(Some(v));
                        i = end;
                    }
                }
                b"agentId" if !self.subagent_file => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    agent_id = v.as_str();
                    i = end;
                }
                b"isSidechain" => {
                    let Some((b, end)) = read_bool_or_skip(raw, i) else { return false };
                    is_sidechain = b;
                    i = end;
                }
                b"isMeta" => {
                    let Some((b, end)) = read_bool_or_skip(raw, i) else { return false };
                    is_meta = b;
                    i = end;
                }
                b"permissionDecision" => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    rejected = str_at(v, "decision") == Some("reject");
                    i = end;
                }
                b"toolUseResult" => {
                    let Some((bg, asyn, end)) = scan_tool_use_result_raw(raw, i) else { return false };
                    background_task = bg;
                    async_agent = asyn;
                    i = end;
                }
                b"message" => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, true) else { return false };
                    msg = Some(v);
                    i = end;
                }
                _ => {
                    let Some(end) = json::skip_value(raw, i) else { return false };
                    i = end;
                }
            }
            i = json::skip_ws(raw, i);
            match raw.get(i) {
                Some(b',') => i = json::skip_ws(raw, i + 1),
                Some(b'}') => {
                    i += 1;
                    break;
                }
                _ => return false,
            }
        }
        if json::skip_ws(raw, i) != raw.len() || !is_user {
            return false;
        }
        // Whole JSON line validated cleanly; now commit state mutations.
        if !self.entrypoint_seen
            && let Some(ep) = entrypoint.filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        if let Some(id) = session_id
            && self.session.id != id
            && self.responses.is_empty()
            && self.requests.is_empty()
        {
            self.session.id = id.to_string();
        }
        if self.session.cwd.is_none()
            && let Some(c) = cwd
        {
            self.session.cwd = Some(c.to_string());
            self.session.project = display_path(c, None, &self.home);
        }
        self.apply_user_fields(ts, agent_id, is_sidechain, is_meta, rejected, background_task, async_agent, msg);
        true
    }

    /// Selective zero-DOM reader for `api-request-blob` lines (~24% of Claude log bytes, ~93% of
    /// which are base64 images): skips duplicate hashes and `image.source` payloads via NEON
    /// `skip_value` without building DOM nodes or validating UTF-8 on base64 data.
    fn try_blob_raw(&mut self, raw: &[u8], arena: &Arena) -> bool {
        let mut i = json::skip_ws(raw, 0);
        if raw.get(i) != Some(&b'{') {
            return false;
        }
        i = json::skip_ws(raw, i + 1);
        if raw.get(i) == Some(&b'}') {
            return false;
        }
        let mut is_blob = false;
        let mut entrypoint: Option<&str> = None;
        let mut hash: Option<MsgHash> = None;
        let mut parsed_msg: Option<ParsedBlobMsg> = None;
        let mut msg_span: Option<usize> = None;
        let mut seen_msg = false;
        let need_entrypoint = !self.entrypoint_seen;

        loop {
            if raw.get(i) != Some(&b'"') {
                return false;
            }
            let k_start = i + 1;
            let Some((k_end, _, k_esc, _)) = json::scan_string_bytes(raw, k_start) else { return false };
            if k_esc {
                return false;
            }
            let key = &raw[k_start..k_end - 1];
            i = json::skip_ws(raw, k_end);
            if raw.get(i) != Some(&b':') {
                return false;
            }
            i = json::skip_ws(raw, i + 1);
            match key {
                b"type" => {
                    let Some((end, s)) = read_plain_ascii_str(raw, i) else { return false };
                    is_blob = s == "api-request-blob";
                    if !is_blob {
                        return false;
                    }
                    i = end;
                }
                b"entrypoint" if need_entrypoint => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    entrypoint = v.as_str();
                    i = end;
                }
                b"hash" => {
                    if raw.get(i) != Some(&b'"') {
                        return false;
                    }
                    let h_start = i + 1;
                    let Some((h_end, _, h_esc, _)) = json::scan_string_bytes(raw, h_start) else { return false };
                    if h_esc {
                        return false;
                    }
                    hash = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                    i = h_end;
                }
                b"message" => {
                    if seen_msg {
                        // Duplicate `message` key: let full parser handle cleanly.
                        return false;
                    }
                    seen_msg = true;
                    if let Some(h) = &hash {
                        if self.msg_by_hash.contains_key(h) {
                            let Some(end) = json::skip_value(raw, i) else { return false };
                            i = end;
                        } else {
                            let Some((pm, end)) = parse_blob_message_raw(raw, i, arena, &self.tools_by_id) else {
                                return false;
                            };
                            parsed_msg = Some(pm);
                            i = end;
                        }
                    } else {
                        msg_span = Some(i);
                        let Some(end) = json::skip_value(raw, i) else { return false };
                        i = end;
                    }
                }
                _ => {
                    let Some(end) = json::skip_value(raw, i) else { return false };
                    i = end;
                }
            }
            i = json::skip_ws(raw, i);
            match raw.get(i) {
                Some(b',') => i = json::skip_ws(raw, i + 1),
                Some(b'}') => {
                    i += 1;
                    break;
                }
                _ => return false,
            }
        }
        if json::skip_ws(raw, i) != raw.len() || !is_blob {
            return false;
        }
        if parsed_msg.is_none()
            && let (Some(h), Some(at)) = (&hash, msg_span)
            && !self.msg_by_hash.contains_key(h)
        {
            let Some((pm, _)) = parse_blob_message_raw(raw, at, arena, &self.tools_by_id) else {
                return false;
            };
            parsed_msg = Some(pm);
        }
        // Whole JSON line validated cleanly; now commit state mutations.
        if !self.entrypoint_seen
            && let Some(ep) = entrypoint.filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        if let (Some(h), Some(pm)) = (hash, parsed_msg)
            && !self.msg_by_hash.contains_key(&h)
        {
            let base = self.session.blocks.len();
            for (rel, id) in pm.block_calls {
                self.blocks_by_call.entry(id).or_default().push(base + rel);
            }
            let idx = self.session.push_message(pm.blocks, pm.is_prompt);
            self.msg_by_hash.insert(h, idx);
        }
        true
    }

    /// Selective reader for `api-request-shape` lines (50–150 KiB tool JSON schemas, mostly
    /// duplicates): skips the entire `shape` object via NEON `skip_value` when `shapeHash` is
    /// already known.
    fn try_shape_raw(&mut self, raw: &[u8], arena: &Arena) -> bool {
        let mut i = json::skip_ws(raw, 0);
        if raw.get(i) != Some(&b'{') {
            return false;
        }
        i = json::skip_ws(raw, i + 1);
        if raw.get(i) == Some(&b'}') {
            return false;
        }
        let mut is_shape = false;
        let mut entrypoint: Option<&str> = None;
        let mut hash: Option<MsgHash> = None;
        let mut shape_val: Option<Json<'_>> = None;
        let mut shape_at: Option<usize> = None;
        let mut seen_shape = false;
        let need_entrypoint = !self.entrypoint_seen;

        loop {
            if raw.get(i) != Some(&b'"') {
                return false;
            }
            let k_start = i + 1;
            let Some((k_end, _, k_esc, _)) = json::scan_string_bytes(raw, k_start) else { return false };
            if k_esc {
                return false;
            }
            let key = &raw[k_start..k_end - 1];
            i = json::skip_ws(raw, k_end);
            if raw.get(i) != Some(&b':') {
                return false;
            }
            i = json::skip_ws(raw, i + 1);
            match key {
                b"type" => {
                    let Some((end, s)) = read_plain_ascii_str(raw, i) else { return false };
                    is_shape = s == "api-request-shape";
                    if !is_shape {
                        return false;
                    }
                    i = end;
                }
                b"entrypoint" if need_entrypoint => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    entrypoint = v.as_str();
                    i = end;
                }
                b"shapeHash" => {
                    if raw.get(i) != Some(&b'"') {
                        return false;
                    }
                    let h_start = i + 1;
                    let Some((h_end, _, h_esc, _)) = json::scan_string_bytes(raw, h_start) else { return false };
                    if h_esc {
                        return false;
                    }
                    hash = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                    i = h_end;
                }
                b"shape" => {
                    if seen_shape {
                        return false;
                    }
                    seen_shape = true;
                    if let Some(h) = &hash {
                        if self.shapes_by_hash.contains_key(h) {
                            let Some(end) = json::skip_value(raw, i) else { return false };
                            i = end;
                        } else {
                            let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, true) else { return false };
                            shape_val = Some(v);
                            i = end;
                        }
                    } else {
                        shape_at = Some(i);
                        let Some(end) = json::skip_value(raw, i) else { return false };
                        i = end;
                    }
                }
                _ => {
                    let Some(end) = json::skip_value(raw, i) else { return false };
                    i = end;
                }
            }
            i = json::skip_ws(raw, i);
            match raw.get(i) {
                Some(b',') => i = json::skip_ws(raw, i + 1),
                Some(b'}') => {
                    i += 1;
                    break;
                }
                _ => return false,
            }
        }
        if json::skip_ws(raw, i) != raw.len() || !is_shape {
            return false;
        }
        if shape_val.is_none()
            && let (Some(h), Some(at)) = (&hash, shape_at)
            && !self.shapes_by_hash.contains_key(h)
        {
            let Some((v, _)) = json::parse_value_bytes_at(arena, raw, at, true) else { return false };
            shape_val = Some(v);
        }
        if !self.entrypoint_seen
            && let Some(ep) = entrypoint.filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        if let (Some(h), Some(shape)) = (hash, shape_val)
            && !self.shapes_by_hash.contains_key(&h)
        {
            let idx = self.add_shape(shape);
            self.shapes_by_hash.insert(h, idx);
        }
        true
    }

    /// Selective reader for `api-request` lines: skips `cacheControl` and `requestDigest`,
    /// parses `tail` hashes directly from raw bytes into `MsgHash`, and avoids sorting top-level
    /// object keys.
    fn try_api_request_raw(&mut self, raw: &[u8], arena: &Arena) -> bool {
        let mut i = json::skip_ws(raw, 0);
        if raw.get(i) != Some(&b'{') {
            return false;
        }
        i = json::skip_ws(raw, i + 1);
        if raw.get(i) == Some(&b'}') {
            return false;
        }
        let mut is_req = false;
        let mut entrypoint: Option<&str> = None;
        let mut id: Option<&str> = None;
        let mut agent_id: Option<&str> = None;
        let mut query_source: Option<&str> = None;
        let mut ts: i64 = 0;
        let mut version: Option<&str> = None;
        let mut keep: usize = 0;
        let mut tail: Vec<MsgHash> = Vec::new();
        let mut shape: Option<MsgHash> = None;
        let mut params_val: Option<Json<'_>> = None;
        let need_entrypoint = !self.entrypoint_seen;

        loop {
            if raw.get(i) != Some(&b'"') {
                return false;
            }
            let k_start = i + 1;
            let Some((k_end, _, k_esc, _)) = json::scan_string_bytes(raw, k_start) else { return false };
            if k_esc {
                return false;
            }
            let key = &raw[k_start..k_end - 1];
            i = json::skip_ws(raw, k_end);
            if raw.get(i) != Some(&b':') {
                return false;
            }
            i = json::skip_ws(raw, i + 1);
            match key {
                b"type" => {
                    let Some((end, s)) = read_plain_ascii_str(raw, i) else { return false };
                    is_req = s == "api-request";
                    if !is_req {
                        return false;
                    }
                    i = end;
                }
                b"entrypoint" if need_entrypoint => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    entrypoint = v.as_str();
                    i = end;
                }
                b"id" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        id = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        id = v.as_str();
                        i = end;
                    }
                }
                b"agentId" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        agent_id = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        agent_id = v.as_str();
                        i = end;
                    }
                }
                b"querySource" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        query_source = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        query_source = v.as_str();
                        i = end;
                    }
                }
                b"timestamp" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        ts = json::parse_rfc3339_ms(s).unwrap_or(0);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        ts = ts_ms(Some(v)).unwrap_or(0);
                        i = end;
                    }
                }
                b"version" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        version = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        version = v.as_str();
                        i = end;
                    }
                }
                b"keep" => {
                    if let Some((n, end)) = read_u64_fast(raw, i) {
                        keep = n as usize;
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        keep = v.as_u64().unwrap_or(0) as usize;
                        i = end;
                    }
                }
                b"tail" => {
                    tail.clear();
                    if raw.get(i) == Some(&b'[') {
                        let mut j = json::skip_ws(raw, i + 1);
                        if raw.get(j) == Some(&b']') {
                            i = j + 1;
                        } else {
                            loop {
                                if raw.get(j) == Some(&b'"') {
                                    let h_start = j + 1;
                                    let Some((h_end, _, h_esc, _)) = json::scan_string_bytes(raw, h_start) else { return false };
                                    if h_esc {
                                        return false;
                                    }
                                    tail.push(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                                    j = h_end;
                                } else {
                                    let Some(end) = json::skip_value(raw, j) else { return false };
                                    j = end;
                                }
                                j = json::skip_ws(raw, j);
                                match raw.get(j) {
                                    Some(b',') => j = json::skip_ws(raw, j + 1),
                                    Some(b']') => {
                                        i = j + 1;
                                        break;
                                    }
                                    _ => return false,
                                }
                            }
                        }
                    } else {
                        let Some(end) = json::skip_value(raw, i) else { return false };
                        i = end;
                    }
                }
                b"shapeHash" => {
                    if raw.get(i) == Some(&b'"') {
                        let h_start = i + 1;
                        let Some((h_end, _, h_esc, _)) = json::scan_string_bytes(raw, h_start) else { return false };
                        if h_esc {
                            return false;
                        }
                        shape = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                        i = h_end;
                    } else {
                        shape = None;
                        let Some(end) = json::skip_value(raw, i) else { return false };
                        i = end;
                    }
                }
                b"params" => {
                    // Params is tiny and needs canonical_string on `thinking` / `context_management`.
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    params_val = Some(v);
                    i = end;
                }
                _ => {
                    let Some(end) = json::skip_value(raw, i) else { return false };
                    i = end;
                }
            }
            i = json::skip_ws(raw, i);
            match raw.get(i) {
                Some(b',') => i = json::skip_ws(raw, i + 1),
                Some(b'}') => {
                    i += 1;
                    break;
                }
                _ => return false,
            }
        }
        if json::skip_ws(raw, i) != raw.len() || !is_req {
            return false;
        }
        if !self.entrypoint_seen
            && let Some(ep) = entrypoint.filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        let Some(id) = id else { return true };
        let params = params_val.unwrap_or(Json::NULL);
        let betas = params.get("betas").and_then(|b| b.as_array()).map(|b| {
            let mut b: Vec<&str> = b.iter().filter_map(|b| b.as_str()).collect();
            b.sort_unstable();
            b.join(",")
        });
        self.requests.push(ApiRequest {
            id: id.to_string(),
            stream: (agent_id.unwrap_or_default().to_string(), query_source.unwrap_or_default().to_string()),
            ts_ms: ts,
            version: version.map(str::to_string),
            keep,
            tail,
            shape,
            params: Params {
                effort: params.get("output_config").and_then(|c| str_at(c, "effort")).map(str::to_string),
                settings: vec![
                    ("thinking", params.get("thinking").map(canonical_string)),
                    ("speed", str_at(params, "speed").map(str::to_string)),
                    ("betas", betas),
                    ("context management", params.get("context_management").map(canonical_string)),
                ],
            },
            failed: None,
        });
        true
    }

    /// Selective reader for `assistant` lines: skips ~12 unused top-level metadata fields via
    /// `skip_value` and avoids sorting top-level object keys, parsing `message` directly.
    fn try_assistant_raw(&mut self, raw: &[u8], arena: &Arena) -> bool {
        let mut i = json::skip_ws(raw, 0);
        if raw.get(i) != Some(&b'{') {
            return false;
        }
        i = json::skip_ws(raw, i + 1);
        if raw.get(i) == Some(&b'}') {
            return false;
        }
        let mut is_assistant = false;
        let mut entrypoint: Option<&str> = None;
        let mut session_id: Option<&str> = None;
        let mut cwd: Option<&str> = None;
        let mut ts: Option<i64> = None;
        let mut agent_id: Option<&str> = None;
        let mut is_sidechain = false;
        let mut request_ref: Option<&str> = None;
        let mut request_id: Option<&str> = None;
        let mut version: Option<&str> = None;
        let mut attr_skill: Option<&str> = None;
        let mut attr_mcp: Option<&str> = None;
        let mut attr_plugin: Option<&str> = None;
        let mut msg: Option<Json<'_>> = None;

        let need_session_id = self.responses.is_empty() && self.requests.is_empty();
        let need_cwd = self.session.cwd.is_none();

        loop {
            if raw.get(i) != Some(&b'"') {
                return false;
            }
            let k_start = i + 1;
            let Some((k_end, _, k_esc, _)) = json::scan_string_bytes(raw, k_start) else { return false };
            if k_esc {
                return false;
            }
            let key = &raw[k_start..k_end - 1];
            i = json::skip_ws(raw, k_end);
            if raw.get(i) != Some(&b':') {
                return false;
            }
            i = json::skip_ws(raw, i + 1);
            match key {
                b"type" => {
                    let Some((end, s)) = read_plain_ascii_str(raw, i) else { return false };
                    is_assistant = s == "assistant";
                    if !is_assistant {
                        return false;
                    }
                    i = end;
                }
                b"entrypoint" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        entrypoint = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        entrypoint = v.as_str();
                        i = end;
                    }
                }
                b"sessionId" if need_session_id => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    session_id = v.as_str();
                    i = end;
                }
                b"cwd" if need_cwd => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    cwd = v.as_str();
                    i = end;
                }
                b"timestamp" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        ts = json::parse_rfc3339_ms(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        ts = ts_ms(Some(v));
                        i = end;
                    }
                }
                b"agentId" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        agent_id = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        agent_id = v.as_str();
                        i = end;
                    }
                }
                b"isSidechain" => {
                    let Some((b, end)) = read_bool_or_skip(raw, i) else { return false };
                    is_sidechain = b;
                    i = end;
                }
                b"requestRef" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        request_ref = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        request_ref = v.as_str();
                        i = end;
                    }
                }
                b"requestId" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        request_id = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        request_id = v.as_str();
                        i = end;
                    }
                }
                b"version" => {
                    if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                        version = Some(s);
                        i = end;
                    } else {
                        let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                        version = v.as_str();
                        i = end;
                    }
                }
                b"attributionSkill" => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    attr_skill = v.as_str();
                    i = end;
                }
                b"attributionMcpServer" => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    attr_mcp = v.as_str();
                    i = end;
                }
                b"attributionPlugin" => {
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, false) else { return false };
                    attr_plugin = v.as_str();
                    i = end;
                }
                b"message" => {
                    // `content` items need canonical ordering for hashing; `parse_value_bytes_at`
                    // parses only the `message` subtree.
                    let Some((v, end)) = json::parse_value_bytes_at(arena, raw, i, true) else { return false };
                    msg = Some(v);
                    i = end;
                }
                _ => {
                    let Some(end) = json::skip_value(raw, i) else { return false };
                    i = end;
                }
            }
            i = json::skip_ws(raw, i);
            match raw.get(i) {
                Some(b',') => i = json::skip_ws(raw, i + 1),
                Some(b'}') => {
                    i += 1;
                    break;
                }
                _ => return false,
            }
        }
        if json::skip_ws(raw, i) != raw.len() || !is_assistant {
            return false;
        }
        if !self.entrypoint_seen
            && let Some(ep) = entrypoint.filter(|e| !e.is_empty())
        {
            self.entrypoint_seen = true;
            self.session.scripted = ep == "sdk-cli";
        }
        self.after_boundary = false;
        if let Some(id) = session_id
            && self.session.id != id
            && self.responses.is_empty()
            && self.requests.is_empty()
        {
            self.session.id = id.to_string();
        }
        if self.session.cwd.is_none()
            && let Some(c) = cwd
        {
            self.session.cwd = Some(c.to_string());
            self.session.project = display_path(c, None, &self.home);
        }
        let attr = attr_skill
            .filter(|s| !s.is_empty())
            .map(|s| format!("skill:{s}"))
            .or_else(|| attr_mcp.filter(|s| !s.is_empty()).map(|s| format!("mcp:{s}")))
            .or_else(|| attr_plugin.filter(|s| !s.is_empty()).map(|s| format!("plugin:{s}")));
        self.apply_assistant_fields(ts, agent_id, is_sidechain, entrypoint, request_ref, request_id, version, attr, msg);
        true
    }

    /// The tool results of a `user` line: how each call ended, by its tool call id. The line's
    /// `permissionDecision` applies to all its results.
    fn note_call_ends_with(&mut self, rejected: bool, msg: Json<'_>) {
        let Some(items) = msg.get("content").and_then(|c| c.as_array()) else { return };
        for item in items.iter().filter(|i| str_at(**i, "type") == Some("tool_result")) {
            let Some(id) = str_at(*item, "tool_use_id") else { continue };
            let is_error = flag(*item, "is_error");
            // Only a result that is an error, or one of a rejected line, tells how its call ended:
            // the text of any other is not looked at.
            if !is_error && !rejected {
                continue;
            }
            if let Some(end) = tools::call_end(is_error, &result_text(item.get("content").unwrap_or(Json::NULL)), rejected) {
                self.call_ends.insert(id.to_string(), end);
            }
        }
    }

    /// The results of a `user` line end their calls at the line's `timestamp`. A `Bash` result
    /// with `toolUseResult.backgroundTaskId`, and an `Agent` result with `toolUseResult.isAsync`
    /// and `status` `async_launched`, returned while their work went on (seen in 2.1.284–2.1.328).
    fn note_results_with(&mut self, ts: Option<i64>, background_task: bool, async_agent: bool, msg: Json<'_>) {
        let Some(items) = msg.get("content").and_then(|c| c.as_array()) else { return };
        for id in items.iter().filter(|i| str_at(**i, "type") == Some("tool_result")).filter_map(|i| str_at(*i, "tool_use_id")) {
            let Some(&at) = self.call_by_id.get(id) else { continue };
            let tool = self.tools_by_id.get(id).map(|(t, _)| t.as_str()).unwrap_or_default();
            let call = &mut self.calls[at];
            if call.done {
                continue;
            }
            call.done = true;
            call.end_ms = ts;
            call.background = (background_task && tool == "Bash") || (async_agent && matches!(tool, "Agent" | "Task"));
        }
    }

    /// Whether a line belongs to the main conversation: not in a subagent's transcript, not a
    /// sidechain, and with no agent id.
    fn main_line(&self, v: Json<'_>) -> bool {
        !self.subagent_file && !flag(v, "isSidechain") && str_at(v, "agentId").is_none_or(str::is_empty)
    }

    /// The hand-off of a main `user` line: the user stopped the agent, something woke it, or the
    /// user answered its question. A line with a tool result has no text, so it is only an answer.
    fn note_user_handoffs_with(&mut self, ts: Option<i64>, prompt: Option<&str>, msg: Json<'_>) {
        let kind = prompt.and_then(user_handoff);
        let mut answered = false;
        if !self.questions.is_empty()
            && let Some(items) = msg.get("content").and_then(|c| c.as_array())
        {
            for id in items.iter().filter(|i| str_at(**i, "type") == Some("tool_result")).filter_map(|i| str_at(*i, "tool_use_id")) {
                answered |= self.questions.remove(id);
            }
        }
        let Some(kind) = kind.or(answered.then_some(HandoffKind::Answer)) else { return };
        if let Some(ts_ms) = ts {
            self.session.push_handoff(ts_ms, kind);
        }
    }

    /// An `attachment` line. A `queued_command` is a message the user typed while the agent
    /// worked, which Claude Code hands the agent in the same turn; background tasks' results and
    /// other sessions' messages come queued too, and their prompts start with a tag.
    fn attachment(&mut self, v: Json<'_>) {
        if let Some(delta) = v.get("attachment").filter(|a| str_at(*a, "type") == Some("deferred_tools_delta")) {
            // Seen in 2.1.284–2.1.328. `removedNames` is not read: a server once there was connected.
            for name in delta.get("addedNames").and_then(|n| n.as_array()).into_iter().flatten().filter_map(|n| n.as_str()) {
                if let Some(server) = tools::mcp_server(name) {
                    self.mcp_servers.insert(server.to_string());
                }
            }
            return;
        }
        let Some(queued) = v.get("attachment").filter(|a| str_at(*a, "type") == Some("queued_command")) else { return };
        if !self.main_line(v) {
            return;
        }
        // `origin.kind` says who queued it: `human`, `peer`, `task-notification`. Without it, a
        // prompt counts unless it is meta or its text starts with a tag.
        let typed = match queued.get("origin").and_then(|o| str_at(o, "kind")) {
            Some(kind) => kind == "human",
            None if flag(queued, "isMeta") => false,
            None => match queued.get("prompt") {
                Some(prompt) => match (prompt.as_str(), prompt.as_array()) {
                    (Some(text), _) => !text.trim_start().starts_with('<'),
                    // A prompt can be a list of content blocks, as with pasted images; its text tells.
                    (None, Some(items)) => items
                        .iter()
                        .find(|i| str_at(**i, "type") == Some("text"))
                        .and_then(|i| str_at(*i, "text"))
                        .is_none_or(|text| !text.trim_start().starts_with('<')),
                    (None, None) => false,
                },
                None => false,
            },
        };
        if typed && let Some(ts_ms) = ts_ms(v.get("timestamp")) {
            self.session.push_handoff(ts_ms, HandoffKind::TypedWhileWorking);
        }
    }

    /// The chain a line belongs to: its agent id and whether it is a sidechain. A subagent's
    /// own transcript is one chain.
    fn chain_key(&self, v: Json<'_>) -> (String, bool) {
        if self.subagent_file {
            return (String::new(), false);
        }
        (str_at(v, "agentId").unwrap_or_default().to_string(), flag(v, "isSidechain"))
    }

    /// What a user message starts: a slash command, the follow-up of a background task, or a
    /// prompt. `None` for a message that carries on the work in progress: an interruption, the
    /// summary that continues a compacted conversation, a shell command run from the prompt.
    fn turn_origin(&mut self, text: &str) -> Option<String> {
        let t = text.trim_start();
        if is_reminder(t) || ["[Request interrupted", "This session is being continued", "<bash-"].iter().any(|p| t.starts_with(p)) {
            return None;
        }
        if t.starts_with("<command-")
            && let Some(name) = tag_text(t, "command-name")
        {
            return Some(format!("command:/{}", name.trim_start_matches('/')));
        }
        if t.starts_with("<task-notification>") {
            let agent = tag_text(t, "task-id").and_then(|id| self.agent_origin(id));
            return Some(agent.unwrap_or_else(|| "notification".to_string()));
        }
        Some("prompt".to_string())
    }

    /// The origin of a background subagent's work, by its task id: what the response that
    /// started it was attributed to, or else the subagent's type, both from its meta file.
    fn agent_origin(&mut self, id: &str) -> Option<String> {
        if !self.agent_origins.contains_key(id) {
            if !id.chars().all(|c| c.is_ascii_alphanumeric()) {
                return None;
            }
            let meta = self.metas.get(id).cloned().or_else(|| crate::read_meta(&self.metas_dir.as_ref()?.join(format!("agent-{id}.meta.json"))));
            // Without a meta file yet, it is looked for again next time.
            let meta = meta?;
            let launcher = meta.tool_use_id.as_ref().and_then(|t| self.launched_by.get(t).cloned());
            let origin = launcher.or_else(|| meta.agent_type.map(|ty| format!("agent:{ty}")));
            self.agent_origins.insert(id.to_string(), origin);
        }
        self.agent_origins.get(id).cloned().flatten()
    }

    fn assistant(&mut self, v: Json<'_>) {
        self.note_meta(v);
        self.apply_assistant_fields(
            ts_ms(v.get("timestamp")),
            str_at(v, "agentId"),
            flag(v, "isSidechain"),
            str_at(v, "entrypoint"),
            str_at(v, "requestRef"),
            str_at(v, "requestId"),
            str_at(v, "version"),
            attribution(v),
            v.get("message"),
        );
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_assistant_fields(
        &mut self,
        ts_opt: Option<i64>,
        agent_id_opt: Option<&str>,
        sidechain: bool,
        entrypoint: Option<&str>,
        request_ref_opt: Option<&str>,
        request_id_opt: Option<&str>,
        version: Option<&str>,
        attr: Option<String>,
        msg: Option<Json<'_>>,
    ) {
        let Some(msg) = msg else { return };
        let message_id = str_at(msg, "id").map(str::to_string);
        let content: &[Json<'_>] = msg.get("content").and_then(|c| c.as_array()).unwrap_or_default();
        self.note_call_starts_with(ts_opt, content);
        if let Some(origin) = &attr {
            let launches = content.iter().filter(|i| str_at(**i, "type") == Some("tool_use") && matches!(str_at(**i, "name"), Some("Agent" | "Task")));
            for id in launches.filter_map(|i| str_at(*i, "id")) {
                self.launched_by.insert(id.to_string(), origin.clone());
            }
        }

        // A response is written one content block per line; requests send it back merged.
        let same = matches!((&self.assistant, &message_id), (Some(partial), Some(id)) if partial.id == *id);
        if !same {
            self.finish_assistant();
            if let Some(id) = &message_id {
                let mut hash = CanonicalHash::new();
                hash.put(MESSAGE_START);
                self.assistant = Some(Partial { id: id.clone(), first_msg: None, blocks: Vec::new(), block_calls: Vec::new(), hash, items: 0, single: None });
            }
        }
        let prev_items = self.assistant.as_ref().map_or(0, |p| p.items);
        let hash = self.hash_line(content);
        let existing = self.msg_by_hash.get(&hash).copied();
        match existing {
            Some(idx) => {
                if !content.is_empty() && prev_items > 0 {
                    // Multi-line response where this line's individual hash was already known:
                    // still build its blocks so the merged message has all content blocks.
                    let built = self.build_message_blocks(Some("assistant"), None, content, false);
                    if let Some(partial) = &mut self.assistant {
                        materialize_first_line(partial, &self.session);
                        let pbase = partial.blocks.len();
                        partial.blocks.extend(built.blocks);
                        for (rel, id) in built.calls {
                            partial.block_calls.push((pbase + rel, id));
                        }
                    }
                } else if !content.is_empty()
                    && let Some(partial) = &mut self.assistant
                {
                    partial.first_msg = Some(idx);
                    partial.block_calls = assistant_item_calls(content);
                }
            }
            None => {
                let built = self.build_message_blocks(Some("assistant"), None, content, false);
                if !content.is_empty()
                    && let Some(partial) = &mut self.assistant
                {
                    if prev_items == 0 {
                        partial.block_calls = built.calls.clone();
                    } else {
                        materialize_first_line(partial, &self.session);
                        let pbase = partial.blocks.len();
                        partial.blocks.extend(built.blocks.iter().cloned());
                        for (rel, id) in &built.calls {
                            partial.block_calls.push((pbase + *rel, id.clone()));
                        }
                    }
                }
                let base = self.session.blocks.len();
                for (rel, id) in built.calls {
                    self.blocks_by_call.entry(id).or_default().push(base + rel);
                }
                let idx = self.session.push_message(built.blocks, built.is_prompt);
                self.msg_by_hash.insert(hash, idx);
                if !content.is_empty()
                    && prev_items == 0
                    && let Some(partial) = &mut self.assistant
                {
                    partial.first_msg = Some(idx);
                }
            }
        }

        let model = str_at(msg, "model").unwrap_or_default();
        let chain_key = if self.subagent_file { (String::new(), false) } else { (agent_id_opt.unwrap_or_default().to_string(), sidechain) };
        if !model.is_empty() && model != "<synthetic>" {
            let pending = self.pending.entry(chain_key.clone()).or_default();
            if let Some(id) = message_id.as_deref()
                && !self.trigger_by_message.contains_key(id)
            {
                self.trigger_by_message.insert(id.to_string(), (pending.trigger(), pending.activity()));
                *pending = Pending::default();
            }
            for item in content.iter().filter(|i| str_at(**i, "type") == Some("tool_use")) {
                pending.call(call_class(str_at(*item, "name").unwrap_or_default(), item.get("input").unwrap_or(Json::NULL)));
            }
        }
        // Before the usage: a `<synthetic>` message that reports an API error ends a turn too.
        let main = !self.subagent_file && !sidechain && agent_id_opt.is_none_or(str::is_empty);
        if main {
            self.note_response_handoffs_with(ts_opt, msg, message_id.as_deref(), content);
        }
        let Some(usage) = msg.get("usage") else { return };
        if model.is_empty() || model == "<synthetic>" {
            return;
        }
        let request_ref = request_ref_opt.map(str::to_string);
        let key = request_ref.clone().or_else(|| request_id_opt.map(str::to_string)).or_else(|| message_id.clone());
        let Some(key) = key else { return };
        let ts = ts_opt.unwrap_or(0);
        if let Some(&i) = self.response_by_key.get(&key) {
            self.responses[i].usage = logged_usage(usage);
            self.responses[i].ended_ms = self.responses[i].ended_ms.max(ts);
            return;
        }
        self.response_by_key.insert(key, self.responses.len());
        let agent_id = agent_id_opt.unwrap_or_default().to_string();
        let origin = attr.or_else(|| if main { self.turn.clone() } else { None });
        let (trigger, activity) = message_id.as_ref().and_then(|id| self.trigger_by_message.get(id).copied()).unwrap_or_default();
        let client = self.client_of_name(entrypoint);
        let input_ms = self.last_input.get(&chain_key).copied();
        let errors = self.api_errors.remove(&chain_key).unwrap_or_default();
        self.responses.push(Response {
            ts_ms: ts,
            model: model.to_string(),
            usage: logged_usage(usage),
            message_id,
            version: version.map(str::to_string),
            agent_id,
            sidechain,
            request_ref,
            origin,
            trigger,
            activity,
            client,
            input_ms,
            ended_ms: ts,
            errors,
        });
    }

    fn note_call_starts_with(&mut self, ts: Option<i64>, content: &[Json<'_>]) {
        let cwd = self.session.cwd.clone();
        for item in content {
            let server = match str_at(*item, "type") {
                Some("tool_use") => false,
                Some("server_tool_use") => true,
                _ => continue,
            };
            let Some(id) = str_at(*item, "id") else { continue };
            if self.call_by_id.contains_key(id) {
                continue;
            }
            let name = str_at(*item, "name").unwrap_or_default();
            let input = item.get("input").unwrap_or(Json::NULL);
            let target = tool_target(name, input, cwd.as_deref(), &self.home);
            self.call_by_id.insert(id.to_string(), self.calls.len());
            self.calls.push(CallRecord {
                start_ms: ts,
                end_ms: None,
                done: server,
                background: false,
                asks_user: asks_the_user(name),
                input: tools::input_head(name, input, target.as_deref()),
            });
        }
    }

    fn note_response_handoffs_with(&mut self, ts_opt: Option<i64>, msg: Json<'_>, message_id: Option<&str>, content: &[Json<'_>]) {
        let questions: Vec<Option<&str>> = content
            .iter()
            .filter(|i| str_at(**i, "type") == Some("tool_use") && str_at(**i, "name").is_some_and(asks_the_user))
            .map(|i| str_at(*i, "id"))
            .collect();
        let ends = str_at(msg, "stop_reason").is_some_and(|s| !s.is_empty() && s != "tool_use");
        let same_response = matches!((&self.last_end, message_id), (Some((last, _)), Some(id)) if last == id);
        if questions.is_empty() && !ends && !same_response {
            return;
        }
        let Some(ts_ms) = ts_opt else { return };
        for id in questions {
            // A question is asked once, however often its line is repeated.
            if id.is_none_or(|id| self.questions.insert(id.to_string())) {
                self.session.push_handoff(ts_ms, HandoffKind::Question);
            }
        }
        if same_response {
            self.move_end(ts_ms);
        } else if ends {
            self.session.push_handoff(ts_ms, HandoffKind::TurnEnd);
            self.last_end = message_id.map(|id| (id.to_string(), self.session.handoffs.len() - 1));
        }
    }

    fn client_of_name(&mut self, name: Option<&str>) -> Option<Arc<str>> {
        let name = name?;
        if self.client.as_deref() != Some(name) {
            self.client = Some(Arc::from(name));
        }
        self.client.clone()
    }

    /// The hash of the message that holds the content items of one `assistant` line, as a request
    /// sends such a line back when it is the whole response. The items also go on to the merged
    /// message of the response being read.
    fn hash_line(&mut self, content: &[Json<'_>]) -> MsgHash {
        let put_items = |out: &mut dyn FnMut(&str)| {
            for (i, item) in content.iter().enumerate() {
                if i > 0 {
                    out(",");
                }
                json::canonical_into(*item, &mut Pieces(out));
            }
        };
        let Some(partial) = &mut self.assistant else {
            let mut hash = CanonicalHash::new();
            hash.put(MESSAGE_START);
            put_items(&mut |piece| hash.put(piece));
            hash.put(MESSAGE_END);
            return MsgHash::Sha(hash.finish_bytes());
        };
        let hash = if partial.items == 0 {
            // The first items of the response: the merged message so far is this line's message.
            put_items(&mut |piece| partial.hash.put(piece));
            let mut hash = partial.hash.clone();
            hash.put(MESSAGE_END);
            MsgHash::Sha(hash.finish_bytes())
        } else {
            self.items.clear();
            put_items(&mut |piece| self.items.push_str(piece));
            let mut hash = CanonicalHash::new();
            hash.put(MESSAGE_START);
            hash.put(&self.items);
            hash.put(MESSAGE_END);
            if !content.is_empty() {
                partial.hash.put(",");
                partial.hash.put(&self.items);
            }
            MsgHash::Sha(hash.finish_bytes())
        };
        partial.items += content.len();
        partial.single = (partial.items == content.len()).then(|| hash.clone());
        hash
    }

    /// A `system` line of subtype `api_error`: an attempt of a request failed, and Claude Code
    /// will send it again. It follows the attempt's `api-request` line, which only the agent id
    /// names, so it marks that agent's latest attempt while no response has come for it. Without
    /// request-audit lines, the chain keeps it for its next response. Seen in 2.1.287–2.1.316.
    fn api_error(&mut self, v: Json<'_>) {
        let Some(ts_ms) = ts_ms(v.get("timestamp")) else { return };
        let error =
            v.get("error").and_then(|e| str_at(e, "formatted").or_else(|| str_at(e, "message"))).map(|t| t.trim().to_string()).filter(|t| !t.is_empty());
        let agent = if self.subagent_file { None } else { Some(str_at(v, "agentId").unwrap_or_default()) };
        let attempt = self.requests.iter_mut().rev().find(|r| agent.is_none_or(|a| r.stream.0 == a));
        if let Some(attempt) = attempt.filter(|r| !self.response_by_key.contains_key(&r.id)) {
            attempt.failed = Some(error.clone());
        }
        let retry_in_ms = v.get("retryInMs").and_then(|n| n.as_i64()).unwrap_or(0);
        self.api_errors.entry(self.chain_key(v)).or_default().push(ApiError { ts_ms, retry_in_ms, error });
    }

    /// Moves the latest end of turn to the time of a later line of its response. When other
    /// hand-offs came between its lines, the end moves behind them, so the order stays the log's.
    fn move_end(&mut self, ts_ms: i64) {
        let Some((_, at)) = &mut self.last_end else { return };
        let handoffs = &mut self.session.handoffs;
        if handoffs.get(*at).is_none_or(|end| end.ts_ms >= ts_ms) {
            return;
        }
        if *at + 1 == handoffs.len() {
            handoffs[*at].ts_ms = ts_ms;
        } else {
            handoffs.remove(*at);
            self.session.push_handoff(ts_ms, HandoffKind::TurnEnd);
            *at = self.session.handoffs.len() - 1;
        }
    }

    /// Ends the response being read: its merged message is the one a later request sends back.
    fn finish_assistant(&mut self) {
        let Some(mut partial) = self.assistant.take() else { return };
        let hash = match partial.single.take() {
            Some(hash) => hash,
            None => {
                partial.hash.put(MESSAGE_END);
                MsgHash::Sha(partial.hash.clone().finish_bytes())
            }
        };
        let idx = match self.msg_by_hash.get(&hash) {
            Some(&idx) => idx,
            None => {
                materialize_first_line(&mut partial, &self.session);
                let base = self.session.blocks.len();
                for (rel, id) in partial.block_calls {
                    self.blocks_by_call.entry(id).or_default().push(base + rel);
                }
                let idx = self.session.push_message(partial.blocks, false);
                self.msg_by_hash.insert(hash, idx);
                idx
            }
        };
        self.msg_by_assistant_id.insert(partial.id, idx);
    }

    fn api_request(&mut self, v: Json<'_>) {
        let Some(id) = str_at(v, "id") else { return };
        let params = v.get("params").unwrap_or(Json::NULL);
        let betas = params.get("betas").and_then(|b| b.as_array()).map(|b| {
            let mut b: Vec<&str> = b.iter().filter_map(|b| b.as_str()).collect();
            b.sort_unstable();
            b.join(",")
        });
        self.requests.push(ApiRequest {
            id: id.to_string(),
            stream: (str_at(v, "agentId").unwrap_or_default().to_string(), str_at(v, "querySource").unwrap_or_default().to_string()),
            ts_ms: ts_ms(v.get("timestamp")).unwrap_or(0),
            version: str_at(v, "version").map(str::to_string),
            keep: u64_at(v, "keep") as usize,
            tail: v.get("tail").and_then(|t| t.as_array()).map(|t| t.iter().filter_map(|h| h.as_str()).map(MsgHash::from_str).collect()).unwrap_or_default(),
            shape: str_at(v, "shapeHash").map(MsgHash::from_str),
            params: Params {
                effort: params.get("output_config").and_then(|c| str_at(c, "effort")).map(str::to_string),
                settings: vec![
                    ("thinking", params.get("thinking").map(canonical_string)),
                    ("speed", str_at(params, "speed").map(str::to_string)),
                    ("betas", betas),
                    ("context management", params.get("context_management").map(canonical_string)),
                ],
            },
            failed: None,
        });
    }

    fn add_shape(&mut self, shape: Json<'_>) -> usize {
        let cwd = self.session.cwd.clone();
        let start = self.session.blocks.len();
        let mut tool_names = Vec::new();
        for tool in shape.get("tools").and_then(|t| t.as_array()).into_iter().flatten() {
            let name = str_at(*tool, "name").unwrap_or("?").to_string();
            if let Some(server) = tools::mcp_server(&name) {
                self.mcp_servers.insert(server.to_string());
            }
            let chars = name.len() as u64 + len_at(*tool, "description").unwrap_or(0) + tool.get("input_schema").map_or(0, json_len);
            self.session.blocks.push(Block {
                class: Class::None,
                kind: BlockKind::Tools,
                chars,
                target: tool_target(&name, Json::NULL, cwd.as_deref(), &self.home),
                tool: Some(name.clone()),
            });
            tool_names.push(name);
        }
        let mut system_chars = 0;
        for block in shape.get("system").and_then(|s| s.as_array()).into_iter().flatten() {
            let chars = len_at(*block, "text").unwrap_or(0);
            system_chars += chars;
            self.session.blocks.push(Block { class: Class::None, kind: BlockKind::System, chars, tool: None, target: None });
        }
        // The shape without its cache marks: where the marks are does not change what is sent.
        let mut hasher = DefaultHasher::new();
        canonical_string_without(shape, "cache_control").hash(&mut hasher);
        self.session.shapes.push(Shape { blocks: start..self.session.blocks.len(), fingerprint: hasher.finish(), tool_names, system_chars });
        self.session.shapes.len() - 1
    }

    /// Adds a message as the transcript or a request-audit blob holds it: its `role`, and its
    /// `content`, a text or a list of items.
    fn add_message_of(&mut self, msg: Json<'_>, meta: bool) -> usize {
        let content = msg.get("content");
        let text = content.filter(|c| c.str_len().is_some());
        let items = content.and_then(|c| c.as_array()).unwrap_or_default();
        self.add_message(str_at(msg, "role"), text, items, meta)
    }

    /// Adds a message of this role whose content is `text`, or else `items`.
    fn add_message(&mut self, role: Option<&str>, text: Option<Json<'_>>, items: &[Json<'_>], meta: bool) -> usize {
        let built = self.build_message_blocks(role, text, items, meta);
        let base = self.session.blocks.len();
        for (rel, id) in built.calls {
            self.blocks_by_call.entry(id).or_default().push(base + rel);
        }
        self.session.push_message(built.blocks, built.is_prompt)
    }

    /// Builds the blocks and `(relative_idx, call_id)` links for a message without pushing it to
    /// `self.session.blocks`, updating `vcs_by_call` and `tools_by_id` for any `tool_use` items.
    fn build_message_blocks(&mut self, role: Option<&str>, text: Option<Json<'_>>, items: &[Json<'_>], meta: bool) -> BuiltMessage {
        let user = role != Some("assistant");
        // Since 2.1.300 request-audit blobs carry Claude Code's reminders (environment, hook
        // context, file-change notes) as messages of role `system`, without reminder tags. One such
        // message joins the reminders of a turn, so it is split into them.
        let system = role == Some("system");
        let meta = meta || system;
        let cwd = self.session.cwd.clone();
        let mut blocks = Vec::new();
        let mut calls = Vec::new();
        let (mut prompt, mut tool_result) = (false, false);
        // A text: `None` stands for a text item without its text, which counts as an empty one.
        let text_block = |blocks: &mut Vec<Block>, s: Option<Json<'_>>, prompt: &mut bool| {
            let chars = s.and_then(|s| s.str_len()).unwrap_or(0) as u64;
            let (kind, target) = if !user {
                (BlockKind::Text, None)
            } else {
                let s = s.and_then(|s| s.as_str()).unwrap_or_default();
                if system {
                    for (chars, label) in reminder_parts(s) {
                        blocks.push(Block { class: Class::None, kind: BlockKind::Reminder, chars, tool: None, target: Some(label.to_string()) });
                    }
                    return;
                } else if meta || is_reminder(s) {
                    (BlockKind::Reminder, Some(reminder_label(s).to_string()))
                } else {
                    *prompt = true;
                    (BlockKind::Prompt, None)
                }
            };
            blocks.push(Block { class: Class::None, kind, chars, tool: None, target });
        };
        if let Some(text) = text {
            text_block(&mut blocks, Some(text), &mut prompt);
        }
        for item in items {
            let item = *item;
            let ty = str_at(item, "type").unwrap_or_default();
            match ty {
                "text" => text_block(&mut blocks, item.get("text").filter(|t| t.str_len().is_some()), &mut prompt),
                "thinking" | "redacted_thinking" => {
                    let chars = len_at(item, "thinking").unwrap_or_else(|| len_at(item, "data").map_or(0, |d| d / 2));
                    blocks.push(Block { class: Class::None, kind: BlockKind::Thinking, chars, tool: None, target: None });
                }
                "tool_use" | "server_tool_use" => {
                    let name = str_at(item, "name").unwrap_or("?").to_string();
                    let input = item.get("input").unwrap_or(Json::NULL);
                    let target = tool_target(&name, input, cwd.as_deref(), &self.home);
                    if let Some(id) = str_at(item, "id") {
                        let vcs = crate::tools::call_vcs(&name, input);
                        if vcs.any() {
                            self.vcs_by_call.insert(id.to_string(), vcs);
                        }
                        self.tools_by_id.insert(id.to_string(), (name.clone(), target.clone()));
                        calls.push((blocks.len(), id.to_string()));
                    }
                    blocks.push(Block { class: Class::None, kind: BlockKind::ToolUse, chars: name.len() as u64 + json_len(input), tool: Some(name), target });
                }
                _ if ty == "tool_result" || ty.ends_with("_tool_result") => {
                    tool_result = true;
                    let (tool, target) =
                        str_at(item, "tool_use_id").and_then(|id| self.tools_by_id.get(id).cloned()).map_or((None, None), |(t, g)| (Some(t), g));
                    let chars = result_chars(item.get("content").unwrap_or(Json::NULL));
                    if let Some(id) = str_at(item, "tool_use_id") {
                        calls.push((blocks.len(), id.to_string()));
                    }
                    blocks.push(Block { class: Class::None, kind: BlockKind::ToolResult, chars, tool, target });
                }
                "image" => blocks.push(Block { class: Class::None, kind: BlockKind::Image, chars: IMAGE_CHARS, tool: None, target: None }),
                _ => blocks.push(Block { class: Class::None, kind: BlockKind::Unknown, chars: json_len(item), tool: None, target: None }),
            }
        }
        BuiltMessage { blocks, calls, is_prompt: user && prompt && !tool_result }
    }

    pub(crate) fn into_session(mut self) -> Session {
        if self.agent.is_none()
            && let Some(file) = &self.meta_file
        {
            self.agent = crate::read_meta(file);
        }
        self.finish_assistant();
        let placeholder = Session::new(self.session.agent.clone(), String::new());
        let mut session = std::mem::replace(&mut self.session, placeholder);

        let resolve = |hash: &MsgHash, session: &mut Session, map: &mut HashMap<MsgHash, usize>| match map.get(hash) {
            Some(&idx) => idx,
            None => {
                let idx = session.push_unresolved_message();
                map.insert(hash.clone(), idx);
                idx
            }
        };

        let mut chains: Vec<Chain> = Vec::new();
        let mut chain_by_key: HashMap<(String, String), usize> = HashMap::new();
        let mut chain_for = |key: (String, String), name: String, kind: ChainKind, chains: &mut Vec<Chain>| {
            *chain_by_key.entry(key).or_insert_with(|| {
                chains.push(Chain { name, kind, requests: Vec::new() });
                chains.len() - 1
            })
        };

        let by_ref: HashMap<&str, usize> = self.responses.iter().enumerate().filter_map(|(i, r)| r.request_ref.as_deref().map(|id| (id, i))).collect();
        let mut used = vec![false; self.responses.len()];
        // Per stream, the attempts that failed with an API error since its latest other request.
        let mut retried: HashMap<(String, String), FailedAttempts> = HashMap::new();

        for req in &self.requests {
            let (name, kind) = stream_chain(&req.stream.0, &req.stream.1, self.subagent_file);
            let ci = chain_for(req.stream.clone(), name, kind, &mut chains);
            let tail = req.tail.iter().map(|h| resolve(h, &mut session, &mut self.msg_by_hash)).collect();
            let delta = PromptDelta { shape: req.shape.as_ref().and_then(|h| self.shapes_by_hash.get(h).copied()), keep: req.keep, tail };
            let mut base = Request {
                ts_ms: req.ts_ms,
                params: Some(req.params.clone()),
                version: req.version.clone(),
                first_sent_ms: Some(req.ts_ms),
                sent_ms: Some(req.ts_ms),
                ..Request::default()
            };
            // An attempt after failed ones repeats them: it takes over their first send, their count
            // and their last error, and the attempt before it keeps no time of its own.
            let before = retried.remove(&req.stream);
            if let Some(b) = &before {
                base.first_sent_ms = Some(b.first_ms);
                base.retries = b.count;
                base.retry_error = b.error.as_deref().map(Arc::from);
                let prev = &mut chains[b.latest.0].requests[b.latest.1];
                (prev.first_sent_ms, prev.sent_ms, prev.retries, prev.retry_error) = (None, None, 0, None);
            }
            let answered = by_ref.contains_key(req.id.as_str());
            if let (false, Some(error)) = (answered, &req.failed) {
                // This attempt failed too, and the next attempt of the stream takes it over. Until
                // then it is the last attempt of a request nobody answered, and keeps its error.
                if let Some(e) = error {
                    base.retry_error = Some(Arc::from(e.as_str()));
                }
                let attempts = FailedAttempts {
                    first_ms: before.as_ref().map_or(req.ts_ms, |b| b.first_ms),
                    count: base.retries + 1,
                    error: base.retry_error.as_deref().map(str::to_string),
                    latest: (ci, chains[ci].requests.len()),
                };
                retried.insert(req.stream.clone(), attempts);
            }
            match by_ref.get(req.id.as_str()) {
                Some(&ri) => {
                    used[ri] = true;
                    let resp = &self.responses[ri];
                    let produced = resp.message_id.as_ref().and_then(|id| self.msg_by_assistant_id.get(id).copied());
                    let base = Request {
                        origin: origin_of(resp, &chains[ci], self.agent.as_ref()).map(|o| Origin::parse(&o)),
                        trigger: resp.trigger,
                        activity: resp.activity,
                        client: resp.client.clone(),
                        ended_ms: Some(resp.ended_ms.max(req.ts_ms)),
                        ..base
                    };
                    push_response(&mut chains[ci], base, resp, Some(delta), produced);
                }
                // Keep the request so later deltas still apply; it has no usage to attribute.
                None => chains[ci].requests.push(Request { prompt: Some(delta), ..base }),
            }
        }

        for (ri, resp) in self.responses.iter().enumerate() {
            if used[ri] {
                continue;
            }
            let (name, kind) = if !resp.agent_id.is_empty() || self.subagent_file {
                ("subagent".to_string(), ChainKind::Subagent)
            } else if resp.sidechain {
                ("sidechain".to_string(), ChainKind::Side)
            } else {
                ("main".to_string(), ChainKind::Main)
            };
            let ci = chain_for((resp.agent_id.clone(), format!("legacy:{name}")), name, kind, &mut chains);
            let origin = origin_of(resp, &chains[ci], self.agent.as_ref());
            let first = resp.input_ms.unwrap_or(resp.ts_ms);
            // After API errors, the answered attempt went when the last error said it would.
            let sent = resp.errors.last().map_or(first, |e| (e.ts_ms + e.retry_in_ms).clamp(first, resp.ended_ms.max(first)));
            let base = Request {
                ts_ms: resp.ts_ms,
                version: resp.version.clone(),
                origin: origin.map(|o| Origin::parse(&o)),
                trigger: resp.trigger,
                activity: resp.activity,
                client: resp.client.clone(),
                first_sent_ms: Some(first),
                sent_ms: Some(sent),
                ended_ms: Some(resp.ended_ms.max(sent)),
                retries: resp.errors.len() as u32,
                retry_error: resp.errors.iter().rev().find_map(|e| e.error.as_deref()).map(Arc::from),
                ..Request::default()
            };
            let produced = resp.message_id.as_ref().and_then(|id| self.msg_by_assistant_id.get(id).copied());
            push_response(&mut chains[ci], base, resp, None, produced);
        }

        self.compactions.sort_unstable();
        let marks: Vec<i64> = self.compactions.iter().map(|(t, _)| *t).collect();
        // A main chain that starts after an earlier main chain of its name has ended continues that
        // conversation (see `Session::main_conversations`), so its first request comes after the
        // earlier chain's last answered request, not after every compaction logged before it.
        let span = |c: &Chain| {
            let ts = c.requests.iter().map(|r| r.ts_ms);
            (ts.clone().min().unwrap_or(0), ts.max().unwrap_or(0))
        };
        let mut order: Vec<usize> = (0..chains.len()).collect();
        order.sort_by_key(|&ci| span(&chains[ci]).0);
        let mut ended: Vec<(usize, i64, i64)> = Vec::new(); // (chain, end, its last answered request)
        for ci in order {
            let (first, last) = span(&chains[ci]);
            let continued = ended
                .iter()
                .filter(|(cj, end, _)| {
                    let (a, b) = (&chains[*cj], &chains[ci]);
                    a.kind == ChainKind::Main && b.kind == ChainKind::Main && a.name == b.name && *end < first
                })
                .max_by_key(|(_, end, _)| *end)
                .map(|(_, _, answered)| *answered);
            let mut prev_ts = continued.unwrap_or(i64::MIN);
            for r in &mut chains[ci].requests {
                let start = marks.partition_point(|&t| t <= prev_ts);
                r.compacted_before = marks.get(start).is_some_and(|&t| t <= r.ts_ms);
                // A request that got no response (cancelled, retried) passes the compaction on
                // to the next one.
                if r.usage.prompt() > 0 || r.usage.output > 0 {
                    prev_ts = r.ts_ms;
                }
            }
            ended.push((ci, last, prev_ts));
        }
        session.title = self.title.take().map(|(title, _)| title);
        session.task = self.agent.as_ref().and_then(|a| a.description.clone());
        if let Some(task) = &session.task {
            for chain in chains.iter_mut().filter(|c| c.kind == ChainKind::Subagent) {
                chain.name = format!("subagent: {task}");
            }
        }
        session.compactions = compaction_kinds(&self.compactions, &self.idle_notices, &chains);
        // A call that did not work marks its call and its result, in every message that holds them.
        for (id, end) in &self.call_ends {
            for &b in self.blocks_by_call.get(id).into_iter().flatten() {
                session.call_ends.insert(b, end.clone());
            }
        }
        // A call's actions go to its call blocks, in every message that holds them.
        for (id, vcs) in &self.vcs_by_call {
            for &b in self.blocks_by_call.get(id).into_iter().flatten() {
                if session.blocks.get(b).is_some_and(|x| x.kind == BlockKind::ToolUse) {
                    session.vcs.insert(b, *vcs);
                }
            }
        }
        for b in &mut session.blocks {
            b.class = class_of(b);
        }
        // A call's times go to all its blocks, in every message that holds them.
        for (id, &at) in &self.call_by_id {
            for &b in self.blocks_by_call.get(id).into_iter().flatten() {
                session.call_of_block.insert(b, at as u32);
            }
        }
        session.calls = std::mem::take(&mut self.calls);
        session.mcp_servers = std::mem::take(&mut self.mcp_servers).into_iter().collect();
        // Claude Code sends every request to the Anthropic API.
        for r in chains.iter_mut().flat_map(|c| &mut c.requests) {
            r.api = ApiId::Anthropic;
        }
        session.chains = chains;
        session
    }
}

/// Compact pre-parsed event emitted by a parallel chunk worker for deterministic sequential
/// assembly in `Parser::apply_chunk_event`.
#[cfg(unix)]
enum ChunkEvent {
    User(PreUser),
    Blob(PreBlob),
    ApiRequest { entrypoint: Option<String>, req: Option<ApiRequest> },
    Shape { entrypoint: Option<String>, hash: MsgHash, raw: Vec<u8> },
    Raw(Vec<u8>),
}

#[cfg(unix)]
struct PreUser {
    entrypoint: Option<String>,
    session_id: Option<String>,
    cwd: Option<String>,
    ts: Option<i64>,
    agent_id: Option<String>,
    sidechain: bool,
    meta: bool,
    background_task: bool,
    async_agent: bool,
    msg: Option<PreUserMsg>,
}

#[cfg(unix)]
struct PreUserMsg {
    hash: MsgHash,
    blocks: Vec<Block>,
    block_calls: Vec<(usize, String)>,
    is_prompt: bool,
    call_ends: Vec<(String, CallEnd)>,
    tool_result_ids: Vec<String>,
    prompt_text: Option<String>,
}

#[cfg(unix)]
struct PreBlob {
    entrypoint: Option<String>,
    hash: MsgHash,
    blocks: Vec<Block>,
    block_calls: Vec<(usize, String)>,
    is_prompt: bool,
}

#[cfg(unix)]
fn read_exact_at(file: &std::fs::File, mut offset: u64, mut dst: &mut [u8]) -> Option<()> {
    use std::os::unix::fs::FileExt;
    while !dst.is_empty() {
        match file.read_at(dst, offset) {
            Ok(0) => return None,
            Ok(n) => {
                offset += n as u64;
                dst = &mut dst[n..];
            }
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(_) => return None,
        }
    }
    Some(())
}

#[cfg(unix)]
thread_local! {
    /// Per-thread reusable chunk buffer and arena for parallel whole-file decoding, eliminating
    /// per-chunk `mmap`/`munmap` zero-fill page faults and TLB shootdowns across Rayon workers.
    static PARALLEL_SCRATCH: std::cell::RefCell<(Vec<u8>, Arena)> = std::cell::RefCell::new((Vec::new(), Arena::new()));
}

/// Reads and pre-parses all lines whose first byte lies in `[start, end)` of `file`.
#[cfg(unix)]
fn parse_chunk_at(file: &std::fs::File, file_len: u64, start: u64, end: u64, subagent_file: bool) -> Option<Vec<ChunkEvent>> {
    use std::os::unix::fs::FileExt;

    PARALLEL_SCRATCH.with(|cell| {
        let mut guard = cell.borrow_mut();
        let (buf, arena) = &mut *guard;

        // Read `[read_from, end)` in one syscall; when `start > 0`, include byte `start - 1` so we
        // can tell whether `start` already sits right after a `\n`.
        let read_from = start.saturating_sub(1);
        let initial_len = (end - read_from) as usize;
        if buf.len() < initial_len {
            buf.resize(initial_len, 0);
        } else {
            buf.truncate(initial_len);
        }
        read_exact_at(file, read_from, buf)?;

        // Find the start offset inside `buf` of the first line owned by this chunk.
        let mut pos = if start == 0 {
            0
        } else if buf[0] == b'\n' {
            1
        } else {
            match memchr::memchr(b'\n', &buf[1..]) {
                Some(nl) => 1 + nl + 1,
                None => {
                    // One huge line spans across the entire `[start, end)` window; the earlier chunk
                    // where it started will read it completely.
                    return Some(Vec::new());
                }
            }
        };

        // If the chunk ends mid-line (last byte in `[start, end)` is not `\n`) and more bytes remain
        // in the file, extend `buf` until the closing `\n` (or EOF).
        let mut file_cursor = end;
        if pos < buf.len() && *buf.last().unwrap_or(&b'\n') != b'\n' && file_cursor < file_len {
            let mut tail = [0u8; 64 * 1024];
            loop {
                let want = ((file_len - file_cursor) as usize).min(tail.len());
                if want == 0 {
                    break;
                }
                let n = match file.read_at(&mut tail[..want], file_cursor) {
                    Ok(0) => return None,
                    Ok(n) => n,
                    Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
                    Err(_) => return None,
                };
                file_cursor += n as u64;
                if let Some(nl) = memchr::memchr(b'\n', &tail[..n]) {
                    buf.extend_from_slice(&tail[..=nl]);
                    break;
                }
                buf.extend_from_slice(&tail[..n]);
            }
        }

        let mut events = Vec::new();
        let mut seen_blobs: HashSet<MsgHash> = HashSet::new();
        let mut seen_shapes: HashSet<MsgHash> = HashSet::new();
        let mut seen_entrypoint = false;
        let mut seen_cwd = false;
        let mut seen_req_or_resp = false;
        let empty_tools: HashMap<String, (String, Option<String>)> = HashMap::new();

        while pos < buf.len() {
            let next_pos = match memchr::memchr(b'\n', &buf[pos..]) {
                Some(nl) => pos + nl + 1,
                None => buf.len(),
            };
            let raw = &buf[pos..next_pos];
            pos = next_pos;

            // Pass `after_boundary = true` conservatively so an idle notice across a chunk boundary
            // is never dropped; sequential assembly enforces the true `self.after_boundary`.
            match classify_raw(raw, true) {
                LineHint::Skip => continue,
                LineHint::User => {
                    arena.reset();
                    if let Some(u) = preparse_user_raw(raw, arena, subagent_file, !seen_entrypoint, !seen_cwd, !seen_req_or_resp) {
                        if u.entrypoint.as_deref().is_some_and(|e| !e.is_empty()) {
                            seen_entrypoint = true;
                        }
                        if u.cwd.is_some() {
                            seen_cwd = true;
                        }
                        events.push(ChunkEvent::User(u));
                        continue;
                    }
                }
                LineHint::Blob => {
                    arena.reset();
                    if let Some(ev) = preparse_blob_raw(raw, arena, !seen_entrypoint, &mut seen_blobs, &empty_tools) {
                        if let ChunkEvent::Blob(ref b) = ev
                            && b.entrypoint.as_deref().is_some_and(|e| !e.is_empty())
                        {
                            seen_entrypoint = true;
                        }
                        events.push(ev);
                        continue;
                    }
                }
                LineHint::ApiRequest => {
                    arena.reset();
                    if let Some((entrypoint, req)) = preparse_api_request_raw(raw, arena, !seen_entrypoint) {
                        if entrypoint.as_deref().is_some_and(|e| !e.is_empty()) {
                            seen_entrypoint = true;
                        }
                        if req.is_some() {
                            seen_req_or_resp = true;
                        }
                        events.push(ChunkEvent::ApiRequest { entrypoint, req });
                        continue;
                    }
                }
                LineHint::Shape => {
                    arena.reset();
                    if let Some(opt_ev) = preparse_shape_raw(raw, arena, !seen_entrypoint, &mut seen_shapes) {
                        if let Some(ev) = opt_ev {
                            if let ChunkEvent::Shape { ref entrypoint, .. } = ev
                                && entrypoint.as_deref().is_some_and(|e| !e.is_empty())
                            {
                                seen_entrypoint = true;
                            }
                            events.push(ev);
                        }
                        continue;
                    }
                }
                LineHint::Assistant => {
                    seen_req_or_resp = true;
                }
                LineHint::Full => {}
            }
            events.push(ChunkEvent::Raw(raw.to_vec()));
        }
        arena.reset();
        if buf.capacity() > 16 * 1024 * 1024 {
            *buf = Vec::new();
        }
        Some(events)
    })
}

#[cfg(unix)]
fn preparse_user_raw(raw: &[u8], arena: &Arena, subagent_file: bool, need_entrypoint: bool, need_cwd: bool, need_session_id: bool) -> Option<PreUser> {
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return None;
    }
    let mut is_user = false;
    let mut entrypoint: Option<&str> = None;
    let mut session_id: Option<&str> = None;
    let mut cwd: Option<&str> = None;
    let mut ts: Option<i64> = None;
    let mut agent_id: Option<&str> = None;
    let mut sidechain = false;
    let mut meta = false;
    let mut rejected = false;
    let mut background_task = false;
    let mut async_agent = false;
    let mut msg: Option<Json<'_>> = None;

    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                is_user = s == "user";
                if !is_user {
                    return None;
                }
                i = end;
            }
            b"entrypoint" if need_entrypoint => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                entrypoint = v.as_str();
                i = end;
            }
            b"sessionId" if need_session_id => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                session_id = v.as_str();
                i = end;
            }
            b"cwd" if need_cwd => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                cwd = v.as_str();
                i = end;
            }
            b"timestamp" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    ts = json::parse_rfc3339_ms(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    ts = ts_ms(Some(v));
                    i = end;
                }
            }
            b"agentId" if !subagent_file => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                agent_id = v.as_str();
                i = end;
            }
            b"isSidechain" => {
                let (b, end) = read_bool_or_skip(raw, i)?;
                sidechain = b;
                i = end;
            }
            b"isMeta" => {
                let (b, end) = read_bool_or_skip(raw, i)?;
                meta = b;
                i = end;
            }
            b"permissionDecision" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                rejected = str_at(v, "decision") == Some("reject");
                i = end;
            }
            b"toolUseResult" => {
                let (bg, asyn, end) = scan_tool_use_result_raw(raw, i)?;
                background_task = bg;
                async_agent = asyn;
                i = end;
            }
            b"message" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, true)?;
                msg = Some(v);
                i = end;
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    if json::skip_ws(raw, i) != raw.len() || !is_user {
        return None;
    }

    let pre_msg = match msg {
        None => None,
        Some(m) => {
            let mut h = CanonicalHash::new();
            h.value(m);
            let hash = MsgHash::Sha(h.finish_bytes());

            let content = m.get("content");
            let text_val = content.filter(|c| c.str_len().is_some());
            let items = content.and_then(|c| c.as_array()).unwrap_or_default();

            let mut call_ends = Vec::new();
            let mut tool_result_ids = Vec::new();
            for item in items {
                if str_at(*item, "type") == Some("tool_result")
                    && let Some(id) = str_at(*item, "tool_use_id")
                {
                    tool_result_ids.push(id.to_string());
                    let is_error = flag(*item, "is_error");
                    if (is_error || rejected)
                        && let Some(end) = tools::call_end(is_error, &result_text(item.get("content").unwrap_or(Json::NULL)), rejected)
                    {
                        call_ends.push((id.to_string(), end));
                    }
                }
            }

            let role = str_at(m, "role");
            let user = role != Some("assistant");
            let system = role == Some("system");
            let eff_meta = meta || system;
            let mut blocks = Vec::new();
            let mut block_calls = Vec::new();
            let (mut has_prompt, mut has_tool_result) = (false, false);

            let push_text = |blocks: &mut Vec<Block>, s: Option<Json<'_>>, has_prompt: &mut bool| {
                let chars = s.and_then(|s| s.str_len()).unwrap_or(0) as u64;
                let (kind, target) = if !user {
                    (BlockKind::Text, None)
                } else {
                    let s = s.and_then(|s| s.as_str()).unwrap_or_default();
                    if system {
                        for (chars, label) in reminder_parts(s) {
                            blocks.push(Block { class: Class::None, kind: BlockKind::Reminder, chars, tool: None, target: Some(label.to_string()) });
                        }
                        return;
                    } else if eff_meta || is_reminder(s) {
                        (BlockKind::Reminder, Some(reminder_label(s).to_string()))
                    } else {
                        *has_prompt = true;
                        (BlockKind::Prompt, None)
                    }
                };
                blocks.push(Block { class: Class::None, kind, chars, tool: None, target });
            };
            if let Some(t) = text_val {
                push_text(&mut blocks, Some(t), &mut has_prompt);
            }
            for item in items {
                let item = *item;
                let ty = str_at(item, "type").unwrap_or_default();
                match ty {
                    "text" => push_text(&mut blocks, item.get("text").filter(|t| t.str_len().is_some()), &mut has_prompt),
                    "thinking" | "redacted_thinking" => {
                        let chars = len_at(item, "thinking").unwrap_or_else(|| len_at(item, "data").map_or(0, |d| d / 2));
                        blocks.push(Block { class: Class::None, kind: BlockKind::Thinking, chars, tool: None, target: None });
                    }
                    "tool_use" | "server_tool_use" => {
                        // Rare tool_use inside a user line needs `cwd`/`tools_by_id`; handle sequentially.
                        return None;
                    }
                    _ if ty == "tool_result" || ty.ends_with("_tool_result") => {
                        has_tool_result = true;
                        let chars = result_chars(item.get("content").unwrap_or(Json::NULL));
                        if let Some(id) = str_at(item, "tool_use_id") {
                            block_calls.push((blocks.len(), id.to_string()));
                        }
                        blocks.push(Block { class: Class::None, kind: BlockKind::ToolResult, chars, tool: None, target: None });
                    }
                    "image" => blocks.push(Block { class: Class::None, kind: BlockKind::Image, chars: IMAGE_CHARS, tool: None, target: None }),
                    _ => blocks.push(Block { class: Class::None, kind: BlockKind::Unknown, chars: json_len(item), tool: None, target: None }),
                }
            }
            let prompt_text = if !meta { prompt_text(m).map(str::to_string) } else { None };
            Some(PreUserMsg { hash, blocks, block_calls, is_prompt: user && has_prompt && !has_tool_result, call_ends, tool_result_ids, prompt_text })
        }
    };

    Some(PreUser {
        entrypoint: entrypoint.map(str::to_string),
        session_id: session_id.map(str::to_string),
        cwd: cwd.map(str::to_string),
        ts,
        agent_id: agent_id.map(str::to_string),
        sidechain,
        meta,
        background_task,
        async_agent,
        msg: pre_msg,
    })
}

#[cfg(unix)]
fn preparse_blob_raw(
    raw: &[u8],
    arena: &Arena,
    need_entrypoint: bool,
    seen_blobs: &mut HashSet<MsgHash>,
    empty_tools: &HashMap<String, (String, Option<String>)>,
) -> Option<ChunkEvent> {
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return None;
    }
    let mut is_blob = false;
    let mut entrypoint: Option<&str> = None;
    let mut hash: Option<MsgHash> = None;
    let mut parsed_msg: Option<ParsedBlobMsg> = None;
    let mut msg_span: Option<usize> = None;
    let mut seen_msg = false;

    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                is_blob = s == "api-request-blob";
                if !is_blob {
                    return None;
                }
                i = end;
            }
            b"entrypoint" if need_entrypoint => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                entrypoint = v.as_str();
                i = end;
            }
            b"hash" => {
                if raw.get(i) != Some(&b'"') {
                    return None;
                }
                let h_start = i + 1;
                let (h_end, _, h_esc, _) = json::scan_string_bytes(raw, h_start)?;
                if h_esc {
                    return None;
                }
                hash = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                i = h_end;
            }
            b"message" => {
                if seen_msg {
                    return None;
                }
                seen_msg = true;
                if let Some(h) = &hash {
                    if seen_blobs.contains(h) {
                        i = json::skip_value(raw, i)?;
                    } else {
                        let (pm, end) = parse_blob_message_raw(raw, i, arena, empty_tools)?;
                        parsed_msg = Some(pm);
                        i = end;
                    }
                } else {
                    msg_span = Some(i);
                    i = json::skip_value(raw, i)?;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    if json::skip_ws(raw, i) != raw.len() || !is_blob {
        return None;
    }
    if parsed_msg.is_none()
        && let (Some(h), Some(at)) = (&hash, msg_span)
        && !seen_blobs.contains(h)
    {
        let (pm, _) = parse_blob_message_raw(raw, at, arena, empty_tools)?;
        parsed_msg = Some(pm);
    }
    let Some(h) = hash else {
        return Some(ChunkEvent::ApiRequest { entrypoint: entrypoint.map(str::to_string), req: None });
    };
    if let Some(pm) = parsed_msg {
        seen_blobs.insert(h.clone());
        Some(ChunkEvent::Blob(PreBlob {
            entrypoint: entrypoint.map(str::to_string),
            hash: h,
            blocks: pm.blocks,
            block_calls: pm.block_calls,
            is_prompt: pm.is_prompt,
        }))
    } else {
        // Duplicate blob within the same chunk: only propagate entrypoint if needed.
        Some(ChunkEvent::ApiRequest { entrypoint: entrypoint.map(str::to_string), req: None })
    }
}

#[cfg(unix)]
fn preparse_api_request_raw(raw: &[u8], arena: &Arena, need_entrypoint: bool) -> Option<(Option<String>, Option<ApiRequest>)> {
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return None;
    }
    let mut is_req = false;
    let mut entrypoint: Option<&str> = None;
    let mut id: Option<&str> = None;
    let mut agent_id: Option<&str> = None;
    let mut query_source: Option<&str> = None;
    let mut ts: i64 = 0;
    let mut version: Option<&str> = None;
    let mut keep: usize = 0;
    let mut tail: Vec<MsgHash> = Vec::new();
    let mut shape: Option<MsgHash> = None;
    let mut params_val: Option<Json<'_>> = None;

    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                is_req = s == "api-request";
                if !is_req {
                    return None;
                }
                i = end;
            }
            b"entrypoint" if need_entrypoint => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                entrypoint = v.as_str();
                i = end;
            }
            b"id" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    id = Some(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    id = v.as_str();
                    i = end;
                }
            }
            b"agentId" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    agent_id = Some(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    agent_id = v.as_str();
                    i = end;
                }
            }
            b"querySource" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    query_source = Some(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    query_source = v.as_str();
                    i = end;
                }
            }
            b"timestamp" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    ts = json::parse_rfc3339_ms(s).unwrap_or(0);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    ts = ts_ms(Some(v)).unwrap_or(0);
                    i = end;
                }
            }
            b"version" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    version = Some(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    version = v.as_str();
                    i = end;
                }
            }
            b"keep" => {
                if let Some((n, end)) = read_u64_fast(raw, i) {
                    keep = n as usize;
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    keep = v.as_u64().unwrap_or(0) as usize;
                    i = end;
                }
            }
            b"tail" => {
                tail.clear();
                if raw.get(i) == Some(&b'[') {
                    let mut j = json::skip_ws(raw, i + 1);
                    if raw.get(j) == Some(&b']') {
                        i = j + 1;
                    } else {
                        loop {
                            if raw.get(j) == Some(&b'"') {
                                let h_start = j + 1;
                                let (h_end, _, h_esc, _) = json::scan_string_bytes(raw, h_start)?;
                                if h_esc {
                                    return None;
                                }
                                tail.push(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                                j = h_end;
                            } else {
                                j = json::skip_value(raw, j)?;
                            }
                            j = json::skip_ws(raw, j);
                            match raw.get(j) {
                                Some(b',') => j = json::skip_ws(raw, j + 1),
                                Some(b']') => {
                                    i = j + 1;
                                    break;
                                }
                                _ => return None,
                            }
                        }
                    }
                } else {
                    i = json::skip_value(raw, i)?;
                }
            }
            b"shapeHash" => {
                if raw.get(i) == Some(&b'"') {
                    let h_start = i + 1;
                    let (h_end, _, h_esc, _) = json::scan_string_bytes(raw, h_start)?;
                    if h_esc {
                        return None;
                    }
                    shape = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                    i = h_end;
                } else {
                    shape = None;
                    i = json::skip_value(raw, i)?;
                }
            }
            b"params" => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                params_val = Some(v);
                i = end;
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    if json::skip_ws(raw, i) != raw.len() || !is_req {
        return None;
    }
    let req = id.map(|id| {
        let params = params_val.unwrap_or(Json::NULL);
        let betas = params.get("betas").and_then(|b| b.as_array()).map(|b| {
            let mut b: Vec<&str> = b.iter().filter_map(|b| b.as_str()).collect();
            b.sort_unstable();
            b.join(",")
        });
        ApiRequest {
            id: id.to_string(),
            stream: (agent_id.unwrap_or_default().to_string(), query_source.unwrap_or_default().to_string()),
            ts_ms: ts,
            version: version.map(str::to_string),
            keep,
            tail,
            shape,
            params: Params {
                effort: params.get("output_config").and_then(|c| str_at(c, "effort")).map(str::to_string),
                settings: vec![
                    ("thinking", params.get("thinking").map(canonical_string)),
                    ("speed", str_at(params, "speed").map(str::to_string)),
                    ("betas", betas),
                    ("context management", params.get("context_management").map(canonical_string)),
                ],
            },
            failed: None,
        }
    });
    Some((entrypoint.map(str::to_string), req))
}

#[cfg(unix)]
fn preparse_shape_raw(raw: &[u8], arena: &Arena, need_entrypoint: bool, seen_shapes: &mut HashSet<MsgHash>) -> Option<Option<ChunkEvent>> {
    let mut i = json::skip_ws(raw, 0);
    if raw.get(i) != Some(&b'{') {
        return None;
    }
    i = json::skip_ws(raw, i + 1);
    if raw.get(i) == Some(&b'}') {
        return None;
    }
    let mut is_shape = false;
    let mut entrypoint: Option<&str> = None;
    let mut hash: Option<MsgHash> = None;

    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                is_shape = s == "api-request-shape";
                if !is_shape {
                    return None;
                }
                i = end;
            }
            b"entrypoint" if need_entrypoint => {
                let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                entrypoint = v.as_str();
                i = end;
            }
            b"shapeHash" => {
                if raw.get(i) != Some(&b'"') {
                    return None;
                }
                let h_start = i + 1;
                let (h_end, _, h_esc, _) = json::scan_string_bytes(raw, h_start)?;
                if h_esc {
                    return None;
                }
                hash = Some(MsgHash::from_bytes(&raw[h_start..h_end - 1]));
                i = h_end;
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                i += 1;
                break;
            }
            _ => return None,
        }
    }
    if json::skip_ws(raw, i) != raw.len() || !is_shape {
        return None;
    }
    if let Some(h) = hash {
        if seen_shapes.insert(h.clone()) {
            Some(Some(ChunkEvent::Shape { entrypoint: entrypoint.map(str::to_string), hash: h, raw: raw.to_vec() }))
        } else if entrypoint.is_some() {
            Some(Some(ChunkEvent::ApiRequest { entrypoint: entrypoint.map(str::to_string), req: None }))
        } else {
            Some(None)
        }
    } else if entrypoint.is_some() {
        Some(Some(ChunkEvent::ApiRequest { entrypoint: entrypoint.map(str::to_string), req: None }))
    } else {
        Some(None)
    }
}

/// Fast byte-level pre-classification of a raw Claude Code JSONL line before UTF-8 validation.
#[derive(Clone, Copy, PartialEq, Eq)]
enum LineHint {
    Skip,
    User,
    Blob,
    Shape,
    ApiRequest,
    Assistant,
    Full,
}

#[inline]
fn classify_raw(raw: &[u8], after_boundary: bool) -> LineHint {
    let marks = &*MARKS;
    if let Some(at) = marks.kind.find_bytes(raw) {
        let rest = &raw[at + 8..];
        if rest.starts_with(b"user\"") {
            return LineHint::User;
        }
        if rest.starts_with(b"api-request-blob\"") {
            return LineHint::Blob;
        }
        if rest.starts_with(b"api-request-shape\"") {
            return LineHint::Shape;
        }
        if rest.starts_with(b"api-request\"") {
            return LineHint::ApiRequest;
        }
        if rest.starts_with(b"assistant\"") {
            return LineHint::Assistant;
        }
        if rest.starts_with(b"message\"") {
            // In Claude Code assistant lines, `"message":{"type":"message",...}` precedes top-level
            // `"type":"assistant"`.
            if marks.kind.is_before_bytes(rest, &[b"assistant\""]) {
                return LineHint::Assistant;
            }
        }
        if rest.starts_with(b"cost-state\"") || rest.starts_with(b"ai-title\"") || rest.starts_with(b"custom-title\"") {
            return LineHint::Full;
        }
        if marks.kind.is_before_bytes(rest, KINDS_BYTES) {
            return LineHint::Full;
        }
    }
    if marks.compact_boundary.is_in_bytes(raw)
        || (after_boundary && marks.idle_notices.iter().any(|n| n.is_in_bytes(raw)))
        || marks.queued_command.is_in_bytes(raw)
        || marks.deferred_tools.is_in_bytes(raw)
        || marks.api_error.is_in_bytes(raw)
    {
        LineHint::Full
    } else {
        LineHint::Skip
    }
}

/// Fast non-negative integer reader for `keep` and similar small JSON numbers.
#[inline]
fn read_u64_fast(raw: &[u8], at: usize) -> Option<(u64, usize)> {
    let first = *raw.get(at)?;
    if first == b'0' {
        let next = raw.get(at + 1).copied();
        if !matches!(next, Some(b'0'..=b'9' | b'.' | b'e' | b'E')) {
            return Some((0, at + 1));
        }
        return None;
    }
    if !first.is_ascii_digit() {
        return None;
    }
    let mut n = u64::from(first - b'0');
    let mut i = at + 1;
    while let Some(&b) = raw.get(i) {
        if b.is_ascii_digit() {
            n = n.checked_mul(10)?.checked_add(u64::from(b - b'0'))?;
            i += 1;
        } else if matches!(b, b'.' | b'e' | b'E') {
            return None;
        } else {
            break;
        }
    }
    Some((n, i))
}

/// Copies the first line's blocks from `session.blocks` into `partial.blocks` when a multi-line
/// assistant response receives its second line (or finishes without a cached single-line hash).
fn materialize_first_line(partial: &mut Partial, session: &Session) {
    if partial.blocks.is_empty()
        && let Some(first) = partial.first_msg
        && let Some(msg) = session.messages.get(first)
    {
        partial.blocks.extend_from_slice(&session.blocks[msg.blocks.clone()]);
    }
}

/// Call-id links of an assistant content array (matching the block order produced by
/// `build_message_blocks` for `role == Some("assistant")`).
fn assistant_item_calls(content: &[Json<'_>]) -> Vec<(usize, String)> {
    let mut out = Vec::new();
    for (idx, item) in content.iter().enumerate() {
        let ty = str_at(*item, "type").unwrap_or_default();
        if matches!(ty, "tool_use" | "server_tool_use") {
            if let Some(id) = str_at(*item, "id") {
                out.push((idx, id.to_string()));
            }
        } else if (ty == "tool_result" || ty.ends_with("_tool_result"))
            && let Some(id) = str_at(*item, "tool_use_id")
        {
            out.push((idx, id.to_string()));
        }
    }
    out
}

/// Reads an unescaped ASCII JSON string starting at `at` (expecting `"`), returning `(end, str)`.
#[inline]
fn read_plain_ascii_str(raw: &[u8], at: usize) -> Option<(usize, &str)> {
    if raw.get(at) != Some(&b'"') {
        return None;
    }
    let start = at + 1;
    let (end, _, escaped, _) = json::scan_string_bytes(raw, start)?;
    if escaped {
        return None;
    }
    let slice = &raw[start..end - 1];
    if !slice.is_ascii() {
        return None;
    }
    // SAFETY: verified ASCII above.
    Some((end, unsafe { std::str::from_utf8_unchecked(slice) }))
}

/// Reads a JSON boolean at `at`, or skips any other JSON value (returning `false`).
#[inline]
fn read_bool_or_skip(raw: &[u8], at: usize) -> Option<(bool, usize)> {
    match raw.get(at)? {
        b't' if raw[at..].starts_with(b"true") => Some((true, at + 4)),
        b'f' if raw[at..].starts_with(b"false") => Some((false, at + 5)),
        _ => json::skip_value(raw, at).map(|end| (false, end)),
    }
}

/// Scans `toolUseResult` extracting only `(background_task, async_agent)` while skipping all
/// other fields (`file`, `content`, `stdout`, `stderr`, `structuredPatch`, ...) via NEON
/// `skip_value` with zero DOM allocation.
fn scan_tool_use_result_raw(raw: &[u8], at: usize) -> Option<(bool, bool, usize)> {
    if raw.get(at) != Some(&b'{') {
        return json::skip_value(raw, at).map(|end| (false, false, end));
    }
    let mut i = json::skip_ws(raw, at + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((false, false, i + 1));
    }
    let (mut bg, mut is_async, mut async_status) = (false, false, false);
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"backgroundTaskId" => {
                if raw.get(i) == Some(&b'"') {
                    let (end, len, _, _) = json::scan_string_bytes(raw, i + 1)?;
                    bg = len > 0;
                    i = end;
                } else {
                    bg = false;
                    i = json::skip_value(raw, i)?;
                }
            }
            b"isAsync" => {
                let (b, end) = read_bool_or_skip(raw, i)?;
                is_async = b;
                i = end;
            }
            b"status" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    async_status = s == "async_launched";
                    i = end;
                } else {
                    async_status = false;
                    i = json::skip_value(raw, i)?;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => return Some((bg, is_async && async_status, i + 1)),
            _ => return None,
        }
    }
}

struct BuiltMessage {
    blocks: Vec<Block>,
    calls: Vec<(usize, String)>,
    is_prompt: bool,
}

struct ParsedBlobMsg {
    blocks: Vec<Block>,
    block_calls: Vec<(usize, String)>,
    is_prompt: bool,
}

/// Extracts blocks directly from an `api-request-blob`'s `message` object on raw bytes, skipping
/// `image.source` base64 payloads via NEON `skip_value` with zero DOM and zero UTF-8 validation
/// on base64 data. Returns `None` on complex/rare shapes so the caller falls back to full parsing.
fn parse_blob_message_raw(raw: &[u8], at: usize, arena: &Arena, tools_by_id: &HashMap<String, (String, Option<String>)>) -> Option<(ParsedBlobMsg, usize)> {
    if raw.get(at) != Some(&b'{') {
        return None;
    }
    let mut i = json::skip_ws(raw, at + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((ParsedBlobMsg { blocks: Vec::new(), block_calls: Vec::new(), is_prompt: false }, i + 1));
    }
    let mut role: Option<&str> = None;
    let mut content_at: Option<usize> = None;
    let mut seen_content = false;
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"role" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                role = Some(s);
                i = end;
            }
            b"content" => {
                if seen_content {
                    return None;
                }
                seen_content = true;
                // If `role` already appeared (standard Claude order `{"role":...,"content":...}`),
                // we can parse `content` in one pass right now; otherwise record its offset.
                if let Some(r) = role {
                    let (pm, end) = parse_blob_content_raw(raw, i, r, arena, tools_by_id)?;
                    i = json::skip_ws(raw, end);
                    match raw.get(i) {
                        Some(b'}') => return Some((pm, i + 1)),
                        Some(b',') => {
                            // Remaining fields after `content`; check there is no duplicate `role`/`content`.
                            let end_obj = skip_remaining_object_fields(raw, i + 1, &[b"role", b"content"])?;
                            return Some((pm, end_obj));
                        }
                        _ => return None,
                    }
                } else {
                    content_at = Some(i);
                    i = json::skip_value(raw, i)?;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                let end = i + 1;
                let pm = match content_at {
                    Some(cat) => parse_blob_content_raw(raw, cat, role.unwrap_or(""), arena, tools_by_id)?.0,
                    None => ParsedBlobMsg { blocks: Vec::new(), block_calls: Vec::new(), is_prompt: false },
                };
                return Some((pm, end));
            }
            _ => return None,
        }
    }
}

/// Skips remaining fields of a JSON object after a comma, returning `None` if any key matches
/// `forbid` (so duplicate keys fall back to full parsing).
fn skip_remaining_object_fields(raw: &[u8], at: usize, forbid: &[&[u8]]) -> Option<usize> {
    let mut i = json::skip_ws(raw, at);
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        if forbid.contains(&key) {
            return None;
        }
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        i = json::skip_value(raw, i)?;
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => return Some(i + 1),
            _ => return None,
        }
    }
}

fn push_blob_text_block(blocks: &mut Vec<Block>, user: bool, system: bool, s: Option<Json<'_>>, prompt: &mut bool) {
    let chars = s.and_then(|s| s.str_len()).unwrap_or(0) as u64;
    let (kind, target) = if !user {
        (BlockKind::Text, None)
    } else {
        let s = s.and_then(|s| s.as_str()).unwrap_or_default();
        if system {
            for (chars, label) in reminder_parts(s) {
                blocks.push(Block { class: Class::None, kind: BlockKind::Reminder, chars, tool: None, target: Some(label.to_string()) });
            }
            return;
        } else if is_reminder(s) {
            (BlockKind::Reminder, Some(reminder_label(s).to_string()))
        } else {
            *prompt = true;
            (BlockKind::Prompt, None)
        }
    };
    blocks.push(Block { class: Class::None, kind, chars, tool: None, target });
}

fn parse_blob_content_raw(
    raw: &[u8],
    at: usize,
    role: &str,
    arena: &Arena,
    tools_by_id: &HashMap<String, (String, Option<String>)>,
) -> Option<(ParsedBlobMsg, usize)> {
    let user = role != "assistant";
    let system = role == "system";
    let mut blocks = Vec::new();
    let mut block_calls = Vec::new();
    let (mut prompt, mut tool_result) = (false, false);

    match *raw.get(at)? {
        b'"' => {
            if !user {
                let (end, len, _, _) = json::scan_string_bytes(raw, at + 1)?;
                blocks.push(Block { class: Class::None, kind: BlockKind::Text, chars: len as u64, tool: None, target: None });
                return Some((ParsedBlobMsg { blocks, block_calls, is_prompt: false }, end));
            }
            let (v, end) = json::parse_value_bytes_at(arena, raw, at, false)?;
            push_blob_text_block(&mut blocks, user, system, Some(v), &mut prompt);
            Some((ParsedBlobMsg { blocks, block_calls, is_prompt: user && prompt }, end))
        }
        b'[' => {
            let mut i = json::skip_ws(raw, at + 1);
            if raw.get(i) == Some(&b']') {
                return Some((ParsedBlobMsg { blocks, block_calls, is_prompt: false }, i + 1));
            }
            loop {
                let item_start = i;
                if raw.get(i) != Some(&b'{') {
                    // Non-object item: fall back to full parser.
                    return None;
                }
                i = parse_blob_item_raw(raw, item_start, user, system, arena, tools_by_id, &mut blocks, &mut block_calls, &mut prompt, &mut tool_result)?;
                i = json::skip_ws(raw, i);
                match raw.get(i) {
                    Some(b',') => i = json::skip_ws(raw, i + 1),
                    Some(b']') => return Some((ParsedBlobMsg { blocks, block_calls, is_prompt: user && prompt && !tool_result }, i + 1)),
                    _ => return None,
                }
            }
        }
        _ => {
            let end = json::skip_value(raw, at)?;
            Some((ParsedBlobMsg { blocks, block_calls, is_prompt: false }, end))
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn parse_blob_item_raw(
    raw: &[u8],
    at: usize,
    user: bool,
    system: bool,
    arena: &Arena,
    tools_by_id: &HashMap<String, (String, Option<String>)>,
    blocks: &mut Vec<Block>,
    block_calls: &mut Vec<(usize, String)>,
    prompt: &mut bool,
    tool_result: &mut bool,
) -> Option<usize> {
    let mut i = json::skip_ws(raw, at + 1);
    if raw.get(i) == Some(&b'}') {
        return None;
    }
    let mut ty: Option<&str> = None;
    let mut text_val: Option<Json<'_>> = None;
    let mut text_len: Option<u64> = None;
    let mut thinking_len: Option<u64> = None;
    let mut data_len: Option<u64> = None;
    let mut tool_use_id: Option<&str> = None;
    let mut res_chars: Option<u64> = None;
    let mut content_at: Option<usize> = None;

    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                let (end, s) = read_plain_ascii_str(raw, i)?;
                if matches!(s, "tool_use" | "server_tool_use") {
                    // Tool calls update `vcs_by_call`/`tools_by_id`; let full parser handle them.
                    return None;
                }
                ty = Some(s);
                i = end;
            }
            b"source" if ty == Some("image") => {
                // Fast path: skip multi-MB base64 image payload via NEON without DOM/UTF-8!
                i = json::skip_value(raw, i)?;
            }
            b"text" => {
                if !user && raw.get(i) == Some(&b'"') {
                    let (end, len, _, _) = json::scan_string_bytes(raw, i + 1)?;
                    text_len = Some(len as u64);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    text_val = v.str_len().is_some().then_some(v);
                    i = end;
                }
            }
            b"thinking" => {
                if raw.get(i) == Some(&b'"') {
                    let (end, len, _, _) = json::scan_string_bytes(raw, i + 1)?;
                    thinking_len = Some(len as u64);
                    i = end;
                } else {
                    thinking_len = None;
                    i = json::skip_value(raw, i)?;
                }
            }
            b"data" => {
                if raw.get(i) == Some(&b'"') {
                    let (end, len, _, _) = json::scan_string_bytes(raw, i + 1)?;
                    data_len = Some(len as u64);
                    i = end;
                } else {
                    data_len = None;
                    i = json::skip_value(raw, i)?;
                }
            }
            b"tool_use_id" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    tool_use_id = Some(s);
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, false)?;
                    tool_use_id = v.as_str();
                    i = end;
                }
            }
            b"content" => {
                if ty.is_some_and(|t| t == "tool_result" || t.ends_with("_tool_result")) {
                    let (chars, end) = result_chars_raw(raw, i, arena)?;
                    res_chars = Some(chars);
                    i = end;
                } else {
                    content_at = Some(i);
                    i = json::skip_value(raw, i)?;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                let end = i + 1;
                match ty.unwrap_or_default() {
                    "image" => blocks.push(Block { class: Class::None, kind: BlockKind::Image, chars: IMAGE_CHARS, tool: None, target: None }),
                    "text" => {
                        if !user && let Some(chars) = text_len {
                            blocks.push(Block { class: Class::None, kind: BlockKind::Text, chars, tool: None, target: None });
                        } else {
                            push_blob_text_block(blocks, user, system, text_val, prompt);
                        }
                    }
                    "thinking" | "redacted_thinking" => {
                        let chars = thinking_len.unwrap_or_else(|| data_len.map_or(0, |d| d / 2));
                        blocks.push(Block { class: Class::None, kind: BlockKind::Thinking, chars, tool: None, target: None });
                    }
                    t if t == "tool_result" || t.ends_with("_tool_result") => {
                        *tool_result = true;
                        let chars = match (res_chars, content_at) {
                            (Some(c), _) => c,
                            (None, Some(cat)) => result_chars_raw(raw, cat, arena)?.0,
                            (None, None) => 0,
                        };
                        let (tool, target) = tool_use_id.and_then(|id| tools_by_id.get(id).cloned()).map_or((None, None), |(t, g)| (Some(t), g));
                        if let Some(id) = tool_use_id {
                            block_calls.push((blocks.len(), id.to_string()));
                        }
                        blocks.push(Block { class: Class::None, kind: BlockKind::ToolResult, chars, tool, target });
                    }
                    _ => {
                        // Rare/unknown block type: fall back to full parser for exact `json_len`.
                        return None;
                    }
                }
                return Some(end);
            }
            _ => return None,
        }
    }
}

/// Computes `result_chars` directly on raw JSON bytes, skipping `image.source` base64 payloads
/// and counting string lengths via NEON `scan_string_bytes` without decoding or DOM allocation.
fn result_chars_raw(raw: &[u8], at: usize, arena: &Arena) -> Option<(u64, usize)> {
    match *raw.get(at)? {
        b'"' => {
            let (end, len, _, _) = json::scan_string_bytes(raw, at + 1)?;
            Some((len as u64, end))
        }
        b'n' if raw[at..].starts_with(b"null") => Some((0, at + 4)),
        b'[' => {
            let mut i = json::skip_ws(raw, at + 1);
            if raw.get(i) == Some(&b']') {
                return Some((0, i + 1));
            }
            let mut total = 0u64;
            loop {
                if raw.get(i) == Some(&b'{') {
                    let (chars, end) = result_array_item_chars_raw(raw, i, arena)?;
                    total += chars;
                    i = end;
                } else {
                    let (v, end) = json::parse_value_bytes_at(arena, raw, i, true)?;
                    total += json_len(v);
                    i = end;
                }
                i = json::skip_ws(raw, i);
                match raw.get(i) {
                    Some(b',') => i = json::skip_ws(raw, i + 1),
                    Some(b']') => return Some((total, i + 1)),
                    _ => return None,
                }
            }
        }
        _ => {
            let (v, end) = json::parse_value_bytes_at(arena, raw, at, true)?;
            Some((json_len(v), end))
        }
    }
}

fn result_array_item_chars_raw(raw: &[u8], at: usize, arena: &Arena) -> Option<(u64, usize)> {
    let mut i = json::skip_ws(raw, at + 1);
    if raw.get(i) == Some(&b'}') {
        return Some((2, i + 1)); // "{}"
    }
    let mut ty: Option<&str> = None;
    let mut text_len: Option<u64> = None;
    loop {
        if raw.get(i) != Some(&b'"') {
            return None;
        }
        let k_start = i + 1;
        let (k_end, _, k_esc, _) = json::scan_string_bytes(raw, k_start)?;
        if k_esc {
            return None;
        }
        let key = &raw[k_start..k_end - 1];
        i = json::skip_ws(raw, k_end);
        if raw.get(i) != Some(&b':') {
            return None;
        }
        i = json::skip_ws(raw, i + 1);
        match key {
            b"type" => {
                if let Some((end, s)) = read_plain_ascii_str(raw, i) {
                    ty = Some(s);
                    i = end;
                } else {
                    ty = None;
                    i = json::skip_value(raw, i)?;
                }
            }
            b"text" => {
                if raw.get(i) == Some(&b'"') {
                    let (end, len, _, _) = json::scan_string_bytes(raw, i + 1)?;
                    text_len = Some(len as u64);
                    i = end;
                } else {
                    text_len = None;
                    i = json::skip_value(raw, i)?;
                }
            }
            _ => {
                i = json::skip_value(raw, i)?;
            }
        }
        i = json::skip_ws(raw, i);
        match raw.get(i) {
            Some(b',') => i = json::skip_ws(raw, i + 1),
            Some(b'}') => {
                let end = i + 1;
                let chars = match ty {
                    Some("image") => IMAGE_CHARS,
                    Some("text") => text_len.unwrap_or(0),
                    _ => {
                        let (v, _) = json::parse_value_bytes_at(arena, raw, at, true)?;
                        json_len(v)
                    }
                };
                return Some((chars, end));
            }
            _ => return None,
        }
    }
}

/// Hands the pieces of a canonical form to a function.
struct Pieces<'f>(&'f mut dyn FnMut(&str));

impl Sink for Pieces<'_> {
    fn put(&mut self, text: &str) {
        (self.0)(text);
    }
}

/// A flag of a line or an item: `true` only when the field holds it.
fn flag(v: Json<'_>, key: &str) -> bool {
    v.get(key).and_then(|b| b.as_bool()).unwrap_or(false)
}

/// A request's origin: what Claude Code attributes the response to, the subagent's type in a
/// subagent's chain, the chain's name for other side requests, the user's turn otherwise.
/// The transcript's compactions with their kinds. A boundary is `idle` when Claude Code's idle
/// notice comes after it and no later than the next answered request of any chain; otherwise it
/// takes the trigger it logged.
fn compaction_kinds(boundaries: &[(i64, Option<String>)], notices: &[i64], chains: &[Chain]) -> Vec<Compaction> {
    let mut answered: Vec<i64> = chains.iter().flat_map(|c| &c.requests).filter(|r| r.usage.prompt() > 0 || r.usage.output > 0).map(|r| r.ts_ms).collect();
    answered.sort_unstable();
    boundaries
        .iter()
        .map(|(ts, trigger)| {
            let next = answered.get(answered.partition_point(|&t| t <= *ts)).copied().unwrap_or(i64::MAX);
            let idle = notices.iter().any(|&n| n >= *ts && n <= next);
            Compaction { ts_ms: *ts, kind: if idle { CompactionTrigger::Idle } else { CompactionTrigger::logged(trigger.as_deref()) } }
        })
        .collect()
}

fn origin_of(resp: &Response, chain: &Chain, agent: Option<&AgentMeta>) -> Option<String> {
    resp.origin.clone().or_else(|| match chain.kind {
        ChainKind::Subagent => {
            let ty = agent.and_then(|a| a.agent_type.clone()).or_else(|| chain.name.strip_prefix("subagent:").map(str::to_string));
            Some(ty.map_or_else(|| "agent".to_string(), |ty| format!("agent:{ty}")))
        }
        ChainKind::Main => None,
        _ => Some(chain.name.clone()),
    })
}

/// The skill, MCP server or plugin Claude Code attributes a response to.
fn attribution(v: Json<'_>) -> Option<String> {
    [("attributionSkill", "skill"), ("attributionMcpServer", "mcp"), ("attributionPlugin", "plugin")]
        .into_iter()
        .find_map(|(key, kind)| str_at(v, key).filter(|s| !s.is_empty()).map(|s| format!("{kind}:{s}")))
}

/// The text of a user message without tool results: a prompt, a command, a notification.
fn prompt_text<'a>(msg: Json<'a>) -> Option<&'a str> {
    let content = msg.get("content")?;
    if let Some(text) = content.as_str() {
        return Some(text);
    }
    let items = content.as_array()?;
    let result = |i: &Json<'_>| str_at(*i, "type").is_some_and(|t| t == "tool_result" || t.ends_with("_tool_result"));
    if items.iter().any(result) {
        return None;
    }
    items.iter().filter(|i| str_at(**i, "type") == Some("text")).filter_map(|i| str_at(*i, "text")).find(|t| !is_reminder(t))
}

/// The label of a typed message: a slash command as its name and arguments, anything else by
/// its last paragraph.
fn typed_label(text: &str) -> String {
    let t = text.trim_start();
    if t.starts_with("<command-")
        && let Some(name) = tag_text(t, "command-name")
    {
        let args = tag_text(t, "command-args").unwrap_or_default();
        return message_label(&format!("/{} {args}", name.trim_start_matches('/')));
    }
    message_label(text)
}

/// What a user message's text tells about the next request: a typed prompt or command, a
/// background task's result, an interruption. `None` for what carries on the work: reminders,
/// the summary after a compaction, a shell command run from the prompt.
fn user_event(text: &str) -> Option<Trigger> {
    let t = text.trim_start();
    if t.starts_with("[Request interrupted") {
        Some(Trigger::Continuation)
    } else if t.starts_with("<task-notification>") {
        Some(Trigger::Notification)
    } else if is_reminder(t) || ["This session is being continued", "<bash-", "<local-command"].iter().any(|p| t.starts_with(p)) {
        None
    } else {
        Some(Trigger::Prompt)
    }
}

/// The hand-off a main user message's text tells: the user stopped the agent (`[Request
/// interrupted by user]`, or `… for tool use]`), or a background task's result or another
/// session's message woke it. Seen in 2.1.310–2.1.316. A background task's notification says in
/// its `<summary>` what it reports (see `tools::wake_source`).
fn user_handoff(text: &str) -> Option<HandoffKind> {
    let t = text.trim_start();
    if t.starts_with("[Request interrupted") {
        Some(HandoffKind::Interrupt)
    } else if t.starts_with("<task-notification>") {
        Some(HandoffKind::Wake(tools::wake_source(tag_text(t, "summary").unwrap_or_default())))
    } else if t.starts_with("<cross-session-message") {
        Some(HandoffKind::Wake(WakeSource::Other))
    } else {
        None
    }
}

/// The text between `<tag>` and `</tag>`.
fn tag_text<'a>(text: &'a str, tag: &str) -> Option<&'a str> {
    let start = text.find(&format!("<{tag}>"))? + tag.len() + 2;
    let end = start + text[start..].find(&format!("</{tag}>"))?;
    Some(text[start..end].trim()).filter(|s| !s.is_empty())
}

/// Adds the requests of one response. A response that consulted the advisor reports several
/// iterations: executor requests that read the growing prompt, and advisor requests that read
/// the conversation with another model. The top-level usage covers only the executor.
fn push_response(chain: &mut Chain, base: Request, resp: &Response, prompt: Option<PromptDelta>, produced: Option<usize>) {
    let iterations = &resp.usage.iterations;
    if iterations.is_empty() {
        chain.requests.push(Request { model: resp.model.clone(), usage: resp.usage.total, prompt, produced, ..base });
        return;
    }
    // Iterations after the first read the same prompt plus what the response added so far,
    // and the advisor reads the conversation as is: none of them change the chain's prompt.
    let keep_all = || PromptDelta { shape: None, keep: usize::MAX, tail: Vec::new() };
    let has_prompt = prompt.is_some();
    let mut prompt = prompt;
    let last_executor = iterations.iter().rposition(|it| !it.advisor);
    for (i, it) in iterations.iter().enumerate() {
        let advisor = it.advisor;
        let mut usage = it.usage;
        if Some(i) == last_executor {
            usage.reasoning = resp.usage.total.reasoning;
        }
        let delta = match (has_prompt, advisor) {
            (false, _) => None,
            (true, true) => Some(keep_all()),
            (true, false) => Some(prompt.take().unwrap_or_else(keep_all)),
        };
        let last = Some(i) == last_executor;
        // One response has one send and one end, which the iteration that wrote its message keeps.
        let timed = |r: Request| if last { r } else { Request { first_sent_ms: None, sent_ms: None, ended_ms: None, retries: 0, retry_error: None, ..r } };
        chain.requests.push(timed(Request {
            model: it.model.as_deref().unwrap_or(&resp.model).to_string(),
            usage,
            prompt: delta,
            produced: if last { produced } else { None },
            advisor,
            ..base.clone()
        }));
    }
}

/// What a `usage` says, with its `iterations` when it lists more than one.
fn logged_usage(u: Json<'_>) -> LoggedUsage {
    let iterations = u.get("iterations").and_then(|i| i.as_array()).filter(|i| i.len() > 1).unwrap_or_default();
    LoggedUsage {
        total: usage_of(u),
        iterations: iterations
            .iter()
            .map(|it| Iteration {
                advisor: str_at(*it, "type") == Some("advisor_message"),
                model: str_at(*it, "model").map(str::to_string),
                usage: usage_of(*it),
            })
            .collect(),
    }
}

fn usage_of(u: Json<'_>) -> Usage {
    let write = u64_at(u, "cache_creation_input_tokens");
    let (short, long) = match u.get("cache_creation") {
        Some(cc) => {
            let (s, l) = (u64_at(cc, "ephemeral_5m_input_tokens"), u64_at(cc, "ephemeral_1h_input_tokens"));
            (s + write.saturating_sub(s + l), l)
        }
        None => (write, 0),
    };
    Usage {
        uncached: u64_at(u, "input_tokens"),
        cache_read: u64_at(u, "cache_read_input_tokens"),
        write_short: short,
        write_long: long,
        output: u64_at(u, "output_tokens"),
        reasoning: u.get("output_tokens_details").map_or(0, |d| u64_at(d, "thinking_tokens")),
    }
}

fn stream_chain(agent_id: &str, source: &str, subagent_file: bool) -> (String, ChainKind) {
    if let Some(rest) = source.strip_prefix("agent:") {
        let ty = rest.rsplit(':').next().unwrap_or(rest);
        return (format!("subagent:{ty}"), ChainKind::Subagent);
    }
    match source {
        "" | "repl_main_thread" | "sdk" | "main" => {
            if agent_id.is_empty() && !subagent_file {
                ("main".to_string(), ChainKind::Main)
            } else {
                ("subagent".to_string(), ChainKind::Subagent)
            }
        }
        s if s.contains("compact") => ("compact".to_string(), ChainKind::Side),
        s => (s.to_string(), ChainKind::Side),
    }
}

/// What injected a reminder, from the opening words Claude Code uses for it.
/// The class of a block's Claude Code tool or reminder.
fn class_of(b: &Block) -> Class {
    match b.kind {
        BlockKind::ToolUse | BlockKind::ToolResult => Class::Tool(match b.tool.as_deref().unwrap_or_default() {
            // `Monitor` runs a command in the background and reports its lines; `TaskStop`, and
            // the retired `KillShell` and `KillBash`, stop such a command (293 of 295 calls in the
            // 30 days to 2026-11-19 stopped a command, 2 a subagent).
            "Bash" | "Monitor" | "TaskStop" | "KillShell" | "KillBash" => ToolClass::Execute,
            "BashOutput" => ToolClass::ExecuteOutput,
            "Read" | "NotebookRead" => ToolClass::Read,
            "Write" => ToolClass::Write,
            "Edit" | "MultiEdit" | "NotebookEdit" => ToolClass::Edit,
            "WebFetch" | "WebSearch" => ToolClass::Fetch,
            "Grep" | "Glob" | "LS" => ToolClass::Search,
            "Agent" | "Task" | "SendMessage" | "ListAgents" | "SubagentHandback" => ToolClass::Subagent,
            "TodoWrite" | "TaskCreate" | "TaskGet" | "TaskUpdate" | "TaskList" => ToolClass::Think,
            "EnterPlanMode" | "ExitPlanMode" | "EnterWorktree" | "ExitWorktree" => ToolClass::SwitchMode,
            "Skill" | "ToolSearch" | "ScheduleWakeup" | "CronCreate" | "CronDelete" | "CronList" | "AskUserQuestion" | "advisor" => ToolClass::Manage,
            _ => ToolClass::Other,
        }),
        BlockKind::Reminder => Class::Reminder(ReminderKind::of_label(b.target.as_deref().unwrap_or_default())),
        _ => Class::None,
    }
}

/// The openings Claude Code gives the reminders it joins into one `system` message, seen in
/// 2.1.300–2.1.316, with the source each opening names.
const OPENINGS: &[(&str, &str)] = &[
    ("[SYSTEM NOTIFICATION", "background notifications"),
    ("<task-notification>", "background notifications"),
    ("Background agent \"", "background notifications"),
    ("The following deferred tools", "deferred tool lists"),
    ("The following tools just became available", "deferred tool lists"),
    ("The following skills are available", "skills"),
    ("The following skills were invoked", "skills"),
    ("Codebase and user instructions are shown below", "instructions"),
    ("Instruction files were re-read", "instructions"),
    ("# MCP Server Instructions\n\nThe following MCP servers", "other"),
    ("# Environment\nYou have been invoked", "other"),
    ("# Advisor Tool\n\nYou have access to an `advisor`", "other"),
    ("You are powered by the model", "other"),
    ("Available agent types", "other"),
    ("While bypass permissions mode is active", "other"),
    ("Today's date is", "other"),
];

/// The source of a reminder whose opening is known.
fn opening_label(text: &str) -> Option<&'static str> {
    if let Some((_, label)) = OPENINGS.iter().find(|(opening, _)| text.starts_with(opening)) {
        return Some(label);
    }
    let line = text.lines().next().unwrap_or_default();
    if (line.starts_with("Called the ") && line.contains(" tool with the following input"))
        || (line.starts_with("Note: ") && line.contains("was read before the last conversation was summarized"))
    {
        Some("attached files")
    } else if line.contains(" hook additional context:") {
        Some("hook context")
    } else {
        None
    }
}

/// A `system` message split into its reminders: a new one starts at each blank line followed by
/// a known opening of another source. Each part has its characters, separators included, and its
/// source.
fn reminder_parts(text: &str) -> Vec<(u64, &'static str)> {
    let mut starts = vec![(0, reminder_label(text))];
    let mut from = 0;
    while let Some(i) = text[from..].find("\n\n") {
        let mut at = from + i + 2;
        while text[at..].starts_with('\n') {
            at += 1;
        }
        if let Some(label) = opening_label(&text[at..])
            && starts.last().is_some_and(|(_, last)| *last != label)
        {
            starts.push((at, label));
        }
        from = at;
    }
    let ends = starts.iter().skip(1).map(|(at, _)| *at).chain([text.len()]);
    starts.iter().zip(ends).map(|((at, label), end)| ((end - at) as u64, *label)).collect()
}

fn reminder_label(text: &str) -> &'static str {
    let body = text.trim_start().trim_start_matches("<system-reminder>").trim_start();
    if let Some(label) = opening_label(body) {
        return label;
    }
    let head: String = body.chars().take(200).collect::<String>().to_ascii_lowercase();
    if head.contains("instruction") || head.contains("claude.md") || head.contains("claudemd") || head.contains("following context") {
        "instructions"
    } else if head.contains("system notification") || head.contains("task-notification") || head.contains("background") {
        "background notifications"
    } else if head.contains("deferred tool") || head.contains("tools are now available") {
        "deferred tool lists"
    } else if head.contains("hook") {
        "hook context"
    } else if head.contains("skill") {
        "skills"
    } else if head.contains("todo") || head.contains("task list") {
        "task list"
    } else if head.contains("called the") || head.contains("file") {
        "attached files"
    } else {
        "other"
    }
}

fn is_reminder(text: &str) -> bool {
    let t = text.trim_start();
    t.starts_with("<system-reminder>") || t.starts_with("<local-command-") || t.starts_with("Caveat:")
}

/// The text of a `tool_result`'s content: the string, or its text items joined by lines.
fn result_text(content: Json<'_>) -> String {
    match (content.as_str(), content.as_array()) {
        (Some(s), _) => s.to_string(),
        (None, Some(items)) => items.iter().filter_map(|it| str_at(*it, "text")).collect::<Vec<_>>().join("\n"),
        (None, None) => String::new(),
    }
}

fn result_chars(content: Json<'_>) -> u64 {
    match content.as_array() {
        Some(items) => items
            .iter()
            .map(|it| match str_at(*it, "type") {
                Some("image") => IMAGE_CHARS,
                Some("text") => len_at(*it, "text").unwrap_or(0),
                _ => json_len(*it),
            })
            .sum(),
        // The length of a string, and of the JSON of anything else.
        None => json_len(content),
    }
}

impl Decoder for Parser {
    fn feed(&mut self, record: &str) {
        self.feed_raw(record.as_bytes());
    }

    fn snapshot(&self) -> Session {
        self.clone().into_session()
    }

    fn finish(self: Box<Self>) -> Session {
        (*self).into_session()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parser(id: &str, subagent_file: bool) -> Parser {
        Parser::new(crate::ClaudeCode::agent(), id.into(), subagent_file, PathBuf::from("/h"))
    }

    fn session_from(lines: &[Value]) -> Session {
        let mut p = parser("s", false);
        for l in lines {
            p.line(&l.to_string());
        }
        p.into_session()
    }

    fn reported_cost(states: &[(i64, f64)]) -> Option<f64> {
        let lines: Vec<Value> = states.iter().map(|(start, usd)| json!({"type": "cost-state", "startTime": start, "totalCostUSD": usd})).collect();
        session_from(&lines).reported_usd.map(|usd| (usd * 100.0).round() / 100.0)
    }

    #[test]
    fn sums_the_highest_value_of_each_counter_run() {
        assert_eq!(reported_cost(&[(1, 10.0), (1, 30.0), (1, 28.0)]), Some(30.0));
        assert_eq!(reported_cost(&[(1, 24.06), (2, 2.66), (2, 32.89)]), Some(56.95));
        assert_eq!(reported_cost(&[(2, 1.34), (1, 1.41), (2, 24.70)]), Some(26.11));
        assert_eq!(reported_cost(&[]), None);
    }

    #[test]
    fn rebuilds_prompts_from_request_records() {
        let user = json!({"role": "user", "content": "hello"});
        let user_hash = canonical_hash(&user);
        let s = session_from(&[
            json!({"type": "user", "sessionId": "s1", "cwd": "/w/p", "message": user}),
            json!({"type": "api-request-shape", "shapeHash": "sh", "shape": {
                "system": [{"type": "text", "text": "You are", "cache_control": {"type": "ephemeral"}}],
                "tools": [{"name": "Read", "description": "reads", "input_schema": {}}]}}),
            json!({"type": "api-request", "id": "r1", "querySource": "repl_main_thread", "timestamp": "2026-10-01T10:00:00Z",
                   "keep": 0, "tail": [user_hash, "missing"], "shapeHash": "sh", "params": {"output_config": {"effort": "high"}}}),
            json!({"type": "assistant", "requestRef": "r1", "requestId": "q1", "timestamp": "2026-10-01T10:00:05Z",
                   "message": {"id": "m1", "model": "claude-opus-5-5", "content": [{"type": "text", "text": "hi"}],
                   "usage": {"input_tokens": 3, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 1000,
                             "cache_creation": {"ephemeral_5m_input_tokens": 0, "ephemeral_1h_input_tokens": 1000}, "output_tokens": 7}}}),
        ]);
        assert_eq!(s.id, "s1");
        assert_eq!(s.project, "/w/p");
        let chain = &s.chains[0];
        assert_eq!((chain.name.as_str(), chain.kind), ("main", ChainKind::Main));
        let r = &chain.requests[0];
        assert_eq!(r.usage.write_long, 1000);
        assert_eq!(r.params.as_ref().unwrap().effort.as_deref(), Some("high"));
        let delta = r.prompt.as_ref().unwrap();
        assert_eq!(delta.tail.len(), 2);
        assert!(s.messages[delta.tail[0]].resolved && s.messages[delta.tail[0]].starts_turn);
        assert!(!s.messages[delta.tail[1]].resolved);
        assert_eq!(s.shapes[delta.shape.unwrap()].tool_names, vec!["Read"]);
        assert!(r.produced.is_some());
    }

    /// The lines Claude Code 2.1.310 writes around an idle compaction, trimmed to the fields read.
    #[test]
    fn compactions_get_their_kind() {
        let reply = |id: &str, ts: &str| assistant_line(id, json!({"timestamp": ts}), json!([{"type": "text", "text": "ok"}]));
        let boundary = |ts: &str, trigger: &str| {
            json!({"type": "system", "subtype": "compact_boundary", "timestamp": ts,
            "compactMetadata": {"trigger": trigger, "preTokens": 440991, "postTokens": 8728}})
        };
        let notice = |ts: &str| {
            json!({"type": "system", "subtype": "informational", "timestamp": ts, "isMeta": false,
            "content": "Compacted while idle, before the prompt cache expired · turn off with \"idleCompaction\": false in settings.json"})
        };
        let s = session_from(&[
            reply("m1", "2026-10-29T18:18:52Z"),
            boundary("2026-10-29T19:13:39Z", "auto"),
            notice("2026-10-29T19:13:40Z"),
            reply("m2", "2026-10-29T19:19:26Z"),
            boundary("2026-10-29T20:00:00Z", "auto"),
            reply("m3", "2026-10-29T20:00:10Z"),
            notice("2026-10-29T20:01:00Z"),
            boundary("2026-10-29T21:00:00Z", "manual"),
            reply("m4", "2026-10-29T21:00:10Z"),
        ]);
        let kinds: Vec<Option<&str>> = s.compactions.iter().map(|c| c.kind.name()).collect();
        // The notice after m3 comes after the next answered request, so the boundary before m3 stays `auto`.
        assert_eq!(kinds, [Some("idle"), Some("auto"), Some("manual")]);
        let marked: Vec<bool> = s.chains[0].requests.iter().map(|r| r.compacted_before).collect();
        assert_eq!(marked, [false, true, true, true]);
    }

    /// A session that ran without request-audit lines, was compacted, and went on after an upgrade
    /// that added them: its main conversation sits in two chains named `main`.
    #[test]
    fn a_main_chain_that_continues_an_earlier_one_follows_its_last_request() {
        let reply = |id: &str, ts: &str| assistant_line(id, json!({"timestamp": ts}), json!([{"type": "text", "text": "ok"}]));
        let s = session_from(&[
            reply("m1", "2026-10-12T18:06:00Z"),
            json!({"type": "system", "subtype": "compact_boundary", "timestamp": "2026-10-13T15:31:39Z", "compactMetadata": {"trigger": "auto"}}),
            reply("m2", "2026-10-13T15:32:31Z"),
            reply("m3", "2026-10-13T16:00:00Z"),
            json!({"type": "api-request", "id": "r1", "querySource": "sdk", "timestamp": "2026-10-19T15:07:22Z", "keep": 0, "tail": []}),
            assistant_line("m4", json!({"requestRef": "r1", "timestamp": "2026-10-19T15:07:30Z"}), json!([{"type": "text", "text": "ok"}])),
        ]);
        let mut chains: Vec<(i64, Vec<bool>)> = s
            .chains
            .iter()
            .filter(|c| c.kind == ChainKind::Main)
            .map(|c| (c.requests[0].ts_ms, c.requests.iter().map(|r| r.compacted_before).collect()))
            .collect();
        chains.sort();
        let marked: Vec<Vec<bool>> = chains.into_iter().map(|(_, m)| m).collect();
        assert_eq!(marked, [vec![false, true, false], vec![false]]);
    }

    /// Claude Code 2.1.316's second idle mode, in the order its binary emits the lines: the summary
    /// written during the break is swapped in at the first turn after the return. Synthetic, since
    /// no log has this notice yet.
    #[test]
    fn an_away_summary_notice_makes_the_compaction_idle() {
        let reply = |id: &str, ts: &str| assistant_line(id, json!({"timestamp": ts}), json!([{"type": "text", "text": "ok"}]));
        let mut prompt = user_line("go on");
        prompt["timestamp"] = json!("2026-11-02T10:02:10Z");
        let mut summary = user_line("This session is being continued from a previous conversation that ran out of context.");
        summary["timestamp"] = json!("2026-11-02T10:02:11Z");
        summary["isCompactSummary"] = json!(true);
        let s = session_from(&[
            reply("m1", "2026-11-02T07:01:40Z"),
            prompt,
            json!({"type": "system", "subtype": "compact_boundary", "timestamp": "2026-11-02T10:02:11Z",
                   "compactMetadata": {"trigger": "auto", "preTokens": 512000, "postTokens": 9100}}),
            summary,
            json!({"type": "system", "subtype": "informational", "level": "notice", "isMeta": false, "timestamp": "2026-11-02T10:02:11Z",
                   "content": "Compacted using a summary written while you were away ·\u{a0}turn off with \"idleCompaction\": false in settings.json"}),
            reply("m2", "2026-11-02T10:02:30Z"),
        ]);
        let kinds: Vec<Option<&str>> = s.compactions.iter().map(|c| c.kind.name()).collect();
        assert_eq!(kinds, [Some("idle")]);
        let marked: Vec<bool> = s.chains[0].requests.iter().map(|r| r.compacted_before).collect();
        assert_eq!(marked, [false, true]);
    }

    fn assistant_line(id: &str, extra: Value, content: Value) -> Value {
        let mut v = json!({"type": "assistant", "requestId": id, "timestamp": "2026-10-01T10:00:05Z",
            "message": {"id": id, "model": "claude-opus-5-5", "content": content, "usage": {"input_tokens": 10, "output_tokens": 1}}});
        if let (Some(line), Value::Object(extra)) = (v.as_object_mut(), extra) {
            line.extend(extra);
        }
        v
    }

    fn user_line(text: &str) -> Value {
        json!({"type": "user", "message": {"role": "user", "content": text}})
    }

    fn results_line(ids: &[&str], agent: Option<&str>) -> Value {
        let items: Vec<Value> = ids.iter().map(|id| json!({"type": "tool_result", "tool_use_id": id, "content": "x"})).collect();
        let mut v = json!({"type": "user", "message": {"role": "user", "content": items}});
        if let Some(a) = agent {
            v["agentId"] = json!(a);
        }
        v
    }

    fn triggers(s: &Session, chain: usize) -> Vec<Trigger> {
        s.chains[chain].requests.iter().map(Request::trigger).collect()
    }

    fn clients(s: &Session) -> Vec<&str> {
        s.chains.iter().flat_map(|c| &c.requests).map(Request::client_name).collect()
    }

    #[test]
    fn each_request_carries_the_entrypoint_of_its_response() {
        // A session started in the terminal and resumed in an IDE through the agent SDK.
        let text = json!([{"type": "text", "text": "ok"}]);
        let s = session_from(&[
            user_line("start"),
            assistant_line("m1", json!({"entrypoint": "cli"}), text.clone()),
            assistant_line("m2", json!({"entrypoint": "cli"}), text.clone()),
            user_line("go on"),
            assistant_line("m3", json!({"entrypoint": "sdk-ts"}), text.clone()),
            assistant_line("m4", json!({}), text),
        ]);
        assert_eq!(clients(&s), ["cli", "cli", "sdk-ts", "unknown"]);
        // Repeated values share one string.
        let r = &s.chains[0].requests;
        assert!(std::sync::Arc::ptr_eq(r[0].client.as_ref().unwrap(), r[1].client.as_ref().unwrap()));
    }

    #[test]
    fn a_subagent_transcript_has_the_client_of_its_lines() {
        let mut p = parser("s", true);
        for l in [user_line("look around"), assistant_line("m1", json!({"entrypoint": "sdk-ts", "agentId": "a1"}), json!([{"type": "text", "text": "ok"}]))] {
            p.line(&l.to_string());
        }
        assert_eq!(clients(&p.into_session()), ["sdk-ts"]);
    }

    #[test]
    fn requests_carry_what_triggered_them() {
        let call = |id: &str, name: &str, input: Value| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let calls = |id: &str, items: Value| assistant_line(id, json!({}), items);
        let s = session_from(&[
            user_line("fix the parser"),
            calls("m1", json!([call("t1", "Read", json!({"file_path": "src/lib.rs"}))])),
            results_line(&["t1"], None),
            // Parallel calls written one per line, with their results in separate lines.
            calls("m2", json!([call("t2", "Grep", json!({"pattern": "fn"}))])),
            calls("m2", json!([call("t3", "Bash", json!({"command": "git show HEAD:src/lib.rs | head -40"}))])),
            results_line(&["t2"], None),
            results_line(&["t3"], None),
            calls("m3", json!([call("t4", "Bash", json!({"command": "cargo test"})), call("t5", "Edit", json!({"file_path": "src/lib.rs"}))])),
            results_line(&["t4", "t5"], None),
            calls("m4", json!([call("t6", "Bash", json!({"command": "cargo test"}))])),
            results_line(&["t6"], None),
            calls("m5", json!([call("t7", "Agent", json!({"description": "x"}))])),
            results_line(&["t7"], None),
            calls("m6", json!([call("t8", "Read", json!({"file_path": "a"}))])),
            user_line("[Request interrupted by user]"),
            calls("m7", json!([{"type": "text", "text": "ok"}])),
            user_line("[Request interrupted by user]"),
            user_line("now the tests"),
            calls("m8", json!([{"type": "text", "text": "ok"}])),
            user_line("<task-notification>\n<task-id>b7x2k9</task-id>"),
            calls("m9", json!([{"type": "text", "text": "ok"}])),
        ]);
        use Trigger::*;
        assert_eq!(triggers(&s, 0), [Prompt, Lookup, Lookups, Edit, Run, Subagent, Continuation, Prompt, Notification]);
    }

    #[test]
    fn requests_carry_the_activity_and_typed_messages_are_kept() {
        let call = |id: &str, name: &str, input: Value| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let mut typed = user_line("Tool results take 47%\n  advice ▸ trim\n\nwhat else can we analyze?");
        typed["timestamp"] = json!("2026-10-01T10:00:00Z");
        let mut command =
            user_line("<command-message>goal</command-message>\n<command-name>/goal</command-name>\n<command-args>finish the parser</command-args>");
        command["timestamp"] = json!("2026-10-01T10:10:00Z");
        let s = session_from(&[
            typed,
            assistant_line("m1", json!({}), json!([call("t1", "Bash", json!({"command": "cargo test"})), call("t2", "Read", json!({"file_path": "a"}))])),
            results_line(&["t1", "t2"], None),
            assistant_line("m2", json!({}), json!([call("t3", "Bash", json!({"command": "cat > notes.md <<'EOF'\nx\nEOF"}))])),
            results_line(&["t3"], None),
            assistant_line("m3", json!({}), json!([{"type": "text", "text": "ok"}])),
            command,
            assistant_line("m4", json!({}), json!([{"type": "text", "text": "ok"}])),
        ]);
        let activities: Vec<&str> = s.chains[0].requests.iter().map(Request::activity).collect();
        assert_eq!(activities, ["prompt", "building and testing", "editing", "prompt"]);
        let labels: Vec<&str> = s.typed.iter().map(|m| m.label.as_str()).collect();
        assert_eq!(labels, ["what else can we analyze?", "/goal finish the parser"]);

        let mut p = parser("agent-a1", true);
        p.line(&user_line("Find the handlers").to_string());
        assert!(p.into_session().typed.is_empty(), "a subagent's brief is not typed by the user");
    }

    /// `(first send, answered send, end)` of each request of the first chain.
    fn times(s: &Session) -> Vec<(Option<i64>, Option<i64>, Option<i64>)> {
        s.chains[0].requests.iter().map(|r| (r.first_sent_ms, r.sent_ms, r.ended_ms)).collect()
    }

    #[test]
    fn an_audited_request_is_sent_at_its_request_line_and_ends_with_its_last_line() {
        let s = session_from(&[
            at(user_line("run the tests"), "2026-10-01T09:59:58Z"),
            json!({"type": "api-request", "id": "r1", "querySource": "sdk", "timestamp": "2026-10-01T10:00:00Z", "keep": 0, "tail": []}),
            at(assistant_line("m1", json!({"requestRef": "r1"}), json!([{"type": "thinking", "thinking": "…"}])), "2026-10-01T10:00:05Z"),
            at(assistant_line("m1", json!({"requestRef": "r1"}), json!([{"type": "text", "text": "done"}])), "2026-10-01T10:00:12Z"),
        ]);
        let t = (Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:12Z")));
        assert_eq!(times(&s), [t]);
        assert_eq!(s.chains[0].requests[0].run_ms(), Some(12_000));
    }

    #[test]
    fn without_audit_lines_a_request_is_sent_at_the_latest_user_line_of_its_chain() {
        let s = session_from(&[
            at(user_line("run the tests"), "2026-10-01T10:00:00Z"),
            // Claude Code stamps some attachments with the response; they are no input.
            at(json!({"type": "attachment", "attachment": {"type": "deferred_tools_record"}}), "2026-10-01T10:00:04Z"),
            // A subagent's line in the main transcript belongs to another chain.
            at(json!({"type": "user", "agentId": "a1", "message": {"role": "user", "content": "brief"}}), "2026-10-01T10:00:03Z"),
            at(assistant_line("m1", json!({}), json!([{"type": "thinking", "thinking": "…"}])), "2026-10-01T10:00:05Z"),
            at(assistant_line("m1", json!({}), json!([{"type": "text", "text": "done"}])), "2026-10-01T10:00:09Z"),
        ]);
        assert_eq!(times(&s), [(Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:09Z")))]);
    }

    #[test]
    fn a_response_never_ends_before_its_send_and_one_without_input_is_sent_at_its_first_line() {
        let first = session_from(&[at(assistant_line("m1", json!({}), json!([{"type": "text", "text": "hi"}])), "2026-10-01T10:00:05Z")]);
        assert_eq!(times(&first), [(Some(ms("2026-10-01T10:00:05Z")), Some(ms("2026-10-01T10:00:05Z")), Some(ms("2026-10-01T10:00:05Z")))]);
        // A user line stamped later than the response it led to.
        let late = session_from(&[
            at(user_line("go"), "2026-10-01T10:00:10Z"),
            at(assistant_line("m1", json!({}), json!([{"type": "text", "text": "hi"}])), "2026-10-01T10:00:05Z"),
        ]);
        let r = &late.chains[0].requests[0];
        assert_eq!((r.sent_ms, r.ended_ms, r.run_ms()), (Some(ms("2026-10-01T10:00:10Z")), Some(ms("2026-10-01T10:00:10Z")), Some(0)));
    }

    #[test]
    fn a_request_without_a_response_is_sent_but_never_ends() {
        let s = session_from(&[json!({"type": "api-request", "id": "r1", "querySource": "sdk", "timestamp": "2026-10-01T10:00:00Z", "keep": 0, "tail": []})]);
        assert_eq!(times(&s), [(Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:00Z")), None)]);
    }

    fn attempt(id: &str, ts: &str) -> Value {
        json!({"type": "api-request", "id": id, "querySource": "sdk", "timestamp": ts, "keep": 0, "tail": []})
    }

    fn api_error(ts: &str, attempt: u32, retry_in_ms: i64) -> Value {
        json!({"type": "system", "subtype": "api_error", "level": "error", "isSidechain": false, "timestamp": ts,
               "error": {"message": "502 local proxy: upstream request failed\n", "status": 502, "formatted": "502 local proxy: upstream request failed"},
               "retryInMs": retry_in_ms, "retryAttempt": attempt, "maxRetries": 10, "source": "request_retry"})
    }

    #[test]
    fn a_request_retried_after_api_errors_counts_from_its_first_attempt() {
        let s = session_from(&[
            at(user_line("go"), "2026-11-03T07:04:04Z"),
            attempt("r1", "2026-11-03T07:04:05.589Z"),
            api_error("2026-11-03T07:04:05.595Z", 1, 580),
            attempt("r2", "2026-11-03T07:04:06.177Z"),
            api_error("2026-11-03T07:04:06.181Z", 2, 1196),
            attempt("r3", "2026-11-03T07:04:07.385Z"),
            api_error("2026-11-03T07:04:07.390Z", 3, 2032),
            attempt("r4", "2026-11-03T07:04:09.426Z"),
            at(assistant_line("m1", json!({"requestRef": "r4"}), json!([{"type": "text", "text": "hi"}])), "2026-11-03T07:04:15Z"),
        ]);
        let answered = s.chains[0].requests.iter().find(|r| r.usage.output > 0).unwrap();
        assert_eq!(
            (answered.first_sent_ms, answered.sent_ms, answered.retries),
            (Some(ms("2026-11-03T07:04:05.589Z")), Some(ms("2026-11-03T07:04:09.426Z")), 3)
        );
        assert_eq!(answered.retry_error.as_deref(), Some("502 local proxy: upstream request failed"));
        assert_eq!(answered.retry_ms(), 3_837);
        // The failed attempts keep no time of their own.
        let attempts: Vec<_> = s.chains[0].requests.iter().filter(|r| r.usage.output == 0).map(|r| r.sent_ms).collect();
        assert_eq!(attempts, [None, None, None]);
    }

    #[test]
    fn without_audit_lines_the_retries_come_between_the_input_and_the_response() {
        let s = session_from(&[
            at(user_line("go"), "2026-10-01T10:00:00Z"),
            api_error("2026-10-01T10:00:01Z", 1, 1_500),
            api_error("2026-10-01T10:00:03Z", 2, 3_000),
            at(assistant_line("m1", json!({}), json!([{"type": "text", "text": "hi"}])), "2026-10-01T10:00:10Z"),
        ]);
        let r = &s.chains[0].requests[0];
        assert_eq!((r.first_sent_ms, r.sent_ms, r.retries), (Some(ms("2026-10-01T10:00:00Z")), Some(ms("2026-10-01T10:00:06Z")), 2));
        assert_eq!(r.run_ms(), Some(4_000));
    }

    #[test]
    fn a_request_nobody_answered_keeps_its_retries_and_its_last_error() {
        let mut synthetic = assistant_line("e1", json!({"isApiErrorMessage": true}), json!([{"type": "text", "text": "API Error: 502"}]));
        synthetic["message"]["model"] = json!("<synthetic>");
        let s = session_from(&[
            attempt("r1", "2026-11-03T07:04:05Z"),
            api_error("2026-11-03T07:04:05.100Z", 1, 500),
            attempt("r2", "2026-11-03T07:04:06Z"),
            api_error("2026-11-03T07:04:06.100Z", 2, 1000),
            at(synthetic, "2026-11-03T07:04:07Z"),
        ]);
        let reqs = &s.chains[0].requests;
        assert_eq!(reqs.len(), 2);
        assert_eq!((reqs[0].sent_ms, reqs[0].retries), (None, 0));
        let last = &reqs[1];
        assert_eq!(
            (last.first_sent_ms, last.sent_ms, last.ended_ms, last.retries),
            (Some(ms("2026-11-03T07:04:05Z")), Some(ms("2026-11-03T07:04:06Z")), None, 1)
        );
        assert_eq!(last.retry_error.as_deref(), Some("502 local proxy: upstream request failed"));
    }

    #[test]
    fn an_api_error_after_an_answer_belongs_to_no_answered_request() {
        let s = session_from(&[
            attempt("r1", "2026-11-03T07:00:00Z"),
            at(assistant_line("m1", json!({"requestRef": "r1"}), json!([{"type": "text", "text": "hi"}])), "2026-11-03T07:00:05Z"),
            api_error("2026-11-03T07:00:06Z", 1, 500),
        ]);
        let r = &s.chains[0].requests[0];
        assert_eq!((r.retries, r.first_sent_ms), (0, Some(ms("2026-11-03T07:00:00Z"))));
    }

    #[test]
    fn a_commit_in_a_chain_marks_its_call() {
        let calls = json!([
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "git add -A && git commit -m x"}},
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "git status"}},
            {"type": "tool_use", "id": "t3", "name": "Read", "input": {"file_path": "/w/git commit"}},
        ]);
        let s = session_from(&[user_line("commit it"), assistant_line("m1", json!({}), calls)]);
        let marked: Vec<(BlockKind, Option<&str>, bool, bool)> =
            s.vcs.iter().map(|(&b, a)| (s.blocks[b].kind, s.blocks[b].target.as_deref(), a.commit, a.push)).collect();
        assert!(!marked.is_empty(), "the commit is found after git add &&");
        assert!(marked.iter().all(|m| *m == (BlockKind::ToolUse, Some("git add"), true, false)), "{marked:?}");
    }

    #[test]
    fn a_call_that_did_not_work_marks_its_call_and_its_result() {
        use tokprof_core::model::Outcome;
        let calls = json!([
            {"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "/w/missing.rs"}},
            {"type": "tool_use", "id": "t2", "name": "Bash", "input": {"command": "rm -rf build"}},
            {"type": "tool_use", "id": "t3", "name": "Bash", "input": {"command": "ls"}},
        ]);
        let mut denied = json!({"type": "user", "permissionDecision": {"decision": "reject", "reasonType": "rule", "source": "config"},
            "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t2", "is_error": true, "content": "Blocked by a hook"}]}});
        denied["timestamp"] = json!("2026-10-01T10:00:07Z");
        let s = session_from(&[
            user_line("look"),
            assistant_line("m1", json!({}), calls),
            at(
                json!({"type": "user", "message": {"role": "user", "content": [
                {"type": "tool_result", "tool_use_id": "t1", "is_error": true, "content": "File does not exist. Note: your current working directory is /w."},
                {"type": "tool_result", "tool_use_id": "t3", "content": [{"type": "text", "text": "a.rs"}]}]}}),
                "2026-10-01T10:00:06Z",
            ),
            denied,
        ]);
        let end = |tool: &str, kind: BlockKind| {
            let mut found: Vec<Outcome> = s
                .blocks
                .iter()
                .enumerate()
                .filter(|(_, b)| b.kind == kind && b.target.as_deref().is_some_and(|t| t.contains(tool)))
                .map(|(i, _)| s.outcome(i))
                .collect();
            found.dedup();
            found
        };
        assert_eq!(end("missing.rs", BlockKind::ToolUse), [Outcome::Failed]);
        assert_eq!(end("missing.rs", BlockKind::ToolResult), [Outcome::Failed]);
        assert_eq!(end("rm -rf", BlockKind::ToolUse), [Outcome::Denied]);
        assert_eq!(end("ls", BlockKind::ToolUse), [Outcome::Worked]);
        let failed = s.call_ends.values().find(|e| e.outcome == Outcome::Failed).unwrap();
        assert_eq!(failed.error.as_deref(), Some("File does not exist. Note: your current working directory is /w."));
    }

    #[test]
    fn a_retry_keeps_the_trigger_of_the_failed_request() {
        let call = json!([{"type": "tool_use", "id": "t1", "name": "Read", "input": {"file_path": "a"}}]);
        let mut failed = assistant_line("e1", json!({"isApiErrorMessage": true}), json!([{"type": "text", "text": "API Error"}]));
        failed["message"]["model"] = json!("<synthetic>");
        let s = session_from(&[
            user_line("go"),
            assistant_line("m1", json!({}), call),
            results_line(&["t1"], None),
            failed,
            assistant_line("m2", json!({}), json!([{"type": "text", "text": "ok"}])),
        ]);
        assert_eq!(triggers(&s, 0), [Trigger::Prompt, Trigger::Lookup]);
    }

    #[test]
    fn a_subagent_starts_from_its_brief_and_legacy_transcripts_get_triggers() {
        // A subagent's own transcript, without request-audit lines.
        let mut p = parser("agent-a1", true);
        for l in [
            user_line("Find the handlers"),
            assistant_line("m1", json!({}), json!([{"type": "tool_use", "id": "t1", "name": "Glob", "input": {"pattern": "*.rs"}}])),
            results_line(&["t1"], None),
            assistant_line("m2", json!({}), json!([{"type": "text", "text": "done"}])),
        ] {
            p.line(&l.to_string());
        }
        let s = p.into_session();
        assert!(s.chains[0].requests.iter().all(|r| r.prompt.is_none()), "a legacy transcript");
        assert_eq!(triggers(&s, 0), [Trigger::Prompt, Trigger::Lookup]);
    }

    #[test]
    fn system_messages_are_reminders_and_start_no_turn() {
        let mut p = parser("s", false);
        let blob = |hash: &str, role: &str, text: &str| json!({"type": "api-request-blob", "hash": hash, "message": {"role": role, "content": [{"type": "text", "text": text}]}});
        p.line(&blob("h1", "system", "The user hasn't heard from you in a while — say in a few words what you're doing, then continue.").to_string());
        p.line(&blob("h2", "system", "UserPromptSubmit hook additional context: Any multi-step request needs a todo list").to_string());
        p.line(&blob("h3", "user", "fix the parser").to_string());
        let s = p.into_session();
        let kinds: Vec<(BlockKind, bool)> = s.messages.iter().map(|m| (s.blocks[m.blocks.start].kind, m.starts_turn)).collect();
        assert_eq!(kinds, [(BlockKind::Reminder, false), (BlockKind::Reminder, false), (BlockKind::Prompt, true)]);
        assert_eq!(s.blocks[s.messages[1].blocks.start].target.as_deref(), Some("hook context"));
    }

    #[test]
    fn requests_carry_the_origin_of_their_work() {
        let reply = |id: &str, extra: Value| assistant_line(id, extra, json!([{"type": "text", "text": "ok"}]));
        let s = session_from(&[
            json!({"type": "ai-title", "aiTitle": "Generated"}),
            user_line("fix the parser"),
            reply("m1", json!({})),
            user_line("<command-message>goal</command-message>\n<command-name>/goal</command-name>"),
            reply("m2", json!({})),
            reply("m3", json!({"attributionSkill": "code-review"})),
            user_line("[Request interrupted by user]"),
            reply("m4", json!({})),
            user_line("<task-notification>\n<task-id>b7x2k9</task-id>\n<status>completed</status>"),
            reply("m5", json!({})),
            json!({"type": "custom-title", "customTitle": "[archived] Mine"}),
            json!({"type": "ai-title", "aiTitle": "Generated later"}),
        ]);
        let origins: Vec<Option<String>> = s.chains[0].requests.iter().map(|r| r.origin.as_ref().map(ToString::to_string)).collect();
        let origins: Vec<Option<&str>> = origins.iter().map(|o| o.as_deref()).collect();
        assert_eq!(origins, [Some("prompt"), Some("command:/goal"), Some("skill:code-review"), Some("command:/goal"), Some("notification")]);
        assert_eq!(s.title.as_deref(), Some("Mine"), "the user's own title wins, without the archive mark");
    }

    #[test]
    fn subagents_are_named_by_their_task_and_credited_to_what_started_them() {
        let dir = std::env::temp_dir().join(format!("tokprof-claude-test-{}", std::process::id()));
        let subagents = dir.join("s1").join("subagents");
        std::fs::create_dir_all(&subagents).unwrap();
        let meta = |id: &str, ty: &str, task: &str, call: &str| {
            let text = json!({"agentType": ty, "description": task, "toolUseId": call}).to_string();
            std::fs::write(subagents.join(format!("agent-{id}.meta.json")), text).unwrap();
        };
        meta("a1", "general-purpose", "Find handlers", "toolu_1");
        meta("a2", "Explore", "Scan docs", "toolu_2");

        // A skill starts one background subagent and a typed prompt another; their results
        // come back as notifications.
        let launch = |id: &str, call: &str, extra: Value| {
            assistant_line(id, extra, json!([{"type": "tool_use", "id": call, "name": "Agent", "input": {"description": "x"}}]))
        };
        let mut p = parser("s1", false);
        p.metas = crate::read_metas(&subagents);
        for line in [
            user_line("review this"),
            launch("m1", "toolu_1", json!({"attributionSkill": "code-review"})),
            launch("m2", "toolu_2", json!({})),
            user_line("<task-notification>\n<task-id>a1</task-id>"),
            assistant_line("m3", json!({}), json!([])),
            user_line("<task-notification>\n<task-id>a2</task-id>"),
            assistant_line("m4", json!({}), json!([])),
        ] {
            p.line(&line.to_string());
        }
        let s = p.into_session();
        let origins: Vec<Option<String>> = s.chains[0].requests.iter().map(|r| r.origin.as_ref().map(ToString::to_string)).collect();
        let origins: Vec<Option<&str>> = origins.iter().map(|o| o.as_deref()).collect();
        assert_eq!(origins, [Some("skill:code-review"), Some("prompt"), Some("skill:code-review"), Some("agent:Explore")]);

        let mut p = parser("s1", true);
        p.agent = crate::read_meta(&subagents.join("agent-a1.meta.json"));
        p.line(&assistant_line("m9", json!({"agentId": "a1", "isSidechain": true}), json!([])).to_string());
        let s = p.into_session();
        std::fs::remove_dir_all(&dir).ok();
        assert_eq!(s.task.as_deref(), Some("Find handlers"));
        assert_eq!(s.chains[0].name, "subagent: Find handlers");
        assert_eq!(s.chains[0].requests[0].origin.as_ref().map(ToString::to_string).as_deref(), Some("agent:general-purpose"));
    }

    #[test]
    fn reminders_are_labelled_by_their_source() {
        assert_eq!(reminder_label("<system-reminder>\nCodebase and user instructions are shown below."), "instructions");
        assert_eq!(reminder_label("<system-reminder>[SYSTEM NOTIFICATION - NOT USER INPUT] This is an automated background"), "background notifications");
        assert_eq!(reminder_label("<system-reminder>The following deferred tools are now available"), "deferred tool lists");
        assert_eq!(reminder_label("<system-reminder>Attribution for git commits"), "other");
        // A skill description that mentions a background task is still the skill listing.
        assert_eq!(reminder_label("The following skills are available for use with the Skill tool:\n\n- profiler: attribute a background task"), "skills");
        assert_eq!(reminder_label("# MCP Server Instructions\n\nThe following MCP servers have provided instructions"), "other");
    }

    /// The `system` message Claude Code 2.1.300 sent after a compaction, trimmed: background
    /// agents' results, the hook context of each turn, restored files and the session's setup.
    #[test]
    fn a_system_message_is_split_into_its_reminders() {
        let parts = [
            "[SYSTEM NOTIFICATION - NOT USER INPUT]\nThis is an automated background-task event.\n\n<task-notification>\n<result>Angle A found 2 bugs\n\nin two files</result>\n</task-notification>",
            "UserPromptSubmit hook additional context: Any multi-step request needs a todo list.",
            "Called the Read tool with the following input: {\"file_path\":\"/tmp/bt.log\"}\nResult of calling the Read tool:\n1\tPASS\n\n2\tPASS",
            "Note: /w/Big.kt was read before the last conversation was summarized, but the contents are too large to include.",
            "The following skills were invoked EARLIER in this session (before the conversation was compacted).\n\n### Skill: youtrack\n\n# YouTrack Integration",
            "The following deferred tools are now available via ToolSearch:\nmcp__idea__search_symbol",
            "# Environment\nYou have been invoked in the following environment:\n - Platform: darwin",
            "The following skills are available for use with the Skill tool:\n\n- deploy: Any deploy work.",
            "# Advisor Tool\n\nYou have access to an `advisor` tool.",
        ];
        let text = parts.join("\n\n");
        let got = reminder_parts(&text);
        let labels: Vec<&str> = got.iter().map(|(_, l)| *l).collect();
        // Neighbours of one source stay one part: the restored file and the note on another.
        assert_eq!(labels, ["background notifications", "hook context", "attached files", "skills", "deferred tool lists", "other", "skills", "other",]);
        assert_eq!(got.iter().map(|(c, _)| c).sum::<u64>(), text.len() as u64);
        assert_eq!(got[0].0, parts[0].len() as u64 + 2);
        // A message with one reminder stays whole, even when its text has a heading of its own.
        let one = "Codebase and user instructions are shown below.\n\n# Environment\nuse bazel";
        assert_eq!(reminder_parts(one), [(one.len() as u64, "instructions")]);
    }

    #[test]
    fn splits_advisor_iterations() {
        let s = session_from(&[json!({"type": "assistant", "requestId": "q1", "timestamp": "2026-10-01T10:00:05Z",
            "message": {"id": "m1", "model": "claude-fable-5-1", "content": [],
            "usage": {"input_tokens": 35, "cache_read_input_tokens": 500, "cache_creation_input_tokens": 0, "output_tokens": 9,
                "iterations": [
                    {"type": "message", "input_tokens": 33, "cache_read_input_tokens": 250, "cache_creation_input_tokens": 0, "output_tokens": 4},
                    {"type": "advisor_message", "model": "claude-fable-5-1", "input_tokens": 260, "cache_read_input_tokens": 0, "cache_creation_input_tokens": 0, "output_tokens": 11},
                    {"type": "message", "input_tokens": 2, "cache_read_input_tokens": 250, "cache_creation_input_tokens": 0, "output_tokens": 5}]}}})]);
        let reqs = &s.chains[0].requests;
        assert_eq!(reqs.len(), 3);
        assert!(reqs[1].advisor && !reqs[0].advisor);
        assert_eq!(reqs[1].usage.uncached, 260);
    }

    #[test]
    fn tools_and_reminders_get_their_class() {
        let block = |kind, name: &str| Block { class: Class::None, kind, chars: 1, tool: Some(name.into()), target: Some(name.into()) };
        let tool = |kind, name| class_of(&block(kind, name));
        assert_eq!(tool(BlockKind::ToolResult, "Bash"), Class::Tool(ToolClass::Execute));
        assert_eq!(tool(BlockKind::ToolResult, "BashOutput"), Class::Tool(ToolClass::ExecuteOutput));
        assert_eq!(tool(BlockKind::ToolUse, "Write"), Class::Tool(ToolClass::Write));
        assert_eq!(tool(BlockKind::ToolUse, "MultiEdit"), Class::Tool(ToolClass::Edit));
        assert_eq!(tool(BlockKind::ToolResult, "WebSearch"), Class::Tool(ToolClass::Fetch));
        assert_eq!(tool(BlockKind::ToolResult, "Glob"), Class::Tool(ToolClass::Search));
        assert_eq!(tool(BlockKind::ToolUse, "Agent"), Class::Tool(ToolClass::Subagent));
        assert_eq!(tool(BlockKind::ToolResult, "SendMessage"), Class::Tool(ToolClass::Subagent));
        assert_eq!(tool(BlockKind::ToolUse, "LS"), Class::Tool(ToolClass::Search));
        assert_eq!(tool(BlockKind::ToolUse, "NotebookRead"), Class::Tool(ToolClass::Read));
        assert_eq!(tool(BlockKind::ToolUse, "NotebookEdit"), Class::Tool(ToolClass::Edit));
        assert_eq!(tool(BlockKind::ToolUse, "TodoWrite"), Class::Tool(ToolClass::Think));
        assert_eq!(tool(BlockKind::ToolUse, "ExitPlanMode"), Class::Tool(ToolClass::SwitchMode));
        assert_eq!(tool(BlockKind::ToolUse, "EnterWorktree"), Class::Tool(ToolClass::SwitchMode));
        for own in ["Skill", "ToolSearch", "ScheduleWakeup", "CronCreate", "CronDelete", "CronList", "AskUserQuestion", "advisor"] {
            assert_eq!(tool(BlockKind::ToolUse, own), Class::Tool(ToolClass::Manage), "{own}");
        }
        for command in ["Monitor", "TaskStop", "KillShell", "KillBash"] {
            assert_eq!(tool(BlockKind::ToolUse, command), Class::Tool(ToolClass::Execute), "{command}");
        }
        // A deliverable for the user, and a name no tool has.
        for other in ["Artifact", "bash"] {
            assert_eq!(tool(BlockKind::ToolUse, other), Class::Tool(ToolClass::Other), "{other}");
        }
        assert_eq!(tool(BlockKind::Reminder, "hook context"), Class::Reminder(ReminderKind::HookContext));
        assert_eq!(tool(BlockKind::Reminder, "task list"), Class::Reminder(ReminderKind::TaskList));
        assert_eq!(tool(BlockKind::Reminder, "attached files"), Class::Reminder(ReminderKind::AttachedFiles));
        assert_eq!(tool(BlockKind::Reminder, "other"), Class::Reminder(ReminderKind::Other));
        assert_eq!(tool(BlockKind::Text, "Bash"), Class::None);
    }

    fn ms(ts: &str) -> i64 {
        parse_ts_ms(Some(&Value::String(ts.to_string()))).unwrap()
    }

    /// A line written at `ts`.
    fn at(mut line: Value, ts: &str) -> Value {
        line["timestamp"] = json!(ts);
        line
    }

    /// A response line written at `ts` that stopped for `stop`.
    fn stopped(id: &str, ts: &str, stop: &str, content: Value) -> Value {
        let mut v = assistant_line(id, json!({"timestamp": ts}), content);
        v["message"]["stop_reason"] = json!(stop);
        v
    }

    /// A queued prompt as logs without `origin` write it.
    fn queued(ts: &str, prompt: Value) -> Value {
        json!({"type": "attachment", "timestamp": ts, "attachment": {"type": "queued_command", "prompt": prompt, "commandMode": "prompt"}})
    }

    fn handoffs(s: &Session) -> Vec<(i64, HandoffKind)> {
        s.handoffs.iter().map(|h| (h.ts_ms, h.kind)).collect()
    }

    #[test]
    fn a_response_that_stops_for_the_user_ends_the_turn() {
        let mut error = stopped("e1", "2026-10-01T10:05:00Z", "stop_sequence", json!([{"type": "text", "text": "API Error: Request timed out"}]));
        error["message"]["model"] = json!("<synthetic>");
        error["isApiErrorMessage"] = json!(true);
        let s = session_from(&[
            at(user_line("fix the parser"), "2026-10-01T10:00:00Z"),
            stopped("m1", "2026-10-01T10:01:00Z", "end_turn", json!([{"type": "text", "text": "fixed"}])),
            at(user_line("go on"), "2026-10-01T10:04:00Z"),
            error.clone(),
        ]);
        use HandoffKind::*;
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:01:00Z"), TurnEnd), (ms("2026-10-01T10:05:00Z"), TurnEnd)]);
        assert_eq!(s.chains[0].requests.len(), 1, "the synthetic message is no request");

        // A synthetic message without an id: each line is an end of its own, and a repeated line adds none.
        error["message"].as_object_mut().unwrap().remove("id");
        let later = at(error.clone(), "2026-10-01T10:06:00Z");
        let s = session_from(&[error.clone(), error, later]);
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:05:00Z"), TurnEnd), (ms("2026-10-01T10:06:00Z"), TurnEnd)]);
    }

    #[test]
    fn the_lines_of_one_response_give_one_end_at_the_last_of_them() {
        let lines = [
            at(user_line("explain the parser"), "2026-10-01T10:00:00Z"),
            stopped("m1", "2026-10-01T10:00:30Z", "end_turn", json!([{"type": "thinking", "thinking": "lines"}])),
            stopped("m1", "2026-10-01T10:00:40Z", "end_turn", json!([{"type": "text", "text": "It reads lines."}])),
            at(user_line("and then?"), "2026-10-01T10:02:00Z"),
            stopped("m2", "2026-10-01T10:02:30Z", "end_turn", json!([{"type": "text", "text": "Then requests."}])),
        ];
        let s = session_from(&lines);
        use HandoffKind::*;
        let ends = [(ms("2026-10-01T10:00:40Z"), TurnEnd), (ms("2026-10-01T10:02:30Z"), TurnEnd)];
        assert_eq!(handoffs(&s), ends);

        // A snapshot between the lines of a response does not split its end.
        let mut p = parser("s", false);
        for (i, line) in lines.iter().enumerate() {
            if i == 2 {
                let _ = p.snapshot();
            }
            p.line(&line.to_string());
        }
        assert_eq!(handoffs(&p.into_session()), ends);

        // An end whose response goes on after another hand-off moves behind it.
        let s = session_from(&[lines[1].clone(), at(user_line("[Request interrupted by user]"), "2026-10-01T10:00:35Z"), lines[2].clone()]);
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:00:35Z"), Interrupt), (ms("2026-10-01T10:00:40Z"), TurnEnd)]);
    }

    #[test]
    fn a_response_that_calls_a_tool_ends_no_turn() {
        let mut unknown = stopped("m3", "2026-10-01T10:02:00Z", "end_turn", json!([{"type": "text", "text": "ok"}]));
        unknown["message"]["stop_reason"] = Value::Null;
        let s = session_from(&[
            at(user_line("run the tests"), "2026-10-01T10:00:00Z"),
            stopped("m1", "2026-10-01T10:00:10Z", "tool_use", json!([{"type": "tool_use", "id": "t1", "name": "Bash", "input": {"command": "cargo test"}}])),
            at(results_line(&["t1"], None), "2026-10-01T10:01:00Z"),
            // Lines without a stop reason, as older versions wrote them.
            assistant_line("m2", json!({"timestamp": "2026-10-01T10:01:10Z"}), json!([{"type": "text", "text": "ok"}])),
            unknown,
        ]);
        assert_eq!(handoffs(&s), []);
    }

    #[test]
    fn the_user_stopping_the_agent_is_an_interrupt() {
        let text = |t: &str| json!({"type": "user", "message": {"role": "user", "content": [{"type": "text", "text": t}]}});
        let s = session_from(&[
            at(user_line("[Request interrupted by user]"), "2026-10-01T10:00:00Z"),
            // A rejected call: its result first, then the interrupt.
            at(results_line(&["t1"], None), "2026-10-01T10:01:00Z"),
            at(text("[Request interrupted by user for tool use]"), "2026-10-01T10:01:00Z"),
        ]);
        use HandoffKind::*;
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:00:00Z"), Interrupt), (ms("2026-10-01T10:01:00Z"), Interrupt)]);
    }

    #[test]
    fn a_background_result_or_another_session_wakes_the_agent() {
        let note = |summary: &str| {
            format!("<task-notification>\n<task-id>b7x2k9</task-id>\n<status>completed</status>\n<summary>{summary}</summary>\n</task-notification>")
        };
        let s = session_from(&[
            at(user_line(&note("Background command \"Run the tests\" completed (exit code 0)")), "2026-10-01T10:00:00Z"),
            at(user_line(&note("Agent \"Review the diff\" finished")), "2026-10-01T10:01:00Z"),
            at(user_line(&note("Monitor \"watch the build\" stream ended")), "2026-10-01T10:02:00Z"),
            at(user_line(&note("Background shell command didn't finish before the previous session ended")), "2026-10-01T10:03:00Z"),
            at(user_line("<task-notification>\n<task-id>b7x2k9</task-id>\n</task-notification>"), "2026-10-01T10:04:00Z"),
            at(user_line("<cross-session-message from=\"other\">the build is green</cross-session-message>"), "2026-10-01T10:05:00Z"),
            at(user_line("thanks, go on"), "2026-10-01T10:06:00Z"),
        ]);
        use HandoffKind::*;
        assert_eq!(
            handoffs(&s),
            [
                (ms("2026-10-01T10:00:00Z"), Wake(WakeSource::Command)),
                (ms("2026-10-01T10:01:00Z"), Wake(WakeSource::Subagent)),
                (ms("2026-10-01T10:02:00Z"), Wake(WakeSource::Command)),
                (ms("2026-10-01T10:03:00Z"), Wake(WakeSource::Other)),
                (ms("2026-10-01T10:04:00Z"), Wake(WakeSource::Other)),
                (ms("2026-10-01T10:05:00Z"), Wake(WakeSource::Other)),
            ]
        );
    }

    #[test]
    fn a_message_queued_by_the_user_is_typed_while_working() {
        let s = session_from(&[
            queued("2026-10-01T10:00:00Z", json!("also check the tests")),
            // With pasted images the prompt is a list of content blocks.
            queued("2026-10-01T10:01:00Z", json!([{"type": "text", "text": "like this"}, {"type": "image", "source": {"type": "base64", "data": "AA=="}}])),
            // Background results and other sessions' messages are queued too.
            queued("2026-10-01T10:02:00Z", json!("<task-notification>\n<task-id>b7x2k9</task-id>\n</task-notification>")),
            queued("2026-10-01T10:03:00Z", json!("  <cross-session-message from=\"other\">done</cross-session-message>")),
            queued("2026-10-01T10:04:00Z", json!([{"type": "text", "text": "<task-notification>\n<task-id>b7x2k9</task-id>"}])),
        ]);
        use HandoffKind::*;
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:00:00Z"), TypedWhileWorking), (ms("2026-10-01T10:01:00Z"), TypedWhileWorking)]);
        assert!(s.typed.is_empty(), "a queued message is no typed message of its own");
    }

    #[test]
    fn the_origin_of_a_queued_message_tells_who_typed_it() {
        let with = |ts: &str, prompt: Value, origin: Option<&str>, meta: bool| {
            let mut a = json!({"type": "queued_command", "prompt": prompt, "commandMode": "prompt"});
            if let Some(kind) = origin {
                a["origin"] = json!({"kind": kind});
            }
            if meta {
                a["isMeta"] = json!(true);
            }
            json!({"type": "attachment", "timestamp": ts, "attachment": a})
        };
        let s = session_from(&[
            // A slash command the user typed starts with a tag, and its origin says it is theirs.
            with("2026-10-01T10:00:00Z", json!("<command-name>/goal</command-name>"), Some("human"), false),
            // Another session's message, and a notice Claude Code queued itself, as 2.1.310 writes them.
            with("2026-10-01T10:01:00Z", json!("<cross-session-message from=\"x\">hi</cross-session-message>"), Some("peer"), true),
            with("2026-10-01T10:02:00Z", json!("[Cross-session delivery notice] held"), None, true),
            // A log without origins counts plain text.
            with("2026-10-01T10:03:00Z", json!("and the docs"), None, false),
        ]);
        use HandoffKind::*;
        assert_eq!(handoffs(&s), [(ms("2026-10-01T10:00:00Z"), TypedWhileWorking), (ms("2026-10-01T10:03:00Z"), TypedWhileWorking)]);
    }

    #[test]
    fn a_question_to_the_user_and_its_answer() {
        let call =
            |id: &str, ts: &str, name: &str, call: &str| stopped(id, ts, "tool_use", json!([{"type": "tool_use", "id": call, "name": name, "input": {}}]));
        let s = session_from(&[
            at(user_line("plan the parser"), "2026-10-01T10:00:00Z"),
            call("m1", "2026-10-01T10:01:00Z", "AskUserQuestion", "q1"),
            at(results_line(&["q1"], None), "2026-10-01T10:03:00Z"),
            call("m2", "2026-10-01T10:04:00Z", "Read", "t1"),
            at(results_line(&["t1"], None), "2026-10-01T10:04:10Z"),
            call("m3", "2026-10-01T10:05:00Z", "ExitPlanMode", "q2"),
            at(results_line(&["q2"], None), "2026-10-01T10:09:00Z"),
            // The question's id is forgotten once answered.
            at(results_line(&["q2"], None), "2026-10-01T10:09:30Z"),
        ]);
        use HandoffKind::*;
        assert_eq!(
            handoffs(&s),
            [
                (ms("2026-10-01T10:01:00Z"), Question),
                (ms("2026-10-01T10:03:00Z"), Answer),
                (ms("2026-10-01T10:05:00Z"), Question),
                (ms("2026-10-01T10:09:00Z"), Answer),
            ]
        );
    }

    #[test]
    fn sidechains_subagents_and_meta_lines_hand_off_nothing() {
        // One line of each kind of hand-off, with `extra` fields on every line.
        let lines = |extra: Value| -> Vec<Value> {
            let mut meta = at(user_line("[Request interrupted by user]"), "2026-10-01T10:00:00Z");
            meta["isMeta"] = json!(true);
            let mut lines = vec![
                meta,
                stopped("m1", "2026-10-01T10:01:00Z", "end_turn", json!([{"type": "text", "text": "done"}])),
                at(user_line("[Request interrupted by user]"), "2026-10-01T10:02:00Z"),
                at(user_line("<task-notification>\n<task-id>b7x2k9</task-id>"), "2026-10-01T10:03:00Z"),
                queued("2026-10-01T10:04:00Z", json!("also the docs")),
                stopped("m2", "2026-10-01T10:05:00Z", "tool_use", json!([{"type": "tool_use", "id": "q1", "name": "AskUserQuestion", "input": {}}])),
                at(results_line(&["q1"], None), "2026-10-01T10:06:00Z"),
            ];
            for line in &mut lines {
                if let (Some(line), Value::Object(extra)) = (line.as_object_mut(), extra.clone()) {
                    line.extend(extra);
                }
            }
            lines
        };
        // The main conversation, also with an empty agent id: every line but the meta one hands off.
        assert_eq!(session_from(&lines(json!({}))).handoffs.len(), 6);
        assert_eq!(session_from(&lines(json!({"agentId": ""}))).handoffs.len(), 6);
        assert_eq!(handoffs(&session_from(&lines(json!({"isSidechain": true})))), []);
        assert_eq!(handoffs(&session_from(&lines(json!({"agentId": "a1"})))), []);
        let mut p = parser("agent-a1", true);
        for line in lines(json!({})) {
            p.line(&line.to_string());
        }
        assert_eq!(handoffs(&p.into_session()), []);
    }

    #[test]
    fn the_first_entrypoint_tells_whether_a_program_ran_the_session() {
        let scripted = |entrypoints: &[Option<&str>]| {
            let lines: Vec<Value> = entrypoints
                .iter()
                .map(|e| {
                    let mut line = user_line("go");
                    if let Some(e) = e {
                        line["entrypoint"] = json!(e);
                    }
                    line
                })
                .collect();
            session_from(&lines).scripted
        };
        assert!(scripted(&[Some("sdk-cli")]), "claude -p");
        assert!(scripted(&[None, Some("sdk-cli"), Some("sdk-ts")]), "the first value tells");
        assert!(!scripted(&[Some("sdk-ts")]));
        assert!(!scripted(&[Some("cli")]));
        assert!(!scripted(&[Some("sdk-ts"), Some("sdk-cli")]), "a program that resumed a session later");
        assert!(!scripted(&[None]));
    }

    /// The record of the call with this id: the decoder keys records by the order of the calls.
    fn call_record<'a>(s: &'a Session, tool: &str) -> &'a CallRecord {
        let b = s.blocks.iter().position(|b| b.kind == BlockKind::ToolUse && b.tool.as_deref() == Some(tool)).unwrap();
        s.call(b).unwrap()
    }

    #[test]
    fn calls_start_at_their_line_and_end_at_their_result() {
        let call = |id: &str, name: &str, input: Value| json!({"type": "tool_use", "id": id, "name": name, "input": input});
        let result = |ts: &str, id: &str, extra: Value| {
            let mut v =
                json!({"type": "user", "timestamp": ts, "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": id, "content": "x"}]}});
            if let (Some(line), Value::Object(extra)) = (v.as_object_mut(), extra) {
                line.extend(extra);
            }
            v
        };
        let s = session_from(&[
            assistant_line("m1", json!({"timestamp": "2026-11-19T14:00:12.100Z"}), json!([call("t1", "Read", json!({"file_path": "/w/a.rs"}))])),
            result("2026-11-19T14:00:12.180Z", "t1", json!({})),
            // Two calls on one line share its time.
            assistant_line(
                "m2",
                json!({"timestamp": "2026-11-19T14:01:00Z"}),
                json!([call("t2", "Grep", json!({"pattern": "fn main"})), call("t3", "Glob", json!({"pattern": "*.rs"}))]),
            ),
            result("2026-11-19T14:01:30Z", "t2", json!({})),
            result("2026-11-19T14:01:30Z", "t3", json!({})),
            // A tool the API runs has its result in the same response.
            assistant_line(
                "m3",
                json!({"timestamp": "2026-11-19T14:02:00Z"}),
                json!([{"type": "server_tool_use", "id": "s1", "name": "WebSearch", "input": {"query": "rust select_nth"}}, {"type": "web_search_tool_result", "tool_use_id": "s1", "content": []}]),
            ),
            // Background work, a question, and a call without a result.
            assistant_line(
                "m4",
                json!({"timestamp": "2026-11-19T14:03:00Z"}),
                json!([
                    call("t4", "Bash", json!({"command": "npm run dev", "run_in_background": true})),
                    call("t5", "Agent", json!({"description": "Find the parser", "run_in_background": true})),
                    call("t6", "AskUserQuestion", json!({"questions": []})),
                    call("t7", "Monitor", json!({})),
                ]),
            ),
            result("2026-11-19T14:03:00.200Z", "t4", json!({"toolUseResult": {"backgroundTaskId": "b1", "stdout": ""}})),
            result("2026-11-19T14:03:01Z", "t5", json!({"toolUseResult": {"isAsync": true, "status": "async_launched", "agentId": "a1"}})),
            result("2026-11-19T14:06:00Z", "t6", json!({"toolUseResult": {"answers": {}}})),
        ]);
        let read = call_record(&s, "Read");
        assert_eq!((read.start_ms, read.end_ms, read.duration_ms()), (Some(ms("2026-11-19T14:00:12.100Z")), Some(ms("2026-11-19T14:00:12.180Z")), Some(80)));
        assert!(read.done && read.timed() && !read.background && !read.asks_user);
        assert_eq!(read.input.as_deref(), Some("/w/a.rs"));
        let (grep, glob) = (call_record(&s, "Grep"), call_record(&s, "Glob"));
        assert_eq!((grep.start_ms, glob.start_ms), (Some(ms("2026-11-19T14:01:00Z")), Some(ms("2026-11-19T14:01:00Z"))));
        assert_eq!((grep.duration_ms(), glob.duration_ms()), (Some(30_000), Some(30_000)));
        let web = call_record(&s, "WebSearch");
        assert!(web.done && web.end_ms.is_none() && web.duration_ms().is_none() && !web.timed());
        assert_eq!(web.input.as_deref(), Some("rust select_nth"));
        let bash = call_record(&s, "Bash");
        assert!(bash.background && !bash.timed());
        assert_eq!(bash.duration_ms(), Some(200));
        assert!(call_record(&s, "Agent").background);
        let ask = call_record(&s, "AskUserQuestion");
        assert!(ask.asks_user && !ask.background && !ask.timed());
        assert_eq!(ask.duration_ms(), Some(180_000));
        let monitor = call_record(&s, "Monitor");
        assert!(!monitor.done && monitor.end_ms.is_none() && monitor.start_ms.is_some());
        // The copy of a call in a later prompt has the same record.
        let copies: Vec<usize> = (0..s.blocks.len()).filter(|&b| s.call(b) == Some(read)).collect();
        assert!(copies.len() >= 2, "{copies:?}");
    }

    #[test]
    fn a_result_without_the_flags_of_its_tool_is_not_background() {
        let s = session_from(&[
            assistant_line("m1", json!({"timestamp": "2026-11-19T14:00:00Z"}), json!([{"type": "tool_use", "id": "t1", "name": "Agent", "input": {}}])),
            json!({"type": "user", "timestamp": "2026-11-19T14:04:10Z", "toolUseResult": {"isAsync": false, "status": "completed"},
                   "message": {"role": "user", "content": [{"type": "tool_result", "tool_use_id": "t1", "content": "done"}]}}),
        ]);
        let agent = call_record(&s, "Agent");
        assert!(!agent.background && agent.timed());
        assert_eq!(agent.duration_ms(), Some(250_000));
    }

    #[test]
    fn tool_lists_and_deferred_tools_name_the_connected_servers() {
        let s = session_from(&[
            json!({"type": "api-request-shape", "shapeHash": "sh", "shape": {"system": [], "tools": [
                {"name": "Read", "description": "reads", "input_schema": {}},
                {"name": "mcp__linear__list_issues", "description": "lists", "input_schema": {}}]}}),
            json!({"type": "attachment", "timestamp": "2026-11-19T14:00:00Z", "attachment": {"type": "deferred_tools_delta",
                   "addedNames": ["WebFetch", "mcp__sentry__search_issues", "mcp__linear__get_issue"], "removedNames": ["mcp__gone__x"]}}),
        ]);
        assert_eq!(s.mcp_servers, ["linear", "sentry"]);
        assert!(session_from(&[user_line("hi")]).mcp_servers.is_empty());
    }

    #[cfg(unix)]
    #[test]
    fn parallel_chunked_matches_sequential_with_tiny_chunks() {
        let fixtures_dir = Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures");
        let mut checked = 0;
        tokprof_logio::walk_matching(&fixtures_dir, &|n| Path::new(n).extension().is_some_and(|e| e == "jsonl"), &mut |path, meta| {
            let subagent = path.components().any(|c| c.as_os_str() == "subagents");
            let id = path.file_stem().and_then(|s| s.to_str()).unwrap_or_default().to_string();
            let mut seq = Parser::new(crate::ClaudeCode::agent(), id.clone(), subagent, PathBuf::from("/h"));
            tokprof_logio::for_each_raw_line(path, |raw| seq.feed_raw(raw)).unwrap();
            let expected = seq.into_session();

            for chunk_size in [17u64, 64, 256, 1024] {
                if meta.len() <= chunk_size {
                    continue;
                }
                let mut par = Parser::new(crate::ClaudeCode::agent(), id.clone(), subagent, PathBuf::from("/h"));
                let got = par.try_read_whole_parallel(path, meta.len(), chunk_size).unwrap().unwrap();
                assert_eq!(format!("{got:?}"), format!("{expected:?}"), "mismatch on {} with chunk_size={chunk_size}", path.display());
            }
            checked += 1;
        });
        assert!(checked > 0);
    }
}
