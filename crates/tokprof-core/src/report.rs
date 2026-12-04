//! Collects analysis output: spend by model, component and work, misses, the cache-lifetime
//! replay and the profile stacks. The CLI renders the reports from it.

use foldhash::{HashMap, HashMapExt, HashSet};
use std::collections::{BTreeMap, BTreeSet};

use crate::analysis::{Component, Fact, Filter, MissEvent, RequestRecord, Sink};
use crate::model::{ChainKind, Session, Usage};
use crate::profile::{Frame, Name, Part, Stacks, TimedStacks, Tint, Values};
use crate::setup::SetupSpend;
use crate::source::AgentId;
use crate::tools::{BlockEntry, ToolShare, ToolTable};
use crate::trigger::Trigger;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Dim {
    Agent,
    Project,
    Session,
    Chain,
    Origin,
    Task,
    Trigger,
    Activity,
    Model,
    Turn,
    Component,
    Cause,
    Kind,
    Tool,
    Target,
}

/// Stack and JFR thread dimensions of `tokprof flame` by default.
pub const DEFAULT_STACK: &str = "agent,project,session,chain,turn,kind,tool,target,component";
pub const DEFAULT_THREADS: &str = "agent,project,session";

/// Dimensions from a comma-separated list; unknown names are skipped.
pub fn dims(list: &str) -> Vec<Dim> {
    list.split(',').filter_map(|d| Dim::parse(d.trim())).collect()
}

impl Dim {
    /// How many dimensions there are.
    const COUNT: usize = 15;

    pub const NAMES: &str = "agent, project, session, chain, origin, task, trigger, activity, model, turn, component, cause, kind, tool, target";

    /// Short name, used as the class name of JFR frames.
    pub fn name(self) -> &'static str {
        match self {
            Dim::Agent => "agent",
            Dim::Project => "project",
            Dim::Session => "session",
            Dim::Chain => "chain",
            Dim::Origin => "origin",
            Dim::Task => "task",
            Dim::Trigger => "trigger",
            Dim::Activity => "activity",
            Dim::Model => "model",
            Dim::Turn => "turn",
            Dim::Component => "component",
            Dim::Cause => "miss",
            Dim::Kind => "kind",
            Dim::Tool => "tool",
            Dim::Target => "target",
        }
    }

    pub fn parse(s: &str) -> Option<Dim> {
        Some(match s {
            "agent" => Dim::Agent,
            "project" => Dim::Project,
            "session" => Dim::Session,
            "chain" => Dim::Chain,
            "origin" => Dim::Origin,
            "task" => Dim::Task,
            "trigger" => Dim::Trigger,
            "activity" => Dim::Activity,
            "model" => Dim::Model,
            "turn" => Dim::Turn,
            "component" => Dim::Component,
            "cause" => Dim::Cause,
            "kind" => Dim::Kind,
            "tool" => Dim::Tool,
            "target" => Dim::Target,
            _ => return None,
        })
    }

    /// What the frame of this dimension is made of; `None` leaves the frame out of the stack.
    fn part<'a>(self, f: &Fact<'a>) -> Option<Part<'a>> {
        use Name::Text;
        let (name, tint) = match self {
            Dim::Agent => (Text(f.agent.name()), Tint::Structure),
            Dim::Project => (Text(Some(f.project).filter(|p| !p.is_empty())?), Tint::Structure),
            Dim::Session => (Text(f.session), Tint::Structure),
            Dim::Chain => (Text(f.chain), Tint::Structure),
            Dim::Origin => (Text(f.origin), Tint::Structure),
            Dim::Task => (Text(f.task), Tint::Structure),
            Dim::Trigger => (Text(f.trigger.name()), Tint::Structure),
            Dim::Activity => (Text(f.activity), Tint::Structure),
            Dim::Model => (Text(f.model), Tint::Structure),
            Dim::Turn => (
                match f.turn {
                    Some(0) | None if matches!(f.kind, crate::model::BlockKind::Tools | crate::model::BlockKind::System) => Text("setup"),
                    Some(t) => Name::Turn(t),
                    None => return None,
                },
                Tint::Structure,
            ),
            Dim::Component => (
                Text(f.component.name()),
                match f.component {
                    Component::Read => Tint::Read,
                    Component::Write => Tint::Write,
                    Component::Rewrite => Tint::Miss,
                    Component::Uncached => Tint::Uncached,
                    Component::Output => Tint::Output,
                },
            ),
            Dim::Cause => (Name::Miss(f.cause?.name()), Tint::Miss),
            Dim::Kind => (Text(f.kind.name()), Tint::Content),
            Dim::Tool => (Text(f.tool?), Tint::Content),
            Dim::Target => (Text(f.target?), Tint::Content),
        };
        Some(Part { name, tint, dim: self.name() })
    }

    /// Frame for this dimension; `None` leaves the frame out of the stack.
    fn frame(self, f: &Fact) -> Option<Frame> {
        self.part(f).map(|part| part.frame())
    }
}

/// Spend of whole requests: how many, their tokens and their cost.
#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Spend {
    pub requests: u64,
    pub tokens: f64,
    pub usd: f64,
}

impl Spend {
    pub fn add(&mut self, o: Spend) {
        self.requests += o.requests;
        self.tokens += o.tokens;
        self.usd += o.usd;
    }
}

/// Spend of the requests with one trigger, and the prompt tokens they read.
#[derive(Clone, Copy, Debug, Default)]
pub struct TriggerSpend {
    pub spend: Spend,
    pub prompt_tokens: f64,
}

impl TriggerSpend {
    pub fn add(&mut self, o: TriggerSpend) {
        self.spend.add(o.spend);
        self.prompt_tokens += o.prompt_tokens;
    }

    /// The mean prompt of the requests.
    pub fn avg_prompt(&self) -> f64 {
        self.prompt_tokens / self.spend.requests.max(1) as f64
    }
}

/// Spend by the kind of work the requests were part of, by what the work was, and by what
/// made the agent send them.
#[derive(Clone, Debug, Default)]
pub struct Work {
    pub by_origin: HashMap<String, Spend>,
    /// Task, then origin.
    pub by_task: HashMap<String, HashMap<String, Spend>>,
    pub by_trigger: HashMap<Trigger, TriggerSpend>,
    pub by_activity: HashMap<&'static str, TriggerSpend>,
}

impl Work {
    pub fn add(&mut self, r: &RequestRecord) {
        let s = Spend { requests: 1, tokens: (r.usage.prompt() + r.usage.output) as f64, usd: r.price.map_or(0.0, |p| p.cost(&r.usage)) };
        add_spend(&mut self.by_origin, r.origin, s);
        if !self.by_task.contains_key(r.task) {
            self.by_task.insert(r.task.to_string(), HashMap::new());
        }
        add_spend(self.by_task.get_mut(r.task).expect("inserted above"), r.origin, s);
        let t = TriggerSpend { spend: s, prompt_tokens: r.usage.prompt() as f64 };
        self.by_trigger.entry(r.trigger).or_default().add(t);
        self.by_activity.entry(r.activity).or_default().add(t);
    }

    pub fn merge(&mut self, o: Work) {
        for (origin, s) in o.by_origin {
            self.by_origin.entry(origin).or_default().add(s);
        }
        for (task, origins) in o.by_task {
            let t = self.by_task.entry(task).or_default();
            for (origin, s) in origins {
                t.entry(origin).or_default().add(s);
            }
        }
        for (trigger, s) in o.by_trigger {
            self.by_trigger.entry(trigger).or_default().add(s);
        }
        for (activity, s) in o.by_activity {
            self.by_activity.entry(activity).or_default().add(s);
        }
    }

    /// Activities, most expensive first.
    pub fn activities(&self) -> Vec<(&'static str, TriggerSpend)> {
        let mut rows: Vec<(&'static str, TriggerSpend)> = self.by_activity.iter().map(|(a, s)| (*a, *s)).collect();
        rows.sort_by(|a, b| b.1.spend.usd.total_cmp(&a.1.spend.usd).then(b.1.spend.tokens.total_cmp(&a.1.spend.tokens)).then(a.0.cmp(b.0)));
        rows
    }

    /// Triggers, most expensive first.
    pub fn triggers(&self) -> Vec<(Trigger, TriggerSpend)> {
        let mut rows: Vec<(Trigger, TriggerSpend)> = self.by_trigger.iter().map(|(t, s)| (*t, *s)).collect();
        rows.sort_by(|a, b| b.1.spend.usd.total_cmp(&a.1.spend.usd).then(b.1.spend.tokens.total_cmp(&a.1.spend.tokens)).then(a.0.cmp(&b.0)));
        rows
    }

    /// Origins, most expensive first.
    pub fn origins(&self) -> Vec<(&str, Spend)> {
        let mut rows: Vec<(&str, Spend)> = self.by_origin.iter().map(|(o, s)| (o.as_str(), *s)).collect();
        rows.sort_by(|a, b| b.1.usd.total_cmp(&a.1.usd).then(b.1.tokens.total_cmp(&a.1.tokens)).then(a.0.cmp(b.0)));
        rows
    }

    /// Tasks, most expensive first, each with the origin most of its spend came from.
    pub fn tasks(&self) -> Vec<(&str, &str, Spend)> {
        let mut rows: Vec<(&str, &str, Spend)> = self
            .by_task
            .iter()
            .map(|(task, origins)| {
                let mut total = Spend::default();
                origins.values().for_each(|s| total.add(*s));
                let main = origins.iter().max_by(|a, b| a.1.usd.total_cmp(&b.1.usd).then(a.1.tokens.total_cmp(&b.1.tokens)).then(b.0.cmp(a.0)));
                (task.as_str(), main.map_or("", |(o, _)| o.as_str()), total)
            })
            .collect();
        rows.sort_by(|a, b| b.2.usd.total_cmp(&a.2.usd).then(b.2.tokens.total_cmp(&a.2.tokens)).then(a.0.cmp(b.0)));
        rows
    }
}

fn add_spend(map: &mut HashMap<String, Spend>, key: &str, s: Spend) {
    match map.get_mut(key) {
        Some(x) => x.add(s),
        None => {
            map.insert(key.to_string(), s);
        }
    }
}

#[derive(Clone, Debug, Default)]
pub struct ModelTotals {
    pub requests: u64,
    pub with_prompt: u64,
    pub priced: bool,
    pub by_component: [Values; 5],
    /// Requests whose log gives no usage (cost-attribution, Requests without usage).
    pub without_usage: u64,
}

impl ModelTotals {
    /// Every request of the row has no usage, so its components and total are not known.
    pub fn no_usage(&self) -> bool {
        self.requests > 0 && self.without_usage == self.requests
    }

    /// What the model's requests cost, over the components.
    pub fn usd(&self) -> f64 {
        self.by_component.iter().map(|v| v.usd).sum()
    }

    /// The model's tokens, over the components.
    pub fn tokens(&self) -> f64 {
        self.by_component.iter().map(|v| v.tokens).sum()
    }
}

#[derive(Clone, Debug, Default)]
struct SessionTotals {
    ours: f64,
    reported: Option<f64>,
    /// Some request of the session has no usage, so tokprof has no figure of its own for it.
    no_usage: bool,
    /// The first and the last request of the session, in every chain and file.
    span: Option<(i64, i64)>,
    /// The clients of its requests, in every chain and file.
    clients: BTreeSet<String>,
}

fn union(a: Option<(i64, i64)>, b: Option<(i64, i64)>) -> Option<(i64, i64)> {
    match (a, b) {
        (Some(a), Some(b)) => Some((a.0.min(b.0), a.1.max(b.1))),
        (a, b) => a.or(b),
    }
}

/// Simulated input cost of the Claude requests under each TTL policy.
#[derive(Clone, Debug, Default)]
pub struct WhatIf {
    pub actual: [f64; 2],
    /// By chain bucket, then policy: bucket 0 = main conversation, 1 = everything else; policy 0 = 5m, 1 = 1h.
    pub simulated: [[f64; 2]; 2],
    pub requests: [u64; 2],
}

/// Spend by model and cost component, and per session for the reconciliation with the agents'
/// own cost counters.
#[derive(Default)]
pub struct ModelSpend {
    pub models: BTreeMap<(AgentId, String), ModelTotals>,
    /// Keyed by short session id (so `fact()` looks up by `&str` without allocating a `String`
    /// or cloning `AgentId`), with one entry per agent sharing that short id (almost always 1).
    sessions: HashMap<String, Vec<(AgentId, SessionTotals)>>,
}

impl ModelSpend {
    fn model_mut(&mut self, agent: &AgentId, model: &str) -> &mut ModelTotals {
        if self.models.len() <= 24 {
            // Avoid allocating `model.to_string()` and cloning `AgentId` on every fact/request.
            let found = self.models.iter_mut().find(|((a, m), _)| a == agent && m == model).map(|(_, v)| v as *mut ModelTotals);
            if let Some(ptr) = found {
                // SAFETY: `ptr` borrows `self.models` exclusively and we return immediately.
                return unsafe { &mut *ptr };
            }
        }
        self.models.entry((agent.clone(), model.to_string())).or_default()
    }

    fn session_mut(&mut self, agent: &AgentId, short_id: &str) -> &mut SessionTotals {
        if !self.sessions.contains_key(short_id) {
            self.sessions.insert(short_id.to_string(), Vec::new());
        }
        let entries = self.sessions.get_mut(short_id).expect("inserted above");
        if let Some(pos) = entries.iter().position(|(a, _)| a == agent) {
            return &mut entries[pos].1;
        }
        entries.push((agent.clone(), SessionTotals::default()));
        &mut entries.last_mut().expect("pushed above").1
    }

    /// The models, most expensive first, as the summary's table lists them; the rows without
    /// usage last.
    pub fn by_cost(&self) -> Vec<(&(AgentId, String), &ModelTotals)> {
        let mut models: Vec<_> = self.models.iter().collect();
        models.sort_by(|a, b| a.1.no_usage().cmp(&b.1.no_usage()).then(b.1.usd().total_cmp(&a.1.usd())).then(a.0.cmp(b.0)));
        models
    }

    /// What the priced models cost, summed in the order of `by_cost`: the summary's `Total
    /// priced`.
    pub fn priced_usd(&self) -> f64 {
        self.by_cost().iter().filter(|(_, m)| m.priced).map(|(_, m)| m.usd()).fold(0.0, |a, b| a + b)
    }

    pub fn merge(&mut self, o: ModelSpend) {
        for (k, v) in o.models {
            let m = self.models.entry(k).or_default();
            m.requests += v.requests;
            m.with_prompt += v.with_prompt;
            m.without_usage += v.without_usage;
            m.priced |= v.priced;
            for (a, b) in m.by_component.iter_mut().zip(v.by_component) {
                a.add(b);
            }
        }
        for (short_id, entries) in o.sessions {
            let dst_entries = self.sessions.entry(short_id).or_default();
            for (agent, v) in entries {
                if let Some((_, s)) = dst_entries.iter_mut().find(|(a, _)| *a == agent) {
                    s.ours += v.ours;
                    s.reported = max_opt(s.reported, v.reported);
                    s.no_usage |= v.no_usage;
                    s.span = union(s.span, v.span);
                    s.clients.extend(v.clients);
                } else {
                    dst_entries.push((agent, v));
                }
            }
        }
    }
}

impl Sink for ModelSpend {
    fn session(&mut self, s: &Session) {
        // Keyed by the short id that facts carry; subagent files share their parent's id.
        let e = self.session_mut(&s.agent, s.short_id());
        e.reported = max_opt(e.reported, s.reported_usd);
        e.no_usage |= s.chains.iter().flat_map(|c| &c.requests).any(|r| r.no_usage);
        let times = s.chains.iter().flat_map(|c| &c.requests).map(|r| r.ts_ms);
        let span = times.clone().min().zip(times.max());
        e.span = union(e.span, span);
        // Only requests with usage, the ones the analysis reports: a request record without a
        // response has no client.
        for r in s.chains.iter().flat_map(|c| &c.requests).filter(|r| r.answered()) {
            if !e.clients.contains(r.client_name()) {
                e.clients.insert(r.client_name().to_string());
            }
        }
    }

    fn request(&mut self, r: &RequestRecord) {
        let m = self.model_mut(r.agent, r.model);
        m.requests += 1;
        m.with_prompt += r.composition as u64;
        m.without_usage += u64::from(r.no_usage);
        m.priced |= r.price.is_some();
    }

    fn miss(&mut self, _: MissEvent) {}

    fn fact(&mut self, f: &Fact) {
        let values = Values { tokens: f.tokens, usd: f.usd.unwrap_or(0.0), avoidable: f.avoidable_usd };
        let comp = match f.component {
            Component::Read => 0,
            Component::Write => 1,
            Component::Rewrite => 2,
            Component::Uncached => 3,
            Component::Output => 4,
        };
        self.model_mut(f.agent, f.model).by_component[comp].add(values);
        if let Some(usd) = f.usd {
            self.session_mut(f.agent, f.session).ours += usd;
        }
    }
}

impl Sink for Work {
    fn session(&mut self, _: &Session) {}

    fn request(&mut self, r: &RequestRecord) {
        self.add(r);
    }

    fn miss(&mut self, _: MissEvent) {}

    fn fact(&mut self, _: &Fact) {}
}

impl WhatIf {
    pub fn merge(&mut self, o: WhatIf) {
        for i in 0..2 {
            self.actual[i] += o.actual[i];
            self.requests[i] += o.requests[i];
            for p in 0..2 {
                self.simulated[i][p] += o.simulated[i][p];
            }
        }
    }
}

impl Sink for WhatIf {
    fn session(&mut self, _: &Session) {}

    fn request(&mut self, r: &RequestRecord) {
        // The replay needs an API with a short and a long cache lifetime to choose between.
        let Some((short, Some(long))) = r.api.rules().map(|c| (c.short, c.long)) else { return };
        let (Some(p), false) = (r.price, r.advisor) else { return };
        let u = &r.usage;
        let bucket = (r.chain_kind != ChainKind::Main) as usize;
        let t = u.prompt() as f64;
        self.requests[bucket] += 1;
        self.actual[bucket] += p.cost(&Usage { output: 0, ..*u });
        for (policy, (ttl_s, write)) in [(short.0 as f64 / 1000.0, p.write_short), (long.0 as f64 / 1000.0, p.write_long)].into_iter().enumerate() {
            let cost = match (r.prev_prompt, r.gap_s) {
                (Some(prev), Some(gap)) if gap <= ttl_s => {
                    let kept = (prev as f64).min(t);
                    kept * p.read + (t - kept) * write
                }
                _ => t * write,
            };
            self.simulated[bucket][policy] += cost / 1e6;
        }
    }

    fn miss(&mut self, _: MissEvent) {}

    fn fact(&mut self, _: &Fact) {}
}

/// The stacks of a profile: what each stack of the chosen dimensions spent, and for JFR the same
/// per thread and minute.
#[derive(Default)]
pub struct Profile {
    pub stack: Option<Vec<Dim>>,
    pub components: Option<Vec<Component>>,
    pub stacks: Stacks,
    /// For JFR output: the dimensions that name a thread. Facts then go to `timed`, by thread
    /// and by the minute their content entered the context.
    pub threads: Option<Vec<Dim>>,
    pub timed: TimedStacks,
}

impl Profile {
    pub fn merge(&mut self, o: Profile) {
        for (k, v) in o.stacks {
            self.stacks.add(k, v);
        }
        for (k, v) in o.timed {
            self.timed.entry(k).or_default().add(v);
        }
    }
}

impl Sink for Profile {
    fn session(&mut self, _: &Session) {}

    fn request(&mut self, _: &RequestRecord) {}

    fn miss(&mut self, _: MissEvent) {}

    fn fact(&mut self, f: &Fact) {
        let Some(stack) = &self.stack else { return };
        if self.components.as_ref().is_some_and(|cs| !cs.contains(&f.component)) {
            return;
        }
        let values = Values { tokens: f.tokens, usd: f.usd.unwrap_or(0.0), avoidable: f.avoidable_usd };
        if let Some(threads) = &self.threads {
            let thread: Vec<String> = threads.iter().filter_map(|d| d.frame(f)).map(|fr| fr.name).collect();
            let key: Vec<Frame> = stack.iter().filter(|d| !threads.contains(d)).filter_map(|d| d.frame(f)).collect();
            let minute = f.ts_ms.div_euclid(60_000) * 60_000;
            self.timed.entry((thread.join(" "), key, minute)).or_default().add(values);
            return;
        }
        // What the frames are made of, on this thread's stack: the frames are built only for a
        // stack that is new. A stack that names more dimensions than there are is built whole.
        let mut parts = [Part { name: Name::Text(""), tint: Tint::Structure, dim: "" }; Dim::COUNT];
        let mut len = 0;
        for part in stack.iter().filter_map(|d| d.part(f)) {
            let Some(slot) = parts.get_mut(len) else {
                return self.stacks.add(stack.iter().filter_map(|d| d.frame(f)).collect(), values);
            };
            *slot = part;
            len += 1;
        }
        self.stacks.add_parts(&parts[..len], values);
    }
}

/// The spend of one client of one agent: its requests, their cost and tokens, and the main
/// sessions they belong to, by short id.
#[derive(Clone, Debug, Default)]
pub struct ClientTotals {
    pub spend: Spend,
    pub sessions: HashSet<String>,
}

/// Spend by agent and client, the program that ran the agent (see `Request::client_name`).
#[derive(Clone, Debug, Default)]
pub struct ClientSpend {
    pub rows: BTreeMap<(AgentId, String), ClientTotals>,
    /// The short id of the session being read; subagent logs carry their main session's.
    session: String,
}

impl ClientSpend {
    pub fn merge(&mut self, o: ClientSpend) {
        for (k, v) in o.rows {
            let row = self.rows.entry(k).or_default();
            row.spend.add(v.spend);
            row.sessions.extend(v.sessions);
        }
    }
}

impl Sink for ClientSpend {
    fn session(&mut self, s: &Session) {
        self.session = s.short_id().to_string();
    }

    fn request(&mut self, r: &RequestRecord) {
        let spend = Spend { requests: 1, tokens: (r.usage.prompt() + r.usage.output) as f64, usd: r.price.map_or(0.0, |p| p.cost(&r.usage)) };
        let row = if self.rows.len() <= 16
            && let Some(ptr) = self.rows.iter_mut().find(|((a, c), _)| a == r.agent && c == r.client).map(|(_, v)| v as *mut ClientTotals)
        {
            // SAFETY: `ptr` borrows `self.rows` exclusively for this statement.
            unsafe { &mut *ptr }
        } else {
            self.rows.entry((r.agent.clone(), r.client.to_string())).or_default()
        };
        row.spend.add(spend);
        if !row.sessions.contains(&self.session) {
            row.sessions.insert(self.session.clone());
        }
    }

    fn miss(&mut self, _: MissEvent) {}

    fn fact(&mut self, _: &Fact) {}
}

/// Everything the reports and the profile writers show, gathered in one pass.
#[derive(Default)]
pub struct Collector {
    pub profile: Profile,
    pub spend: ModelSpend,
    pub misses: Vec<MissEvent>,
    pub whatif: WhatIf,
    pub work: Work,
    pub tools: ToolTable,
    pub setup: SetupSpend,
    pub clients: ClientSpend,
}

impl Collector {
    pub fn new(stack: Option<Vec<Dim>>, components: Option<Vec<Component>>) -> Collector {
        Collector { profile: Profile { stack, components, ..Profile::default() }, ..Collector::default() }
    }

    /// The premium of the misses the cause table lists, expected rebuilds left out: the
    /// summary's `avoidable on cache misses`.
    pub fn avoidable_usd(&self) -> f64 {
        self.misses.iter().filter(|m| !m.cause.expected()).filter_map(|m| m.premium_usd).sum()
    }

    pub fn merge(&mut self, o: Collector) {
        self.profile.merge(o.profile);
        self.spend.merge(o.spend);
        self.misses.extend(o.misses);
        self.whatif.merge(o.whatif);
        self.work.merge(o.work);
        self.tools.merge(o.tools);
        self.setup.merge(o.setup);
        self.clients.merge(o.clients);
    }
}

impl Sink for Collector {
    fn session(&mut self, s: &Session) {
        self.spend.session(s);
        self.clients.session(s);
        self.tools.session(s);
    }

    fn request(&mut self, r: &RequestRecord) {
        self.spend.request(r);
        self.work.request(r);
        self.whatif.request(r);
        self.clients.request(r);
        self.tools.request(r);
    }

    fn miss(&mut self, miss: MissEvent) {
        self.misses.miss(miss);
    }

    fn fact(&mut self, f: &Fact) {
        self.spend.fact(f);
        self.profile.fact(f);
        self.tools.fact(f);
        self.setup.add(f);
    }

    fn block_entered(&mut self, b: &BlockEntry) {
        self.tools.block_entered(b);
    }

    fn platform_call(&mut self, s: &Session, b: usize) {
        self.tools.platform_call(s, b);
    }

    fn tool_share(&mut self, t: &ToolShare) {
        self.tools.tool_share(t);
    }
}

fn max_opt(a: Option<f64>, b: Option<f64>) -> Option<f64> {
    match (a, b) {
        (Some(x), Some(y)) => Some(x.max(y)),
        (x, None) => x,
        (None, y) => y,
    }
}

/// What an agent's own cost counter says against tokprof, for the sessions it counted.
#[derive(Clone, Debug, PartialEq)]
pub struct Reconciliation {
    pub agent: AgentId,
    /// How many sessions the counter covers.
    pub sessions: usize,
    pub reported_usd: f64,
    pub ours_usd: f64,
    /// The sessions' requests have no usage, so `ours_usd` says nothing (cost-attribution, Own
    /// cost without usage).
    pub no_usage: bool,
}

impl ModelSpend {
    /// One reconciliation per agent that reports its own cost, by agent. With a time window or a
    /// client filter, only the sessions whose every request it keeps count, since an agent's
    /// counter covers a session's whole life.
    pub fn reconciliation(&self, window: &Filter) -> Vec<Reconciliation> {
        let windowed = window.since_ms.is_some() || window.until_ms.is_some();
        let in_time = |s: &SessionTotals| !windowed || s.span.is_some_and(|(first, last)| window.accepts(first) && window.accepts(last));
        let inside = |s: &SessionTotals| in_time(s) && s.clients.iter().all(|c| window.keeps_client(c));
        let mut by_agent: BTreeMap<(&AgentId, bool), (f64, f64, usize)> = BTreeMap::new();
        for (agent, s) in self.sessions.values().flat_map(|v| v.iter()).filter(|(_, s)| inside(s)) {
            if let Some(r) = s.reported {
                let e = by_agent.entry((agent, s.no_usage)).or_default();
                *e = (e.0 + s.ours, e.1 + r, e.2 + 1);
            }
        }
        by_agent
            .into_iter()
            .map(|((agent, no_usage), (ours_usd, reported_usd, sessions))| Reconciliation { agent: agent.clone(), sessions, reported_usd, ours_usd, no_usage })
            .collect()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_pair_of_sinks_gets_everything_both_would() {
        use crate::model::{Chain, Request};
        let mut s = Session::new(crate::testing::claude(), "s".into());
        let request =
            Request { ts_ms: 1, model: "claude-opus-5-5".into(), usage: Usage { cache_read: 1_000, output: 10, ..Usage::default() }, ..Request::default() };
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests: vec![request] });
        let pricing = crate::pricing::Pricing::defaults();
        let mut pair = (ModelSpend::default(), Work::default());
        crate::analysis::analyze(&s, &pricing, &Filter::default(), &mut pair);
        let mut whole = Collector::new(None, None);
        crate::analysis::analyze(&s, &pricing, &Filter::default(), &mut whole);
        assert_eq!(pair.0.models.len(), whole.spend.models.len());
        assert_eq!(pair.1.origins().len(), whole.work.origins().len());
    }

    /// A Claude Code session with one request per client given, a minute apart, each reading
    /// `read` tokens from the cache.
    fn session_of_clients(id: &str, clients: &[Option<&str>], read: u64, reported: Option<f64>) -> Session {
        use crate::model::{Chain, Request};
        let mut s = Session::new(crate::testing::claude(), id.into());
        s.reported_usd = reported;
        let requests = clients
            .iter()
            .enumerate()
            .map(|(i, c)| Request {
                ts_ms: 60_000 * i as i64,
                api: crate::api::ApiId::Anthropic,
                model: "claude-opus-5-5".into(),
                usage: Usage { cache_read: read, output: 10, ..Usage::default() },
                client: c.map(Into::into),
                ..Request::default()
            })
            .collect();
        s.chains.push(Chain { name: "main".into(), kind: ChainKind::Main, requests });
        s
    }

    fn collect(sessions: &[Session], filter: &Filter) -> Collector {
        let pricing = crate::pricing::Pricing::defaults();
        let mut c = Collector::new(None, None);
        for s in sessions {
            crate::analysis::analyze(s, &pricing, filter, &mut c);
        }
        c
    }

    #[test]
    fn spend_by_client_counts_requests_sessions_and_cost() {
        let sessions = [
            session_of_clients("s1", &[Some("cli"), Some("sdk-ts"), Some("sdk-ts")], 1_000_000, None),
            session_of_clients("s2", &[Some("sdk-ts")], 1_000_000, None),
            session_of_clients("s3", &[None], 1_000_000, None),
        ];
        let c = collect(&sessions, &Filter::default());
        let row = |client: &str| c.clients.rows.get(&(crate::testing::claude(), client.to_string())).unwrap();
        // A session in two clients counts in both rows, each request in one.
        assert_eq!((row("sdk-ts").spend.requests, row("sdk-ts").sessions.len()), (3, 2));
        assert_eq!((row("cli").spend.requests, row("cli").sessions.len()), (1, 1));
        // Requests without a client form their own row.
        assert_eq!(row("unknown").spend.requests, 1);
        // The rows add up to the priced spend.
        let rows: f64 = c.clients.rows.values().map(|r| r.spend.usd).sum();
        let priced: f64 = c.spend.models.values().flat_map(|m| m.by_component.iter()).map(|v| v.usd).sum();
        assert!((rows - priced).abs() < 1e-9, "{rows} vs {priced}");
    }

    #[test]
    fn a_client_filter_leaves_mixed_sessions_out_of_the_reconciliation() {
        let sessions =
            [session_of_clients("s1", &[Some("cli"), Some("sdk-ts")], 1_000, Some(1.0)), session_of_clients("s2", &[Some("sdk-ts")], 1_000, Some(2.0))];
        let all = collect(&sessions, &Filter::default());
        assert_eq!(all.spend.reconciliation(&Filter::default())[0].sessions, 2);
        let sdk = Filter { client: Some("sdk-ts".into()), ..Filter::default() };
        let c = collect(&sessions, &sdk);
        let r = &c.spend.reconciliation(&sdk)[0];
        assert_eq!((r.sessions, r.reported_usd), (1, 2.0), "only the session whose every request is sdk-ts");
    }

    #[test]
    fn a_task_shows_the_origin_most_of_its_spend_came_from() {
        let price = crate::pricing::Pricing::defaults().get("claude-opus-5-5", 0, 1);
        let mut w = Work::default();
        for (origin, task, read) in [("prompt", "Fix the parser", 1_000), ("skill:code-review", "Fix the parser", 5_000), ("agent:Explore", "Scan docs", 2_000)]
        {
            w.add(&RequestRecord {
                no_usage: false,
                agent: &crate::testing::claude(),
                ts_ms: 0,
                chain: "main",
                chain_index: 0,
                api: crate::api::ApiId::Anthropic,
                chain_kind: ChainKind::Main,
                advisor: false,
                origin,
                trigger: crate::trigger::Trigger::Prompt,
                activity: "prompt",
                task,
                model: "claude-opus-5-5",
                price,
                usage: Usage { cache_read: read, ..Usage::default() },
                gap_s: None,
                prev_prompt: None,
                composition: true,
                client: "unknown",
                effort: None,
                version: None,
            });
        }
        let tasks = w.tasks();
        assert_eq!((tasks[0].0, tasks[0].1, tasks[0].2.requests), ("Fix the parser", "skill:code-review", 2));
        assert_eq!(w.origins().iter().map(|(o, _)| *o).collect::<Vec<_>>(), ["skill:code-review", "agent:Explore", "prompt"]);
        assert_eq!(dims("origin, task"), [Dim::Origin, Dim::Task]);
    }

    /// The stacks as lines `frame;frame tokens usd avoidable`, each frame with its tint and
    /// dimension, sorted.
    fn lines(stacks: &Stacks) -> Vec<String> {
        let frame = |f: &Frame| format!("{}|{:?}|{}", f.name, f.tint, f.dim);
        let mut lines: Vec<String> = stacks
            .iter()
            .map(|(stack, v)| format!("{} {} {} {}", stack.iter().map(frame).collect::<Vec<_>>().join(";"), v.tokens, v.usd, v.avoidable))
            .collect();
        lines.sort();
        lines
    }

    #[test]
    fn a_share_is_added_to_the_stack_of_its_frames_whether_they_are_built_or_not() {
        use crate::analysis::cache::Cause;
        use crate::model::{BlockKind, Class};
        let agent = crate::testing::claude();
        let fact = |project: &'static str, turn, component, cause, kind, tool, target, tokens| Fact {
            agent: &agent,
            project,
            session: "ab12cd34",
            chain: "subagent: look; then\nfix",
            chain_kind: ChainKind::Subagent,
            origin: "prompt",
            trigger: Trigger::Prompt,
            activity: "edit",
            task: "Fix the parser",
            model: "claude-opus-5-5",
            turn,
            component,
            cause,
            kind,
            tool,
            target,
            class: Class::None,
            tokens,
            usd: Some(tokens / 1e6),
            avoidable_usd: tokens / 4e6,
            ts_ms: 90_000,
        };
        let facts = [
            fact("~/p", Some(3), Component::Read, None, BlockKind::ToolResult, Some("Bash"), Some("git status; git diff"), 1.0),
            // The same stack again, and one whose target differs only where a frame has a space.
            fact("~/p", Some(3), Component::Read, None, BlockKind::ToolResult, Some("Bash"), Some("git status; git diff"), 2.0),
            fact("~/p", Some(3), Component::Read, None, BlockKind::ToolResult, Some("Bash"), Some("git status\n git diff"), 4.0),
            fact("~/p", Some(3), Component::Read, None, BlockKind::ToolResult, Some("Bash"), Some("git status  git diff"), 8.0),
            fact("~/p", Some(3), Component::Read, None, BlockKind::ToolResult, Some("Bash"), Some("git status, git diff"), 16.0),
            // A tool without a target, and a target that reads as the tool of another.
            fact("~/p", Some(3), Component::Write, None, BlockKind::ToolUse, Some("Read"), None, 32.0),
            fact("~/p", Some(3), Component::Write, None, BlockKind::ToolUse, None, Some("Read"), 64.0),
            // Setup, turn 0, no turn, a long turn number, a miss, and no project.
            fact("~/p", Some(0), Component::Read, None, BlockKind::System, None, None, 128.0),
            fact("~/p", None, Component::Read, None, BlockKind::Tools, None, None, 256.0),
            fact("~/p", Some(0), Component::Uncached, None, BlockKind::Prompt, None, None, 512.0),
            fact("~/p", None, Component::Output, None, BlockKind::Text, None, None, 1024.0),
            fact("~/p", Some(u32::MAX), Component::Output, None, BlockKind::Thinking, None, None, 2048.0),
            fact("~/p", Some(12), Component::Rewrite, Some(Cause::IdleTtl), BlockKind::Prompt, None, None, 4096.0),
            fact("~/p", Some(12), Component::Rewrite, Some(Cause::Unknown), BlockKind::Prompt, None, None, 8192.0),
            fact("", Some(12), Component::Rewrite, Some(Cause::Unknown), BlockKind::Prompt, None, None, 16384.0),
        ];
        // The default stack, every dimension, ones that leave frames out, and more dimensions
        // than there are.
        for list in [DEFAULT_STACK, Dim::NAMES, "tool,target", "cause,turn,project", &[Dim::NAMES, DEFAULT_STACK].join(",")] {
            let stack = dims(list);
            let mut profile = Profile { stack: Some(stack.clone()), ..Profile::default() };
            let mut built = Stacks::new();
            for f in &facts {
                profile.fact(f);
                let values = Values { tokens: f.tokens, usd: f.usd.unwrap_or(0.0), avoidable: f.avoidable_usd };
                built.add(stack.iter().filter_map(|d| d.frame(f)).collect(), values);
            }
            assert_eq!(lines(&profile.stacks), lines(&built), "{list}");
            // Merged into an empty profile and into itself, the stacks stay and their values double.
            let mut merged = Profile::default();
            merged.merge(Profile { stacks: profile.stacks.clone(), ..Profile::default() });
            assert_eq!(lines(&merged.stacks), lines(&built), "{list}");
            merged.merge(Profile { stacks: profile.stacks.clone(), ..Profile::default() });
            assert_eq!(merged.stacks.len(), built.len(), "{list}");
            assert!(merged.stacks.iter().zip(built.iter()).all(|((a, x), (b, y))| a == b && x.tokens == 2.0 * y.tokens), "{list}");
        }
        let stacks = |list: &str| {
            let mut profile = Profile { stack: Some(dims(list)), ..Profile::default() };
            facts.iter().for_each(|f| profile.fact(f));
            lines(&profile.stacks)
        };
        // `;` and a line break are spaces in a frame, so three targets are one stack.
        let targets = stacks("target");
        assert!(
            targets[2].starts_with("git status  git diff|Content|target 15 ") && targets[3].starts_with("git status, git diff|Content|target 16 "),
            "{targets:?}"
        );
        // The frame of each stack of one dimension; the stack without a frame comes first.
        let names = |list: &str| stacks(list).iter().map(|l| l.split('|').next().unwrap().to_string()).collect::<Vec<_>>();
        assert_eq!(names("chain"), ["subagent: look  then fix"]);
        assert!(names("turn")[0].starts_with(' '), "a text without a turn has no turn frame");
        assert_eq!(names("turn")[1..], ["setup", "turn 0", "turn 12", "turn 3", "turn 4294967295"]);
        assert_eq!(names("cause")[1..], ["miss: idle > TTL", "miss: unknown (server side?)"]);
    }
}
