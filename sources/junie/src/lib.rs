//! The session logs of Junie CLI: `<session id>/events.jsonl` in `$JUNIE_HOME/sessions`, by
//! default `~/.junie/sessions`. Each LLM call logs `LlmResponseMetadataEvent` with its per-call
//! tokens and reported USD cost; `ContextWindowReportEvent` reports the context window limit and
//! prompt breakdown; `summary.json`, `session_metadata.json` and `settings.json` beside the log
//! supply the session id, project folder, title and initial effort.

mod decoder;

use std::fs::Metadata;
use std::io::BufRead;
use std::ops::ControlFlow;
use std::path::{Path, PathBuf};

use anyhow::Result;
use foldhash::{HashSet, HashSetExt};
use tokprof_core::labels::display_path;
use tokprof_core::model::Session;
use tokprof_core::source::{
    Activity, AgentId, AgentInfo, Capabilities, Claim, Decoder, Detail, Harness, Head, Locator, LogSource, OwnCost, PublicNames, ReadOn, Records, SessionRef,
    Touched,
};
use tokprof_logio::file_times;
use tokprof_logio::json::{self, Arena, Json, str_at};

pub use decoder::model_name;
use decoder::{KNOWN_TOP_KINDS, Parser, Sidecars, leading_kind_bytes};

/// The normalized tool names emitted by the Junie source.
const TOOLS: &[&str] = &["open", "edit", "create", "delete", "bash", "search", "skill", "ask_user", "spawn_subagent", "tool"];

/// Built-in slash commands that ship with Junie CLI.
const COMMANDS: &[&str] = &[
    "account",
    "agent-mode",
    "balance",
    "branch",
    "brave",
    "commands",
    "compact",
    "compress",
    "context",
    "continue",
    "copy",
    "cost",
    "credits",
    "debug",
    "demo",
    "effort",
    "export-logs",
    "extensions",
    "feedback",
    "goal",
    "history",
    "ide",
    "import",
    "install-github-action",
    "link",
    "local",
    "logs",
    "mcp",
    "mic",
    "model",
    "new",
    "plan",
    "pr",
    "project-onboarding",
    "promo",
    "pull-request",
    "quit",
    "quota",
    "record",
    "remote",
    "rename",
    "restart",
    "review",
    "sandbox",
    "settings",
    "skills",
    "stats",
    "teleport",
    "theme",
    "themes",
    "title",
    "update",
    "usage",
    "voice",
    "worktree",
];

const LOG: &str = "events.jsonl";
const SUMMARY: &str = "summary.json";
const METADATA: &str = "session_metadata.json";
const SETTINGS: &str = "settings.json";

pub struct Junie {
    /// The folder of the session folders (`$JUNIE_HOME/sessions`).
    root: PathBuf,
    home: PathBuf,
    agent: AgentId,
}

impl Junie {
    /// The logs under `$JUNIE_HOME/sessions`, by default `~/.junie/sessions`.
    pub fn from_env(home: &Path) -> Junie {
        let dir = std::env::var_os("JUNIE_HOME").filter(|v| !v.is_empty()).map_or_else(|| home.join(".junie"), PathBuf::from);
        Junie::at(dir.join("sessions"), home.to_path_buf())
    }

    /// The logs of the session folders in `root`, with `home` as the home directory.
    pub fn at(root: PathBuf, home: PathBuf) -> Junie {
        Junie { root, home, agent: Junie::agent() }
    }

    pub fn agent() -> AgentId {
        AgentId::new(AgentInfo {
            name: "junie".to_string(),
            title: "Junie".to_string(),
            // `session-YYMMDD-HHMMSS-xxxx` is 26 characters; the trailing 4 characters distinguish
            // sessions started in the same second.
            short_id_len: 26,
            instruction_files: vec![".junie/guidelines.md".to_string()],
            ttl_settings: None,
            setup_hints: Vec::new(),
            cost_counter: Some("Junie's reported cost".to_string()),
            harness: Harness::default(),
            capabilities: Capabilities {
                own_cost: OwnCost::Session,
                compaction_trigger: false,
                context_window: true,
                prompt_composition: true,
                titles: true,
                subagent_tasks: false,
                origins: false,
            },
            public_names: PublicNames { tools: TOOLS, commands: COMMANDS, ..PublicNames::default() },
        })
    }

    fn reference(&self, path: &Path, meta: &Metadata) -> SessionRef {
        let session_id = summary_info(path).id.unwrap_or_else(|| folder_name(path));
        let (modified_ns, created_ms) = file_times(meta);
        SessionRef {
            source: "junie",
            agent: self.agent.clone(),
            locator: Locator::File(path.to_path_buf()),
            main_id: session_id.clone(),
            session_id,
            subagent: false,
            size: meta.len(),
            modified_ns,
            created_ms,
        }
    }

    /// The logs of the session folders in `dir`.
    fn logs_in(&self, dir: &Path) -> Vec<PathBuf> {
        let Ok(entries) = std::fs::read_dir(dir) else { return Vec::new() };
        let mut out: Vec<PathBuf> =
            entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_dir())).map(|e| e.path().join(LOG)).filter(|p| p.is_file()).collect();
        out.sort();
        out
    }
}

impl LogSource for Junie {
    fn name(&self) -> &'static str {
        "junie"
    }

    fn agents(&self) -> Vec<AgentId> {
        vec![self.agent.clone()]
    }

    fn detail(&self) -> Detail {
        Detail::Requests
    }

    fn discover(&self) -> Vec<SessionRef> {
        self.logs_in(&self.root).iter().filter_map(|p| self.session_at(p)).collect()
    }

    fn session_at(&self, path: &Path) -> Option<SessionRef> {
        let meta = std::fs::metadata(path).ok().filter(|m| m.is_file() && is_log(path))?;
        Some(self.reference(path, &meta))
    }

    /// A log of a session folder under `self.root`, or an `events.jsonl` elsewhere whose first
    /// line is a known Junie event with `timestampMs`.
    fn claim(&self, path: &Path) -> Claim {
        let ours = path.parent().and_then(Path::parent) == Some(self.root.as_path());
        if is_log(path) && (ours || looks_like_junie_log(path)) { Claim::Yes } else { Claim::No }
    }

    fn watched_paths(&self) -> Vec<PathBuf> {
        vec![self.root.clone()]
    }

    fn touched(&self, changed: &Path, arrived: bool) -> Touched {
        if is_log(changed) {
            Touched::Log(Some(changed.to_path_buf()))
        } else if matches!(file_name(changed), SUMMARY | METADATA | SETTINGS) {
            let log = changed.with_file_name(LOG);
            if log.is_file() { Touched::Log(Some(log)) } else { Touched::Other }
        } else if arrived && changed.is_dir() {
            let log = changed.join(LOG);
            Touched::Logs(if log.is_file() { vec![log] } else { self.logs_in(changed) })
        } else {
            Touched::Other
        }
    }

    fn head(&self, s: &SessionRef) -> Head {
        let dir = summary_info(s.path()).project_dir.or_else(|| first_cwd_in_log(s.path()));
        let project = dir.map(|cwd| display_path(&cwd, None, &self.home)).unwrap_or_default();
        Head { project, session_id: s.session_id.clone(), client: None, ..Head::default() }
    }

    fn first_active(&self, s: &SessionRef) -> Option<i64> {
        let mut r = tokprof_logio::open_small(s.path()).ok()?;
        let mut line = String::new();
        while r.read_line(&mut line).ok()? > 0 {
            if let Some(ts) = timestamp_ms(&line) {
                return Some(ts);
            }
            line.clear();
        }
        None
    }

    fn last_active(&self, s: &SessionRef) -> Option<i64> {
        let mut last = None;
        tokprof_logio::for_each_line_back(s.path(), |line| {
            last = timestamp_ms(line);
            if last.is_some() { ControlFlow::Break(()) } else { ControlFlow::Continue(()) }
        })
        .ok()?;
        last
    }

    fn subagents(&self, _: &SessionRef) -> Vec<SessionRef> {
        Vec::new()
    }

    fn open(&self, s: &SessionRef) -> Result<Box<dyn Records>> {
        Ok(Box::new(Lines(s.path().to_path_buf())))
    }

    fn decoder(&self, s: &SessionRef) -> Box<dyn Decoder> {
        Box::new(Parser::new(self.agent.clone(), s.session_id.clone(), self.home.clone(), read_sidecars(s.path())))
    }

    fn read_whole(&self, s: &SessionRef) -> Result<Session> {
        let mut p = Parser::new(self.agent.clone(), s.session_id.clone(), self.home.clone(), read_sidecars(s.path()));
        tokprof_logio::for_each_raw_line(s.path(), |raw| p.feed_raw(raw))?;
        Ok(Box::new(p).finish())
    }

    fn activity(&self, s: &SessionRef) -> Result<Activity> {
        let mut a = Activity::default();
        if let Some(dir) = summary_info(s.path()).project_dir {
            a.cwd = Some(dir);
        }
        let mut seen_cmds: HashSet<String> = HashSet::new();
        let mut seen_reads: HashSet<String> = HashSet::new();
        let mut arena = Arena::new();
        tokprof_logio::for_each_raw_line(s.path(), |raw| {
            if let Some(kind) = leading_kind_bytes(raw)
                && !matches!(kind, b"UserPromptEvent" | b"SessionA2uxEvent")
            {
                return;
            }
            arena.reset();
            if let Some(v) = json::parse_unsorted_bytes(&arena, raw) {
                activity_line(&mut a, v, &mut seen_cmds, &mut seen_reads);
            }
        })?;
        Ok(a)
    }
}

fn activity_line(a: &mut Activity, v: Json<'_>, seen_cmds: &mut HashSet<String>, seen_reads: &mut HashSet<String>) {
    let Some(kind) = str_at(v, "kind") else { return };
    let ts = v.get("timestampMs").and_then(|t| t.as_i64());
    if kind == "UserPromptEvent" {
        a.seen(ts);
        if let Some(p) = str_at(v, "prompt").or_else(|| str_at(v, "presentablePrompt")).map(str::trim).filter(|s| !s.is_empty()) {
            a.prompts.push((ts.unwrap_or(0), p.to_string()));
        }
        return;
    }
    if kind != "SessionA2uxEvent" {
        return;
    }
    let Some(ae) = v.get("event").and_then(|e| e.get("agentEvent")) else { return };
    if ae.get("agent").and_then(|ag| str_at(ag, "kind")).is_some_and(|k| k != "MainAgent") {
        return;
    }
    let Some(aek) = str_at(ae, "kind") else { return };
    match aek {
        "CurrentDirectoryUpdatedEvent" => {
            if let Some(dir) = str_at(ae, "currentDirectory").filter(|s| !s.is_empty()) {
                a.cwd = Some(dir.to_string());
            }
        }
        "ResultBlockUpdatedEvent" => {
            a.seen(ts);
            if let Some(text) = str_at(ae, "result").map(str::trim).filter(|s| !s.is_empty()) {
                a.last_text = Some(text.to_string());
            }
        }
        "MarkdownBlockUpdatedEvent" => {
            a.seen(ts);
            if let Some(text) = str_at(ae, "text").map(str::trim).filter(|s| !s.is_empty()) {
                a.last_text = Some(text.to_string());
            }
        }
        "TerminalBlockUpdatedEvent" => {
            a.seen(ts);
            if let (Some(sid), Some(cmd)) = (str_at(ae, "stepId"), str_at(ae, "command").filter(|s| !s.trim().is_empty()))
                && seen_cmds.insert(sid.to_string())
            {
                a.commands.push(cmd.to_string());
            }
        }
        "ViewFilesBlockUpdatedEvent" => {
            a.seen(ts);
            let Some(sid) = str_at(ae, "stepId") else { return };
            if !seen_reads.insert(sid.to_string()) {
                return;
            }
            if let Some(files) = ae.get("files").and_then(|f| f.as_array()) {
                for f in files {
                    if let Some(path) = str_at(*f, "relativePath").or_else(|| str_at(*f, "absolutePath")).filter(|s| !s.is_empty()) {
                        a.read_file(path);
                    }
                }
            }
        }
        "FileChangesBlockUpdatedEvent" => {
            a.seen(ts);
            if let Some(changes) = ae.get("changes").and_then(|c| c.as_array()) {
                for ch in changes {
                    if let Some(path) = str_at(*ch, "afterRelativePath")
                        .or_else(|| str_at(*ch, "afterAbsolutePath"))
                        .or_else(|| str_at(*ch, "beforeRelativePath"))
                        .filter(|s| !s.is_empty())
                        && !a.changed.iter().any(|c| c == path)
                    {
                        a.changed.push(path.to_string());
                    }
                }
            }
        }
        "AgentPlanUpdatedEvent" => {
            if let Some(items) = ae.get("items").and_then(|x| x.as_array()) {
                let todos: Vec<(String, String)> = items
                    .iter()
                    .filter_map(|it| {
                        let text = str_at(*it, "text").or_else(|| str_at(*it, "description")).or_else(|| str_at(*it, "title"))?;
                        let status = str_at(*it, "status").unwrap_or("pending");
                        Some((status.to_string(), text.to_string()))
                    })
                    .collect();
                if !todos.is_empty() {
                    a.todos = todos;
                }
            }
        }
        _ => {}
    }
}

struct Lines(PathBuf);

impl Records for Lines {
    fn for_each(&mut self, f: &mut dyn FnMut(&str)) -> Result<()> {
        tokprof_logio::for_each_line(&self.0, f)
    }

    fn for_each_from(&mut self, from: u64, check: &[u8], f: &mut dyn FnMut(&str)) -> Result<Option<ReadOn>> {
        let read = tokprof_logio::for_each_line_from(&self.0, from, check, f)?;
        Ok(read.map(|r| ReadOn { end: r.end, check: r.check, open: r.open }))
    }
}

fn file_name(path: &Path) -> &str {
    path.file_name().and_then(|n| n.to_str()).unwrap_or_default()
}

fn is_log(path: &Path) -> bool {
    file_name(path) == LOG
}

fn folder_name(path: &Path) -> String {
    path.parent().map(file_name).unwrap_or_default().to_string()
}

#[derive(Default)]
struct SummaryInfo {
    id: Option<String>,
    project_dir: Option<String>,
    task_name: Option<String>,
}

fn summary_info(log: &Path) -> SummaryInfo {
    let Ok(bytes) = std::fs::read(log.with_file_name(SUMMARY)) else { return SummaryInfo::default() };
    let arena = Arena::new();
    let Some(v) = json::parse_unsorted_bytes(&arena, &bytes) else { return SummaryInfo::default() };
    let non_empty = |k: &str| str_at(v, k).map(str::trim).filter(|s| !s.is_empty()).map(str::to_string);
    SummaryInfo { id: non_empty("sessionId"), project_dir: non_empty("projectDir"), task_name: non_empty("taskName") }
}

fn explicit_title(log: &Path) -> Option<String> {
    let bytes = std::fs::read(log.with_file_name(METADATA)).ok()?;
    let arena = Arena::new();
    let v = json::parse_unsorted_bytes(&arena, &bytes)?;
    str_at(v, "explicitTitle").map(str::trim).filter(|s| !s.is_empty()).map(str::to_string)
}

fn initial_effort(log: &Path) -> Option<String> {
    let bytes = std::fs::read(log.with_file_name(SETTINGS)).ok()?;
    let arena = Arena::new();
    let v = json::parse_unsorted_bytes(&arena, &bytes)?;
    str_at(v.get("model")?, "effortWireId").filter(|s| !s.is_empty()).map(str::to_string)
}

fn read_sidecars(log: &Path) -> Sidecars {
    let s = summary_info(log);
    Sidecars { project_dir: s.project_dir, explicit_title: explicit_title(log), summary_title: s.task_name, initial_effort: initial_effort(log) }
}

/// Whether `path` starts with a known Junie event line carrying `timestampMs`.
fn looks_like_junie_log(path: &Path) -> bool {
    let Ok(mut r) = tokprof_logio::open_small(path) else { return false };
    let mut line = String::new();
    while r.read_line(&mut line).is_ok_and(|n| n > 0) {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            line.clear();
            continue;
        }
        let arena = Arena::new();
        let Some(v) = json::parse_unsorted(&arena, trimmed) else { return false };
        let kind = str_at(v, "kind").map(str::as_bytes);
        return kind.is_some_and(|k| KNOWN_TOP_KINDS.contains(&k)) && v.get("timestampMs").and_then(|t| t.as_i64()).is_some();
    }
    false
}

/// Reads the first `CurrentDirectoryUpdatedEvent.currentDirectory` from a log without `summary.json`.
fn first_cwd_in_log(path: &Path) -> Option<String> {
    let mut found = None;
    let mut arena = Arena::new();
    let _ = tokprof_logio::for_each_raw_line(path, |raw| {
        if found.is_some() {
            return;
        }
        if leading_kind_bytes(raw) != Some(b"SessionA2uxEvent") {
            return;
        }
        if !raw.windows(b"CurrentDirectoryUpdatedEvent".len()).any(|w| w == b"CurrentDirectoryUpdatedEvent") {
            return;
        }
        arena.reset();
        if let Some(v) = json::parse_unsorted_bytes(&arena, raw)
            && let Some(ae) = v.get("event").and_then(|e| e.get("agentEvent"))
            && str_at(ae, "kind") == Some("CurrentDirectoryUpdatedEvent")
            && let Some(dir) = str_at(ae, "currentDirectory").filter(|s| !s.is_empty())
        {
            found = Some(dir.to_string());
        }
    });
    found
}

fn timestamp_ms(line: &str) -> Option<i64> {
    let arena = Arena::new();
    let v = json::parse_unsorted(&arena, line)?;
    v.get("timestampMs").and_then(|t| t.as_i64())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn fixtures() -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests").join("fixtures").join("sessions")
    }

    #[test]
    fn a_session_is_a_folder_with_a_log() {
        let j = Junie::at(fixtures(), PathBuf::from("/Users/me"));
        let ids: Vec<String> = j.discover().into_iter().map(|s| s.session_id).collect();
        assert_eq!(ids, ["session-261102-110000-aa01", "session-261102-120000-bb02"], "the folder without a log adds none");
        assert!(fixtures().join("session-261102-130000-cc03").join(SETTINGS).is_file());
    }

    #[test]
    fn the_folder_is_the_one_given() {
        let j = Junie::at(PathBuf::from("/data/junie/sessions"), PathBuf::from("/h"));
        assert_eq!(j.watched_paths(), [PathBuf::from("/data/junie/sessions")]);
        assert_eq!(j.claim(Path::new("/data/junie/sessions/session-261102-110000-aa01/events.jsonl")), Claim::Yes);
        assert_eq!(j.claim(Path::new("/data/junie/sessions/session-261102-110000-aa01/summary.json")), Claim::No);
        assert_eq!(j.claim(Path::new("/elsewhere/x/events.jsonl")), Claim::No, "no file, so no first line");
        assert!(!j.on_request(), "read by default");
    }

    #[test]
    fn a_log_elsewhere_is_claimed_by_its_first_line() {
        let j = Junie::at(PathBuf::from("/nowhere/sessions"), PathBuf::from("/h"));
        let log = fixtures().join("session-261102-110000-aa01").join(LOG);
        assert_eq!(j.claim(&log), Claim::Yes);
        let s = j.session_at(&log).unwrap();
        assert_eq!(s.session_id, "session-261102-110000-aa01");
        assert_eq!(j.head(&s).project, "/Users/me/src/app", "another home");
    }

    #[test]
    fn a_copilot_log_is_not_claimed() {
        let j = Junie::at(PathBuf::from("/nowhere/sessions"), PathBuf::from("/h"));
        let copilot = PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("..")
            .join("copilot")
            .join("tests")
            .join("fixtures")
            .join("session-state")
            .join("c0de0001-0000-4000-8000-000000000001")
            .join(LOG);
        assert!(copilot.is_file());
        assert_eq!(j.claim(&copilot), Claim::No);
    }
}
