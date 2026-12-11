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
use crate::cli::{CliModel, CliOut, one_line, rel};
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
    if o.auto_approve {
        args.push("--dangerously-skip-permissions".into());
    }
    args
}

pub fn fallback_models() -> Vec<CliModel> {
    vec![
        CliModel {
            value: String::new(),
            label: "Default".into(),
            description: Some("Antigravity CLI default model".into()),
            efforts: vec![],
            default_effort: None,
        },
        CliModel {
            value: "gemini-4-neon-medium".into(),
            label: "Gemini 4 Neon (Medium)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
        },
        CliModel {
            value: "gemini-4-neon-high".into(),
            label: "Gemini 4 Neon (High)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
        },
        CliModel {
            value: "claude-sonnet-5-5-medium".into(),
            label: "Claude Sonnet 5.5 (Medium)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
        },
        CliModel {
            value: "claude-opus-5-5-high".into(),
            label: "Claude Opus 5.5 (High)".into(),
            description: None,
            efforts: vec![],
            default_effort: None,
        },
    ]
}

/// Parses the stdout of `agy models` (`<slug>   <Display Name>` per line, ignoring spinner CRs).
pub fn parse_models_output(raw: &str) -> Vec<CliModel> {
    let mut out = vec![CliModel {
        value: String::new(),
        label: "Default".into(),
        description: Some("Antigravity CLI default model".into()),
        efforts: vec![],
        default_effort: None,
    }];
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
        out.push(CliModel {
            value: slug.to_owned(),
            label: label.to_owned(),
            description: None,
            efforts: vec![],
            default_effort: None,
        });
    }
    out
}

/// Queries `agy models` for the user's live available models, with a fallback list.
pub async fn cli_models(binary: Option<PathBuf>) -> Vec<CliModel> {
    let Some(binary) = binary else {
        return fallback_models();
    };
    let mut cmd = Command::new(&binary);
    cmd.arg("models")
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
            return parsed;
        }
    }
    fallback_models()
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

fn extract_usage(u: &Value) -> Option<CliOut> {
    let prompt = u
        .get("input_tokens")
        .or_else(|| u.get("prompt_tokens"))
        .and_then(Value::as_u64);
    let completion = u
        .get("output_tokens")
        .or_else(|| u.get("completion_tokens"))
        .and_then(Value::as_u64);
    if prompt.is_some() || completion.is_some() {
        Some(CliOut::Usage {
            prompt,
            completion,
            cost_usd: None,
            context: prompt,
            context_limit: None,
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
                        let step_idx = su.get("step_index").and_then(Value::as_u64).unwrap_or(0);
                        let call_id = self.step_call_id(step_idx);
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
                if let Some(u) = res.get("usage").and_then(extract_usage) {
                    out.push(u);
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
}
