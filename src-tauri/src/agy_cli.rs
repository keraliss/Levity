//! Native chat on top of `agy -p --output-format stream-json` (Google Antigravity CLI).
//!
//! Verified against the installed `agy` CLI:
//! - One process per turn; `--conversation <id>` resumes a conversation.
//! - NDJSON lines carry `"event"`:
//!   - `"init"`: `conversation_id`, `init: { cwd, tools, permission_mode }`
//!   - `"step_update"`: `step_update: { conversation_id, step_index, state, step_type, text_delta?,
//!     thinking_delta?, tool_name?, tool_info?: { name, parameters, output?, error? }, usage? }`
//!   - `"result"`: `result: { conversation_id, status, response, error?, usage? }`
//! - `agy models` lists available `<slug>  <Display Name>` pairs on the user's account.

use crate::chat::{Level, ToolStatus};
use crate::cli::{
    AgentUsage, CliModel, CliOut, QuotaWindow, format_reset_value, now_ms, one_line, rel,
};
use crate::platform::HostEnv;
use serde_json::{Value, json};
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use tokio::process::Command;

pub struct AgyOptions<'a> {
    pub prompt: &'a str,
    pub conversation: Option<&'a str>,
    pub model: &'a str,
    pub auto_approve: bool,
    pub sandbox: bool,
    pub mode: &'a str,
}

/// Arguments for one `agy -p --output-format stream-json` turn.
pub fn args(o: &AgyOptions) -> Vec<String> {
    let mut args: Vec<String> = vec![
        "-p".into(),
        o.prompt.to_owned(),
        "--output-format".into(),
        "stream-json".into(),
    ];
    if let Some(conv) = o.conversation.filter(|c| !c.trim().is_empty()) {
        args.extend(["--conversation".into(), conv.trim().to_owned()]);
    }
    if !o.model.trim().is_empty() {
        args.extend(["--model".into(), o.model.trim().to_owned()]);
    }
    if matches!(o.mode.trim(), "accept-edits" | "auto" | "plan") {
        args.extend(["--mode".into(), o.mode.trim().to_owned()]);
    }
    if o.sandbox {
        args.push("--sandbox".into());
    }
    if o.auto_approve {
        args.push("--dangerously-skip-permissions".into());
    }
    args
}

/// Known fallback context window for Antigravity models when not reported in usage.
pub fn fallback_context_window(model: &str) -> u64 {
    let lower = model.to_lowercase();
    if lower.contains("claude") {
        200_000
    } else if lower.contains("gpt") {
        272_000
    } else {
        1_000_000
    }
}

pub fn configured_default_model() -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    for rel in [
        ".gemini/antigravity-cli/settings.json",
        ".gemini/antigravity/settings.json",
        ".antigravity/settings.json",
    ] {
        let Ok(bytes) = std::fs::read(home.join(rel)) else {
            continue;
        };
        let Ok(v) = serde_json::from_slice::<Value>(&bytes) else {
            continue;
        };
        for key in ["defaultModel", "model", "selectedModel", "default_model"] {
            if let Some(m) = v.get(key).and_then(Value::as_str).map(str::trim)
                && !m.is_empty()
            {
                return Some(slug(m));
            }
        }
    }
    None
}

/// The settings hold the name on screen, `Gemini 4 Neon (Medium)`, not the model ID.
fn slug(name: &str) -> String {
    if !name.contains(' ') {
        return name.to_owned();
    }
    name.to_lowercase()
        .split(|c: char| !c.is_ascii_alphanumeric())
        .filter(|part| !part.is_empty())
        .collect::<Vec<_>>()
        .join("-")
}

fn make_default_entry(models: &[CliModel], configured: Option<&str>) -> CliModel {
    let matched = configured.and_then(|slug| models.iter().find(|m| m.value == slug));
    let label = match (matched, configured) {
        (Some(m), _) => format!("Default ({})", m.label),
        (None, Some(slug)) => format!("Default ({slug})"),
        (None, None) => "Default (CLI default)".into(),
    };
    let description = match configured {
        Some(slug) => Some(format!("Antigravity CLI default ({slug})")),
        None => Some("Antigravity CLI default model".into()),
    };
    CliModel {
        value: String::new(),
        label,
        description,
        efforts: vec![],
        default_effort: None,
        context_window: matched
            .and_then(|m| m.context_window)
            .or_else(|| configured.map(fallback_context_window)),
        resolved_model: configured.map(str::to_owned),
    }
}

pub fn fallback_models() -> Vec<CliModel> {
    let listed = vec![
        CliModel {
            value: "gemini-4-neon-medium".into(),
            label: "Gemini 4 Neon (Medium)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
            context_window: Some(1_000_000),
            resolved_model: None,
        },
        CliModel {
            value: "gemini-4-neon-high".into(),
            label: "Gemini 4 Neon (High)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
            context_window: Some(1_000_000),
            resolved_model: None,
        },
        CliModel {
            value: "claude-sonnet-5-5-medium".into(),
            label: "Claude Sonnet 5.5 (Medium)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
            context_window: Some(200_000),
            resolved_model: None,
        },
        CliModel {
            value: "claude-opus-5-5-high".into(),
            label: "Claude Opus 5.5 (High)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
            context_window: Some(200_000),
            resolved_model: None,
        },
    ];
    let configured = configured_default_model();
    let mut out = vec![make_default_entry(&listed, configured.as_deref())];
    out.extend(listed);
    out
}

/// Parses the stdout of `agy models` (`<slug>   <Display Name>` per line, ignoring spinner CRs).
pub fn parse_models_output(raw: &str) -> Vec<CliModel> {
    let mut listed = Vec::new();
    let mut seen = HashSet::new();
    for line in raw.lines() {
        // Spinner frames end with '\r' before the final text on the same line.
        let clean = line.rsplit('\r').next().unwrap_or(line).trim();
        if clean.is_empty()
            || clean.starts_with("Fetching ")
            || clean.starts_with("ERROR:")
            || clean.starts_with("Failed ")
        {
            continue;
        }
        let Some((slug, rest)) = clean.split_once(char::is_whitespace) else {
            continue;
        };
        let label = rest.trim();
        if slug.is_empty() || label.is_empty() || !seen.insert(slug.to_owned()) {
            continue;
        }
        listed.push(CliModel {
            value: slug.to_owned(),
            label: label.to_owned(),
            description: None,
            efforts: vec![],
            default_effort: None,
            context_window: Some(fallback_context_window(slug)),
            resolved_model: None,
        });
    }
    let configured = configured_default_model();
    let mut out = vec![make_default_entry(&listed, configured.as_deref())];
    out.extend(listed);
    out
}

/// Parses the stdout of `agy usage --json` (or plain-text fallback) into [`AgentUsage`].
pub fn parse_usage_output(raw: &str) -> AgentUsage {
    let cleaned: String = raw
        .lines()
        .map(|l| l.rsplit('\r').next().unwrap_or(l))
        .collect::<Vec<_>>()
        .join("\n");

    let mut windows = Vec::new();
    let mut plan: Option<String> = None;

    let json = cleaned
        .find(['{', '['])
        .and_then(|start| serde_json::from_str::<Value>(&cleaned[start..]).ok());
    if let Some(v) = &json {
        plan = v
            .get("plan")
            .or_else(|| v.get("tier"))
            .or_else(|| v.get("planName"))
            .or_else(|| v.get("plan_name"))
            .and_then(Value::as_str)
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .map(str::to_owned);

        let parse_item = |item: &Value, fallback_name: Option<&str>| -> Option<QuotaWindow> {
            if !item.is_object() {
                return None;
            }
            let used_percent = if let Some(u) = item
                .get("usedPercent")
                .or_else(|| item.get("used_percent"))
                .and_then(Value::as_f64)
            {
                u
            } else if let Some(u) = item
                .get("usedFraction")
                .or_else(|| item.get("used_fraction"))
                .or_else(|| item.get("utilization"))
                .and_then(Value::as_f64)
            {
                if u <= 1.0 && u >= 0.0 { u * 100.0 } else { u }
            } else if let Some(rem) = item
                .get("remainingPercent")
                .or_else(|| item.get("remaining_percent"))
                .and_then(Value::as_f64)
            {
                100.0 - rem
            } else if let Some(rem) = item
                .get("remainingFraction")
                .or_else(|| item.get("remaining_fraction"))
                .or_else(|| item.get("remaining"))
                .and_then(Value::as_f64)
            {
                if rem <= 1.0 && rem >= 0.0 {
                    (1.0 - rem) * 100.0
                } else {
                    100.0 - rem
                }
            } else {
                return None;
            }
            .clamp(0.0, 100.0);

            let label = [
                "displayName",
                "display_name",
                "label",
                "model",
                "name",
                "id",
            ]
            .into_iter()
            .find_map(|k| {
                item.get(k)
                    .and_then(Value::as_str)
                    .map(str::trim)
                    .filter(|t| !t.is_empty())
            })
            .or(fallback_name)
            .unwrap_or("Quota")
            .to_owned();

            let resets_at = [
                "resetsAt",
                "resets_at",
                "resetTime",
                "reset_time",
                "resetAt",
            ]
            .into_iter()
            .find_map(|k| item.get(k).and_then(format_reset_value));

            let status = item
                .get("status")
                .and_then(Value::as_str)
                .map(str::trim)
                .filter(|t| !t.is_empty())
                .map(str::to_owned)
                .or_else(|| {
                    Some(if used_percent >= 100.0 {
                        "rejected".into()
                    } else if used_percent >= 80.0 {
                        "allowed_warning".into()
                    } else {
                        "allowed".into()
                    })
                });

            Some(QuotaWindow {
                label,
                used_percent,
                status,
                resets_at,
            })
        };

        let array_candidate = v.as_array().or_else(|| {
            ["models", "quotas", "buckets", "windows", "items", "entries"]
                .into_iter()
                .find_map(|k| v.get(k).and_then(Value::as_array))
        });

        if let Some(arr) = array_candidate {
            for item in arr {
                if let Some(w) = parse_item(item, None) {
                    windows.push(w);
                }
            }
        } else if let Some(obj) = v.as_object() {
            if let Some(w) = parse_item(v, None) {
                windows.push(w);
            } else {
                for (k, val) in obj {
                    if let Some(w) = parse_item(val, Some(k)) {
                        windows.push(w);
                    }
                }
            }
        }
    }

    // Plain-text fallback if JSON had no windows (e.g. "Gemini 4 Neon  80% remaining").
    if windows.is_empty() {
        // agy wraps its tab-separated quota table in a JSON response string.
        let table = match &json {
            Some(v) => v
                .get("response")
                .and_then(Value::as_str)
                .unwrap_or_default(),
            None => &cleaned,
        };
        for line in table.lines() {
            let line = line.trim();
            if line.contains(['{', '}', '[', ']']) {
                continue;
            }
            let Some(pct_idx) = line.find('%') else {
                continue;
            };
            let before = line[..pct_idx].trim_end();
            let num_start = before
                .trim_end_matches(|c: char| c.is_ascii_digit() || c == '.')
                .len();
            let Ok(num) = before[num_start..].parse::<f64>() else {
                continue;
            };
            let label = before[..num_start].trim().trim_end_matches(':').trim();
            let (label, remaining) = match label.rsplit_once('\t') {
                Some((group, limit)) if limit.trim().ends_with(" Remaining") => {
                    let limit = limit.trim().trim_end_matches(" Remaining");
                    let name = match limit {
                        "Weekly Limit" => "Weekly limit",
                        "5 Hour Limit" | "5-Hour Limit" => "5-hour limit",
                        other => other,
                    };
                    let label = if group.trim() == "Gemini Models" {
                        name.to_owned()
                    } else {
                        format!("{} · {name}", group.trim())
                    };
                    (label, true)
                }
                _ => (label.to_owned(), false),
            };
            let after = line[pct_idx + 1..].to_lowercase();
            let used_percent = if remaining || after.contains("remaining") || after.contains("left")
            {
                (100.0 - num).clamp(0.0, 100.0)
            } else {
                num.clamp(0.0, 100.0)
            };
            windows.push(QuotaWindow {
                label: if label.is_empty() {
                    "Quota".into()
                } else {
                    label
                },
                used_percent,
                status: Some(if used_percent >= 100.0 {
                    "rejected".into()
                } else if used_percent >= 80.0 {
                    "allowed_warning".into()
                } else {
                    "allowed".into()
                }),
                resets_at: None,
            });
        }
    }

    AgentUsage {
        agent: "agy".into(),
        note: windows
            .is_empty()
            .then(|| "No quota data returned by agy usage".into()),
        windows,
        plan,
        updated_at: now_ms(),
    }
}

/// Queries `agy usage --json` for account/model quota usage.
pub async fn cli_usage(binary: Option<PathBuf>) -> AgentUsage {
    let Some(binary) = binary else {
        return AgentUsage {
            agent: "agy".into(),
            windows: Vec::new(),
            plan: None,
            note: Some("agy CLI not found".into()),
            updated_at: now_ms(),
        };
    };
    let mut cmd = Command::new(&binary);
    cmd.host_env()
        .args(["usage", "--json"])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);
    for key in crate::cli::scrubbed_variables() {
        cmd.env_remove(key);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(15), cmd.output())
        .await
        .ok()
        .and_then(Result::ok);
    match output {
        Some(out) if out.status.success() => {
            parse_usage_output(&String::from_utf8_lossy(&out.stdout))
        }
        Some(out) => {
            let err = String::from_utf8_lossy(&out.stderr);
            // Authentication failures may contain private sign-in URLs.
            let msg = if err.contains("accounts.google.com") {
                "Sign in to Antigravity, then refresh."
            } else {
                "Gemini limits are unavailable. Try refreshing later."
            };
            AgentUsage {
                agent: "agy".into(),
                windows: Vec::new(),
                plan: None,
                note: Some(msg.into()),
                updated_at: now_ms(),
            }
        }
        None => AgentUsage {
            agent: "agy".into(),
            windows: Vec::new(),
            plan: None,
            note: Some("agy usage timed out".into()),
            updated_at: now_ms(),
        },
    }
}

/// Queries `agy models` for the user's live available models, with a fallback list.
pub async fn cli_models(binary: Option<PathBuf>) -> Vec<CliModel> {
    if let Some(binary) = binary {
        if let Some(list) = live_models(&binary).await {
            return list;
        }
    }
    fallback_models()
}

// Delegation must never mistake the UI fallback list for account access.
pub async fn live_models(binary: &std::path::Path) -> Option<Vec<CliModel>> {
    let mut cmd = Command::new(binary);
    cmd.host_env()
        .arg("models")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true);
    for key in crate::cli::scrubbed_variables() {
        cmd.env_remove(key);
    }
    let output = tokio::time::timeout(std::time::Duration::from_secs(20), cmd.output())
        .await
        .ok()
        .and_then(Result::ok);
    if let Some(out) = output
        && out.status.success()
    {
        let parsed = parse_models_output(&String::from_utf8_lossy(&out.stdout));
        if parsed.len() > 1 {
            return Some(parsed);
        }
    }
    None
}

pub async fn models(binary: Option<PathBuf>) -> Vec<String> {
    cli_models(binary)
        .await
        .into_iter()
        .map(|m| m.value)
        .collect()
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// One-line human-readable label for an Antigravity tool call.
pub fn summary(name: &str, input: &Value, cwd: &Path) -> String {
    let path = |keys: &[&str]| {
        keys.iter()
            .map(|k| s(input, k))
            .find(|v| !v.is_empty())
            .map(|p| rel(cwd, p))
            .unwrap_or_default()
    };
    match name {
        "read_file" | "Read" | "view_file" => {
            format!(
                "Read {}",
                path(&["Path", "file_path", "path", "AbsolutePath"])
            )
        }
        "write_file" | "Write" | "write_to_file" => {
            format!(
                "Write {}",
                path(&["Path", "file_path", "path", "TargetFile"])
            )
        }
        "edit_file" | "Edit" | "replace_file_content" | "multi_replace_file_content" => {
            format!(
                "Edit {}",
                path(&["Path", "file_path", "path", "TargetFile"])
            )
        }
        "run_command" | "Bash" | "bash" => {
            let cmd = s(input, "CommandLine");
            let cmd = if cmd.is_empty() {
                s(input, "command")
            } else {
                cmd
            };
            format!("$ {}", one_line(cmd, 80))
        }
        "grep_search" | "Grep" | "grep" => {
            let q = s(input, "Query");
            let q = if q.is_empty() { s(input, "pattern") } else { q };
            format!("Grep {}", one_line(q, 60))
        }
        "find_by_name" | "Glob" | "glob" => {
            let p = s(input, "Pattern");
            let p = if p.is_empty() { s(input, "pattern") } else { p };
            format!("Glob {}", one_line(p, 60))
        }
        "list_dir" => format!("List {}", path(&["DirectoryPath", "Path", "path"])),
        "search_web" | "WebSearch" => {
            let q = s(input, "query");
            format!("Search {}", one_line(q, 60))
        }
        other => other.to_owned(),
    }
}

/// `input_tokens` leaves out what came from the cache; Levity counts it as input.
fn extract_usage(u: &Value) -> Option<CliOut> {
    let cached = u
        .get("cache_read_tokens")
        .and_then(Value::as_u64)
        .unwrap_or(0);
    let prompt = u
        .get("input_tokens")
        .or_else(|| u.get("prompt_tokens"))
        .and_then(Value::as_u64)
        .map(|n| n + cached);
    let completion = u
        .get("output_tokens")
        .or_else(|| u.get("completion_tokens"))
        .and_then(Value::as_u64);
    let context_limit = u
        .get("context_window")
        .or_else(|| u.get("context_limit"))
        .or_else(|| u.get("max_context_tokens"))
        .and_then(Value::as_u64);
    if prompt.unwrap_or(0) + completion.unwrap_or(0) > 0 {
        Some(CliOut::Usage {
            cached: Some(cached),
            prompt,
            completion,
            cost_usd: None,
            context: prompt,
            context_limit,
        })
    } else {
        None
    }
}

/// Maps `agy --output-format stream-json` lines to [`CliOut`]s.
pub struct AgyMapper {
    cwd: PathBuf,
    prefix: String,
    streamed_text: bool,
    emitted_any_text: bool,
    emitted_tools: HashSet<String>,
    counted_steps: HashSet<u64>,
    /// The turn continues a conversation, whose earlier turns are in the total.
    pub resumed: bool,
    pub completed: bool,
    pub failed: Option<String>,
}

impl AgyMapper {
    pub fn new(cwd: &Path, prefix: &str) -> Self {
        AgyMapper {
            cwd: cwd.to_owned(),
            prefix: prefix.to_owned(),
            streamed_text: false,
            emitted_any_text: false,
            emitted_tools: HashSet::new(),
            counted_steps: HashSet::new(),
            resumed: false,
            completed: false,
            failed: None,
        }
    }

    fn step_call_id(&self, step_index: u64) -> String {
        format!("{}-s{step_index}", self.prefix)
    }

    pub fn feed_line(&mut self, line: &str) -> Vec<CliOut> {
        let trimmed = line.trim();
        if trimmed.is_empty() {
            return Vec::new();
        }
        let Ok(v) = serde_json::from_str::<Value>(trimmed) else {
            // Plain text fallback if the CLI emits non-JSON output.
            self.streamed_text = true;
            self.emitted_any_text = true;
            return vec![CliOut::Text(format!("{line}\n"))];
        };

        let mut out = Vec::new();

        // Capture conversation_id from top-level or nested payload.
        for candidate in [
            s(&v, "conversation_id"),
            s(&v["init"], "conversation_id"),
            s(&v["step_update"], "conversation_id"),
            s(&v["result"], "conversation_id"),
        ] {
            if !candidate.is_empty() {
                out.push(CliOut::Session(candidate.to_owned()));
                break;
            }
        }

        match s(&v, "event") {
            "init" => {}
            "step_update" => {
                let su = &v["step_update"];
                let state = s(su, "state");
                let step_type = s(su, "step_type");
                let step_index = su.get("step_index").and_then(Value::as_u64).unwrap_or(0);
                if state != "ACTIVE"
                    && let Some(usage) = su.get("usage").and_then(extract_usage)
                    && self.counted_steps.insert(step_index)
                {
                    out.push(usage);
                }
                match step_type {
                    "agent_response" => {
                        let thinking = if !s(su, "thinking_delta").is_empty() {
                            s(su, "thinking_delta")
                        } else {
                            s(su, "thought_delta")
                        };
                        if !thinking.is_empty() {
                            out.push(CliOut::Thinking(thinking.to_owned()));
                        }
                        let delta = s(su, "text_delta");
                        if !delta.is_empty() {
                            self.streamed_text = true;
                            self.emitted_any_text = true;
                            out.push(CliOut::Text(delta.to_owned()));
                        }
                        if state == "DONE" && self.streamed_text {
                            out.push(CliOut::EndMessage);
                            self.streamed_text = false;
                        }
                    }
                    "tool" => {
                        let call_id = self.step_call_id(step_index);
                        let info = &su["tool_info"];
                        let name = {
                            let n = s(su, "tool_name");
                            if n.is_empty() { s(info, "name") } else { n }
                        }
                        .to_owned();
                        let args = info
                            .get("parameters")
                            .or_else(|| info.get("args"))
                            .cloned()
                            .unwrap_or_else(|| json!({}));
                        if self.emitted_tools.insert(call_id.clone()) {
                            let sum = summary(&name, &args, &self.cwd);
                            out.push(CliOut::ToolCall {
                                call_id: call_id.clone(),
                                name,
                                args,
                                summary: sum,
                                parent: None,
                            });
                        }
                        if matches!(state, "DONE" | "ERROR" | "FAILED" | "CANCELLED") {
                            let err = s(info, "error");
                            let is_err = !err.is_empty() || matches!(state, "ERROR" | "FAILED");
                            let output = if !err.is_empty() {
                                err.to_owned()
                            } else {
                                match info.get("output") {
                                    Some(Value::String(text)) => text.clone(),
                                    Some(Value::Null) | None => String::new(),
                                    Some(other) => other.to_string(),
                                }
                            };
                            out.push(CliOut::ToolResult {
                                call_id,
                                output,
                                status: if is_err {
                                    ToolStatus::Error
                                } else {
                                    ToolStatus::Ok
                                },
                                parent: None,
                            });
                        }
                    }
                    "thinking" | "thought" => {
                        let t = if !s(su, "thinking_delta").is_empty() {
                            s(su, "thinking_delta")
                        } else {
                            s(su, "text_delta")
                        };
                        if !t.is_empty() {
                            out.push(CliOut::Thinking(t.to_owned()));
                        }
                    }
                    _ => {}
                }
            }
            "result" => {
                let res = &v["result"];
                // This is the total of the conversation, not of the turn.
                if self.counted_steps.is_empty()
                    && !self.resumed
                    && let Some(usage) = res.get("usage").and_then(extract_usage)
                {
                    out.push(usage);
                }
                let status = s(res, "status");
                let err_msg = s(res, "error");
                if !err_msg.is_empty() || (!status.is_empty() && status != "SUCCESS") {
                    let err = if !err_msg.is_empty() {
                        err_msg.to_owned()
                    } else {
                        format!("Antigravity ended with status {status}")
                    };
                    self.failed = Some(err.clone());
                    self.completed = true;
                    out.push(CliOut::TurnDone(Some(err)));
                } else {
                    let response = s(res, "response");
                    if !response.is_empty() && !self.emitted_any_text {
                        self.emitted_any_text = true;
                        out.push(CliOut::Text(response.to_owned()));
                        out.push(CliOut::EndMessage);
                    }
                    self.completed = true;
                    out.push(CliOut::TurnDone(None));
                }
            }
            "error" => {
                let msg = if !s(&v, "message").is_empty() {
                    s(&v, "message")
                } else if !s(&v, "error").is_empty() {
                    s(&v, "error")
                } else {
                    "Antigravity error"
                };
                out.push(CliOut::Notice(Level::Error, format!("Antigravity: {msg}")));
            }
            _ => {}
        }

        out
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn args_include_conversation_model_mode_and_auto_approve() {
        let a = args(&AgyOptions {
            prompt: "Fix bug",
            conversation: Some("conv-42"),
            model: "gemini-4-neon-high",
            auto_approve: true,
            sandbox: false,
            mode: "auto",
        });
        assert_eq!(
            a,
            vec![
                "-p",
                "Fix bug",
                "--output-format",
                "stream-json",
                "--conversation",
                "conv-42",
                "--model",
                "gemini-4-neon-high",
                "--mode",
                "auto",
                "--dangerously-skip-permissions",
            ]
        );

        let sandboxed = args(&AgyOptions {
            prompt: "Fix bug",
            conversation: None,
            model: "",
            auto_approve: false,
            sandbox: true,
            mode: "auto",
        });
        assert_eq!(
            sandboxed,
            vec![
                "-p",
                "Fix bug",
                "--output-format",
                "stream-json",
                "--mode",
                "auto",
                "--sandbox",
            ]
        );
    }

    #[test]
    fn parse_models_handles_spinner_and_columns() {
        let raw = "\r⠋ Fetching available models...\rgemini-4-neon-high             Gemini 4 Neon (High)\nclaude-opus-5-5-high           Claude Opus 5.5 (High)\n";
        let list = parse_models_output(raw);
        assert_eq!(list.len(), 3);
        assert_eq!(list[0].value, "");
        assert_eq!(list[1].value, "gemini-4-neon-high");
        assert_eq!(list[1].label, "Gemini 4 Neon (High)");
        assert_eq!(list[2].value, "claude-opus-5-5-high");
    }

    #[test]
    fn mapper_handles_real_agy_stream_json_events() {
        let mut m = AgyMapper::new(Path::new("/w"), "t1");
        assert_eq!(
            m.feed_line(r#"{"event":"init","conversation_id":"b3e8","init":{"cwd":"/w"}}"#),
            vec![CliOut::Session("b3e8".into())]
        );
        let a = m.feed_line(
            r#"{"event":"step_update","step_update":{"conversation_id":"b3e8","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"ok"}}"#,
        );
        assert!(a.contains(&CliOut::Text("ok".into())));
        let b = m.feed_line(
            r#"{"event":"step_update","step_update":{"conversation_id":"b3e8","step_index":2,"state":"ACTIVE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/Cargo.toml"}}}}"#,
        );
        assert!(b.iter().any(|o| matches!(
            o,
            CliOut::ToolCall { call_id, name, summary, .. }
            if call_id == "t1-s2" && name == "read_file" && summary == "Read Cargo.toml"
        )));
        let c = m.feed_line(
            r#"{"event":"step_update","step_update":{"conversation_id":"b3e8","step_index":2,"state":"DONE","step_type":"tool","tool_name":"read_file","tool_info":{"name":"read_file","parameters":{"Path":"/w/Cargo.toml"},"output":"14 lines"}}}"#,
        );
        assert!(c.iter().any(|o| matches!(
            o,
            CliOut::ToolResult { call_id, output, status: ToolStatus::Ok, .. }
            if call_id == "t1-s2" && output == "14 lines"
        )));
        let d = m.feed_line(
            r#"{"event":"result","result":{"conversation_id":"b3e8","status":"SUCCESS","response":"ok\n","usage":{"input_tokens":100,"output_tokens":20}}}"#,
        );
        assert!(m.completed);
        assert!(d.contains(&CliOut::TurnDone(None)));
    }

    #[test]
    fn usage_is_the_sum_of_the_steps_and_not_the_running_total() {
        let step = |index: u64, input: u64, cached: u64, output: u64| {
            json!({"event":"step_update","step_update":{"step_index":index,"state":"DONE","step_type":"agent_response","usage":{"input_tokens":input,"cache_read_tokens":cached,"output_tokens":output}}}).to_string()
        };
        let total = json!({"event":"result","result":{"status":"SUCCESS","usage":{"input_tokens":17365,"cache_read_tokens":21593,"output_tokens":394}}}).to_string();
        let counts = |m: &mut AgyMapper, lines: &[String]| -> Vec<_> {
            lines
                .iter()
                .flat_map(|line| m.feed_line(line))
                .filter_map(|out| match out {
                    CliOut::Usage {
                        prompt,
                        cached,
                        completion,
                        context,
                        ..
                    } => Some((prompt?, cached?, completion?, context?)),
                    _ => None,
                })
                .collect()
        };
        let mut m = AgyMapper::new(Path::new("/w"), "t");
        m.resumed = true;
        let lines = [
            step(3, 2448, 10596, 39),
            step(3, 2448, 10596, 39),
            step(5, 2117, 10997, 142),
            total.clone(),
        ];
        assert_eq!(
            counts(&mut m, &lines),
            [(13044, 10596, 39, 13044), (13114, 10997, 142, 13114)]
        );
        // Without counts for the steps, only a new conversation can use the total.
        let mut fresh = AgyMapper::new(Path::new("/w"), "t");
        assert_eq!(
            counts(&mut fresh, std::slice::from_ref(&total)),
            [(38958, 21593, 394, 38958)]
        );
        let mut resumed = AgyMapper::new(Path::new("/w"), "t");
        resumed.resumed = true;
        assert!(counts(&mut resumed, &[total]).is_empty());
        let nothing = json!({"event":"result","result":{"status":"ERROR","usage":{"input_tokens":0,"output_tokens":0}}});
        let mut failed = AgyMapper::new(Path::new("/w"), "t");
        assert!(counts(&mut failed, &[nothing.to_string()]).is_empty());
    }

    #[test]
    fn default_model_name_becomes_its_id() {
        assert_eq!(slug("Gemini 4 Neon (Medium)"), "gemini-4-neon-medium");
        assert_eq!(slug("Claude Opus 5.5 (High)"), "claude-opus-5-5-high");
        assert_eq!(slug("gemini-3.5-flash-lite"), "gemini-3.5-flash-lite");
    }

    #[test]
    fn plain_text_fallback_marks_emitted_any_text_so_result_does_not_repeat() {
        let mut m = AgyMapper::new(Path::new("/w"), "t2");
        let a = m.feed_line("Plain text reply");
        assert_eq!(a, vec![CliOut::Text("Plain text reply\n".into())]);
        let b = m.feed_line(
            r#"{"event":"result","result":{"conversation_id":"c1","status":"SUCCESS","response":"Plain text reply"}}"#,
        );
        assert!(
            !b.iter().any(|o| matches!(o, CliOut::Text(_))),
            "result repeated plain-text answer: {b:?}"
        );
        assert!(b.contains(&CliOut::TurnDone(None)));
    }

    #[test]
    fn wrapped_quota_table_uses_remaining_percentages() {
        let raw = r#"{"conversation_id":"","status":"SUCCESS","response":"Gemini Models\tWeekly Limit Remaining\t100%\nOther Models\tWeekly Limit Remaining\t35%"}"#;
        let usage = parse_usage_output(raw);
        assert_eq!(usage.windows.len(), 2);
        assert_eq!(usage.windows[0].label, "Weekly limit");
        assert_eq!(usage.windows[0].used_percent, 0.0);
        assert_eq!(usage.windows[1].label, "Other Models · Weekly limit");
        assert_eq!(usage.windows[1].used_percent, 65.0);
        assert!(parse_usage_output(r#"{"error":"50%"}"#).windows.is_empty());
    }

    #[test]
    fn parse_usage_handles_json_and_text_formats() {
        let json_raw = r#"{"plan":"Pro","models":[{"displayName":"Gemini 4 Neon","remainingFraction":0.75,"resetTime":"2026-12-12T18:00:00Z"},{"displayName":"Claude Opus 5.5","usedPercent":40.0}]}"#;
        let parsed = parse_usage_output(json_raw);
        assert_eq!(parsed.plan.as_deref(), Some("Pro"));
        assert_eq!(parsed.windows.len(), 2);
        assert_eq!(parsed.windows[0].label, "Gemini 4 Neon");
        assert!((parsed.windows[0].used_percent - 25.0).abs() < 0.01);
        assert_eq!(
            parsed.windows[0].resets_at.as_deref(),
            Some("2026-12-12T18:00:00Z")
        );
        assert_eq!(parsed.windows[1].label, "Claude Opus 5.5");
        assert!((parsed.windows[1].used_percent - 40.0).abs() < 0.01);

        let text_raw = "Gemini 4 Neon: 80% remaining\nClaude Opus 5.5: 35% used\n";
        let text_parsed = parse_usage_output(text_raw);
        assert_eq!(text_parsed.windows.len(), 2);
        assert!((text_parsed.windows[0].used_percent - 20.0).abs() < 0.01);
        assert!((text_parsed.windows[1].used_percent - 35.0).abs() < 0.01);
    }
}
