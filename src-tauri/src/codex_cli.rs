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
use crate::cli::{CliModel, CliOut, one_line, rel};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

fn toml_string(value: &str) -> String {
    // A JSON string literal is a valid TOML basic string.
    Value::String(value.to_owned()).to_string()
}

pub struct ExecOptions<'a> {
    pub thread: Option<&'a str>,
    pub sandbox: &'a str,
    pub approval: &'a str,
    pub model: &'a str,
    /// Reasoning effort (`model_reasoning_effort`); `""` = the CLI default.
    pub effort: &'a str,
    pub images: &'a [PathBuf],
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
                out.push(CliOut::Usage {
                    prompt: usage["input_tokens"].as_u64(),
                    completion: usage["output_tokens"].as_u64(),
                    cost_usd: None,
                    // `input_tokens` sums every model call of the turn, so it says nothing
                    // about how full the context window is.
                    context: None,
                    context_limit: None,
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

/// `{ value: "", label: "Default" }` followed by the listed models of `codex debug models`.
pub async fn cli_models(binary: Option<PathBuf>) -> Vec<CliModel> {
    let mut out = vec![CliModel {
        value: String::new(),
        label: "Default".into(),
        description: None,
        efforts: Vec::new(),
        default_effort: None,
    }];
    let Some(binary) = binary else { return out };
    let mut command = tokio::process::Command::new(binary);
    command
        .args(["debug", "models"])
        .stdin(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(true);
    for key in crate::cli::scrubbed_variables() {
        command.env_remove(key);
    }
    let Ok(Ok(output)) =
        tokio::time::timeout(std::time::Duration::from_secs(5), command.output()).await
    else {
        return out;
    };
    out.extend(parse_models(&String::from_utf8_lossy(&output.stdout)));
    out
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
            })
        })
        .collect()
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
                CliOut::Notice(..) => "notice",
                CliOut::Status(_) => "status",
                CliOut::TurnDone(_) => "done",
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
            prompt: Some(36990),
            completion: Some(44),
            cost_usd: None,
            context: None,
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
            thread: None,
            sandbox: "workspace-write",
            approval: "on-request",
            model: "gpt-x",
            effort: "",
            images: &images,
        })
        .join(" ");
        assert_eq!(
            new,
            "exec --json --skip-git-repo-check -s workspace-write -c approval_policy=\"on-request\" -m gpt-x -i /tmp/a.png -- -"
        );
        let resume = args(&ExecOptions {
            thread: Some("th"),
            sandbox: "read-only",
            approval: "",
            model: "",
            effort: "high",
            images: &[],
        })
        .join(" ");
        assert_eq!(
            resume,
            "exec resume th --json --skip-git-repo-check -c sandbox_mode=\"read-only\" -c model_reasoning_effort=\"high\" -- -"
        );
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
                },
                CliModel {
                    value: "gpt-c".into(),
                    label: "gpt-c".into(),
                    description: None,
                    efforts: vec!["minimal".into()],
                    default_effort: None,
                },
            ]
        );
        assert_eq!(
            serde_json::to_value(&models[0]).unwrap()["defaultEffort"],
            "medium"
        );
    }
}
