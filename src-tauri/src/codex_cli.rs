//! Native chat on top of `codex exec --json` (Codex CLI 0.169).
//!
//! Verified with codex-cli 0.169.0-alpha.11.1 (fixture tests/fixtures/codex_exec.jsonl): one
//! process per turn; JSONL events `thread.started{thread_id}`, `turn.started`,
//! `item.started|updated|completed{item}`, `turn.completed{usage}`, `turn.failed{error}`,
//! `error{message}`. Item ids (`item_0`, …) restart in every process, so they are prefixed per
//! turn. `codex exec resume <thread_id>` continues a thread; it has no `-s`, so the sandbox goes
//! through `-c sandbox_mode=…`. The prompt is passed on stdin (`-`) after `--`, because `-i`
//! takes several values.

use crate::chat::{Level, ToolStatus};
use crate::cli::{
    AgentUsage, CliModel, CliOut, CliProcess, QuotaWindow, format_reset_value, now_ms, one_line,
    rel,
};
use crate::platform::HostEnv;
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn toml_string(value: &str) -> String {
    // A JSON string literal is a valid TOML basic string.
    Value::String(value.to_owned()).to_string()
}

pub struct ExecOptions<'a> {
    /// When to summarize the conversation, as a config option.
    pub compact: Option<&'a str>,
    pub thread: Option<&'a str>,
    pub sandbox: &'a str,
    pub approval: &'a str,
    pub model: &'a str,
    /// Reasoning effort (`model_reasoning_effort`); `""` = the CLI default.
    pub effort: &'a str,
    pub images: &'a [PathBuf],
    /// Optional Levity Streamable HTTP MCP bridge URL.
    pub mcp_url: Option<&'a str>,
    /// Optional HTTP headers for the Levity MCP bridge.
    pub mcp_headers: &'a [(String, String)],
    /// Levity's guidelines for the agent.
    pub guidelines: Option<&'a str>,
}

/// Levity's guidelines as `codex` options.
pub fn guideline_args(text: &str) -> [String; 2] {
    [
        "-c".into(),
        format!("developer_instructions={}", toml_string(text)),
    ]
}

/// Options that connect `codex` to the Levity MCP bridge.
pub fn bridge_args(url: &str, headers: &[(String, String)], sandbox: &str) -> Vec<String> {
    let mut options = vec![
        format!("url={}", toml_string(url.trim())),
        format!("tool_timeout_sec={}", crate::mcp::CLIENT_TIMEOUT_SECS),
    ];
    // `codex exec` cannot ask, so it refuses every tool that is not approved up front.
    let mut tools = vec![
        crate::mcp::LIST_AGENTS,
        crate::mcp::ASK_AGENT,
        crate::mcp::WAIT_AGENTS,
    ];
    let mut headers = headers.to_vec();
    if sandbox == "read-only" {
        // The bridge then refuses `allow_edits`, so asking is no way around the sandbox.
        headers.push((crate::mcp::READ_ONLY_HEADER.into(), "1".into()));
    } else {
        tools.extend([crate::pull_request::OPEN_PR, crate::pull_request::MERGE_PR]);
    }
    for tool in tools {
        options.push(format!("tools.{tool}.approval_mode=\"approve\""));
    }
    if !headers.is_empty() {
        let pairs: Vec<String> = headers
            .iter()
            .map(|(k, v)| format!("{}={}", toml_string(k), toml_string(v)))
            .collect();
        options.push(format!("http_headers={{{}}}", pairs.join(",")));
    }
    options
        .into_iter()
        .flat_map(|o| ["-c".into(), format!("mcp_servers.levity.{o}")])
        .collect()
}

/// Arguments for one `codex exec` turn; the prompt is written to stdin.
pub fn args(o: &ExecOptions) -> Vec<String> {
    let mut args: Vec<String> = vec!["exec".into()];
    if let Some(thread) = o.thread.filter(|t| !t.is_empty()) {
        args.extend(["resume".into(), thread.to_owned()]);
    }
    args.extend(["--json".into(), "--skip-git-repo-check".into()]);
    let sandbox = if o.sandbox.trim().is_empty() {
        "workspace-write"
    } else {
        o.sandbox.trim()
    };
    if o.thread.is_some_and(|t| !t.is_empty()) {
        args.extend([
            "-c".into(),
            format!("sandbox_mode={}", toml_string(sandbox)),
        ]);
    } else {
        args.extend(["-s".into(), sandbox.to_owned()]);
    }
    if !o.approval.trim().is_empty() {
        args.extend([
            "-c".into(),
            format!("approval_policy={}", toml_string(o.approval.trim())),
        ]);
    }
    if !o.model.trim().is_empty() {
        args.extend(["-m".into(), o.model.trim().to_owned()]);
    }
    if !o.effort.trim().is_empty() {
        args.extend([
            "-c".into(),
            format!("model_reasoning_effort={}", toml_string(o.effort.trim())),
        ]);
    }
    if let Some(option) = o.compact {
        args.extend(["-c".into(), option.to_owned()]);
    }
    if let Some(url) = o.mcp_url.filter(|u| !u.trim().is_empty()) {
        args.extend(bridge_args(url, o.mcp_headers, sandbox));
    }
    if let Some(text) = o.guidelines {
        args.extend(guideline_args(text));
    }
    for image in o.images {
        args.extend(["-i".into(), image.to_string_lossy().into_owned()]);
    }
    args.extend(["--".into(), "-".into()]);
    args
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// `/bin/zsh -lc 'cat x'` → `cat x`.
pub fn unwrap_shell(command: &str) -> String {
    for prefix in [
        "/bin/zsh -lc ",
        "/bin/bash -lc ",
        "bash -lc ",
        "zsh -lc ",
        "/bin/sh -c ",
    ] {
        if let Some(rest) = command.strip_prefix(prefix) {
            let rest = rest.trim();
            if rest.len() >= 2
                && ((rest.starts_with('\'') && rest.ends_with('\''))
                    || (rest.starts_with('"') && rest.ends_with('"')))
            {
                return rest[1..rest.len() - 1].replace("'\\''", "'");
            }
            return rest.to_owned();
        }
    }
    command.to_owned()
}

/// Maps `codex exec --json` lines to [`CliOut`]s.
pub struct CodexMapper {
    cwd: PathBuf,
    prefix: String,
    started: std::collections::HashSet<String>,
    pub failed: Option<String>,
    pub completed: bool,
}

impl CodexMapper {
    pub fn new(cwd: &Path, prefix: &str) -> Self {
        CodexMapper {
            cwd: cwd.to_owned(),
            prefix: prefix.to_owned(),
            started: Default::default(),
            failed: None,
            completed: false,
        }
    }

    pub fn feed_line(&mut self, line: &str) -> Vec<CliOut> {
        match serde_json::from_str::<Value>(line.trim()) {
            Ok(v) => self.feed(&v),
            Err(_) => Vec::new(),
        }
    }

    fn tool(&self, item: &Value) -> Option<(String, Value, String)> {
        Some(match s(item, "type") {
            "command_execution" => {
                let command = unwrap_shell(s(item, "command"));
                let summary = format!("$ {}", one_line(&command, 80));
                ("bash".into(), json!({"command": command}), summary)
            }
            "file_change" => {
                let changes = item.get("changes").cloned().unwrap_or(json!([]));
                let paths: Vec<String> = changes
                    .as_array()
                    .into_iter()
                    .flatten()
                    .map(|c| rel(&self.cwd, s(c, "path")))
                    .collect();
                let summary = format!("Edit {}", paths.join(", "));
                ("apply_patch".into(), json!({"changes": changes}), summary)
            }
            "mcp_tool_call" => {
                let name = format!("{}.{}", s(item, "server"), s(item, "tool"));
                let args = item.get("arguments").cloned().unwrap_or(json!({}));
                (name.clone(), args, name)
            }
            "web_search" => {
                let query = s(item, "query").to_owned();
                (
                    "web_search".into(),
                    json!({"query": query}),
                    format!("Search {query}"),
                )
            }
            _ => return None,
        })
    }

    fn result(&self, item: &Value) -> (String, ToolStatus) {
        let status = match s(item, "status") {
            "declined" => ToolStatus::Denied,
            "failed" => ToolStatus::Error,
            _ if item["exit_code"].as_i64().is_some_and(|c| c != 0) => ToolStatus::Error,
            _ => ToolStatus::Ok,
        };
        let output = match s(item, "type") {
            "command_execution" => {
                let mut out = s(item, "aggregated_output").to_owned();
                if let Some(code) = item["exit_code"].as_i64().filter(|c| *c != 0) {
                    out.push_str(&format!("\n[exit code {code}]"));
                }
                out
            }
            "file_change" => item["changes"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|c| format!("{} {}", s(c, "kind"), rel(&self.cwd, s(c, "path"))))
                .collect::<Vec<_>>()
                .join("\n"),
            "mcp_tool_call" => match item.get("error").filter(|e| !e.is_null()) {
                Some(e) => s(e, "message").to_owned(),
                None => item
                    .get("result")
                    .map(|r| r.to_string())
                    .unwrap_or_default(),
            },
            _ => String::new(),
        };
        (output, status)
    }

    pub fn feed(&mut self, v: &Value) -> Vec<CliOut> {
        let mut out = Vec::new();
        match s(v, "type") {
            "thread.started" => out.push(CliOut::Session(s(v, "thread_id").to_owned())),
            "turn.completed" => {
                let usage = &v["usage"];
                let prompt = usage["input_tokens"].as_u64();
                let context = usage
                    .get("last_input_tokens")
                    .and_then(Value::as_u64)
                    .or(prompt);
                let context_limit = usage
                    .get("model_context_window")
                    .or_else(|| usage.get("context_window"))
                    .and_then(Value::as_u64);
                out.push(CliOut::Usage {
                    cached: usage["cached_input_tokens"].as_u64(),
                    prompt,
                    completion: usage["output_tokens"].as_u64(),
                    cost_usd: None,
                    context,
                    context_limit,
                });
                out.push(CliOut::EndMessage);
                self.completed = true;
                out.push(CliOut::TurnDone(None));
            }
            "turn.failed" => {
                let message = s(&v["error"], "message");
                let error = format!(
                    "Codex: {}",
                    if message.is_empty() {
                        "turn failed"
                    } else {
                        message
                    }
                );
                self.failed = Some(error.clone());
                out.push(CliOut::EndMessage);
                out.push(CliOut::TurnDone(Some(error)));
            }
            // Transient (e.g. reconnecting); a fatal one is followed by turn.failed.
            "error" => {
                let message = s(v, "message").trim();
                if message.starts_with("Reconnecting") || message.starts_with("Falling back") {
                    out.push(CliOut::Status(one_line(message, 200)));
                } else {
                    out.push(CliOut::Notice(Level::Info, message.to_owned()));
                }
            }
            "item.started" | "item.updated" | "item.completed" => {
                let item = &v["item"];
                let id = format!("{}-{}", self.prefix, s(item, "id"));
                let completed = s(v, "type") == "item.completed";
                match s(item, "type") {
                    "agent_message" if completed => {
                        out.push(CliOut::Text(s(item, "text").to_owned()));
                        out.push(CliOut::EndMessage);
                    }
                    "reasoning" if completed => {
                        out.push(CliOut::Thinking(s(item, "text").to_owned()));
                    }
                    "error" if completed => {
                        out.push(CliOut::Notice(Level::Error, s(item, "message").to_owned()));
                    }
                    _ => {
                        if let Some((name, args, summary)) = self.tool(item) {
                            if self.started.insert(id.clone()) {
                                out.push(CliOut::EndMessage);
                                out.push(CliOut::ToolCall {
                                    call_id: id.clone(),
                                    name,
                                    args,
                                    summary,
                                    parent: None,
                                });
                            }
                            if completed {
                                let (output, status) = self.result(item);
                                out.push(CliOut::ToolResult {
                                    call_id: id,
                                    output,
                                    status,
                                    parent: None,
                                });
                            }
                        }
                    }
                }
            }
            _ => {}
        }
        out.retain(|o| !matches!(o, CliOut::Text(t) | CliOut::Thinking(t) if t.is_empty()));
        out
    }
}

/// Model choices for Codex: "" (CLI default) plus the listed models from `codex debug models`.
pub async fn models(binary: Option<PathBuf>) -> Vec<String> {
    cli_models(binary)
        .await
        .into_iter()
        .map(|m| m.value)
        .collect()
}

/// Reads top-level `model = "..."` from `~/.codex/config.toml` if present.
pub fn parse_config_default_model(toml_text: &str) -> Option<String> {
    parse_config_key(toml_text, "model")
}

fn parse_config_key(toml_text: &str, wanted: &str) -> Option<String> {
    for raw_line in toml_text.lines() {
        let line = raw_line.trim();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        // Stop at the first `[section]` header; top-level keys come before sections.
        if line.starts_with('[') {
            break;
        }
        let Some((key, val)) = line.split_once('=') else {
            continue;
        };
        if key.trim() != wanted {
            continue;
        }
        let val = val.split('#').next().unwrap_or(val).trim();
        let unquoted = val
            .strip_prefix('"')
            .and_then(|s| s.strip_suffix('"'))
            .or_else(|| val.strip_prefix('\'').and_then(|s| s.strip_suffix('\'')))
            .unwrap_or(val)
            .trim();
        if !unquoted.is_empty() {
            return Some(unquoted.to_owned());
        }
    }
    None
}

fn config_text() -> Option<String> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    std::fs::read_to_string(home.join(".codex/config.toml")).ok()
}

fn configured_default_model() -> Option<String> {
    parse_config_default_model(&config_text()?)
}

/// The user sends Codex requests to a model provider of their own.
pub fn has_own_provider() -> bool {
    config_text().is_some_and(|text| {
        [
            "model_provider",
            "openai_base_url",
            "chatgpt_base_url",
            "profile",
        ]
        .iter()
        .any(|key| parse_config_key(&text, key).is_some())
    })
}

/// `{ value: "", label: "Default (...)" }` followed by the listed models of `codex debug models`.
pub async fn cli_models(binary: Option<PathBuf>) -> Vec<CliModel> {
    let listed = if let Some(binary) = binary {
        let mut command = tokio::process::Command::new(binary);
        command
            .host_env()
            .args(["debug", "models"])
            .stdin(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .kill_on_drop(true);
        for key in crate::cli::scrubbed_variables() {
            command.env_remove(key);
        }
        match tokio::time::timeout(std::time::Duration::from_secs(5), command.output()).await {
            Ok(Ok(output)) => parse_models(&String::from_utf8_lossy(&output.stdout)),
            _ => Vec::new(),
        }
    } else {
        Vec::new()
    };

    let configured = configured_default_model();
    let matched = configured
        .as_deref()
        .and_then(|slug| listed.iter().find(|m| m.value == slug))
        .or_else(|| listed.first());
    let resolved_slug = configured
        .clone()
        .or_else(|| matched.map(|m| m.value.clone()));
    let default_label = match (matched, resolved_slug.as_deref()) {
        (Some(m), _) => format!("Default ({})", m.label),
        (None, Some(slug)) => format!("Default ({slug})"),
        (None, None) => "Default (CLI default)".into(),
    };
    let default_desc = match resolved_slug.as_deref() {
        Some(slug) => Some(format!("Codex CLI default ({slug})")),
        None => Some("Codex CLI default model".into()),
    };

    let mut out = vec![CliModel {
        value: String::new(),
        label: default_label,
        description: default_desc,
        efforts: matched.map(|m| m.efforts.clone()).unwrap_or_default(),
        default_effort: matched.and_then(|m| m.default_effort.clone()),
        context_window: matched.and_then(|m| m.context_window),
        resolved_model: resolved_slug,
    }];
    out.extend(listed);
    out
}

/// Known fallback context window for Codex models when not reported by the CLI.
pub fn fallback_context_window(model: &str) -> u64 {
    let lower = model.to_lowercase();
    if lower.contains("gpt-5") || lower.contains("codex") {
        272_000
    } else if lower.contains("o3") || lower.contains("o4") {
        200_000
    } else {
        200_000
    }
}

fn parse_models(text: &str) -> Vec<CliModel> {
    let Some(start) = text.find('{') else {
        return Vec::new();
    };
    let Ok(v) = serde_json::from_str::<Value>(&text[start..]) else {
        return Vec::new();
    };
    let text_of = |v: &Value| match v {
        Value::String(t) => Some(t.trim().to_owned()),
        Value::Object(_) => Some(s(v, "effort").trim().to_owned()),
        _ => None,
    };
    v["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|m| s(m, "visibility") != "hide")
        .filter_map(|m| {
            let slug = m["slug"].as_str()?.trim();
            if slug.is_empty() {
                return None;
            }
            let context_window = m
                .get("context_window")
                .or_else(|| m.get("contextWindow"))
                .or_else(|| m.get("max_context_tokens"))
                .and_then(Value::as_u64);
            Some(CliModel {
                value: slug.to_owned(),
                label: match s(m, "display_name").trim() {
                    "" => slug.to_owned(),
                    name => name.to_owned(),
                },
                description: Some(s(m, "description").trim().to_owned()).filter(|d| !d.is_empty()),
                efforts: m["supported_reasoning_levels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(text_of)
                    .filter(|e| !e.is_empty())
                    .collect(),
                default_effort: m
                    .get("default_reasoning_level")
                    .and_then(text_of)
                    .filter(|e| !e.is_empty()),
                context_window,
                resolved_model: None,
            })
        })
        .collect()
}

/// Parses Codex rate-limit payload (from `app-server` `account/rateLimits/read` or session JSONL).
pub fn parse_rate_limits(v: &Value) -> (Vec<QuotaWindow>, Option<String>) {
    let root = v
        .get("rateLimits")
        .or_else(|| v.get("rate_limits"))
        .unwrap_or(v);
    let plan = root
        .get("planType")
        .or_else(|| root.get("plan_type"))
        .and_then(Value::as_str)
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(str::to_owned);

    let window_label = |w: &Value, fallback: &str| -> String {
        let mins = w
            .get("windowDurationMins")
            .or_else(|| w.get("window_minutes"))
            .and_then(Value::as_u64);
        match mins {
            Some(m) if m >= 1440 && m % 1440 == 0 => format!("{}d", m / 1440),
            Some(m) if m >= 60 && m % 60 == 0 => format!("{}h", m / 60),
            Some(m) if m > 0 => format!("{m}m"),
            _ => fallback.to_owned(),
        }
    };

    let parse_window = |w: &Value, fallback: &str| -> Option<QuotaWindow> {
        if !w.is_object() {
            return None;
        }
        let used = w
            .get("usedPercent")
            .or_else(|| w.get("used_percent"))
            .and_then(Value::as_f64)?;
        let used_percent = used.clamp(0.0, 100.0);
        let resets_at = w
            .get("resetsAt")
            .or_else(|| w.get("resets_at"))
            .and_then(format_reset_value);
        Some(QuotaWindow {
            label: window_label(w, fallback),
            used_percent,
            status: Some(if used_percent >= 100.0 {
                "rejected".into()
            } else if used_percent >= 80.0 {
                "allowed_warning".into()
            } else {
                "allowed".into()
            }),
            resets_at,
        })
    };

    let mut windows = Vec::new();
    if let Some(p) = root.get("primary").and_then(|w| parse_window(w, "5h")) {
        windows.push(p);
    }
    if let Some(sec) = root.get("secondary").and_then(|w| parse_window(w, "7d")) {
        windows.push(sec);
    }
    (windows, plan)
}

/// Reads the most recent `rate_limits` snapshot from `~/.codex/sessions/**/*.jsonl`.
fn read_session_rate_limits() -> Option<(Vec<QuotaWindow>, Option<String>)> {
    let home = std::env::var_os("HOME").map(PathBuf::from)?;
    let root = home.join(".codex/sessions");
    if !root.is_dir() {
        return None;
    }
    let mut files: Vec<(std::time::SystemTime, PathBuf)> = Vec::new();
    let mut stack = vec![root];
    while let Some(dir) = stack.pop() {
        let Ok(entries) = std::fs::read_dir(&dir) else {
            continue;
        };
        for entry in entries.flatten() {
            let path = entry.path();
            if path.is_dir() {
                stack.push(path);
            } else if path.extension().and_then(|e| e.to_str()) == Some("jsonl")
                && let Ok(meta) = entry.metadata()
                && let Ok(modified) = meta.modified()
            {
                files.push((modified, path));
            }
        }
    }
    files.sort_by(|a, b| b.0.cmp(&a.0));
    for (_, path) in files.into_iter().take(5) {
        let Ok(content) = std::fs::read_to_string(&path) else {
            continue;
        };
        for line in content.lines().rev() {
            if !line.contains("rate_limits") && !line.contains("rateLimits") {
                continue;
            }
            let Ok(v) = serde_json::from_str::<Value>(line) else {
                continue;
            };
            let candidate = v
                .get("payload")
                .and_then(|p| p.get("rate_limits").or_else(|| p.get("rateLimits")))
                .or_else(|| v.get("rate_limits"))
                .or_else(|| v.get("rateLimits"));
            if let Some(rl) = candidate {
                let (windows, plan) = parse_rate_limits(rl);
                if !windows.is_empty() {
                    return Some((windows, plan));
                }
            }
        }
    }
    None
}

/// Queries Codex subscription rate limits via `codex app-server` (`account/rateLimits/read`),
/// falling back to the latest Codex session rollout JSONL.
pub async fn cli_usage(binary: Option<PathBuf>) -> AgentUsage {
    if let Some(binary) = binary {
        let cwd = std::env::var_os("HOME")
            .map(PathBuf::from)
            .unwrap_or_else(|| PathBuf::from("/"));
        let args: Vec<String> = ["app-server", "--listen", "stdio://"]
            .map(String::from)
            .to_vec();
        if let Ok(mut proc) = CliProcess::spawn(&binary, &args, &cwd) {
            let query = async {
                proc.write_line(&json!({
                    "id": 1,
                    "method": "initialize",
                    "params": {
                        "clientInfo": {"name": "levity", "title": "Levity", "version": env!("CARGO_PKG_VERSION")},
                        "capabilities": {"experimentalApi": false}
                    }
                }))
                .await
                .ok()?;
                let mut sent_read = false;
                while let Some(line) = proc.lines.recv().await {
                    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                        continue;
                    };
                    if v.get("id").and_then(Value::as_u64) == Some(1) && !sent_read {
                        sent_read = true;
                        let _ = proc
                            .write_line(&json!({"id": 2, "method": "account/rateLimits/read", "params": {}}))
                            .await;
                    } else if v.get("id").and_then(Value::as_u64) == Some(2) {
                        if let Some(result) = v.get("result") {
                            let (windows, plan) = parse_rate_limits(result);
                            if !windows.is_empty() {
                                return Some((windows, plan));
                            }
                        }
                        return None;
                    }
                }
                None
            };
            let res = tokio::time::timeout(std::time::Duration::from_secs(6), query)
                .await
                .ok()
                .flatten();
            proc.kill().await;
            if let Some((windows, plan)) = res {
                return AgentUsage {
                    agent: "codex".into(),
                    windows,
                    plan,
                    note: None,
                    updated_at: now_ms(),
                };
            }
        }
    }

    if let Some((windows, plan)) = read_session_rate_limits() {
        return AgentUsage {
            agent: "codex".into(),
            windows,
            plan,
            note: Some("From latest Codex session".into()),
            updated_at: now_ms(),
        };
    }

    AgentUsage {
        agent: "codex".into(),
        windows: Vec::new(),
        plan: None,
        note: Some("Codex usage limits unavailable (sign in to Codex CLI)".into()),
        updated_at: now_ms(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn real_exec_stream_maps_command_and_answer() {
        let mut out = Vec::new();
        let mut thread = None;
        // The fixture holds two processes (a turn and its resume); each gets a fresh prefix.
        let mut mapper = CodexMapper::new(Path::new("/w"), "t1");
        for line in include_str!("../tests/fixtures/codex_exec.jsonl").lines() {
            if line.contains("thread.started") && thread.is_some() {
                mapper = CodexMapper::new(Path::new("/w"), "t2");
            }
            let mapped = mapper.feed_line(line);
            for o in &mapped {
                if let CliOut::Session(id) = o {
                    thread = Some(id.clone());
                }
            }
            out.extend(mapped);
        }
        assert_eq!(thread.as_deref(), Some("id001"));
        let kinds: Vec<&str> = out
            .iter()
            .map(|o| match o {
                CliOut::Text(_) => "text",
                CliOut::Thinking(_) => "thinking",
                CliOut::EndMessage => "end",
                CliOut::ToolCall { .. } => "call",
                CliOut::ToolResult { .. } => "result",
                CliOut::Approval { .. } => "approval",
                CliOut::SubagentText { .. } => "subagent",
                CliOut::Session(_) => "session",
                CliOut::Usage { .. } => "usage",
                CliOut::RateLimit(_) => "rate_limit",
                CliOut::Notice(..) => "notice",
                CliOut::Status(_) => "status",
                CliOut::TurnDone(_) => "done",
                _ => "claude only",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "session", "end", "call", "result", "text", "end", "usage", "end", "done",
                "session", "text", "end", "usage", "end", "done"
            ]
        );
        assert!(out.contains(&CliOut::ToolResult {
            call_id: "t1-item_id002".into(),
            output: "<text3>".into(),
            status: ToolStatus::Ok,
            parent: None,
        }));
        assert!(out.contains(&CliOut::Usage {
            cached: Some(30848),
            prompt: Some(36990),
            completion: Some(44),
            cost_usd: None,
            context: Some(36990),
            context_limit: None,
        }));
        // Item ids repeat across processes; prefixes keep call ids unique.
        assert!(out.iter().any(
            |o| matches!(o, CliOut::ToolCall { call_id, name, .. } if call_id == "t1-item_id002" && name == "bash")
        ));
    }

    #[test]
    fn synthetic_items_failures_and_args() {
        let mut m = CodexMapper::new(Path::new("/w"), "p");
        let out = m.feed(
            &json!({"type":"item.completed","item":{"id":"item_3","type":"file_change",
            "changes":[{"path":"/w/src/a.rs","kind":"update"}],"status":"completed"}}),
        );
        assert!(matches!(&out[1], CliOut::ToolCall { summary, .. } if summary == "Edit src/a.rs"));
        assert!(
            matches!(&out[2], CliOut::ToolResult { output, status: ToolStatus::Ok, .. } if output == "update src/a.rs")
        );
        let out = m.feed(&json!({"type":"item.completed","item":{"id":"item_4","type":"command_execution",
            "command":"/bin/zsh -lc 'false'","aggregated_output":"","exit_code":1,"status":"failed"}}));
        assert!(matches!(&out[1], CliOut::ToolCall { summary, .. } if summary == "$ false"));
        assert!(matches!(
            &out[2],
            CliOut::ToolResult {
                status: ToolStatus::Error,
                ..
            }
        ));
        let out = m.feed(
            &json!({"type":"item.completed","item":{"id":"r","type":"reasoning","text":"plan"}}),
        );
        assert_eq!(out, [CliOut::Thinking("plan".into())]);
        let out = m.feed(&json!({"type":"turn.failed","error":{"message":"quota"}}));
        assert_eq!(
            out.last(),
            Some(&CliOut::TurnDone(Some("Codex: quota".into())))
        );
        assert_eq!(
            unwrap_shell("/bin/zsh -lc 'echo '\\''hi'\\'''"),
            "echo 'hi'"
        );

        let images = [PathBuf::from("/tmp/a.png")];
        let new = args(&ExecOptions {
            compact: None,
            thread: None,
            sandbox: "workspace-write",
            approval: "on-request",
            model: "gpt-x",
            effort: "",
            images: &images,
            mcp_url: None,
            mcp_headers: &[],
            guidelines: None,
        })
        .join(" ");
        assert_eq!(
            new,
            "exec --json --skip-git-repo-check -s workspace-write -c approval_policy=\"on-request\" -m gpt-x -i /tmp/a.png -- -"
        );
        let resume = args(&ExecOptions {
            compact: None,
            thread: Some("th"),
            sandbox: "read-only",
            approval: "",
            model: "",
            effort: "high",
            images: &[],
            mcp_url: None,
            mcp_headers: &[],
            guidelines: None,
        })
        .join(" ");
        assert_eq!(
            resume,
            "exec resume th --json --skip-git-repo-check -c sandbox_mode=\"read-only\" -c model_reasoning_effort=\"high\" -- -"
        );
        let headers = vec![
            ("Authorization".into(), "Bearer secret".into()),
            ("X-Levity-Caller".into(), "codex".into()),
        ];
        let with_mcp = args(&ExecOptions {
            compact: Some("model_auto_compact_token_limit=150000"),
            thread: None,
            sandbox: "read-only",
            approval: "",
            model: "",
            effort: "",
            images: &[],
            mcp_url: Some("http://127.0.0.1:4567/mcp"),
            mcp_headers: &headers,
            guidelines: None,
        })
        .join(" ");
        assert!(
            with_mcp.contains("-c mcp_servers.levity.url=\"http://127.0.0.1:4567/mcp\""),
            "{with_mcp}"
        );
        assert!(with_mcp.contains("-c model_auto_compact_token_limit=150000"));
        assert!(
            with_mcp.contains("-c mcp_servers.levity.tool_timeout_sec=660"),
            "{with_mcp}"
        );
        assert!(
            with_mcp.contains(
                "-c mcp_servers.levity.http_headers={\"Authorization\"=\"Bearer secret\",\"X-Levity-Caller\"=\"codex\",\"X-Levity-Read-Only\"=\"1\"}"
            ),
            "{with_mcp}"
        );
        // A read-only tab may ask other agents, but not publish anything.
        assert!(
            with_mcp.contains("tools.ask_agent.approval_mode=\"approve\""),
            "{with_mcp}"
        );
        assert!(!with_mcp.contains("_pr.approval_mode"), "{with_mcp}");
        let writes = args(&ExecOptions {
            compact: None,
            thread: None,
            sandbox: "",
            approval: "never",
            model: "",
            effort: "",
            images: &[],
            mcp_url: Some("http://127.0.0.1:4567/mcp"),
            mcp_headers: &[],
            guidelines: Some("Line \"one\"\ntwo"),
        })
        .join(" ");
        assert!(!writes.contains("Read-Only"), "{writes}");
        for part in [
            "-c mcp_servers.levity.tools.list_agents.approval_mode=\"approve\"",
            "-c mcp_servers.levity.tools.ask_agent.approval_mode=\"approve\"",
            "-c mcp_servers.levity.tools.open_pr.approval_mode=\"approve\"",
            "-c mcp_servers.levity.tools.merge_pr.approval_mode=\"approve\"",
            r#"-c developer_instructions="Line \"one\"\ntwo""#,
        ] {
            assert!(writes.contains(part), "{writes}");
        }
    }

    #[test]
    fn reconnects_are_status_and_models_parse() {
        let mut m = CodexMapper::new(Path::new("/w"), "p");
        assert_eq!(
            m.feed(&json!({"type":"error","message":"Reconnecting... 2/5 (workspace routing discovery timed out)"})),
            [CliOut::Status(
                "Reconnecting... 2/5 (workspace routing discovery timed out)".into()
            )]
        );
        assert_eq!(
            m.feed(&json!({"type":"error","message":"Falling back from WebSockets to HTTPS transport."})),
            [CliOut::Status(
                "Falling back from WebSockets to HTTPS transport.".into()
            )]
        );
        assert_eq!(
            m.feed(&json!({"type":"error","message":"stream disconnected"})),
            [CliOut::Notice(Level::Info, "stream disconnected".into())]
        );

        let models = parse_models(
            r#"noise
{"models":[
  {"slug":"gpt-a","display_name":"GPT A","description":"Fast.","visibility":"list",
   "default_reasoning_level":"medium",
   "supported_reasoning_levels":[{"effort":"low","description":"x"},{"effort":"medium"},{"effort":"high"}]},
  {"slug":"gpt-b","visibility":"hide"},
  {"slug":"gpt-c","visibility":"other","supported_reasoning_levels":["minimal"]}
]}"#,
        );
        assert_eq!(
            models,
            [
                CliModel {
                    value: "gpt-a".into(),
                    label: "GPT A".into(),
                    description: Some("Fast.".into()),
                    efforts: vec!["low".into(), "medium".into(), "high".into()],
                    default_effort: Some("medium".into()),
                    context_window: None,
                    resolved_model: None,
                },
                CliModel {
                    value: "gpt-c".into(),
                    label: "gpt-c".into(),
                    description: None,
                    efforts: vec!["minimal".into()],
                    default_effort: None,
                    context_window: None,
                    resolved_model: None,
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&models[0]).unwrap()["defaultEffort"],
            "medium"
        );
    }

    #[test]
    fn parses_codex_config_default_and_rate_limits() {
        let toml = "# comment\nmodel = \"gpt-5.4\" # inline\n[profiles.fast]\nmodel = \"other\"\n";
        assert_eq!(parse_config_default_model(toml).as_deref(), Some("gpt-5.4"));
        let (windows, plan) = parse_rate_limits(&json!({
            "rateLimits": {
                "planType": "plus",
                "primary": {"usedPercent": 34.5, "windowDurationMins": 300, "resetsAt": 1770000000},
                "secondary": {"usedPercent": 12.0, "windowDurationMins": 10080, "resetsAt": 1770500000}
            }
        }));
        assert_eq!(plan.as_deref(), Some("plus"));
        assert_eq!(windows.len(), 2);
        assert_eq!(windows[0].label, "5h");
        assert!((windows[0].used_percent - 34.5).abs() < 0.01);
        assert_eq!(windows[0].resets_at.as_deref(), Some("epoch:1770000000"));
        assert_eq!(windows[1].label, "7d");
    }
}
