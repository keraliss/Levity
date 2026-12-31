//! Native chat on top of `claude -p` stream-json (Claude Code CLI 2.1.x).
//!
//! Verified with CLI 2.1.325 (fixtures in tests/fixtures/claude_*.jsonl):
//! - one process serves many turns; each user line yields `system/init` (carries `session_id`),
//!   `stream_event`s (Anthropic SSE events: `text_delta`, `thinking_delta`, `input_json_delta`),
//!   one `assistant` message per content block, `user` messages with `tool_result` blocks, and a
//!   final `result` (usage, `total_cost_usd`, `is_error`).
//! - `--permission-prompt-tool stdio` makes the CLI send `control_request`/`can_use_tool` and wait
//!   for a `control_response` (`behavior: allow|deny`). Without it, `-p` silently denies anything
//!   that would prompt (`system/permission_denied`).
//! - `control_request`/`interrupt` stops the turn: the CLI answers, emits an `aborted` assistant
//!   message and a `result` with subtype `error_during_execution`; the process stays usable.
//! - `--resume <session_id>` in a new process continues the same session id.
//!
//! Verified with CLI 2.1.354:
//! - A background subagent keeps reporting after the turn's `result`. When it finishes, the CLI
//!   starts a turn by itself (`init`, `status: requesting`, answer) whose `result` has
//!   `origin.kind: "task-notification"`. A user message sent meanwhile runs afterwards.
//! - `background_tasks_changed` lists every running background task; `stop_task` stops one.
//!   `interrupt` stops the turn and all of them.
//! - `AskUserQuestion` and `ExitPlanMode` arrive as `can_use_tool`. Answers go back in
//!   `updatedInput.answers` (question text → answer; several labels joined with ", ").
//! - After an approved plan the CLI leaves plan mode and says so in `status.permissionMode`.

use crate::chat::{Decision, Level, ToolStatus};
use crate::cli::{
    CliModel, CliOut, CliProcess, QuotaWindow, TaskInfo, TaskStatus, format_reset_value, now_ms,
    one_line, rel,
};
use crate::providers::Image;
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::path::Path;

/// Prefixes of the ids of control requests whose answers matter.
pub const SET_MODE: &str = "levity-set-mode-";
pub const STOP_TASK: &str = "levity-stop-task-";

pub const INTERRUPTED: &str = "[Request interrupted by user]";

/// Arguments for a long-lived `claude -p` stream-json session.
pub fn args(permission_mode: &str, model: &str, effort: &str, resume: Option<&str>) -> Vec<String> {
    args_with_mcp(permission_mode, model, effort, resume, None, None)
}

/// Levity's guidelines as `claude` options.
pub fn guideline_args(text: &str) -> [String; 4] {
    [
        "--allowedTools".into(),
        format!("mcp__levity__{}", crate::pull_request::OPEN_PR),
        "--append-system-prompt".into(),
        text.to_owned(),
    ]
}

/// Arguments for a long-lived `claude -p` stream-json session, optionally attaching an MCP config
/// and Levity's guidelines. With those, `open_pr` runs without asking: the setting is the consent.
pub fn args_with_mcp(
    permission_mode: &str,
    model: &str,
    effort: &str,
    resume: Option<&str>,
    mcp_config: Option<&str>,
    guidelines: Option<&str>,
) -> Vec<String> {
    let mut args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--verbose",
        "--permission-prompt-tool",
        "stdio",
        "--permission-mode",
    ]
    .map(String::from)
    .to_vec();
    args.push(if permission_mode.trim().is_empty() {
        "auto".into()
    } else {
        permission_mode.trim().to_owned()
    });
    if !model.trim().is_empty() {
        args.extend(["--model".into(), model.trim().to_owned()]);
    }
    if !effort.trim().is_empty() {
        args.extend(["--effort".into(), effort.trim().to_owned()]);
    }
    if let Some(id) = resume.filter(|s| !s.is_empty()) {
        args.extend(["--resume".into(), id.to_owned()]);
    }
    if let Some(cfg) = mcp_config.filter(|s| !s.trim().is_empty()) {
        args.extend(["--mcp-config".into(), cfg.to_owned()]);
        // Starting a helper may need approval; hearing back from it does not.
        args.extend([
            "--allowedTools".into(),
            format!("mcp__levity__{}", crate::mcp::WAIT_AGENTS),
        ]);
    }
    if let Some(text) = guidelines {
        args.extend(guideline_args(text));
    }
    args
}

pub fn initialize(request_id: &str) -> Value {
    json!({"type": "control_request", "request_id": request_id, "request": {"subtype": "initialize"}})
}

/// Changes the permission mode of a running process (works mid-turn, verified on 2.1.325).
pub fn set_permission_mode(request_id: &str, mode: &str) -> Value {
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "set_permission_mode", "mode": mode}})
}

/// Changes the model of a running process; `""` resets to the CLI default.
pub fn set_model(request_id: &str, model: &str) -> Value {
    let model = match model.trim() {
        "" => "default",
        m => m,
    };
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "set_model", "model": model}})
}

pub fn interrupt(request_id: &str) -> Value {
    json!({"type": "control_request", "request_id": request_id, "request": {"subtype": "interrupt"}})
}

/// A user turn: plain text, or image blocks followed by the text.
pub fn user_message(text: &str, images: &[Image]) -> Value {
    let content = if images.is_empty() {
        Value::String(text.to_owned())
    } else {
        let mut blocks: Vec<Value> = images
            .iter()
            .map(|i| {
                json!({"type": "image", "source": {"type": "base64", "media_type": i.mime, "data": i.data}})
            })
            .collect();
        if !text.trim().is_empty() {
            blocks.push(json!({"type": "text", "text": text}));
        }
        Value::Array(blocks)
    };
    json!({"type": "user", "message": {"role": "user", "content": content},
           "parent_tool_use_id": null, "session_id": ""})
}

/// Stops one subagent or background task; the turn goes on.
pub fn stop_task(request_id: &str, task_id: &str) -> Value {
    json!({"type": "control_request", "request_id": request_id,
           "request": {"subtype": "stop_task", "task_id": task_id}})
}

/// The tool input to run with: the original one plus the user's answers, if it asked.
pub fn answered_input(decision: &Decision, input: &Value) -> Value {
    let mut input = input.clone();
    if let (Some(answers), Some(object)) = (&decision.answers, input.as_object_mut()) {
        object.insert("answers".into(), json!(answers));
    }
    input
}

pub fn permission_response(
    request_id: &str,
    decision: &Decision,
    input: &Value,
    suggestions: &[Value],
) -> Value {
    let response = if decision.allow {
        let mut response =
            json!({"behavior": "allow", "updatedInput": answered_input(decision, input)});
        if decision.always && !suggestions.is_empty() {
            response["updatedPermissions"] = json!(suggestions);
        }
        response
    } else {
        json!({"behavior": "deny", "message": decision.denial()})
    };
    json!({"type": "control_response",
           "response": {"subtype": "success", "request_id": request_id, "response": response}})
}

/// The `permission_suggestions` Levity can offer as "always allow", limited to this session so
/// that a click never edits the user's settings files.
fn session_suggestions(request: &Value) -> Vec<Value> {
    request["permission_suggestions"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|p| match s(p, "type") {
            "addRules" => s(p, "behavior") == "allow",
            "setMode" => s(p, "mode") == "acceptEdits",
            "addDirectories" => true,
            _ => false,
        })
        .map(|p| {
            let mut p = p.clone();
            p["destination"] = json!("session");
            p
        })
        .collect()
}

/// What "always allow" would allow, e.g. `Bash(npm test:*)`.
pub fn suggestion_label(suggestions: &[Value]) -> Option<String> {
    let list = |v: &Value| -> Vec<String> {
        match s(v, "type") {
            "addRules" => v["rules"]
                .as_array()
                .into_iter()
                .flatten()
                .map(|r| match s(r, "ruleContent") {
                    "" => s(r, "toolName").to_owned(),
                    content => format!("{}({content})", s(r, "toolName")),
                })
                .collect(),
            "setMode" => vec!["all file edits".into()],
            _ => v["directories"]
                .as_array()
                .into_iter()
                .flatten()
                .filter_map(Value::as_str)
                .map(str::to_owned)
                .collect(),
        }
    };
    let what: Vec<String> = suggestions.iter().flat_map(list).collect();
    (!what.is_empty()).then(|| what.join(", "))
}

/// Whether this line shows the main agent working (as opposed to a subagent reporting).
/// Between turns it means the CLI started a turn by itself.
pub fn starts_turn(line: &str) -> bool {
    if !["\"requesting\"", "\"stream_event\"", "\"assistant\""]
        .iter()
        .any(|m| line.contains(m))
    {
        return false;
    }
    let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
        return false;
    };
    if !s(&v, "parent_tool_use_id").is_empty() {
        return false;
    }
    match s(&v, "type") {
        "stream_event" | "assistant" => true,
        "system" => s(&v, "subtype") == "status" && s(&v, "status") == "requesting",
        _ => false,
    }
}

fn unsupported_response(request_id: &str, subtype: &str) -> Value {
    json!({"type": "control_response",
           "response": {"subtype": "error", "request_id": request_id,
                        "error": format!("Levity does not support `{subtype}` requests")}})
}

fn s<'a>(v: &'a Value, key: &str) -> &'a str {
    v.get(key).and_then(Value::as_str).unwrap_or("")
}

/// One-line label for a Claude Code tool call.
pub fn summary(name: &str, input: &Value, cwd: &Path) -> String {
    let path = |key: &str| rel(cwd, s(input, key));
    match name {
        "Read" => format!("Read {}", path("file_path")),
        "Write" => format!("Write {}", path("file_path")),
        "Edit" | "MultiEdit" => format!("Edit {}", path("file_path")),
        "NotebookEdit" => format!("Edit {}", path("notebook_path")),
        "Bash" => format!("$ {}", one_line(s(input, "command"), 80)),
        "Grep" => {
            let mut out = format!("Grep {}", s(input, "pattern"));
            if !s(input, "path").is_empty() {
                out.push_str(&format!(" in {}", path("path")));
            }
            out
        }
        "Glob" => format!("Glob {}", s(input, "pattern")),
        "LS" => format!("List {}", path("path")),
        "Task" | "Agent" => {
            let kind = match s(input, "subagent_type") {
                "" => "Subagent",
                kind => kind,
            };
            match one_line(s(input, "description"), 80) {
                what if what.is_empty() => kind.to_owned(),
                what => format!("{kind}: {what}"),
            }
        }
        "WebFetch" => format!("Fetch {}", s(input, "url")),
        "WebSearch" => format!("Search {}", s(input, "query")),
        "TodoWrite" => "Update todo list".into(),
        "ExitPlanMode" => "Plan ready".into(),
        "AskUserQuestion" => match one_line(s(&input["questions"][0], "question"), 80) {
            q if q.is_empty() => "Question".into(),
            q => q,
        },
        other => other.to_owned(),
    }
}

/// Flattens `tool_result` content (string or text/image blocks).
fn result_text(content: &Value) -> String {
    match content {
        Value::String(s) => s.clone(),
        Value::Array(blocks) => blocks
            .iter()
            .map(|b| match s(b, "type") {
                "text" => s(b, "text").to_owned(),
                "image" => "[image]".to_owned(),
                other => format!("[{other}]"),
            })
            .collect::<Vec<_>>()
            .join("\n"),
        Value::Null => String::new(),
        other => other.to_string(),
    }
}

/// What a subagent's Task/Agent call returned, without the CLI's hand-back framing.
fn agent_output(v: &Value, block: &Value) -> String {
    let report: Vec<&str> = v["tool_use_result"]["content"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|b| s(b, "type") == "text")
        .map(|b| s(b, "text").trim())
        .filter(|t| !t.is_empty() && !t.starts_with("<tools-used-before-summary>"))
        .collect();
    if report.is_empty() {
        result_text(&block["content"])
    } else {
        report.join("\n")
    }
}

/// Prompt tokens of one API call: fresh input plus cache reads and writes.
fn prompt_size(usage: &Value) -> Option<u64> {
    let n = |k: &str| usage.get(k).and_then(Value::as_u64);
    match (
        n("input_tokens"),
        n("cache_read_input_tokens"),
        n("cache_creation_input_tokens"),
    ) {
        (None, None, None) => None,
        (a, b, c) => Some(a.unwrap_or(0) + b.unwrap_or(0) + c.unwrap_or(0)),
    }
}

/// "Retrying API request (attempt 3/10): <error>" from a `system/api_retry` message.
fn retry_status(v: &Value) -> String {
    let n = |k: &str| v.get(k).and_then(Value::as_u64);
    let mut text = String::from("Retrying API request");
    match (n("attempt"), n("max_retries")) {
        (Some(a), Some(m)) => text.push_str(&format!(" (attempt {a}/{m})")),
        (Some(a), None) => text.push_str(&format!(" (attempt {a})")),
        _ => {}
    }
    let error = match v.get("error") {
        Some(Value::String(e)) => e.trim().to_owned(),
        Some(e @ Value::Object(_)) => {
            let message = s(e, "message").trim();
            if message.is_empty() {
                s(&e["error"], "message").trim().to_owned()
            } else {
                message.to_owned()
            }
        }
        _ => String::new(),
    };
    let error = if !error.is_empty() {
        error
    } else {
        match v.get("error_status") {
            Some(Value::Number(code)) => format!("HTTP {code}"),
            Some(Value::String(code)) if !code.trim().is_empty() => code.trim().to_owned(),
            _ => String::new(),
        }
    };
    if !error.is_empty() {
        text.push_str(": ");
        text.push_str(&one_line(&error, 200));
    }
    text
}

/// Parses a Claude `rate_limit_event` into one or more [`QuotaWindow`]s.
pub fn parse_rate_limit(v: &Value) -> Vec<QuotaWindow> {
    let info = v.get("rate_limit_info").unwrap_or(v);
    let mut windows = Vec::new();
    let label_for = |raw: &str| -> String {
        match raw {
            "five_hour" | "5h" | "session" => "5h".into(),
            "seven_day" | "7d" | "weekly" => "7d".into(),
            "seven_day_opus" => "7d Opus".into(),
            "seven_day_sonnet" => "7d Sonnet".into(),
            "overage" => "Extra usage".into(),
            "" => "Rate limit".into(),
            other => other.replace('_', " "),
        }
    };
    let normalize_pct = |val: f64| -> f64 {
        let pct = if val <= 1.0 && val >= 0.0 {
            val * 100.0
        } else {
            val
        };
        pct.clamp(0.0, 100.0)
    };
    let push_obj = |windows: &mut Vec<QuotaWindow>, obj: &Value, default_label: &str| {
        let status = Some(s(obj, "status").trim().to_owned()).filter(|x| !x.is_empty());
        let raw_util = obj
            .get("utilization")
            .or_else(|| obj.get("usedPercent"))
            .or_else(|| obj.get("used_percent"))
            .and_then(Value::as_f64);
        let rejected = matches!(
            status.as_deref(),
            Some("rejected" | "rate_limited" | "blocked")
        );
        let warning = matches!(status.as_deref(), Some("allowed_warning" | "warning"));
        let used_percent = match raw_util {
            Some(u) => normalize_pct(u),
            None if rejected => 100.0,
            None if warning => 85.0,
            None => return,
        };
        let raw_type = s(obj, "rateLimitType");
        let raw_type = if raw_type.is_empty() {
            s(obj, "rate_limit_type")
        } else {
            raw_type
        };
        let label = if !raw_type.is_empty() {
            label_for(raw_type)
        } else {
            label_for(default_label)
        };
        let resets_at = obj
            .get("resetsAt")
            .or_else(|| obj.get("resets_at"))
            .and_then(format_reset_value);
        windows.push(QuotaWindow {
            label,
            used_percent,
            status,
            resets_at,
        });
    };

    if let Some(arr) = info.get("windows").and_then(Value::as_array) {
        for item in arr {
            push_obj(&mut windows, item, "");
        }
    }
    for key in [
        "five_hour",
        "seven_day",
        "seven_day_opus",
        "seven_day_sonnet",
    ] {
        if let Some(sub) = info.get(key).filter(|x| x.is_object()) {
            push_obj(&mut windows, sub, key);
        }
    }
    // 2.1.354 reports every window at once here, with the utilization the meter needs.
    for (key, sub) in info["unifiedWindows"].as_object().into_iter().flatten() {
        if sub.is_object() && !windows.iter().any(|w| w.label == label_for(key)) {
            push_obj(&mut windows, sub, key);
        }
    }
    if windows.is_empty() {
        push_obj(&mut windows, info, "");
    }
    windows
}

pub const BACKGROUND: &str = "Running in the background…";

/// Maps stream-json output lines to [`CliOut`]s. Pure; replies to the CLI are returned in
/// `replies` (e.g. errors for unsupported control requests). One mapper serves every turn of
/// a CLI process, so subagents that outlive a turn keep their parent.
///
/// Subagents (verified with 2.1.325, fixtures `claude_subagent*.jsonl`): their `assistant` /
/// `user` messages carry `parent_tool_use_id` (= the Task/Agent call) and `agent_id`; they are
/// never streamed as `stream_event`s. `system/task_started` links `task_id` (= `agent_id`) to
/// the call's `tool_use_id`. A subagent's `can_use_tool` request carries `tool_use_id` and
/// `agent_id` but no parent id. A background agent's call returns at once
/// (`tool_use_result.status: "async_launched"`); its report arrives later in
/// `system/task_notification` (`status`, `summary`).
#[derive(Default)]
pub struct ClaudeMapper {
    pub cwd: std::path::PathBuf,
    /// API message ids whose text/thinking already arrived as stream deltas.
    streamed: HashSet<String>,
    current_message: Option<String>,
    /// Tool calls the CLI denied by itself (permission mode) or we denied.
    denied: HashSet<String>,
    pub interrupted: bool,
    pub replies: Vec<Value>,
    /// Subagent id (`agent_id` / `task_id`) → the Task/Agent call that started it.
    agents: HashMap<String, String>,
    /// Tool calls made inside subagents → their Task/Agent call.
    tool_parents: HashMap<String, String>,
    /// Task/Agent calls of the main agent.
    agent_calls: HashSet<String>,
    /// Background Task/Agent calls whose report has not arrived yet.
    background: HashSet<String>,
    /// Subagents and background tasks, oldest first. Finished ones stay until the next message.
    tasks: Vec<TaskInfo>,
    /// Finished background tasks already named by [`ClaudeMapper::wake_reason`].
    announced: HashSet<String>,
    /// The last `result` closed a turn the CLI started itself, not the user's.
    pub own_turn_result: bool,
    /// Prompt size and model of the main agent's latest API call in this turn.
    context: Option<u64>,
    model: String,
}

impl ClaudeMapper {
    pub fn new(cwd: &Path) -> Self {
        ClaudeMapper {
            cwd: cwd.to_owned(),
            ..Default::default()
        }
    }

    /// Resets per-turn state before a new user message.
    pub fn begin_turn(&mut self) {
        self.interrupted = false;
        self.context = None;
        self.current_message = None;
    }

    /// Drops finished tasks from the list; returns the new list if it changed.
    pub fn forget_finished(&mut self) -> Option<Vec<TaskInfo>> {
        let before = self.tasks.len();
        self.tasks.retain(TaskInfo::running);
        self.announced.clear();
        (self.tasks.len() != before).then(|| self.tasks.clone())
    }

    /// Why the CLI started working by itself, from the tasks that finished since the last time.
    pub fn wake_reason(&mut self) -> String {
        let done: Vec<&TaskInfo> = self
            .tasks
            .iter()
            .filter(|t| t.background && !t.running() && !self.announced.contains(&t.id))
            .collect();
        let text = match done.as_slice() {
            [] => "Claude continued on its own".to_owned(),
            [t] => {
                let what = match t.kind.as_str() {
                    "agent" => "Agent",
                    "shell" => "Background command",
                    _ => "Background task",
                };
                let how = match t.status {
                    TaskStatus::Failed => "failed",
                    TaskStatus::Stopped => "stopped",
                    _ => "finished",
                };
                format!("{what} {how}: {}", t.title)
            }
            many => format!("{} background tasks finished", many.len()),
        };
        let ids: Vec<String> = done.iter().map(|t| t.id.clone()).collect();
        self.announced.extend(ids);
        text
    }

    /// The entry of a task, created when first mentioned. `v` is any message naming the task.
    fn task(&mut self, v: &Value) -> &mut TaskInfo {
        let id = s(v, "task_id");
        let i = match self.tasks.iter().position(|t| t.id == id) {
            Some(i) => i,
            None => {
                self.tasks.push(TaskInfo {
                    id: id.to_owned(),
                    call_id: None,
                    kind: match s(v, "task_type") {
                        "local_agent" | "remote_agent" | "" => "agent".into(),
                        "local_bash" => "shell".into(),
                        other => other.to_owned(),
                    },
                    title: match one_line(s(v, "description"), 120) {
                        t if t.is_empty() => "Background task".into(),
                        t => t,
                    },
                    agent_type: None,
                    activity: None,
                    tool_uses: 0,
                    tokens: 0,
                    background: false,
                    status: TaskStatus::Running,
                    started_at: v["start_time"].as_u64().unwrap_or_else(now_ms),
                    ended_at: None,
                });
                self.tasks.len() - 1
            }
        };
        let task = &mut self.tasks[i];
        if !s(v, "subagent_type").is_empty() {
            task.agent_type = Some(s(v, "subagent_type").to_owned());
        }
        if task.call_id.is_none() && !s(v, "tool_use_id").is_empty() {
            task.call_id = Some(s(v, "tool_use_id").to_owned());
        }
        let usage = |k: &str| v["usage"].get(k).and_then(Value::as_u64);
        task.tool_uses = usage("tool_uses").unwrap_or(task.tool_uses);
        task.tokens = usage("total_tokens").unwrap_or(task.tokens);
        task
    }

    fn known_task(&self, id: &str) -> bool {
        self.tasks.iter().any(|t| t.id == id)
    }

    /// Keeps the task list in step with the CLI's `task_*` messages.
    fn track(&mut self, v: &Value, out: &mut Vec<CliOut>) {
        let before = self.tasks.clone();
        let id = s(v, "task_id").to_owned();
        match s(v, "subtype") {
            "background_tasks_changed" => {
                let Some(list) = v["tasks"].as_array() else {
                    return;
                };
                for entry in list {
                    if !s(entry, "task_id").is_empty() {
                        self.task(entry).background = true;
                    }
                }
                // The list is complete: whatever is missing has ended, even unannounced.
                for t in self
                    .tasks
                    .iter_mut()
                    .filter(|t| t.background && t.running())
                {
                    if !list.iter().any(|e| s(e, "task_id") == t.id) {
                        t.status = TaskStatus::Completed;
                        t.activity = None;
                        t.ended_at = Some(now_ms());
                    }
                }
            }
            // Foreground shell commands are ordinary tool calls, not tasks to monitor.
            "task_started"
                if !id.is_empty()
                    && (s(v, "task_type") != "local_bash"
                        || v["is_backgrounded"].as_bool() == Some(true)) =>
            {
                let background = v["is_backgrounded"].as_bool() == Some(true);
                let task = self.task(v);
                task.background |= background;
                // A finished agent can be woken again with a message.
                task.status = TaskStatus::Running;
                task.ended_at = None;
            }
            "task_progress" if self.known_task(&id) => {
                let activity = one_line(s(v, "description"), 120);
                self.task(v).activity = Some(activity).filter(|a| !a.is_empty());
            }
            "task_updated" | "task_notification" if self.known_task(&id) => {
                let patch = v.get("patch").unwrap_or(v);
                let ended_at = patch["end_time"].as_u64().unwrap_or_else(now_ms);
                let status = match s(patch, "status") {
                    "completed" => Some(TaskStatus::Completed),
                    "failed" | "error" => Some(TaskStatus::Failed),
                    "stopped" | "killed" | "cancelled" => Some(TaskStatus::Stopped),
                    _ => None,
                };
                let background = patch["is_backgrounded"].as_bool() == Some(true);
                let task = self.task(v);
                task.background |= background;
                if let Some(status) = status {
                    task.status = status;
                    task.activity = None;
                    task.ended_at.get_or_insert(ended_at);
                }
            }
            _ => {}
        }
        if self.tasks != before {
            out.push(CliOut::Tasks(self.tasks.clone()));
        }
    }

    pub fn mark_denied(&mut self, call_id: &str) {
        self.denied.insert(call_id.to_owned());
    }

    pub fn feed_line(&mut self, line: &str) -> Vec<CliOut> {
        let line = line.trim();
        if line.is_empty() {
            return Vec::new();
        }
        match serde_json::from_str::<Value>(line) {
            Ok(v) => self.feed(&v),
            // Not protocol output (e.g. a warning printed to stdout): ignore.
            Err(_) => Vec::new(),
        }
    }

    pub fn feed(&mut self, v: &Value) -> Vec<CliOut> {
        let mut out = Vec::new();
        if let Some(parent) = v
            .get("parent_tool_use_id")
            .and_then(Value::as_str)
            .filter(|p| !p.is_empty())
        {
            let parent = parent.to_owned();
            if !s(v, "agent_id").is_empty() {
                self.agents
                    .insert(s(v, "agent_id").to_owned(), parent.clone());
            }
            match s(v, "type") {
                "assistant" => self.subagent_assistant(v, &parent, &mut out),
                "user" => self.user(v, Some(&parent), &mut out),
                _ => {} // subagent stream events (not observed) and future types
            }
            return out;
        }
        match s(v, "type") {
            "system" => match s(v, "subtype") {
                "init" => {
                    out.push(CliOut::ClaudeInit {
                        model: s(v, "model").to_owned(),
                        api_key: s(v, "apiKeySource") == "ANTHROPIC_API_KEY",
                    });
                    if !s(v, "session_id").is_empty() {
                        out.push(CliOut::Session(s(v, "session_id").to_owned()));
                    }
                }
                "permission_denied" => {
                    self.denied.insert(s(v, "tool_use_id").to_owned());
                }
                "task_started" => {
                    self.track(v, &mut out);
                    let call = s(v, "tool_use_id");
                    if !call.is_empty() {
                        self.agents
                            .insert(s(v, "task_id").to_owned(), call.to_owned());
                        if v["is_backgrounded"].as_bool() == Some(true) {
                            self.background.insert(call.to_owned());
                        }
                    }
                }
                "background_tasks_changed" | "task_progress" | "task_updated" => {
                    self.track(v, &mut out);
                }
                "task_notification" => {
                    self.track(v, &mut out);
                    let call = s(v, "tool_use_id");
                    if self.background.remove(call) {
                        let status = s(v, "status");
                        let summary = s(v, "summary").trim();
                        out.push(CliOut::ToolResult {
                            call_id: call.to_owned(),
                            output: if summary.is_empty() {
                                format!("Subagent {status}")
                            } else if matches!(status, "stopped" | "killed") {
                                // The summary is only the task's title here.
                                "Stopped before it finished".to_owned()
                            } else {
                                summary.to_owned()
                            },
                            status: if status == "completed" {
                                ToolStatus::Ok
                            } else {
                                ToolStatus::Error
                            },
                            parent: None,
                        });
                    }
                }
                "api_retry" => out.push(CliOut::Status(retry_status(v))),
                "status" => {
                    if !s(v, "permissionMode").is_empty() {
                        out.push(CliOut::Mode(match s(v, "permissionMode") {
                            "default" => "manual".into(),
                            mode => mode.to_owned(),
                        }));
                    }
                    if let Some(status) = v
                        .get("status")
                        .and_then(Value::as_str)
                        .map(str::trim)
                        // "requesting" precedes every API call and says nothing useful.
                        .filter(|t| !t.is_empty() && *t != "requesting")
                    {
                        out.push(CliOut::Status(status.to_owned()));
                    }
                }
                _ => {}
            },
            "stream_event" => self.stream_event(&v["event"], &mut out),
            "assistant" => self.assistant(v, &mut out),
            "user" => self.user(v, None, &mut out),
            "control_request" => {
                let request = &v["request"];
                let request_id = s(v, "request_id").to_owned();
                match s(request, "subtype") {
                    "can_use_tool" => {
                        let name = s(request, "tool_name").to_owned();
                        let args = request.get("input").cloned().unwrap_or(json!({}));
                        let call_id = match s(request, "tool_use_id") {
                            "" => request_id.clone(),
                            id => id.to_owned(),
                        };
                        let parent = self
                            .agents
                            .get(s(request, "agent_id"))
                            .or_else(|| self.tool_parents.get(&call_id))
                            .cloned();
                        out.push(CliOut::Approval {
                            summary: summary(&name, &args, &self.cwd),
                            request_id,
                            call_id,
                            name,
                            args,
                            parent,
                            suggestions: session_suggestions(request),
                        });
                    }
                    other => self.replies.push(unsupported_response(&request_id, other)),
                }
            }
            "control_cancel_request" => out.push(CliOut::Withdrawn {
                request_id: s(v, "request_id").to_owned(),
            }),
            "control_response" => {
                let response = &v["response"];
                let id = s(response, "request_id");
                if id.starts_with(SET_MODE) || id.starts_with(STOP_TASK) {
                    out.push(CliOut::Control {
                        request_id: id.to_owned(),
                        error: (s(response, "subtype") == "error")
                            .then(|| s(response, "error").to_owned()),
                    });
                }
            }
            "result" => {
                self.own_turn_result = s(&v["origin"], "kind") == "task-notification";
                let usage = &v["usage"];
                let n = |k: &str| usage.get(k).and_then(Value::as_u64);
                let context = self.context.or_else(|| {
                    usage["iterations"]
                        .as_array()
                        .and_then(|i| i.last())
                        .and_then(prompt_size)
                });
                let windows = v["modelUsage"].as_object();
                let context_limit = windows
                    .and_then(|m| m.get(&self.model))
                    .and_then(|m| m["contextWindow"].as_u64())
                    .or_else(|| {
                        windows?
                            .values()
                            .filter_map(|m| m["contextWindow"].as_u64())
                            .max()
                    });
                out.push(CliOut::Usage {
                    cached: n("cache_read_input_tokens"),
                    prompt: prompt_size(usage).filter(|p| *p > 0),
                    completion: n("output_tokens").filter(|c| *c > 0),
                    cost_usd: v.get("total_cost_usd").and_then(Value::as_f64),
                    context: context.filter(|c| *c > 0),
                    context_limit,
                });
                out.push(CliOut::EndMessage);
                let failed = v["is_error"].as_bool() == Some(true) || s(v, "subtype") != "success";
                let error = if !failed || self.interrupted {
                    None
                } else {
                    let detail = [s(v, "result"), s(v, "subtype")]
                        .into_iter()
                        .find(|t| !t.is_empty())
                        .unwrap_or("error");
                    let errors: Vec<&str> = v["errors"]
                        .as_array()
                        .into_iter()
                        .flatten()
                        .filter_map(Value::as_str)
                        .collect();
                    Some(if errors.is_empty() {
                        format!("Claude: {detail}")
                    } else {
                        format!("Claude: {}", errors.join("; "))
                    })
                };
                out.push(CliOut::TurnDone(error));
            }
            "rate_limit_event" => {
                for window in parse_rate_limit(v) {
                    if matches!(
                        window.status.as_deref(),
                        Some("rejected" | "rate_limited" | "blocked")
                    ) {
                        let reset = window
                            .resets_at
                            .as_deref()
                            .map(|r| format!(" (resets {r})"))
                            .unwrap_or_default();
                        out.push(CliOut::Notice(
                            Level::Error,
                            format!("Claude {} limit reached{reset}", window.label),
                        ));
                    }
                    out.push(CliOut::RateLimit(window));
                }
            }
            _ => {} // future events
        }
        out
    }

    fn stream_event(&mut self, event: &Value, out: &mut Vec<CliOut>) {
        match s(event, "type") {
            "message_start" => {
                self.current_message = Some(s(&event["message"], "id").to_owned());
            }
            "content_block_delta" => {
                let delta = &event["delta"];
                let (text, thinking) = match s(delta, "type") {
                    "text_delta" => (s(delta, "text"), false),
                    "thinking_delta" => (s(delta, "thinking"), true),
                    _ => return,
                };
                if let Some(id) = &self.current_message {
                    self.streamed.insert(id.clone());
                }
                if !text.is_empty() {
                    out.push(if thinking {
                        CliOut::Thinking(text.to_owned())
                    } else {
                        CliOut::Text(text.to_owned())
                    });
                }
            }
            _ => {}
        }
    }

    fn assistant(&mut self, v: &Value, out: &mut Vec<CliOut>) {
        let message = &v["message"];
        if let Some(size) = message.get("usage").and_then(prompt_size) {
            self.context = Some(size);
            self.model = s(message, "model").to_owned();
        }
        let streamed = self.streamed.contains(s(message, "id"));
        for block in message["content"].as_array().into_iter().flatten() {
            match s(block, "type") {
                "text" if !streamed && !s(block, "text").is_empty() => {
                    out.push(CliOut::Text(s(block, "text").to_owned()));
                }
                "thinking" if !streamed && !s(block, "thinking").is_empty() => {
                    out.push(CliOut::Thinking(s(block, "thinking").to_owned()));
                }
                "tool_use" => {
                    let name = s(block, "name").to_owned();
                    let args = block.get("input").cloned().unwrap_or(json!({}));
                    if matches!(name.as_str(), "Task" | "Agent") {
                        self.agent_calls.insert(s(block, "id").to_owned());
                    }
                    out.push(CliOut::EndMessage);
                    out.push(CliOut::ToolCall {
                        call_id: s(block, "id").to_owned(),
                        summary: summary(&name, &args, &self.cwd),
                        name,
                        args,
                        parent: None,
                    });
                }
                _ => {}
            }
        }
    }

    /// A subagent's message: its text goes to the parent call, its tool calls are nested.
    fn subagent_assistant(&mut self, v: &Value, parent: &str, out: &mut Vec<CliOut>) {
        for block in v["message"]["content"].as_array().into_iter().flatten() {
            match s(block, "type") {
                "text" if !s(block, "text").trim().is_empty() => {
                    out.push(CliOut::SubagentText {
                        parent: parent.to_owned(),
                        text: s(block, "text").to_owned(),
                    });
                }
                "tool_use" => {
                    let call_id = s(block, "id").to_owned();
                    let name = s(block, "name").to_owned();
                    let args = block.get("input").cloned().unwrap_or(json!({}));
                    self.tool_parents.insert(call_id.clone(), parent.to_owned());
                    if matches!(name.as_str(), "Task" | "Agent") {
                        self.agent_calls.insert(call_id.clone());
                    }
                    out.push(CliOut::ToolCall {
                        summary: summary(&name, &args, &self.cwd),
                        call_id,
                        name,
                        args,
                        parent: Some(parent.to_owned()),
                    });
                }
                _ => {}
            }
        }
    }

    fn user(&mut self, v: &Value, parent: Option<&str>, out: &mut Vec<CliOut>) {
        let content = &v["message"]["content"];
        for block in content.as_array().into_iter().flatten() {
            match s(block, "type") {
                "tool_result" => {
                    let call_id = s(block, "tool_use_id").to_owned();
                    let rejected =
                        v["tool_result_meta"]
                            .as_array()
                            .into_iter()
                            .flatten()
                            .any(|m| {
                                s(m, "id") == call_id
                                    && s(&m["permission_decision"], "decision") == "reject"
                            });
                    let status = if self.denied.contains(&call_id) || rejected {
                        ToolStatus::Denied
                    } else if block["is_error"].as_bool() == Some(true) {
                        ToolStatus::Error
                    } else {
                        ToolStatus::Ok
                    };
                    let mut status = status;
                    let output = if !self.agent_calls.contains(&call_id) {
                        result_text(&block["content"])
                    } else if s(&v["tool_use_result"], "status") == "async_launched"
                        || v["tool_use_result"]["isAsync"].as_bool() == Some(true)
                    {
                        self.background.insert(call_id.clone());
                        status = ToolStatus::Running;
                        BACKGROUND.to_owned()
                    } else {
                        agent_output(v, block)
                    };
                    out.push(CliOut::ToolResult {
                        call_id,
                        output,
                        status,
                        parent: parent.map(str::to_owned),
                    });
                }
                "text" if parent.is_none() && s(block, "text") == INTERRUPTED => {
                    self.interrupted = true
                }
                _ => {}
            }
        }
    }
}

/// Model choices offered for Claude ("" = the CLI's default).
pub fn models() -> Vec<String> {
    ["", "opus", "sonnet", "haiku"].map(String::from).to_vec()
}

/// Used when the CLI can't be asked for its model list.
pub fn fallback_models() -> Vec<CliModel> {
    ["", "opus", "sonnet", "haiku", "fable"]
        .into_iter()
        .map(|value| CliModel {
            value: value.to_owned(),
            label: if value.is_empty() {
                "Default (CLI default)".to_owned()
            } else {
                value.to_owned()
            },
            description: if value.is_empty() {
                Some("Claude CLI default model".to_owned())
            } else {
                None
            },
            efforts: Vec::new(),
            default_effort: None,
            context_window: None,
            resolved_model: None,
        })
        .collect()
}

/// The model list of an `initialize` control response (`response.models[]`).
pub fn parse_models(response: &Value) -> Vec<CliModel> {
    response["models"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|m| {
            let value = m.get("value")?.as_str()?.trim();
            if value.is_empty() {
                return None;
            }
            let resolved = s(m, "resolvedModel").trim();
            let mut label = match s(m, "displayName").trim() {
                "" => value.to_owned(),
                name => name.to_owned(),
            };
            if value == "default" {
                if !resolved.is_empty() {
                    label = format!("Default ({resolved})");
                }
            } else if !resolved.is_empty() && resolved != value {
                label.push_str(&format!(" ({resolved})"));
            }
            Some(CliModel {
                value: if value == "default" {
                    String::new()
                } else {
                    value.to_owned()
                },
                label,
                description: Some(s(m, "description").trim().to_owned()).filter(|d| !d.is_empty()),
                efforts: m["supportedEffortLevels"]
                    .as_array()
                    .into_iter()
                    .flatten()
                    .filter_map(Value::as_str)
                    .map(str::to_owned)
                    .collect(),
                default_effort: None,
                context_window: m.get("contextWindow").and_then(Value::as_u64),
                resolved_model: (value == "default" && !resolved.is_empty())
                    .then(|| resolved.to_owned()),
            })
        })
        .collect()
}

/// Asks the CLI for its exact model list: starts `claude -p` stream-json in `cwd`, sends
/// `initialize` (no model call) and reads the control response, then kills the process.
pub async fn cli_models(binary: &Path, cwd: &Path) -> Result<Vec<CliModel>, String> {
    const ID: &str = "levity-models";
    let args: Vec<String> = [
        "-p",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--verbose",
    ]
    .map(String::from)
    .to_vec();
    let mut proc = CliProcess::spawn(binary, &args, cwd)?;
    let read = async {
        proc.write_line(&initialize(ID)).await?;
        while let Some(line) = proc.lines.recv().await {
            let Ok(v) = serde_json::from_str::<Value>(line.trim()) else {
                continue;
            };
            let response = &v["response"];
            if s(&v, "type") != "control_response" || s(response, "request_id") != ID {
                continue;
            }
            if s(response, "subtype") != "success" {
                return Err(format!("Claude: {}", s(response, "error")));
            }
            let models = parse_models(&response["response"]);
            return if models.is_empty() {
                Err("Claude listed no models".into())
            } else {
                Ok(models)
            };
        }
        Err("Claude exited before listing its models".into())
    };
    let result = tokio::time::timeout(std::time::Duration::from_secs(20), read)
        .await
        .unwrap_or_else(|_| Err("Claude did not list its models in time".into()));
    proc.kill().await;
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    fn run(fixture: &str) -> (ClaudeMapper, Vec<CliOut>) {
        let mut mapper = ClaudeMapper::new(Path::new("/work"));
        let mut out = Vec::new();
        for line in fixture.lines() {
            out.extend(mapper.feed_line(line));
        }
        (mapper, out)
    }

    fn texts(out: &[CliOut]) -> Vec<&str> {
        out.iter()
            .filter_map(|o| match o {
                CliOut::Text(t) => Some(t.as_str()),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn only_explicit_api_key_turns_are_eligible_for_cost_estimates() {
        for source in ["none", "", "ANTHROPIC_API_KEY"] {
            let mut mapper = ClaudeMapper::new(Path::new("/work"));
            let events = mapper.feed(&json!({
                "type": "system", "subtype": "init", "apiKeySource": source,
                "model": "haiku"
            }));
            assert!(events.contains(&CliOut::ClaudeInit {
                model: "haiku".into(),
                api_key: source == "ANTHROPIC_API_KEY",
            }));
        }
    }

    #[test]
    fn real_stream_maps_turns_tools_denials_and_interrupt() {
        let (mapper, out) = run(include_str!("../tests/fixtures/claude_turns.jsonl"));
        // Five turns, each closed by a result.
        let done: Vec<&Option<String>> = out
            .iter()
            .filter_map(|o| match o {
                CliOut::TurnDone(e) => Some(e),
                _ => None,
            })
            .collect();
        assert_eq!(done.len(), 5);
        // The interrupted turn is not an error.
        assert!(done.iter().all(|e| e.is_none()), "{done:?}");
        assert!(mapper.interrupted);
        assert!(out.contains(&CliOut::Session("id002".into())));
        // Text arrives once: streamed deltas, not repeated from the assistant message.
        let t = texts(&out);
        assert_eq!(t.len(), 1 + 4 + 24 + 1 + 5, "{t:?}");
        // Bash ran (ok), Write was refused by the permission mode (denied).
        let calls: Vec<(&str, &str)> = out
            .iter()
            .filter_map(|o| match o {
                CliOut::ToolCall { name, summary, .. } => Some((name.as_str(), summary.as_str())),
                _ => None,
            })
            .collect();
        assert_eq!(
            calls,
            [("Bash", "$ <redacted>"), ("Write", "Write <redacted>")]
        );
        let results: Vec<ToolStatus> = out
            .iter()
            .filter_map(|o| match o {
                CliOut::ToolResult { status, .. } => Some(*status),
                _ => None,
            })
            .collect();
        assert_eq!(results, [ToolStatus::Ok, ToolStatus::Denied]);
        // Haiku's thinking is redacted to empty text: no thinking output.
        assert!(!out.iter().any(|o| matches!(o, CliOut::Thinking(_))));
        // Tool calls close the open assistant message first.
        let i = out
            .iter()
            .position(|o| matches!(o, CliOut::ToolCall { .. }))
            .unwrap();
        assert_eq!(out[i - 1], CliOut::EndMessage);
        let usage = out
            .iter()
            .find_map(|o| match o {
                CliOut::Usage {
                    prompt,
                    completion,
                    cost_usd,
                    ..
                } => Some((*prompt, *completion, *cost_usd)),
                _ => None,
            })
            .unwrap();
        assert_eq!(usage.0, Some(2 + 35983));
        assert_eq!(usage.1, Some(4));
        assert!(usage.2.unwrap() > 0.0);
        assert!(mapper.replies.is_empty());
    }

    #[test]
    fn real_stream_approval_request() {
        let (_, out) = run(include_str!("../tests/fixtures/claude_approval.jsonl"));
        let approval = out
            .iter()
            .find_map(|o| match o {
                CliOut::Approval {
                    request_id,
                    call_id,
                    name,
                    ..
                } => Some((request_id.clone(), call_id.clone(), name.clone())),
                _ => None,
            })
            .expect("can_use_tool maps to an approval");
        assert_eq!(approval.2, "Write");
        // The approval refers to the tool_use block that preceded it.
        let call = out
            .iter()
            .find_map(|o| match o {
                CliOut::ToolCall { call_id, .. } => Some(call_id.clone()),
                _ => None,
            })
            .unwrap();
        assert_eq!(approval.1, call);
        assert_ne!(approval.0, call);
        assert!(out.contains(&CliOut::TurnDone(None)));
        let response = permission_response(&approval.0, &true.into(), &json!({"a": 1}), &[]);
        assert_eq!(response["response"]["response"]["behavior"], "allow");
        assert_eq!(response["response"]["request_id"], approval.0.as_str());
    }

    #[test]
    fn non_streamed_text_errors_and_unsupported_requests() {
        let mut m = ClaudeMapper::new(Path::new("/w"));
        let out = m.feed(&json!({"type":"assistant","message":{"id":"m1","content":[
            {"type":"thinking","thinking":"hmm"},{"type":"text","text":"Hello"}]},"parent_tool_use_id":null}));
        assert_eq!(
            out,
            [CliOut::Thinking("hmm".into()), CliOut::Text("Hello".into())]
        );
        // Subagent text is routed to its parent call, not the main answer.
        assert_eq!(
            m.feed(&json!({"type":"assistant","message":{"id":"m2","content":[{"type":"text","text":"x"}]},"parent_tool_use_id":"t1"})),
            [CliOut::SubagentText {
                parent: "t1".into(),
                text: "x".into()
            }]
        );
        let out = m
            .feed(&json!({"type":"result","subtype":"error_max_turns","is_error":true,"usage":{}}));
        assert!(
            matches!(out.last(), Some(CliOut::TurnDone(Some(e))) if e.contains("error_max_turns"))
        );
        m.feed(&json!({"type":"control_request","request_id":"r9","request":{"subtype":"hook_callback"}}));
        assert_eq!(m.replies[0]["response"]["subtype"], "error");
        assert_eq!(m.replies[0]["response"]["request_id"], "r9");
        let out = m.feed(&json!({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"t","is_error":true,
            "content":[{"type":"text","text":"boom"}]}]}}));
        assert_eq!(
            out,
            [CliOut::ToolResult {
                call_id: "t".into(),
                output: "boom".into(),
                status: ToolStatus::Error,
                parent: None,
            }]
        );
    }

    #[test]
    fn args_messages_and_summaries() {
        let a = args("acceptEdits", "haiku", "", Some("abc")).join(" ");
        assert!(a.starts_with("-p --input-format stream-json --output-format stream-json --include-partial-messages --verbose"));
        assert!(a.contains("--permission-prompt-tool stdio --permission-mode acceptEdits"));
        assert!(a.ends_with("--model haiku --resume abc"));
        assert!(!a.contains("--effort"));
        let plain = args("", "", "", None).join(" ");
        assert!(!plain.contains("--model") && !plain.contains("--effort"));
        assert!(plain.ends_with("--permission-mode auto"));
        let e = args("plan", "opus", " high ", Some("s")).join(" ");
        assert!(e.ends_with("--permission-mode plan --model opus --effort high --resume s"));
        let g = args_with_mcp("auto", "", "", None, None, Some("RULES")).join(" ");
        assert!(
            g.ends_with("--allowedTools mcp__levity__open_pr --append-system-prompt RULES"),
            "{g}"
        );
        assert_eq!(
            set_permission_mode("r1", "plan"),
            json!({"type":"control_request","request_id":"r1","request":{"subtype":"set_permission_mode","mode":"plan"}})
        );
        assert_eq!(set_model("r2", "")["request"]["model"], "default");
        assert_eq!(set_model("r3", "sonnet")["request"]["model"], "sonnet");
        let m = user_message(
            "What?",
            &[Image {
                mime: "image/png".into(),
                data: "AAA".into(),
                name: None,
            }],
        );
        assert_eq!(
            m["message"]["content"][0]["source"]["media_type"],
            "image/png"
        );
        assert_eq!(m["message"]["content"][1]["text"], "What?");
        assert_eq!(user_message("hi", &[])["message"]["content"], "hi");
        let cwd = Path::new("/p");
        assert_eq!(
            summary("Read", &json!({"file_path":"/p/src/a.rs"}), cwd),
            "Read src/a.rs"
        );
        assert_eq!(summary("Bash", &json!({"command":"ls\npwd"}), cwd), "$ ls…");
        assert_eq!(
            summary("Grep", &json!({"pattern":"fn","path":"/p/src"}), cwd),
            "Grep fn in src"
        );
        assert_eq!(
            summary("Task", &json!({"description":"Find bugs"}), cwd),
            "Subagent: Find bugs"
        );
        assert_eq!(
            summary(
                "Agent",
                &json!({"description":"find the config loader","subagent_type":"Explore"}),
                cwd
            ),
            "Explore: find the config loader"
        );
        assert_eq!(summary("mcp__x__y", &json!({}), cwd), "mcp__x__y");
    }

    fn calls(out: &[CliOut]) -> Vec<(String, String, String, Option<String>)> {
        out.iter()
            .filter_map(|o| match o {
                CliOut::ToolCall {
                    call_id,
                    name,
                    summary,
                    parent,
                    ..
                } => Some((
                    call_id.clone(),
                    name.clone(),
                    summary.clone(),
                    parent.clone(),
                )),
                _ => None,
            })
            .collect()
    }

    fn results(out: &[CliOut]) -> Vec<(String, String, ToolStatus, Option<String>)> {
        out.iter()
            .filter_map(|o| match o {
                CliOut::ToolResult {
                    call_id,
                    output,
                    status,
                    parent,
                } => Some((call_id.clone(), output.clone(), *status, parent.clone())),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn real_foreground_subagent_nests_its_calls() {
        let (_, out) = run(include_str!("../tests/fixtures/claude_subagent.jsonl"));
        let calls = calls(&out);
        assert_eq!(calls.len(), 2, "{calls:?}");
        let (agent, name, summary, parent) = &calls[0];
        assert_eq!(name, "Agent");
        assert_eq!(summary, "Explore: List files in working folder");
        assert!(parent.is_none());
        // The subagent's Bash call hangs under the Agent call.
        assert_eq!(calls[1].1, "Bash");
        assert_eq!(calls[1].3.as_ref(), Some(agent));
        let results = results(&out);
        assert_eq!(results.len(), 2);
        assert_eq!(results[0].0, calls[1].0);
        assert_eq!(results[0].1, "a.txt\nb.md");
        assert_eq!(results[0].3.as_ref(), Some(agent));
        // The Agent result is the report without the CLI's hand-back framing.
        assert_eq!(
            results[1],
            (agent.clone(), "a.txt\nb.md".into(), ToolStatus::Ok, None)
        );
        // Subagent traffic never becomes main-chat text.
        assert_eq!(
            texts(&out).concat(),
            "The folder contains two files:\n\n- a.txt\n- b.md"
        );
        let usage = out
            .iter()
            .find_map(|o| match o {
                CliOut::Usage {
                    context,
                    context_limit,
                    ..
                } => Some((*context, *context_limit)),
                _ => None,
            })
            .unwrap();
        // Last main-agent API call: 2 fresh + 23699 cache reads + 3856 cache writes.
        assert_eq!(usage, (Some(2 + 23_699 + 3_856), Some(1_000_000)));
        assert_eq!(out.last(), Some(&CliOut::TurnDone(None)));
    }

    #[test]
    fn real_background_subagents_approval_text_and_report() {
        let (mapper, out) = run(include_str!(
            "../tests/fixtures/claude_subagent_async.jsonl"
        ));
        let calls = calls(&out);
        let agents: Vec<&String> = calls
            .iter()
            .filter(|c| c.1 == "Agent")
            .map(|c| &c.0)
            .collect();
        assert_eq!(agents.len(), 2, "{calls:?}");
        assert!(
            calls
                .iter()
                .filter(|c| c.1 == "Agent")
                .all(|c| c.3.is_none())
        );
        assert_eq!(
            calls[0].2,
            "general-purpose: List folder and create done.txt"
        );
        let bash = calls.iter().find(|c| c.1 == "Bash").unwrap();
        assert_eq!(bash.3.as_ref(), Some(agents[0]));
        // The subagent's permission prompt has no parent id on the wire; it is found through
        // its agent_id.
        let approval = out
            .iter()
            .find_map(|o| match o {
                CliOut::Approval {
                    call_id, parent, ..
                } => Some((call_id.clone(), parent.clone())),
                _ => None,
            })
            .unwrap();
        assert_eq!(approval, (bash.0.clone(), Some(agents[0].clone())));
        // Background calls return at once, then their report arrives as a second result.
        let results = results(&out);
        let first: Vec<_> = results.iter().filter(|r| r.0 == *agents[0]).collect();
        assert_eq!(first.len(), 2, "{results:?}");
        assert_eq!(first[0].1, BACKGROUND);
        assert_eq!(first[1].2, ToolStatus::Ok);
        assert!(first[1].1.contains("done.txt"), "{:?}", first[1]);
        let bash_result = results.iter().find(|r| r.0 == bash.0).unwrap();
        assert_eq!(bash_result.3.as_ref(), Some(agents[0]));
        assert!(results.iter().filter(|r| r.0 == *agents[1]).count() == 2);
        // Subagent text goes to its parent, not into the main answer.
        let sub: Vec<(&str, &str)> = out
            .iter()
            .filter_map(|o| match o {
                CliOut::SubagentText { parent, text } => Some((parent.as_str(), text.as_str())),
                _ => None,
            })
            .collect();
        assert!(
            sub.iter()
                .any(|(p, t)| *p == agents[0] && t.contains("done.txt")),
            "{sub:?}"
        );
        assert!(sub.iter().any(|(p, _)| *p == agents[1]));
        let main = texts(&out).concat();
        assert!(main.starts_with("The folder-listing subagent"), "{main}");
        assert!(!main.contains("Files in the folder"));
        assert!(mapper.background.is_empty());
        assert!(mapper.replies.is_empty());
        assert_eq!(
            out.iter()
                .filter(|o| matches!(o, CliOut::TurnDone(None)))
                .count(),
            1
        );
    }

    #[test]
    fn retries_and_status_become_status_and_control_responses_are_ignored() {
        let mut m = ClaudeMapper::new(Path::new("/w"));
        let out = m.feed_line(
            r#"{"type":"system","subtype":"api_retry","attempt":3,"max_retries":10,"retry_delay_ms":4000,"error_status":null,"error":"API Error: Can't reach the API server (ENOTFOUND)","session_id":"s"}"#,
        );
        assert_eq!(
            out,
            [CliOut::Status(
                "Retrying API request (attempt 3/10): API Error: Can't reach the API server (ENOTFOUND)"
                    .into()
            )]
        );
        let out = m.feed(
            &json!({"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,
            "error":{"message":"Overloaded"}}),
        );
        assert_eq!(
            out,
            [CliOut::Status(
                "Retrying API request (attempt 1/10): Overloaded".into()
            )]
        );
        let out =
            m.feed(&json!({"type":"system","subtype":"api_retry","attempt":2,"error_status":529}));
        assert_eq!(
            out,
            [CliOut::Status(
                "Retrying API request (attempt 2): HTTP 529".into()
            )]
        );
        assert_eq!(
            m.feed(&json!({"type":"system","subtype":"status","status":"compacting"})),
            [CliOut::Status("compacting".into())]
        );
        assert!(
            m.feed(&json!({"type":"system","subtype":"status","status":null}))
                .is_empty()
        );
        let line = include_str!("../tests/fixtures/claude_initialize.json");
        assert!(m.feed_line(line).is_empty());
        assert!(
            m.feed(
                &json!({"type":"control_response","response":{"subtype":"success",
            "request_id":"levity-mode-1","response":{"mode":"plan"}}})
            )
            .is_empty()
        );
        assert!(m.replies.is_empty());
    }

    #[test]
    fn initialize_response_lists_exact_models() {
        let v: Value =
            serde_json::from_str(include_str!("../tests/fixtures/claude_initialize.json")).unwrap();
        let models = parse_models(&v["response"]["response"]);
        let values: Vec<&str> = models.iter().map(|m| m.value.as_str()).collect();
        assert_eq!(
            values,
            [
                "",
                "opus",
                "haiku",
                "claude-haiku-4-5-20251001",
                "claude-opus-5"
            ]
        );
        assert_eq!(models[0].label, "Default (claude-opus-5-5)");
        assert_eq!(models[0].resolved_model.as_deref(), Some("claude-opus-5-5"));
        assert_eq!(
            models[0].description.as_deref(),
            Some("Opus 5.5 · Best for everyday, complex tasks")
        );
        assert_eq!(models[0].efforts, ["low", "medium", "high", "xhigh", "max"]);
        assert_eq!(models[1].label, "Opus 5.5 (claude-opus-5-5)");
        assert_eq!(models[3].label, "Haiku 4.5");
        assert!(models[3].efforts.is_empty());
        assert_eq!(
            serde_json::to_value(&models[3]).unwrap(),
            json!({"value":"claude-haiku-4-5-20251001","label":"Haiku 4.5",
                   "description":"Fastest for quick answers","efforts":[]})
        );
        assert_eq!(fallback_models().len(), 5);
    }

    #[test]
    fn rate_limit_events_parse_windows_and_rejections() {
        let mut m = ClaudeMapper::new(Path::new("/w"));
        // Plain status=allowed without utilization does not emit a fake 0% window.
        assert!(
            m.feed(&json!({"type":"rate_limit_event","rate_limit_info":{"status":"allowed"}}))
                .is_empty()
        );
        // Utilization in 0..1 converts to percentage.
        let out = m.feed(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "allowed",
                "rateLimitType": "five_hour",
                "utilization": 0.62,
                "resetsAt": 1770000000
            }
        }));
        assert_eq!(
            out,
            vec![CliOut::RateLimit(QuotaWindow {
                label: "5h".into(),
                used_percent: 62.0,
                status: Some("allowed".into()),
                resets_at: Some("epoch:1770000000".into()),
            })]
        );
        // Rejected emits an error notice + 100% window.
        let rej = m.feed(&json!({
            "type": "rate_limit_event",
            "rate_limit_info": {
                "status": "rejected",
                "rateLimitType": "seven_day",
                "resetsAt": 1770100000
            }
        }));
        assert!(matches!(&rej[0], CliOut::Notice(Level::Error, msg) if msg.contains("7d")));
        assert!(matches!(
            &rej[1],
            CliOut::RateLimit(QuotaWindow {
                label,
                used_percent,
                ..
            }) if label == "7d" && (*used_percent - 100.0).abs() < 0.01
        ));
    }

    #[test]
    fn every_quota_window_of_a_rate_limit_event_is_read() {
        // Shape of CLI 2.1.354.
        let windows = parse_rate_limit(&json!({"type":"rate_limit_event","rate_limit_info":{
            "status":"allowed","resetsAt":1797936000,"rateLimitType":"five_hour",
            "unifiedWindows":{"five_hour":{"utilization":0.79,"resetsAt":1797936000,"status":"allowed"},
                              "seven_day":{"utilization":0.11,"resetsAt":1798390800,"status":"allowed"}}}}));
        let seen: Vec<(&str, u32)> = windows
            .iter()
            .map(|w| (w.label.as_str(), w.used_percent.round() as u32))
            .collect();
        assert_eq!(seen, [("5h", 79), ("7d", 11)]);
    }

    #[test]
    fn only_the_main_agent_starts_a_turn() {
        assert!(starts_turn(
            r#"{"type":"system","subtype":"status","status":"requesting"}"#
        ));
        assert!(starts_turn(
            r#"{"type":"stream_event","event":{},"parent_tool_use_id":null}"#
        ));
        for other in [
            r#"{"type":"assistant","message":{},"parent_tool_use_id":"toolu_1"}"#,
            r#"{"type":"system","subtype":"init"}"#,
            r#"{"type":"system","subtype":"task_progress","description":"\"assistant\""}"#,
            "not json \"assistant\"",
        ] {
            assert!(!starts_turn(other), "{other}");
        }
    }

    #[test]
    fn real_background_subagents_are_tracked_as_tasks() {
        let (_, out) = run(include_str!(
            "../tests/fixtures/claude_subagent_async.jsonl"
        ));
        let lists: Vec<&Vec<TaskInfo>> = out
            .iter()
            .filter_map(|o| match o {
                CliOut::Tasks(t) => Some(t),
                _ => None,
            })
            .collect();
        assert!(
            lists
                .iter()
                .any(|l| l.iter().filter(|t| t.running()).count() == 2)
        );
        let last = lists.last().unwrap();
        assert_eq!(last.len(), 2);
        assert!(last.iter().all(|t| t.status == TaskStatus::Completed
            && t.background
            && t.call_id.is_some()
            && t.ended_at.is_some()));
        assert_eq!((last[0].tool_uses, last[0].tokens), (1, 17931));
    }

    /// Asks the installed `claude` for its models (`initialize` only: no model call, no cost).
    #[tokio::test]
    #[ignore]
    async fn real_cli_lists_models() {
        let binary = crate::cli::discover("claude").unwrap();
        let home = std::path::PathBuf::from(std::env::var_os("HOME").unwrap());
        let models = cli_models(&binary, &home).await.unwrap();
        eprintln!("{models:#?}");
        assert_eq!(models[0].value, "");
    }
}
