//! Turns sessions into cost facts, cache-miss events and per-request records.
//!
//! Cost is attributed by prompt position, the way prefix caching bills: the first
//! `cache_read` tokens of a prompt are charged at the read rate, the next `cache_write` tokens
//! at the write rate and the rest at the full input rate. Each block of the prompt gets the
//! share of that charge that falls on its span, in every request it is part of, so a block
//! pays for as long as it stays in the context. When a request misses, the span of the prefix
//! it had to process again is charged as `rewrite`, with the cause and the avoidable premium
//! (the difference to the read rate). Output is charged to the blocks the response produced.

pub mod cache;

use std::borrow::Cow;

use foldhash::{HashMap, HashMapExt};

use crate::api::ApiId;
use crate::model::{BlockKind, Chain, ChainKind, Class, Outcome, PromptDelta, Request, Session, Usage};
use crate::pricing::{Price, Pricing};
use crate::source::AgentId;
use crate::tools::{BlockEntry, ToolShare};
use crate::trigger::Trigger;
use cache::{Cause, Edit, Prev};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, PartialOrd, Ord)]
#[non_exhaustive]
pub enum Component {
    Read,
    Write,
    Rewrite,
    Uncached,
    Output,
}

impl Component {
    pub const ALL: [Component; 5] = [Component::Read, Component::Write, Component::Rewrite, Component::Uncached, Component::Output];

    pub fn name(self) -> &'static str {
        match self {
            Component::Read => "cache read",
            Component::Write => "cache write",
            Component::Rewrite => "rewrite after miss",
            Component::Uncached => "uncached input",
            Component::Output => "output",
        }
    }

    pub fn parse(s: &str) -> Option<Component> {
        match s {
            "read" => Some(Component::Read),
            "write" => Some(Component::Write),
            "rewrite" => Some(Component::Rewrite),
            "uncached" => Some(Component::Uncached),
            "output" => Some(Component::Output),
            _ => None,
        }
    }
}

/// The requests a report counts: a time window and the text their client contains.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub since_ms: Option<i64>,
    pub until_ms: Option<i64>,
    /// Text the client of a request contains, ignoring case (see `Request::client_name`).
    pub client: Option<String>,
}

impl Filter {
    /// Whether a moment falls in the time window.
    pub fn accepts(&self, ts_ms: i64) -> bool {
        self.since_ms.is_none_or(|s| ts_ms >= s) && self.until_ms.is_none_or(|u| ts_ms < u)
    }

    /// Whether a client passes the client filter.
    pub fn keeps_client(&self, client: &str) -> bool {
        self.client.as_deref().is_none_or(|text| client.to_lowercase().contains(&text.to_lowercase()))
    }

    /// Whether a report counts a request: its time is in the window and its client passes.
    pub fn keeps(&self, r: &Request) -> bool {
        self.accepts(r.ts_ms) && self.keeps_client(r.client_name())
    }
}

/// A share of spend with every dimension a profile can be stacked by.
pub struct Fact<'a> {
    pub agent: &'a AgentId,
    pub project: &'a str,
    pub session: &'a str,
    pub chain: &'a str,
    /// The kind of the chain: `Advisor` for an advisor call, whatever chain made it.
    pub chain_kind: ChainKind,
    /// What kind of work the request was part of (see `Request::origin`).
    pub origin: &'a str,
    /// What made the agent send the request (see `Request::trigger`).
    pub trigger: Trigger,
    /// What the agent was doing before the request (see `Request::activity`).
    pub activity: &'static str,
    /// What the work was: a subagent's task or the session title (see `Session::task_label`).
    pub task: &'a str,
    pub model: &'a str,
    pub turn: Option<u32>,
    pub component: Component,
    pub cause: Option<Cause>,
    pub kind: BlockKind,
    pub tool: Option<&'a str>,
    pub target: Option<&'a str>,
    /// The class of the block's tool or reminder.
    pub class: Class,
    pub tokens: f64,
    pub usd: Option<f64>,
    pub avoidable_usd: f64,
    /// When the content entered the context (the request time for output): spend is charged
    /// back to what caused it.
    pub ts_ms: i64,
}

#[derive(Clone, Debug)]
pub struct MissEvent {
    pub agent: AgentId,
    pub project: String,
    pub session: String,
    pub chain: String,
    pub ts_ms: i64,
    pub model: String,
    pub cause: Cause,
    pub detail: String,
    pub context: u64,
    pub rewritten: u64,
    pub premium_usd: Option<f64>,
    /// The client of the request that missed (see `Request::client_name`).
    pub client: String,
}

pub struct RequestRecord<'a> {
    pub agent: &'a AgentId,
    pub ts_ms: i64,
    /// The chain's name, as profiles show it.
    pub chain: &'a str,
    /// The chain's place in its session: chains of one name are told apart by it.
    pub chain_index: usize,
    /// The API the request was sent to.
    pub api: ApiId,
    pub chain_kind: ChainKind,
    pub advisor: bool,
    pub origin: &'a str,
    pub trigger: Trigger,
    pub activity: &'static str,
    pub task: &'a str,
    pub model: &'a str,
    pub price: Option<Price>,
    pub usage: Usage,
    pub gap_s: Option<f64>,
    pub prev_prompt: Option<u64>,
    pub composition: bool,
    /// The program that ran the agent (see `Request::client_name`).
    pub client: &'a str,
    /// The reasoning effort the request asked for, as the log names it.
    pub effort: Option<&'a str>,
    /// The version of the agent that wrote the request's log, as the log names it.
    pub version: Option<&'a str>,
    /// The log gives no usage for the request: its zero usage and missing price say nothing.
    pub no_usage: bool,
}

pub trait Sink {
    fn session(&mut self, session: &Session);
    fn request(&mut self, request: &RequestRecord);
    fn miss(&mut self, miss: MissEvent);
    fn fact(&mut self, fact: &Fact);
    /// A tool block the first time a request held it, with its size there.
    fn block_entered(&mut self, _: &BlockEntry) {}
    /// A share of a request's spend charged to a tool call or result, or to no tool.
    fn tool_share(&mut self, _: &ToolShare) {}
    /// What a request added to its chain's context, after its request, miss and shares.
    fn entered(&mut self, _: &Entered) {}
    /// A call that no request made (see `Session::platform_calls`), by its call block, once per
    /// session after `session`.
    fn platform_call(&mut self, _: &Session, _: usize) {}
}

/// A request with what entered its chain's context since the previous request: for the X-ray's
/// request timeline.
pub struct Entered<'a> {
    pub session: &'a Session,
    pub request: &'a Request,
    pub chain_kind: ChainKind,
    /// The prompt's shape in force: tool names and system prompt.
    pub shape: Option<usize>,
    /// The previous request the miss check compared this one with.
    pub prev: Option<&'a Prev>,
    /// The blocks the prompt held for the first time, with their tokens; `None` when the log
    /// does not show the prompt.
    pub blocks: Option<&'a [(usize, f64)]>,
    pub price: Option<Price>,
    /// Tokens of the cached prefix the request processed again, when it missed.
    pub rewritten: u64,
}

/// A request's cost in the X-ray's five components (read, write, rewrite after miss, uncached,
/// output), sliced as the attribution slices it: the re-processed prefix comes out of the cache
/// write first, then out of the uncached input. The rewrite's avoidable part is the premium over
/// the read price.
pub fn request_parts(usage: &Usage, price: Option<Price>, rewritten: u64) -> [crate::profile::Values; 5] {
    use crate::profile::Values;
    let (pr, pw, pu, po) = match price {
        Some(p) => {
            let w = usage.cache_write().max(1) as f64;
            let pw =
                if usage.cache_write() == 0 { p.write_short } else { (usage.write_short as f64 * p.write_short + usage.write_long as f64 * p.write_long) / w };
            (p.read / 1e6, pw / 1e6, p.input / 1e6, p.output / 1e6)
        }
        None => (0.0, 0.0, 0.0, 0.0),
    };
    let (r, w, u) = (usage.cache_read as f64, usage.cache_write() as f64, usage.uncached as f64);
    let rw = (rewritten as f64).min(w + u);
    let w_re = w.min(rw);
    let u_re = (rw - w_re).min(u);
    let o = usage.output as f64;
    let v = |tokens: f64, usd: f64, avoidable: f64| Values { tokens, usd, avoidable };
    [
        v(r, r * pr, 0.0),
        v(w - w_re, (w - w_re) * pw, 0.0),
        v(w_re + u_re, w_re * pw + u_re * pu, w_re * (pw - pr) + u_re * (pu - pr)),
        v(u - u_re, (u - u_re) * pu, 0.0),
        v(o, o * po, 0.0),
    ]
}

/// Two sinks fed at once, so a command collects only what it shows.
impl<A: Sink, B: Sink> Sink for (A, B) {
    fn session(&mut self, s: &Session) {
        self.0.session(s);
        self.1.session(s);
    }

    fn request(&mut self, r: &RequestRecord) {
        self.0.request(r);
        self.1.request(r);
    }

    fn miss(&mut self, miss: MissEvent) {
        self.0.miss(miss.clone());
        self.1.miss(miss);
    }

    fn fact(&mut self, f: &Fact) {
        self.0.fact(f);
        self.1.fact(f);
    }

    fn block_entered(&mut self, b: &BlockEntry) {
        self.0.block_entered(b);
        self.1.block_entered(b);
    }

    fn tool_share(&mut self, t: &ToolShare) {
        self.0.tool_share(t);
        self.1.tool_share(t);
    }

    fn platform_call(&mut self, s: &Session, b: usize) {
        self.0.platform_call(s, b);
        self.1.platform_call(s, b);
    }

    fn entered(&mut self, e: &Entered) {
        self.0.entered(e);
        self.1.entered(e);
    }
}

/// The misses, in the order they were found.
impl Sink for Vec<MissEvent> {
    fn session(&mut self, _: &Session) {}

    fn request(&mut self, _: &RequestRecord) {}

    fn miss(&mut self, miss: MissEvent) {
        self.push(miss);
    }

    fn fact(&mut self, _: &Fact) {}
}

/// A request's origin as written; a request without one is a prompt.
#[inline]
fn origin_name(req: &Request) -> Cow<'_, str> {
    match &req.origin {
        Some(o) => Cow::Owned(o.to_string()),
        None => Cow::Borrowed("prompt"),
    }
}

pub fn analyze(s: &Session, pricing: &Pricing, filter: &Filter, sink: &mut dyn Sink) {
    sink.session(s);
    for &b in &s.platform_calls {
        let start = s.call(b).and_then(|c| c.start_ms);
        if start.is_none_or(|t| filter.accepts(t)) && filter.keeps_client(s.first_client()) {
            sink.platform_call(s, b);
        }
    }
    let msg_chars = message_chars(s);
    let task = s.task_label();
    let n_blocks = s.blocks.len();
    let mut scratch = SessionScratch {
        block_turn: vec![None; n_blocks],
        block_ts: vec![None; n_blocks],
        block_seen: vec![false; n_blocks],
        slot_of_block: vec![NO_SLOT; n_blocks],
    };
    for (chain_index, chain) in s.chains.iter().enumerate() {
        let mut w = Walker::new(s, chain, chain_index, &task, &msg_chars, pricing, filter, &mut scratch);
        for req in &chain.requests {
            w.step(req, sink);
        }
        w.flush(sink);
    }
}

pub fn message_chars(s: &Session) -> Vec<u64> {
    s.messages.iter().map(|m| s.blocks[m.blocks.clone()].iter().map(|b| b.chars).sum()).collect()
}

/// Prompt layout: tools and system prompt, then the messages in order, sized in characters.
/// Unresolved messages count as an average resolved one. `on_block` sees every message block
/// with its turn number. Returns the number of turns.
fn layout(s: &Session, msg_chars: &[u64], shape: Option<usize>, list: &[usize], spans: &mut Vec<(Slot, f64)>, mut on_block: impl FnMut(usize, u32)) -> u32 {
    if let Some(shape) = shape {
        spans.extend(s.shapes[shape].blocks.clone().map(|b| (Slot::Block(b), s.blocks[b].chars as f64)));
    }
    let (known, count) = list.iter().filter(|&&m| s.messages[m].resolved).fold((0u64, 0u64), |(c, n), &m| (c + msg_chars[m], n + 1));
    let unresolved_chars = if count > 0 { known as f64 / count as f64 } else { 1.0 };
    let mut turn = 0;
    for &m in list {
        let msg = &s.messages[m];
        if msg.starts_turn {
            turn += 1;
        }
        for b in msg.blocks.clone() {
            on_block(b, turn);
            spans.push((Slot::Block(b), if msg.resolved { s.blocks[b].chars as f64 } else { unresolved_chars }));
        }
    }
    turn
}

/// The prompt of the latest request of a session's main conversation.
pub struct LiveContext {
    pub chain: String,
    pub ts_ms: i64,
    pub model: String,
    pub usage: Usage,
    pub context_window: Option<u64>,
    /// Block index, or `None` for content the log does not show; tokens; turn.
    pub blocks: Vec<(Option<usize>, f64, u32)>,
    pub turns: u32,
    /// The chain's requests whose prompt the log shows, per prompt the user sent in them. Each
    /// request adds the turns its prompt holds beyond the previous one's; the first after a
    /// compaction adds none, since the compaction re-sends earlier prompts.
    pub requests_per_prompt: f64,
}

/// The prompt of one request, laid out: block index, or `None` for content the log does not
/// show; tokens; turn. And the number of turns it holds.
pub struct PromptLayout {
    pub blocks: Vec<(Option<usize>, f64, u32)>,
    pub turns: u32,
}

/// A chain's prompt as its deltas are replayed: the messages, the shape and the turn starts in
/// `list[..i]`, so each prompt's turns are known as it is replayed.
struct Replay {
    list: Vec<usize>,
    shape: Option<usize>,
    starts: Vec<u32>,
}

impl Replay {
    fn new() -> Replay {
        Replay { list: Vec::new(), shape: None, starts: vec![0] }
    }

    fn apply(&mut self, s: &Session, d: &PromptDelta) {
        self.list.truncate(d.keep.min(self.list.len()));
        self.starts.truncate(self.list.len() + 1);
        for &m in &d.tail {
            self.starts.push(self.starts[self.starts.len() - 1] + u32::from(s.messages[m].starts_turn));
        }
        self.list.extend_from_slice(&d.tail);
        if d.shape.is_some() {
            self.shape = d.shape;
        }
    }

    fn turns(&self) -> u32 {
        self.starts[self.starts.len() - 1]
    }

    /// The prompt of `req` as replayed so far. Each block gets its share of the characters,
    /// scaled to the request's prompt tokens. A request whose prompt the log does not show is one
    /// `None` block of its whole prompt.
    fn lay_out(&self, s: &Session, msg_chars: &[u64], req: &Request) -> PromptLayout {
        let (mut spans, mut turns) = (Vec::new(), HashMap::new());
        let mut count = 0;
        if req.prompt.is_some() {
            count = layout(s, msg_chars, self.shape, &self.list, &mut spans, |b, t| {
                turns.insert(b, t);
            });
        }
        let total: f64 = spans.iter().map(|(_, c)| c).sum();
        let prompt = req.usage.prompt() as f64;
        let blocks = if total <= 0.0 {
            vec![(None, prompt, 0)]
        } else {
            spans
                .iter()
                .map(|&(slot, c)| match slot {
                    Slot::Block(b) => (Some(b), c * prompt / total, turns.get(&b).copied().unwrap_or(0)),
                    _ => (None, c * prompt / total, 0),
                })
                .collect()
        };
        PromptLayout { blocks, turns: count }
    }
}

/// The prompt of the request at `upto` in `chain`, laid out by replaying the chain's prompt
/// deltas up to it. `msg_chars` is `message_chars(s)`.
pub fn prompt_of(s: &Session, chain: &Chain, upto: usize, msg_chars: &[u64]) -> PromptLayout {
    let mut replay = Replay::new();
    for r in &chain.requests[..=upto] {
        if let Some(d) = &r.prompt {
            replay.apply(s, d);
        }
    }
    replay.lay_out(s, msg_chars, &chain.requests[upto])
}

/// Whether `chain` is a main chain that continues an earlier main chain of its name, which
/// ended before it started (see `Session::main_conversations`).
pub fn continues_earlier_chain(s: &Session, chain: &Chain) -> bool {
    let first_ts = chain.requests.iter().map(|r| r.ts_ms).min().unwrap_or(0);
    chain.kind == ChainKind::Main
        && s.chains.iter().any(|c| {
            c.kind == ChainKind::Main
                && c.name == chain.name
                && !std::ptr::eq(c, chain)
                && c.requests.iter().map(|r| r.ts_ms).max().is_some_and(|end| end < first_ts)
        })
}

/// The main chain that holds the session's latest request with a prompt, advisor calls left
/// out, and that request's index.
pub fn live_chain(s: &Session) -> Option<(&Chain, usize)> {
    let chain = s
        .chains
        .iter()
        .filter(|c| c.kind == ChainKind::Main)
        .max_by_key(|c| c.requests.iter().filter(|r| billed(r)).map(|r| r.ts_ms).max().unwrap_or(i64::MIN))?;
    Some((chain, chain.requests.iter().rposition(billed)?))
}

/// A request that sent a prompt and is not an advisor call.
pub fn billed(r: &Request) -> bool {
    r.usage.prompt() > 0 && !r.advisor
}

pub fn live_context(s: &Session) -> Option<LiveContext> {
    let (chain, last) = live_chain(s)?;
    let mut replay = Replay::new();
    let (mut requests, mut prompts, mut held) = (0u32, 0u32, 0u32);
    // A chain that continues an earlier main chain of its name starts with turns typed in that
    // chain: its first known prompt sets the count off.
    let mut baseline = continues_earlier_chain(s, chain);
    for r in &chain.requests[..=last] {
        if let Some(d) = &r.prompt {
            replay.apply(s, d);
            if billed(r) {
                let turns = replay.turns();
                if !r.compacted_before && !baseline {
                    prompts += turns.saturating_sub(held);
                }
                baseline = false;
                held = turns;
                requests += 1;
            }
        }
    }
    let req = &chain.requests[last];
    let laid = replay.lay_out(s, &message_chars(s), req);
    Some(LiveContext {
        chain: chain.name.clone(),
        ts_ms: req.ts_ms,
        model: req.model.clone(),
        usage: req.usage,
        context_window: req.context_window,
        blocks: laid.blocks,
        turns: laid.turns,
        requests_per_prompt: f64::from(requests) / f64::from(prompts.max(1)),
    })
}

/// Pseudo blocks after the session's own blocks.
#[derive(Clone, Copy, PartialEq, Eq, Hash)]
enum Slot {
    Block(usize),
    UnknownContext,
    Response,
    HiddenThinking,
}

const ADVISOR: usize = 1;
const NO_SLOT: u32 = u32::MAX;

/// Per-session reusable scratch arrays shared across all chains of a session and cleared only on
/// the blocks touched by each chain, avoiding `O(chains * s.blocks.len())` allocations and zeroes.
struct SessionScratch {
    block_turn: Vec<Option<u32>>,
    block_ts: Vec<Option<i64>>,
    block_seen: Vec<bool>,
    slot_of_block: Vec<u32>,
}

struct Walker<'a, 'b> {
    s: &'a Session,
    chain: &'a Chain,
    /// The chain's place in the session.
    chain_index: usize,
    task: &'a str,
    msg_chars: &'a [u64],
    pricing: &'a Pricing,
    filter: &'a Filter,
    list: Vec<usize>,
    shape: Option<usize>,
    prev: Option<Prev>,
    scratch: &'b mut SessionScratch,
    /// Distinct block indices touched by this chain; maps compact slot `0..active_blocks.len()`
    /// back to `s.blocks[b]`, keeping `input` rows proportional to this chain instead of the
    /// whole session.
    active_blocks: Vec<usize>,
    /// Blocks the latest request held for the first time, with their tokens there.
    entered: Vec<(usize, f64)>,
    /// Whether the log showed the latest request's prompt.
    known: bool,
    first_ts: Option<i64>,
    models: Vec<String>,
    /// Origin and trigger of the requests, which every share of a request carries.
    origins: Vec<(String, Trigger, &'static str)>,
    /// (label, model, origin) -> per active slot [read, read $, write, write $, uncached, uncached $].
    input: HashMap<(usize, usize, usize), Vec<[f64; 6]>>,
    unknown_input: HashMap<(usize, usize, usize), [f64; 6]>,
    rewrite: HashMap<(usize, usize, usize, Slot, Cause), [f64; 3]>,
    output: HashMap<(usize, usize, usize, Slot), [f64; 2]>,
    priced: HashMap<usize, bool>,
    spans: Vec<(Slot, f64)>,
}

impl<'a, 'b> Walker<'a, 'b> {
    #[allow(clippy::too_many_arguments)]
    fn new(
        s: &'a Session,
        chain: &'a Chain,
        chain_index: usize,
        task: &'a str,
        msg_chars: &'a [u64],
        pricing: &'a Pricing,
        filter: &'a Filter,
        scratch: &'b mut SessionScratch,
    ) -> Self {
        Walker {
            s,
            chain,
            chain_index,
            task,
            msg_chars,
            pricing,
            filter,
            list: Vec::new(),
            shape: None,
            prev: None,
            scratch,
            active_blocks: Vec::new(),
            entered: Vec::new(),
            known: false,
            first_ts: None,
            models: Vec::new(),
            origins: Vec::new(),
            input: HashMap::new(),
            unknown_input: HashMap::new(),
            rewrite: HashMap::new(),
            output: HashMap::new(),
            priced: HashMap::new(),
            spans: Vec::new(),
        }
    }

    fn model_idx(&mut self, model: &str) -> usize {
        match self.models.iter().position(|m| m == model) {
            Some(i) => i,
            None => {
                self.models.push(model.to_string());
                self.models.len() - 1
            }
        }
    }

    fn origin_idx(&mut self, origin: &str, trigger: Trigger, activity: &'static str) -> usize {
        match self.origins.iter().position(|(o, t, a)| o == origin && *t == trigger && *a == activity) {
            Some(i) => i,
            None => {
                self.origins.push((origin.to_string(), trigger, activity));
                self.origins.len() - 1
            }
        }
    }

    fn step(&mut self, req: &'a Request, sink: &mut dyn Sink) {
        let s = self.s;
        let mut removed = Vec::new();
        let mut edit_at = None;
        let mut tail_blocks = 0;
        let len_before = self.list.len();
        if let Some(d) = &req.prompt {
            let keep = d.keep.min(self.list.len());
            if keep < self.list.len() {
                edit_at = Some(keep);
                removed = self.list[keep..].to_vec();
            }
            self.list.truncate(keep);
            self.list.extend_from_slice(&d.tail);
            if d.shape.is_some() {
                self.shape = d.shape;
            }
            tail_blocks = d.tail.iter().map(|&m| s.messages[m].blocks.len()).sum();
        }
        let usage = req.usage;
        let prompt = usage.prompt();
        if !req.answered() {
            return; // a request record without a response
        }

        let verdict = match (&self.prev, req.advisor || req.no_usage) {
            (Some(prev), false) => {
                let edit = edit_at.map(|at| Edit { at, len_before, removed: &removed, added: &self.list[at..self.list.len().min(at + removed.len())] });
                cache::judge(s, prev, req, self.shape, edit.as_ref(), tail_blocks)
            }
            _ => None,
        };

        if self.filter.keeps(req) {
            // A request without usage has no price: its zero usage would read as $0.
            let price = if req.no_usage { None } else { self.pricing.get(&req.model, prompt, req.ts_ms) };
            let origin = origin_name(req);
            sink.request(&RequestRecord {
                agent: &s.agent,
                ts_ms: req.ts_ms,
                chain: &self.chain.name,
                chain_index: self.chain_index,
                api: req.api,
                chain_kind: if req.advisor { ChainKind::Advisor } else { self.chain.kind },
                advisor: req.advisor,
                origin: &origin,
                trigger: req.trigger(),
                activity: req.activity(),
                task: self.task,
                model: &req.model,
                price,
                usage,
                gap_s: self.prev.as_ref().map(|p| (req.ts_ms - p.ts_ms) as f64 / 1000.0),
                prev_prompt: self.prev.as_ref().map(|p| p.prompt),
                composition: req.prompt.is_some(),
                client: req.client_name(),
                effort: req.params.as_ref().and_then(|p| p.effort.as_deref()),
                version: req.version.as_deref(),
                no_usage: req.no_usage,
            });
            let premium = self.attribute(req, price, verdict.as_ref());
            self.tool_shares(req, price, sink);
            if let Some(v) = &verdict {
                sink.miss(MissEvent {
                    agent: s.agent.clone(),
                    project: s.project.clone(),
                    session: s.short_id().to_string(),
                    chain: self.chain.name.clone(),
                    ts_ms: req.ts_ms,
                    model: req.model.clone(),
                    cause: v.cause,
                    detail: v.detail.clone(),
                    context: prompt,
                    rewritten: v.rewritten,
                    premium_usd: price.map(|_| premium),
                    client: req.client_name().to_string(),
                });
            }
            sink.entered(&Entered {
                session: s,
                request: req,
                chain_kind: if req.advisor { ChainKind::Advisor } else { self.chain.kind },
                shape: self.shape,
                prev: self.prev.as_ref(),
                blocks: (self.known && !req.no_usage).then_some(self.entered.as_slice()),
                price,
                rewritten: verdict.as_ref().map_or(0, |v| v.rewritten),
            });
        }

        if !req.advisor && !req.no_usage {
            // A request that wrote nothing to the cache says nothing about its lifetime, so the
            // lifetime of the latest one that did carries on, as in the X-ray.
            let long_ttl = match &self.prev {
                Some(p) if usage.cache_write() == 0 => p.long_ttl,
                _ => usage.write_long > usage.write_short,
            };
            self.prev = Some(Prev {
                prompt,
                ts_ms: req.ts_ms,
                model: req.model.clone(),
                long_ttl,
                params: req.params.clone(),
                version: req.version.clone(),
                shape: self.shape,
            });
        }
    }

    /// Reports the tool blocks the request held for the first time, and charges its input to
    /// the tool results among them and its output to the calls its response made.
    fn tool_shares(&mut self, req: &Request, price: Option<Price>, sink: &mut dyn Sink) {
        let s = self.s;
        let block = |b: usize| &s.blocks[b];
        let mut triggers = Vec::new();
        for &(b, tokens) in &self.entered {
            let blk = block(b);
            if matches!(blk.kind, BlockKind::ToolUse | BlockKind::ToolResult) {
                // A request without usage has no tokens to scale: the block has the size its log
                // gives, or none.
                let logged = req.no_usage.then(|| s.logged_tokens.get(&b).map(|&t| t as f64));
                sink.block_entered(&BlockEntry {
                    kind: blk.kind,
                    tool: blk.tool.as_deref(),
                    target: blk.target.as_deref(),
                    class: blk.class,
                    tokens: logged.map_or(tokens, |t| t.unwrap_or(0.0)),
                    sized: logged.is_none_or(|t| t.is_some()),
                    call: s.call_of_block.get(&b).copied(),
                });
            }
            if blk.kind == BlockKind::ToolResult {
                triggers.push(b);
            }
        }
        let usage = req.usage;
        let output_usd = price.map_or(0.0, |p| usage.output as f64 * p.output / 1e6);
        let input_usd = price.map_or(0.0, |p| p.cost(&usage)) - output_usd;
        let input_tokens = usage.prompt() as f64;
        let share = |b: Option<usize>, tokens: f64, usd: f64, call: Option<bool>| {
            let blk = b.map(block);
            // A call's share says how the call ended.
            let ended = b.filter(|_| call.is_some());
            ToolShare {
                tool: blk.and_then(|x| x.tool.as_deref()),
                target: blk.and_then(|x| x.target.as_deref()),
                class: blk.map_or(Class::None, |x| x.class),
                tokens,
                usd,
                call,
                outcome: ended.map_or(Outcome::Worked, |b| s.outcome(b)),
                error: ended.and_then(|b| s.error_line(b)),
                vcs: ended.and_then(|b| s.vcs.get(&b).copied()).unwrap_or_default(),
                duration_ms: ended.and_then(|b| s.call(b)).and_then(|c| c.duration_ms()),
                timed: ended.and_then(|b| s.call(b)).is_some_and(|c| c.timed()),
                no_usage: req.no_usage,
            }
        };
        if triggers.is_empty() {
            sink.tool_share(&share(None, input_tokens, input_usd, None));
        }
        let n = triggers.len().max(1) as f64;
        for &b in &triggers {
            sink.tool_share(&share(Some(b), input_tokens / n, input_usd / n, None));
        }
        let calls: Vec<usize> =
            req.produced.map(|m| s.messages[m].blocks.clone().filter(|&b| block(b).kind == BlockKind::ToolUse).collect()).unwrap_or_default();
        if calls.is_empty() {
            sink.tool_share(&share(None, usage.output as f64, output_usd, None));
        }
        let n = calls.len().max(1) as f64;
        for &b in &calls {
            sink.tool_share(&share(Some(b), usage.output as f64 / n, output_usd / n, Some(calls.len() == 1)));
        }
    }

    /// Charges the request to the blocks of its prompt and response; returns the avoidable
    /// premium of its re-written prefix.
    fn attribute(&mut self, req: &'a Request, price: Option<Price>, verdict: Option<&cache::Verdict>) -> f64 {
        let s = self.s;
        self.first_ts.get_or_insert(req.ts_ms);
        let label = if req.advisor { ADVISOR } else { 0 };
        let model = self.model_idx(&req.model);
        let origin_str = origin_name(req);
        let origin = self.origin_idx(&origin_str, req.trigger(), req.activity());
        self.priced.insert(model, price.is_some());
        let usage = req.usage;
        let t = usage.prompt() as f64;

        let mut spans = std::mem::take(&mut self.spans);
        spans.clear();
        let mut turn = 0u32;
        let mut entered = std::mem::take(&mut self.entered);
        entered.clear();
        if req.prompt.is_some() {
            let active_blocks = &mut self.active_blocks;
            let scratch = &mut *self.scratch;
            turn = layout(s, self.msg_chars, self.shape, &self.list, &mut spans, |b, t| {
                if scratch.slot_of_block[b] == NO_SLOT {
                    scratch.slot_of_block[b] = active_blocks.len() as u32;
                    active_blocks.push(b);
                }
                scratch.block_turn[b].get_or_insert(t);
                scratch.block_ts[b].get_or_insert(req.ts_ms);
                if !scratch.block_seen[b] {
                    scratch.block_seen[b] = true;
                    entered.push((b, 0.0));
                }
            });
        }
        let mut total_chars = 0.0;
        for &(slot, c) in &spans {
            total_chars += c;
            if let Slot::Block(b) = slot
                && self.scratch.slot_of_block[b] == NO_SLOT
            {
                self.scratch.slot_of_block[b] = self.active_blocks.len() as u32;
                self.active_blocks.push(b);
            }
        }
        self.known = total_chars > 0.0;
        let denom = if total_chars <= 0.0 {
            spans.clear();
            spans.push((Slot::UnknownContext, 1.0));
            entered.clear();
            1.0
        } else {
            total_chars
        };
        let scale = t / denom;
        for e in &mut entered {
            e.1 = s.blocks[e.0].chars as f64 * scale;
        }
        self.entered = entered;

        let (pr, pw, pu, po) = match price {
            Some(p) => {
                let w = usage.cache_write().max(1) as f64;
                let pw = (usage.write_short as f64 * p.write_short + usage.write_long as f64 * p.write_long) / w;
                let pw = if usage.cache_write() == 0 { p.write_short } else { pw };
                (p.read / 1e6, pw / 1e6, p.input / 1e6, p.output / 1e6)
            }
            None => (0.0, 0.0, 0.0, 0.0),
        };
        let r = usage.cache_read as f64;
        let w = usage.cache_write() as f64;
        let rw = verdict.map_or(0.0, |v| (v.rewritten as f64).min(t - r));
        let cause = verdict.map(|v| v.cause);
        let ov = |a: f64, z: f64, lo: f64, hi: f64| (z.min(hi) - a.max(lo)).max(0.0);

        let mut premium = 0.0;
        let mut pos = 0.0;
        let rw_hi = r + w;
        let active_len = self.active_blocks.len();
        let has_blocks = spans.iter().any(|(slot, _)| matches!(slot, Slot::Block(_)));
        let mut input_rows = has_blocks.then(|| {
            let v = self.input.entry((label, model, origin)).or_default();
            if v.len() < active_len {
                v.resize(active_len, [0.0; 6]);
            }
            v
        });
        let slot_of = &self.scratch.slot_of_block;
        let mut unk_acc = [0.0f64; 6];
        let mut has_unk = false;
        if let Some(cause) = cause.filter(|_| rw > 0.0) {
            let w_re_hi = rw_hi.min(r + rw);
            let u_re_hi = (r + rw).max(rw_hi);
            for &(slot, chars) in &spans {
                let a = pos;
                let z = pos + chars * scale;
                pos = z;
                let read = ov(a, z, 0.0, r);
                let w_re = ov(a, z, r, w_re_hi);
                let u_re = ov(a, z, rw_hi, u_re_hi);
                let write = ov(a, z, r, rw_hi) - w_re;
                let uncached = ov(a, z, rw_hi, t) - u_re;
                match slot {
                    Slot::Block(b) => {
                        let idx = slot_of[b] as usize;
                        let row = &mut input_rows.as_deref_mut().expect("has_blocks")[idx];
                        row[0] += read;
                        row[1] += read * pr;
                        row[2] += write;
                        row[3] += write * pw;
                        row[4] += uncached;
                        row[5] += uncached * pu;
                    }
                    _ => {
                        has_unk = true;
                        unk_acc[0] += read;
                        unk_acc[1] += read * pr;
                        unk_acc[2] += write;
                        unk_acc[3] += write * pw;
                        unk_acc[4] += uncached;
                        unk_acc[5] += uncached * pu;
                    }
                }
                if w_re + u_re > 0.0 {
                    let avoidable = w_re * (pw - pr) + u_re * (pu - pr);
                    premium += avoidable;
                    let row = self.rewrite.entry((label, model, origin, slot, cause)).or_insert([0.0; 3]);
                    row[0] += w_re + u_re;
                    row[1] += w_re * pw + u_re * pu;
                    row[2] += avoidable;
                }
            }
        } else {
            for &(slot, chars) in &spans {
                let a = pos;
                let z = pos + chars * scale;
                pos = z;
                let read = ov(a, z, 0.0, r);
                let write = ov(a, z, r, rw_hi);
                let uncached = ov(a, z, rw_hi, t);
                match slot {
                    Slot::Block(b) => {
                        let idx = slot_of[b] as usize;
                        let row = &mut input_rows.as_deref_mut().expect("has_blocks")[idx];
                        row[0] += read;
                        row[1] += read * pr;
                        row[2] += write;
                        row[3] += write * pw;
                        row[4] += uncached;
                        row[5] += uncached * pu;
                    }
                    _ => {
                        has_unk = true;
                        unk_acc[0] += read;
                        unk_acc[1] += read * pr;
                        unk_acc[2] += write;
                        unk_acc[3] += write * pw;
                        unk_acc[4] += uncached;
                        unk_acc[5] += uncached * pu;
                    }
                }
            }
        }
        if has_unk {
            let row = self.unknown_input.entry((label, model, origin)).or_insert([0.0; 6]);
            for i in 0..6 {
                row[i] += unk_acc[i];
            }
        }
        self.spans = spans;

        // Output goes to what the response produced: thinking gets the reported reasoning
        // tokens, text and tool calls share the rest by size.
        if usage.output > 0 {
            let produced: Vec<usize> = req.produced.map(|m| s.messages[m].blocks.clone().collect()).unwrap_or_default();
            for &b in &produced {
                if self.scratch.slot_of_block[b] == NO_SLOT {
                    self.scratch.slot_of_block[b] = self.active_blocks.len() as u32;
                    self.active_blocks.push(b);
                }
                self.scratch.block_turn[b].get_or_insert(turn);
                self.scratch.block_ts[b].get_or_insert(req.ts_ms);
            }
            let thinking: Vec<usize> = produced.iter().copied().filter(|&b| s.blocks[b].kind == BlockKind::Thinking).collect();
            let visible: Vec<usize> = produced.iter().copied().filter(|&b| s.blocks[b].kind != BlockKind::Thinking).collect();
            let reasoning = usage.reasoning.min(usage.output) as f64;
            let mut charge = |slots: Vec<(Slot, f64)>, tokens: f64, fallback: Slot| {
                let total: f64 = slots.iter().map(|(_, c)| c).sum();
                if tokens <= 0.0 {
                    return;
                }
                if total <= 0.0 {
                    let row = self.output.entry((label, model, origin, fallback)).or_insert([0.0; 2]);
                    row[0] += tokens;
                    row[1] += tokens * po;
                    return;
                }
                for (slot, c) in slots {
                    let row = self.output.entry((label, model, origin, slot)).or_insert([0.0; 2]);
                    row[0] += tokens * c / total;
                    row[1] += tokens * c / total * po;
                }
            };
            let sized = |bs: &[usize]| bs.iter().map(|&b| (Slot::Block(b), s.blocks[b].chars as f64)).collect::<Vec<_>>();
            if reasoning > 0.0 {
                charge(sized(&thinking), reasoning, Slot::HiddenThinking);
                charge(sized(&visible), usage.output as f64 - reasoning, Slot::Response);
            } else {
                charge(sized(&produced), usage.output as f64, Slot::Response);
            }
        }
        premium
    }

    fn flush(self, sink: &mut dyn Sink) {
        let s = self.s;
        let short = s.short_id();
        let first = self.first_ts.unwrap_or(0);
        let chain_name = |label: usize| if label == ADVISOR { "advisor" } else { self.chain.name.as_str() };
        let task = self.task;
        let make_fact = |(label, model, origin): (usize, usize, usize),
                         is_priced: bool,
                         slot: Slot,
                         component: Component,
                         tokens: f64,
                         usd: f64,
                         cause: Option<Cause>,
                         avoidable: f64| {
            let (kind, tool, target, turn, ts_ms, class) = match slot {
                Slot::Block(b) => {
                    let blk = &s.blocks[b];
                    (blk.kind, blk.tool.as_deref(), blk.target.as_deref(), self.scratch.block_turn[b], self.scratch.block_ts[b].unwrap_or(first), blk.class)
                }
                Slot::UnknownContext => (BlockKind::Unknown, None, None, None, first, Class::None),
                Slot::Response => (BlockKind::Text, None, None, None, first, Class::None),
                Slot::HiddenThinking => (BlockKind::Thinking, None, None, None, first, Class::None),
            };
            Fact {
                agent: &s.agent,
                project: &s.project,
                session: short,
                chain: chain_name(label),
                chain_kind: if label == ADVISOR { ChainKind::Advisor } else { self.chain.kind },
                origin: &self.origins[origin].0,
                trigger: self.origins[origin].1,
                activity: self.origins[origin].2,
                task,
                model: &self.models[model],
                turn,
                component,
                cause,
                kind,
                tool,
                target,
                class,
                tokens,
                usd: is_priced.then_some(usd),
                avoidable_usd: avoidable,
                ts_ms,
            }
        };
        let emit_input = |sink: &mut dyn Sink, key: (usize, usize, usize), is_priced: bool, slot: Slot, row: &[f64; 6]| {
            if row[0] > 0.0 {
                sink.fact(&make_fact(key, is_priced, slot, Component::Read, row[0], row[1], None, 0.0));
            }
            if row[2] > 0.0 {
                sink.fact(&make_fact(key, is_priced, slot, Component::Write, row[2], row[3], None, 0.0));
            }
            if row[4] > 0.0 {
                sink.fact(&make_fact(key, is_priced, slot, Component::Uncached, row[4], row[5], None, 0.0));
            }
        };
        for (&key, rows) in &self.input {
            let is_priced = self.priced.get(&key.1).copied().unwrap_or(false);
            for (slot_idx, row) in rows.iter().enumerate() {
                if row[0] == 0.0 && row[2] == 0.0 && row[4] == 0.0 {
                    continue;
                }
                let b = self.active_blocks[slot_idx];
                emit_input(sink, key, is_priced, Slot::Block(b), row);
            }
        }
        for (&key, row) in &self.unknown_input {
            let is_priced = self.priced.get(&key.1).copied().unwrap_or(false);
            emit_input(sink, key, is_priced, Slot::UnknownContext, row);
        }
        for (&(label, model, origin, slot, cause), row) in &self.rewrite {
            let is_priced = self.priced.get(&model).copied().unwrap_or(false);
            sink.fact(&make_fact((label, model, origin), is_priced, slot, Component::Rewrite, row[0], row[1], Some(cause), row[2]));
        }
        for (&(label, model, origin, slot), row) in &self.output {
            let is_priced = self.priced.get(&model).copied().unwrap_or(false);
            sink.fact(&make_fact((label, model, origin), is_priced, slot, Component::Output, row[0], row[1], None, 0.0));
        }
        // Reset only the blocks this chain touched so the next chain reuses the buffers in O(active).
        for &b in &self.active_blocks {
            self.scratch.block_turn[b] = None;
            self.scratch.block_ts[b] = None;
            self.scratch.block_seen[b] = false;
            self.scratch.slot_of_block[b] = NO_SLOT;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::model::{Block, PromptDelta};

    #[test]
    fn live_context_scales_the_last_prompt_to_its_usage() {
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let block = |kind, chars, tool: Option<&str>| Block { class: crate::model::Class::None, kind, chars, tool: tool.map(str::to_string), target: None };
        let prompt = s.push_message(vec![block(BlockKind::Prompt, 300, None)], true);
        let result = s.push_message(vec![block(BlockKind::ToolResult, 700, Some("Read"))], false);
        let request = |ts_ms, keep, tail, read| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage: Usage { cache_read: read, ..Usage::default() },
            prompt: Some(PromptDelta { shape: None, keep, tail }),
            ..Request::default()
        };
        let requests = vec![request(1, 0, vec![prompt], 100), request(2, 1, vec![result], 2000)];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let live = live_context(&s).unwrap();
        assert_eq!((live.ts_ms, live.turns, live.requests_per_prompt), (2, 1, 2.0));
        let sizes: Vec<(Option<usize>, f64)> = live.blocks.iter().map(|(b, t, _)| (*b, *t)).collect();
        assert_eq!(sizes, vec![(Some(0), 600.0), (Some(1), 1400.0)]);
    }

    #[test]
    fn a_compaction_that_re_sends_prompts_does_not_count_them_again() {
        let mut s = Session::new(crate::testing::codex(), "s".into());
        let mut message =
            |kind, starts_turn| s.push_message(vec![Block { class: crate::model::Class::None, kind, chars: 10, tool: None, target: None }], starts_turn);
        let typed: Vec<usize> = (0..300).map(|_| message(BlockKind::Prompt, true)).collect();
        let output = message(BlockKind::Text, false);
        // The compaction re-sends the last 20 prompts as new items, then a summary.
        let mut rebuilt: Vec<usize> = (0..20).map(|_| message(BlockKind::Prompt, true)).collect();
        rebuilt.push(message(BlockKind::Text, false));
        let later: Vec<usize> = (0..2).map(|_| message(BlockKind::Prompt, true)).collect();
        let request = |keep, tail: Vec<usize>, compacted_before| Request {
            ts_ms: 1,
            model: "gpt-5.6-sol".into(),
            usage: Usage { cache_read: 100, ..Usage::default() },
            prompt: Some(PromptDelta { shape: None, keep, tail }),
            compacted_before,
            ..Request::default()
        };
        // 700 requests over 300 prompts: each prompt, then an output until the next one.
        let mut requests = Vec::new();
        let mut len = 0;
        for (n, &p) in typed.iter().enumerate() {
            let calls = if n < 100 { 3 } else { 2 };
            requests.push(request(len, vec![p], false));
            len += 1;
            for _ in 1..calls {
                requests.push(request(len, vec![output], false));
                len += 1;
            }
        }
        assert_eq!(requests.len(), 700);
        requests.push(request(0, rebuilt.clone(), true));
        let mut len = rebuilt.len();
        for (n, &p) in later.iter().enumerate() {
            requests.push(request(len, vec![p], false));
            len += 1;
            for _ in 1..if n == 0 { 9 } else { 10 } {
                requests.push(request(len, vec![output], false));
                len += 1;
            }
        }
        assert_eq!(requests.len(), 720);
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let live = live_context(&s).unwrap();
        assert_eq!(live.turns, 22);
        assert_eq!(live.requests_per_prompt, 720.0 / 302.0);
    }

    /// A session resumed after the upgrade that added request-audit lines: the audited chain's
    /// first prompt holds 5 turns typed before it, then the user types one more.
    #[test]
    fn a_continued_chain_does_not_count_the_turns_typed_before_it() {
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let mut message =
            |kind, starts_turn| s.push_message(vec![Block { class: crate::model::Class::None, kind, chars: 10, tool: None, target: None }], starts_turn);
        let earlier: Vec<usize> = (0..5).map(|_| message(BlockKind::Prompt, true)).collect();
        let output = message(BlockKind::Text, false);
        let typed = message(BlockKind::Prompt, true);
        let request = |ts_ms, keep, tail: Vec<usize>| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage: Usage { cache_read: 100, ..Usage::default() },
            prompt: Some(PromptDelta { shape: None, keep, tail }),
            ..Request::default()
        };
        let unaudited = Request { ts_ms: 1, model: "claude-opus-5-5".into(), usage: Usage { cache_read: 100, ..Usage::default() }, ..Request::default() };
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests: vec![unaudited] });
        let mut first = earlier.clone();
        first.push(output);
        let requests = vec![request(10, 0, first), request(11, 6, vec![output]), request(12, 7, vec![typed]), request(13, 8, vec![output])];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let live = live_context(&s).unwrap();
        assert_eq!(live.turns, 6);
        assert_eq!(live.requests_per_prompt, 4.0);
    }

    #[test]
    fn spend_goes_to_the_origin_of_each_request() {
        let mut s = Session::new(crate::testing::claude(), "s".into());
        s.title = Some("Fix the parser".into());
        let prompt = s.push_message(vec![Block { class: crate::model::Class::None, kind: BlockKind::Prompt, chars: 400, tool: None, target: None }], true);
        let usage = Usage { cache_read: 1000, output: 100, ..Usage::default() };
        let request = |ts_ms, keep, origin: Option<&str>| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage,
            prompt: Some(PromptDelta { shape: None, keep, tail: if keep == 0 { vec![prompt] } else { Vec::new() } }),
            origin: origin.map(crate::model::Origin::parse),
            ..Request::default()
        };
        let requests = vec![request(1, 0, None), request(2, 1, Some("skill:code-review"))];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let pricing = Pricing::defaults();
        let one = pricing.get("claude-opus-5-5", 1000, 1).unwrap().cost(&usage);
        let mut c = crate::report::Collector::new(Some(crate::report::dims("origin,task")), None);
        analyze(&s, &pricing, &Filter::default(), &mut c);
        let spend = |origin: &str| c.profile.stacks.iter().filter(|(k, _)| k[0].name == origin).map(|(_, v)| v.usd).sum::<f64>();
        assert!((spend("prompt") - one).abs() < 1e-12 && (spend("skill:code-review") - one).abs() < 1e-12);
        assert!(c.profile.stacks.keys().all(|k| k[1].name == "Fix the parser"));
        assert!((c.work.by_origin["skill:code-review"].usd - one).abs() < 1e-12, "whole requests agree with the facts");
    }

    #[test]
    fn shares_carry_the_kind_of_their_chain() {
        #[derive(Default)]
        struct Kinds(Vec<(String, ChainKind)>);
        impl Sink for Kinds {
            fn session(&mut self, _: &Session) {}
            fn request(&mut self, _: &RequestRecord) {}
            fn miss(&mut self, _: MissEvent) {}
            fn fact(&mut self, f: &Fact) {
                self.0.push((f.chain.to_string(), f.chain_kind));
            }
        }
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let prompt = s.push_message(vec![Block { class: crate::model::Class::None, kind: BlockKind::Prompt, chars: 400, tool: None, target: None }], true);
        let usage = Usage { cache_read: 1000, output: 100, ..Usage::default() };
        let request = |ts_ms, advisor| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage,
            prompt: Some(PromptDelta { shape: None, keep: 0, tail: vec![prompt] }),
            advisor,
            ..Request::default()
        };
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests: vec![request(1, false), request(2, true)] });
        s.chains.push(Chain { name: "subagent: Find handlers".into(), kind: ChainKind::Subagent, requests: vec![request(3, false)] });

        let mut kinds = Kinds::default();
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut kinds);
        let of = |chain: &str| kinds.0.iter().filter(|(c, _)| c == chain).map(|(_, k)| *k).collect::<Vec<_>>();
        assert!(!of("main").is_empty() && of("main").iter().all(|k| *k == ChainKind::Main));
        assert!(!of("subagent: Find handlers").is_empty() && of("subagent: Find handlers").iter().all(|k| *k == ChainKind::Subagent));
        assert!(!of("advisor").is_empty() && of("advisor").iter().all(|k| *k == ChainKind::Advisor));
    }

    #[test]
    fn every_share_of_a_request_carries_its_trigger() {
        use crate::trigger::Trigger;
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let prompt = s.push_message(vec![Block { class: crate::model::Class::None, kind: BlockKind::Prompt, chars: 400, tool: None, target: None }], true);
        let usage = Usage { cache_read: 1000, output: 100, ..Usage::default() };
        let request = |ts_ms, keep, trigger| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage,
            prompt: Some(PromptDelta { shape: None, keep, tail: if keep == 0 { vec![prompt] } else { Vec::new() } }),
            trigger: Some(trigger),
            ..Request::default()
        };
        let requests = vec![request(1, 0, Trigger::Prompt), request(2, 1, Trigger::Lookup)];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let pricing = Pricing::defaults();
        let one = pricing.get("claude-opus-5-5", 1000, 1).unwrap().cost(&usage);
        let mut c = crate::report::Collector::new(Some(crate::report::dims("trigger,origin")), None);
        analyze(&s, &pricing, &Filter::default(), &mut c);
        let spend = |t: &str| c.profile.stacks.iter().filter(|(k, _)| k[0].name == t).map(|(_, v)| v.usd).sum::<f64>();
        assert!((spend("lookup") - one).abs() < 1e-12, "the cache reads and the output of the second request");
        assert!(c.profile.stacks.keys().all(|k| k[1].name == "prompt"), "the trigger frame comes before the origin");
        let lookup = c.work.by_trigger[&Trigger::Lookup];
        assert_eq!((lookup.spend.requests, lookup.avg_prompt()), (1, 1000.0));
        let total: f64 = c.work.triggers().iter().map(|(_, t)| t.spend.usd).sum();
        assert!((total - 2.0 * one).abs() < 1e-12, "the triggers sum to the total");
    }

    #[test]
    fn tool_blocks_get_their_size_once_and_their_trips() {
        use crate::model::{Class, ToolClass};
        use crate::tools::ToolTable;
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let blk = |kind, tool: Option<&str>, target: Option<&str>, class, chars| Block {
            class,
            kind,
            chars,
            tool: tool.map(str::to_string),
            target: target.map(str::to_string),
        };
        let read = Class::Tool(ToolClass::Read);
        let shell = Class::Tool(ToolClass::Execute);
        let prompt = s.push_message(vec![blk(BlockKind::Prompt, None, None, Class::None, 400)], true);
        let calls = s.push_message(
            vec![blk(BlockKind::ToolUse, Some("Read"), Some("a.rs"), read, 100), blk(BlockKind::ToolUse, Some("Bash"), Some("grep -n"), shell, 100)],
            false,
        );
        let results = s.push_message(
            vec![blk(BlockKind::ToolResult, Some("Read"), Some("a.rs"), read, 300), blk(BlockKind::ToolResult, Some("Bash"), Some("grep -n"), shell, 100)],
            false,
        );
        let usage = |read, output| Usage { cache_read: read, output, ..Usage::default() };
        let req = |ts_ms, keep, tail: Vec<usize>, u, produced| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            usage: u,
            prompt: Some(PromptDelta { shape: None, keep, tail }),
            produced,
            ..Request::default()
        };
        let requests = vec![
            req(1, 0, vec![prompt], usage(1_000, 100), Some(calls)),
            req(2, 1, vec![calls, results], usage(2_000, 50), None),
            req(3, 3, vec![], usage(2_000, 10), None),
        ];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        let pricing = Pricing::defaults();
        let mut t = ToolTable::default();
        analyze(&s, &pricing, &Filter::default(), &mut t);
        let p = pricing.get("claude-opus-5-5", 1000, 1).unwrap();
        let read_row = &t.rows[&("Read".to_string(), None)];
        let grep_row = &t.rows[&("Bash".to_string(), Some("grep -n".to_string()))];
        assert_eq!((read_row.calls, read_row.single, read_row.results, read_row.inputs), (1, 0, 1, 1), "each block once");
        assert!((read_row.result_tokens - 2_000.0 * 300.0 / 1_000.0).abs() < 1e-9, "its size in the first request that held it");
        // The second request's input goes half to each result; the first response's output half to each call.
        let input2 = p.cost(&usage(2_000, 0));
        let output1 = p.cost(&usage(0, 100));
        assert!((grep_row.trips.usd - (input2 + output1) / 2.0).abs() < 1e-12);
        let rent: f64 = t.rows.values().map(|r| r.rent.usd).sum::<f64>() + t.other_rent.usd;
        let trips: f64 = t.rows.values().map(|r| r.trips.usd).sum::<f64>() + t.other_trips.usd;
        assert!((rent - t.spend.usd).abs() < 1e-12 && (trips - t.spend.usd).abs() < 1e-12, "both views add up to the spend");
    }

    /// A session of a log without usage: a prompt, a response that reads a file and runs a
    /// command, and the response after their results; the read's result has logged tokens.
    fn session_without_usage() -> Session {
        use crate::model::{Class, ToolClass};
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let blk = |kind, tool: Option<&str>, target: Option<&str>, class, chars| Block {
            class,
            kind,
            chars,
            tool: tool.map(str::to_string),
            target: target.map(str::to_string),
        };
        let read = Class::Tool(ToolClass::Read);
        let shell = Class::Tool(ToolClass::Execute);
        let prompt = s.push_message(vec![blk(BlockKind::Prompt, None, None, Class::None, 400)], true);
        let calls = s.push_message(
            vec![blk(BlockKind::ToolUse, Some("view"), Some("a.rs"), read, 100), blk(BlockKind::ToolUse, Some("bash"), Some("grep -n"), shell, 100)],
            false,
        );
        let results = s.push_message(
            vec![blk(BlockKind::ToolResult, Some("view"), Some("a.rs"), read, 300), blk(BlockKind::ToolResult, Some("bash"), Some("grep -n"), shell, 100)],
            false,
        );
        s.logged_tokens.insert(s.messages[results].blocks.start, 80);
        let req = |ts_ms, keep, tail: Vec<usize>, produced| Request {
            ts_ms,
            model: "claude-opus-5-5".into(),
            prompt: Some(PromptDelta { shape: None, keep, tail }),
            produced,
            sent_ms: Some(ts_ms - 1),
            ended_ms: Some(ts_ms),
            no_usage: true,
            ..Request::default()
        };
        let requests = vec![req(10, 0, vec![prompt], Some(calls)), req(20, 1, vec![calls, results], None)];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        s
    }

    #[test]
    fn a_request_without_usage_reaches_the_sinks_without_tokens_or_dollars() {
        use crate::report::Collector;
        use crate::tools::ToolTable;
        let s = session_without_usage();
        let pricing = Pricing::defaults();
        let mut t = ToolTable::default();
        analyze(&s, &pricing, &Filter::default(), &mut t);
        let view = &t.rows[&("view".to_string(), None)];
        let grep = &t.rows[&("bash".to_string(), Some("grep -n".to_string()))];
        assert_eq!((view.calls, view.results, view.result_tokens), (1, 1, 80.0), "the size its log gives");
        assert_eq!((grep.calls, grep.results, grep.avg_result()), (1, 0, None), "no logged size, no size");
        assert_eq!(view.avg_input(), None, "call inputs have no logged size");
        assert!(view.no_usage() && grep.no_usage());
        assert_eq!((t.spend.tokens, t.spend.usd), (0.0, 0.0));
        let mut c = Collector::default();
        analyze(&s, &pricing, &Filter::default(), &mut c);
        let m = &c.spend.models[&(crate::testing::claude(), "claude-opus-5-5".to_string())];
        assert_eq!((m.requests, m.without_usage, m.priced), (2, 2, false), "counted, never priced");
        assert!(m.no_usage() && m.tokens() == 0.0 && m.usd() == 0.0);
        assert!(c.misses.is_empty(), "never judged");
    }

    #[test]
    fn a_request_without_usage_is_no_base_of_a_cache_verdict() {
        #[derive(Default)]
        struct Misses(Vec<i64>);
        impl Sink for Misses {
            fn session(&mut self, _: &Session) {}
            fn request(&mut self, _: &RequestRecord) {}
            fn miss(&mut self, m: MissEvent) {
                self.0.push(m.ts_ms);
            }
            fn fact(&mut self, _: &Fact) {}
        }
        let mut s = session_without_usage();
        // A request with usage that cached its prompt comes first: the requests without usage,
        // which read nothing, are not judged against it, nor is it the base of theirs.
        let before =
            Request { ts_ms: 5, model: "claude-opus-5-5".into(), usage: Usage { cache_read: 5_000, output: 10, ..Usage::default() }, ..Request::default() };
        s.chains[0].requests.insert(0, before);
        let mut m = Misses::default();
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut m);
        assert!(m.0.is_empty(), "{:?}", m.0);
    }

    #[test]
    fn calls_no_request_made_count_once_per_session() {
        use crate::model::{CallRecord, Class, ToolClass};
        use crate::tools::ToolTable;
        let mut s = session_without_usage();
        let step = Block { class: Class::Tool(ToolClass::EnvironmentSetup), kind: BlockKind::ToolUse, chars: 10, tool: Some("run_setup".into()), target: None };
        let m = s.push_message(vec![step], false);
        let b = s.messages[m].blocks.start;
        s.calls.push(CallRecord { start_ms: Some(0), end_ms: Some(4_000), done: true, ..CallRecord::default() });
        s.call_of_block.insert(b, 0);
        s.platform_calls.push(b);
        let mut t = ToolTable::default();
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut t);
        let row = &t.rows[&("run_setup".to_string(), None)];
        assert_eq!((row.calls, row.time_ms, row.no_usage()), (1, 4_000, true));
        let (groups, _) = t.groups();
        assert!(groups.iter().any(|g| g.group == Some(crate::tools::Group::Environment) && g.calls == 1));
        let mut later = ToolTable::default();
        analyze(&s, &Pricing::defaults(), &Filter { since_ms: Some(1), ..Filter::default() }, &mut later);
        assert!(!later.rows.contains_key(&("run_setup".to_string(), None)), "a window that starts after it leaves it out");
    }

    #[test]
    fn a_calls_actions_reach_the_sinks_with_its_outcome() {
        use crate::model::{CallEnd, Class, Outcome, ToolClass};
        use crate::tools::ToolShare;
        use crate::trigger::VcsActions;
        #[derive(Default)]
        struct Calls(Vec<(VcsActions, Outcome)>);
        impl Sink for Calls {
            fn session(&mut self, _: &Session) {}
            fn request(&mut self, _: &RequestRecord) {}
            fn miss(&mut self, _: MissEvent) {}
            fn fact(&mut self, _: &Fact) {}
            fn tool_share(&mut self, t: &ToolShare) {
                if t.call.is_some() {
                    self.0.push((t.vcs, t.outcome));
                }
            }
        }
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let shell = Class::Tool(ToolClass::Execute);
        let call = |target: &str| Block { class: shell, kind: BlockKind::ToolUse, chars: 10, tool: Some("Bash".into()), target: Some(target.into()) };
        let prompt = s.push_message(vec![Block { class: Class::None, kind: BlockKind::Prompt, chars: 100, tool: None, target: None }], true);
        let calls = s.push_message(vec![call("git commit"), call("git push")], false);
        let blocks: Vec<usize> = s.messages[calls].blocks.clone().collect();
        s.vcs.insert(blocks[0], VcsActions { commit: true, ..VcsActions::default() });
        s.vcs.insert(blocks[1], VcsActions { push: true, ..VcsActions::default() });
        s.call_ends.insert(blocks[1], CallEnd { outcome: Outcome::Failed, error: Some("rejected".into()) });
        let req = Request {
            ts_ms: 1,
            model: "claude-opus-5-5".into(),
            usage: Usage { cache_read: 1_000, output: 20, ..Usage::default() },
            prompt: Some(PromptDelta { shape: None, keep: 0, tail: vec![prompt] }),
            produced: Some(calls),
            ..Request::default()
        };
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests: vec![req] });
        let mut sink = Calls::default();
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut sink);
        let commit = VcsActions { commit: true, ..VcsActions::default() };
        let push = VcsActions { push: true, ..VcsActions::default() };
        assert_eq!(sink.0, [(commit, Outcome::Worked), (push, Outcome::Failed)]);
    }

    #[test]
    fn a_request_without_a_prompt_gives_no_trips() {
        use crate::tools::ToolTable;
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let requests = vec![Request {
            ts_ms: 1,
            model: "claude-opus-5-5".into(),
            usage: Usage { cache_read: 1_000, output: 10, ..Usage::default() },
            ..Request::default()
        }];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        let mut t = ToolTable::default();
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut t);
        assert!(t.rows.is_empty() && (t.other_trips.usd - t.spend.usd).abs() < 1e-12);
    }

    #[test]
    fn every_share_of_a_request_carries_its_activity() {
        use crate::trigger::{CallClass, Trigger};
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let usage = Usage { cache_read: 1000, output: 100, ..Usage::default() };
        let request =
            |ts_ms, trigger, activity| Request { ts_ms, model: "claude-opus-5-5".into(), usage, trigger: Some(trigger), activity, ..Request::default() };
        let requests = vec![request(1, Trigger::Prompt, None), request(2, Trigger::Run, Some(CallClass::Building))];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        let mut c = crate::report::Collector::new(Some(crate::report::dims("activity,component")), None);
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut c);
        let mut names: Vec<&str> = c.profile.stacks.keys().map(|k| k[0].name.as_str()).collect();
        names.sort_unstable();
        names.dedup();
        assert_eq!(names, ["building and testing", "prompt"]);
        assert_eq!(c.work.activities().len(), 2);
    }

    #[test]
    fn the_cache_lifetime_carries_over_requests_that_write_nothing() {
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let request = |ts_ms, usage| Request { ts_ms, api: crate::api::ApiId::Anthropic, model: "claude-opus-5-5".into(), usage, ..Request::default() };
        let minute = 60_000;
        let requests = vec![
            request(0, Usage { write_long: 50_000, output: 100, ..Usage::default() }),
            // Read from the cache, written nothing: the 1-hour lifetime still holds.
            request(minute, Usage { cache_read: 50_000, output: 100, ..Usage::default() }),
            // 20 minutes later, the whole prompt is processed again.
            request(21 * minute, Usage { write_long: 50_000, output: 100, ..Usage::default() }),
        ];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });

        let mut c = crate::report::Collector::new(None, None);
        analyze(&s, &Pricing::defaults(), &Filter::default(), &mut c);
        assert_eq!(c.misses.len(), 1);
        assert_ne!(c.misses[0].cause, Cause::IdleTtl, "{}", c.misses[0].detail);

        // A chain that only ever wrote with the 5-minute lifetime keeps it.
        let mut s5 = Session::new(crate::testing::claude(), "s".into());
        let requests = vec![
            request(0, Usage { write_short: 50_000, output: 100, ..Usage::default() }),
            request(minute, Usage { cache_read: 50_000, output: 100, ..Usage::default() }),
            request(21 * minute, Usage { write_short: 50_000, output: 100, ..Usage::default() }),
        ];
        s5.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        let mut c = crate::report::Collector::new(None, None);
        analyze(&s5, &Pricing::defaults(), &Filter::default(), &mut c);
        assert_eq!((c.misses.len(), c.misses[0].cause), (1, Cause::IdleTtl));
        assert_eq!(c.misses[0].detail, "20m idle, 5m TTL");
    }

    #[test]
    fn a_client_filter_still_judges_a_request_against_the_one_it_leaves_out() {
        // A session started in the terminal and resumed through the agent SDK two hours later.
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let hour = 3_600_000;
        let request = |ts_ms, client: &str, usage| Request {
            ts_ms,
            api: crate::api::ApiId::Anthropic,
            model: "claude-opus-5-5".into(),
            usage,
            client: Some(client.into()),
            ..Request::default()
        };
        let requests = vec![
            request(0, "cli", Usage { write_long: 50_000, output: 100, ..Usage::default() }),
            request(2 * hour, "sdk-ts", Usage { write_long: 50_000, output: 100, ..Usage::default() }),
        ];
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        let filter = Filter { client: Some("sdk".into()), ..Filter::default() };
        let mut c = crate::report::Collector::new(None, None);
        analyze(&s, &Pricing::defaults(), &filter, &mut c);
        let requests: u64 = c.spend.models.values().map(|m| m.requests).sum();
        assert_eq!(requests, 1, "only the sdk-ts request is counted");
        assert_eq!(c.misses.len(), 1);
        assert_eq!((c.misses[0].cause, c.misses[0].client.as_str()), (Cause::IdleTtl, "sdk-ts"), "judged against the cli request before it");
    }
}
