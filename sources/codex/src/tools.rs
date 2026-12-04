//! What a Codex tool call worked on, for the `target` profile dimension, for the tools that
//! `call_target` does not know itself.

use std::path::Path;
use std::sync::LazyLock;

use tokprof_core::labels::{exit_line, first_line};
use tokprof_core::model::{CallEnd, Outcome};
use tokprof_logio::Needle;
use tokprof_logio::json::{self, Arena, Json};

static EXIT_CODE_NEEDLE: LazyLock<Needle> = LazyLock::new(|| Needle::new("exit_code"));
static PROC_EXIT_NEEDLE: LazyLock<Needle> = LazyLock::new(|| Needle::new("Process exited with code "));
static UNICODE_ESC_NEEDLE: LazyLock<Needle> = LazyLock::new(|| Needle::new("\\u"));

/// Whether a raw (possibly JSON-escaped) string could start with `prefix` after trimming
/// leading whitespace once decoded.
#[inline]
fn raw_could_start_with(raw: &str, escaped: bool, prefix: &str) -> bool {
    let b = raw.as_bytes();
    let mut i = 0;
    while i < b.len() {
        match b[i] {
            b' ' | b'\t' | b'\n' | b'\r' => i += 1,
            b'\\' if escaped && i + 1 < b.len() && matches!(b[i + 1], b'n' | b'r' | b't') => i += 2,
            // Any `\uXXXX` or non-ASCII byte could be unicode whitespace or an escaped prefix char.
            b'\\' if escaped && i + 1 < b.len() && b[i + 1] == b'u' => return true,
            c if c >= 0x80 => return true,
            _ => break,
        }
    }
    let rest = &raw[i..];
    rest.starts_with(prefix) || (escaped && rest.starts_with("\\u"))
}

/// Checks whether a JSON string node might trigger any failure branch in [`call_end`] without
/// decoding escapes on the 95%+ of successful tool outputs.
#[inline]
fn raw_may_fail(s: Json<'_>, is_first: bool) -> bool {
    let Some(raw) = s.raw_str() else { return false };
    let esc = s.is_escaped();
    if is_first && (raw_could_start_with(raw, esc, "aborted by user") || raw_could_start_with(raw, esc, "Script failed")) {
        return true;
    }
    if EXIT_CODE_NEEDLE.is_in(raw) {
        return true;
    }
    if is_first && PROC_EXIT_NEEDLE.is_in(raw) {
        return true;
    }
    // Conservative fallback if raw contains `\u` escapes that could spell one of the markers.
    esc && UNICODE_ESC_NEEDLE.is_in(raw)
}

pub(crate) fn tool_target(tool: &str, _input: Json<'_>, _cwd: Option<&str>, _home: &Path) -> Option<String> {
    let rest = tool.strip_prefix("mcp__")?;
    rest.split("__").next().filter(|server| !server.is_empty()).map(|server| format!("mcp:{server}"))
}

/// Whether a Codex tool asks the user and waits for the answer. `request_user_input_async` returns
/// at once and the answer comes later as a message (seen in 0.159); `request_user_input` was seen
/// only in tool lists.
pub(crate) fn asks_the_user(tool: &str) -> bool {
    matches!(tool, "request_user_input" | "request_user_input_async")
}

/// How a call ended, from its output item: `None` for a call that worked. In code mode an `exec`
/// output starts with `Script failed` when the script threw, and each command it printed is a JSON
/// object with its `exit_code`; a direct command reports `Process exited with code <n>`. Seen in
/// 0.147–0.166.
pub(crate) fn call_end(output: Json<'_>) -> Option<CallEnd> {
    if output.raw_str().is_some() {
        if !raw_may_fail(output, true) {
            return None;
        }
        return call_end_single(output.as_str()?);
    }
    let items = output.as_array()?;
    // Fast pre-scan over raw (undecoded) strings: skip decoding entirely on healthy outputs.
    let mut text_idx = 0usize;
    let mut any_candidate = false;
    for item in items {
        let Some(t) = item.get("text").filter(|v| v.raw_str().is_some()) else { continue };
        if raw_may_fail(t, text_idx == 0) {
            any_candidate = true;
            break;
        }
        text_idx += 1;
    }
    if !any_candidate {
        return None;
    }
    let mut texts: Vec<Json<'_>> = Vec::with_capacity(items.len());
    for item in items {
        if let Some(t) = item.get("text").filter(|v| v.raw_str().is_some()) {
            texts.push(t);
        }
    }
    let first_node = *texts.first()?;
    let first_str = first_node.as_str().unwrap_or_default();
    let first = first_str.trim_start();
    if first.starts_with("aborted by user") {
        return Some(CallEnd { outcome: Outcome::Refused, error: None });
    }
    let failed = |error: Option<String>| Some(CallEnd { outcome: Outcome::Failed, error });
    if first.starts_with("Script failed") {
        let all: String = texts.iter().filter_map(|t| t.as_str()).collect::<Vec<_>>().join("\n");
        let error = all.split_once("Script error:").and_then(|(_, rest)| first_line(rest)).or_else(|| first_line(&all));
        return failed(error);
    }
    let mut arena = Arena::new();
    for node in &texts {
        let Some(raw) = node.raw_str() else { continue };
        if !EXIT_CODE_NEEDLE.is_in(raw) && !(node.is_escaped() && UNICODE_ESC_NEEDLE.is_in(raw)) {
            continue;
        }
        let Some(text) = node.as_str() else { continue };
        if !text.contains("\"exit_code\"") {
            continue;
        }
        arena.reset();
        let Some(result) = json::parse_unsorted(&arena, text.trim()) else { continue };
        if let Some(code) = result.get("exit_code").and_then(|v| v.as_i64()).filter(|&c| c != 0) {
            return failed(Some(exit_line(code, result.get("output").and_then(|v| v.as_str()).unwrap_or_default())));
        }
    }
    if PROC_EXIT_NEEDLE.is_in(first) {
        let exited = first.lines().find_map(|l| l.trim().strip_prefix("Process exited with code ")).and_then(|c| c.trim().parse::<i64>().ok());
        if let Some(code) = exited.filter(|&c| c != 0) {
            let output = first.split_once("Output:\n").map_or("", |(_, rest)| rest);
            return failed(Some(exit_line(code, output)));
        }
    }
    None
}

fn call_end_single(s: &str) -> Option<CallEnd> {
    let first = s.trim_start();
    if first.starts_with("aborted by user") {
        return Some(CallEnd { outcome: Outcome::Refused, error: None });
    }
    let failed = |error: Option<String>| Some(CallEnd { outcome: Outcome::Failed, error });
    if first.starts_with("Script failed") {
        let error = s.split_once("Script error:").and_then(|(_, rest)| first_line(rest)).or_else(|| first_line(s));
        return failed(error);
    }
    if s.contains("\"exit_code\"") {
        let arena = Arena::new();
        if let Some(result) = json::parse_unsorted(&arena, s.trim())
            && let Some(code) = result.get("exit_code").and_then(|v| v.as_i64()).filter(|&c| c != 0)
        {
            return failed(Some(exit_line(code, result.get("output").and_then(|v| v.as_str()).unwrap_or_default())));
        }
    }
    if PROC_EXIT_NEEDLE.is_in(first) {
        let exited = first.lines().find_map(|l| l.trim().strip_prefix("Process exited with code ")).and_then(|c| c.trim().parse::<i64>().ok());
        if let Some(code) = exited.filter(|&c| c != 0) {
            let output = first.split_once("Output:\n").map_or("", |(_, rest)| rest);
            return failed(Some(exit_line(code, output)));
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::{Value, json};

    fn end(output: Value) -> (Outcome, Option<String>) {
        let (arena, text) = (tokprof_logio::json::Arena::new(), output.to_string());
        call_end(tokprof_logio::json::parse(&arena, &text).unwrap()).map_or((Outcome::Worked, None), |e| (e.outcome, e.error))
    }

    #[test]
    fn a_script_that_threw_failed_with_its_error() {
        let output = json!([{"type": "input_text", "text": "Script failed\nWall time 0.0 seconds\nOutput:\n"}, {"type": "input_text", "text": "Script error:\nSyntaxError: Unexpected token ')'"}]);
        assert_eq!(end(output), (Outcome::Failed, Some("SyntaxError: Unexpected token ')'".to_string())));
    }

    #[test]
    fn a_command_with_an_exit_code_failed_with_its_last_line() {
        let result = json!({"chunk_id": "c26f8a", "exit_code": 1, "output": "Traceback (most recent call last):\n  File \"<stdin>\", line 2\nModuleNotFoundError: No module named 'bs4'\n"});
        let output =
            json!([{"type": "input_text", "text": "Script completed\nWall time 0.2 seconds\nOutput:\n"}, {"type": "input_text", "text": result.to_string()}]);
        assert_eq!(end(output), (Outcome::Failed, Some("exit code 1: ModuleNotFoundError: No module named 'bs4'".to_string())));
        let fine = json!({"exit_code": 0, "output": "ok"});
        assert_eq!(
            end(json!([{"type": "input_text", "text": "Script completed\n"}, {"type": "input_text", "text": fine.to_string()}])),
            (Outcome::Worked, None)
        );
        let direct =
            "Chunk ID: 60d45d\nWall time: 0.4 seconds\nProcess exited with code 2\nOriginal token count: 9\nOutput:\nls: x: No such file or directory\n";
        assert_eq!(end(json!(direct)), (Outcome::Failed, Some("exit code 2: ls: x: No such file or directory".to_string())));
        assert_eq!(end(json!("Process exited with code 0\nOutput:\nfine")), (Outcome::Worked, None));
    }

    #[test]
    fn a_call_the_user_aborted_was_refused() {
        assert_eq!(end(json!("aborted by user after 0.5s")), (Outcome::Refused, None));
    }
}
