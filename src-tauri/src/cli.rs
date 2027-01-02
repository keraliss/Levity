//! Shared plumbing for the official `claude` / `codex` CLIs: discovery, environment scrubbing,
//! child processes in their own group, and the provider-neutral output of the protocol mappers.

use crate::chat::{Level, ToolStatus};
use crate::platform::HostEnv;
use serde_json::Value;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    process::Stdio,
    sync::{Arc, Mutex},
};
use tokio::{
    io::{AsyncBufReadExt, BufReader},
    process::{Child, ChildStdin, Command},
    sync::mpsc,
};

/// Finds an official CLI binary (PATH, ~/.local/bin, Homebrew, the VS Code ChatGPT extension).
pub fn discover(name: &str) -> Result<PathBuf, String> {
    let mut candidates = Vec::new();
    for paths in [
        std::env::var_os("PATH"),
        option_env!("PATH").map(std::ffi::OsString::from),
    ]
    .into_iter()
    .flatten()
    {
        candidates.extend(std::env::split_paths(&paths).map(|path| path.join(name)));
    }
    if let Some(home) = std::env::var_os("HOME") {
        let home = PathBuf::from(home);
        candidates.push(home.join(".local/bin").join(name));
        candidates.push(home.join(".cargo/bin").join(name));
        if name == "agy" {
            candidates.push(home.join(".antigravity/bin/agy"));
            candidates.push(home.join(".gemini/antigravity/bin/agy"));
        }
        if name == "codex"
            && let Ok(extensions) = std::fs::read_dir(home.join(".vscode/extensions"))
        {
            let mut extensions: Vec<_> = extensions
                .flatten()
                .filter(|e| {
                    e.file_name()
                        .to_string_lossy()
                        .starts_with("openai.chatgpt-")
                })
                .map(|e| e.path())
                .collect();
            extensions.sort();
            extensions.reverse();
            for extension in extensions {
                candidates.push(extension.join(format!(
                    "bin/{}-{}/codex",
                    std::env::consts::OS,
                    std::env::consts::ARCH
                )));
            }
        }
    }
    candidates.extend([
        PathBuf::from("/opt/homebrew/bin").join(name),
        PathBuf::from("/usr/local/bin").join(name),
    ]);
    if name == "agy" {
        candidates.extend([
            PathBuf::from("/Applications/Antigravity.app/Contents/Resources/app/bin/agy"),
            PathBuf::from("/Applications/Antigravity.app/Contents/MacOS/agy"),
        ]);
    }
    candidates.into_iter().find(|path| path.is_file()).ok_or_else(|| {
        format!("{name} was not found. Install and sign in to the official CLI, then restart Levity.")
    })
}

/// Variables never passed to an agent CLI: API keys (the CLIs use the subscription login) and
/// the marker that would make `claude` think it runs inside another Claude Code session.
pub fn scrubbed_variables() -> impl Iterator<Item = &'static str> {
    levity::agents::env::SCRUBBED_VARIABLES
        .iter()
        .copied()
        .chain([
            "CLAUDECODE",
            "GEMINI_API_KEY",
            "GOOGLE_API_KEY",
            "CODEX_API_KEY",
            "ANTHROPIC_BASE_URL",
            "OPENAI_BASE_URL",
            "CLAUDE_CODE_USE_BEDROCK",
            "CLAUDE_CODE_USE_VERTEX",
            "CLAUDE_CODE_USE_FOUNDRY",
        ])
}

pub fn signal_group(pid: u32, signal: i32) {
    // SAFETY: plain syscalls on a pid (group) we spawned.
    unsafe {
        if libc::killpg(pid as i32, signal) != 0 {
            libc::kill(pid as i32, signal);
        }
    }
}

/// What a CLI protocol mapper produced from one line of output.
#[derive(Clone, Debug, PartialEq)]
pub enum CliOut {
    /// Visible answer text.
    Text(String),
    Thinking(String),
    /// The current assistant message is complete.
    EndMessage,
    ToolCall {
        call_id: String,
        name: String,
        args: Value,
        summary: String,
        /// The Task/Agent call whose subagent made this call.
        parent: Option<String>,
    },
    ToolResult {
        call_id: String,
        output: String,
        status: ToolStatus,
        parent: Option<String>,
    },
    /// Claude asks the host whether a tool may run (`can_use_tool`).
    Approval {
        request_id: String,
        call_id: String,
        name: String,
        args: Value,
        summary: String,
        parent: Option<String>,
        /// Permission updates the CLI offers for "always allow" (`permission_suggestions`).
        suggestions: Vec<Value>,
    },
    /// The CLI withdrew a permission request; it no longer wants an answer.
    Withdrawn {
        request_id: String,
    },
    /// Every subagent / background task known to the process, after a change.
    Tasks(Vec<TaskInfo>),
    /// The CLI reports the permission mode it now runs in.
    Mode(String),
    /// The CLI answered one of our control requests.
    Control {
        request_id: String,
        error: Option<String>,
    },
    /// Text written by a subagent (not shown as main-chat text).
    SubagentText {
        parent: String,
        text: String,
    },
    /// The CLI's own conversation id (Claude session id / Codex thread id).
    Session(String),
    ClaudeInit {
        model: String,
        api_key: bool,
    },
    Usage {
        cached: Option<u64>,
        prompt: Option<u64>,
        completion: Option<u64>,
        cost_usd: Option<f64>,
        /// Prompt size of the last model call (how full the context window is).
        context: Option<u64>,
        context_limit: Option<u64>,
    },
    /// Subscription / account quota window emitted mid-stream (e.g. Claude `rate_limit_event`).
    RateLimit(QuotaWindow),
    Notice(Level, String),
    /// Transient one-line progress (e.g. an API retry); shown, never stored.
    Status(String),
    /// The turn ended; `Some` carries an error message.
    TurnDone(Option<String>),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "lowercase")]
pub enum TaskStatus {
    Running,
    Completed,
    Failed,
    Stopped,
}

/// A subagent or background command of an agent CLI, for the activity list.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct TaskInfo {
    pub id: String,
    /// The Task/Agent (or Bash) call that started it.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub call_id: Option<String>,
    /// `agent`, `shell`, or the CLI's own task type.
    pub kind: String,
    pub title: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub agent_type: Option<String>,
    /// What it is doing right now.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    pub tool_uses: u64,
    pub tokens: u64,
    /// Keeps running after the turn that started it.
    pub background: bool,
    pub status: TaskStatus,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
}

impl TaskInfo {
    pub fn running(&self) -> bool {
        self.status == TaskStatus::Running
    }
}

/// One subscription/quota rate-limit window (e.g. "5h", "7d", or a per-model quota bucket).
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct QuotaWindow {
    /// Human-readable bucket label, e.g. "5h", "7d", or model name.
    pub label: String,
    /// Percentage used (0.0..=100.0).
    pub used_percent: f64,
    /// Optional status string (e.g. "allowed", "allowed_warning", "rejected").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Optional reset timestamp (ISO-8601 or human-readable).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resets_at: Option<String>,
}

/// Account/model quota snapshot for an agent CLI.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentUsage {
    pub agent: String,
    /// Quota windows (5h, 7d, per-model buckets, etc.).
    pub windows: Vec<QuotaWindow>,
    /// Optional plan / tier label (e.g. "Pro", "Max", "Plus").
    #[serde(skip_serializing_if = "Option::is_none")]
    pub plan: Option<String>,
    /// Note explaining why quota isn't available yet or how it was obtained.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub note: Option<String>,
    /// Unix epoch milliseconds when this snapshot was collected.
    pub updated_at: u64,
}

/// One model choice of an official CLI (`cli_models`).
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct CliModel {
    /// What is passed to the CLI (`""` = the CLI's default).
    pub value: String,
    pub label: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub description: Option<String>,
    /// Supported reasoning effort levels (empty = none / unknown).
    pub efforts: Vec<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub default_effort: Option<String>,
    /// Context window in tokens, when known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub context_window: Option<u64>,
    /// Resolved model id when `value` is `""` (CLI default), if known.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub resolved_model: Option<String>,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

/// Formats a reset timestamp (epoch seconds, epoch milliseconds, or ISO-8601 string).
pub fn format_reset_value(v: &Value) -> Option<String> {
    if let Some(text) = v.as_str().map(str::trim).filter(|s| !s.is_empty()) {
        return Some(text.to_owned());
    }
    let raw = v.as_i64().or_else(|| v.as_f64().map(|f| f as i64))?;
    if raw <= 0 {
        return None;
    }
    // Distinguish seconds vs milliseconds.
    let secs = if raw > 10_000_000_000 {
        raw / 1000
    } else {
        raw
    };
    Some(format!("epoch:{secs}"))
}

/// A CLI child in its own process group, stdout delivered line by line.
pub struct CliProcess {
    pub child: Child,
    pub pid: u32,
    pub stdin: Option<ChildStdin>,
    pub lines: mpsc::UnboundedReceiver<String>,
    stderr: Arc<Mutex<VecDeque<String>>>,
}

impl CliProcess {
    pub fn spawn(binary: &Path, args: &[String], cwd: &Path) -> Result<Self, String> {
        Self::spawn_with(binary, args, cwd, None)
    }

    pub fn spawn_with(
        binary: &Path,
        args: &[String],
        cwd: &Path,
        variable: Option<(&str, String)>,
    ) -> Result<Self, String> {
        let mut command = Command::new(binary);
        command
            .host_env()
            .args(args)
            .current_dir(cwd)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            .process_group(0);
        for key in scrubbed_variables() {
            command.env_remove(key);
        }
        command.envs(variable);
        let mut child = {
            let mut attempt = 0;
            loop {
                match command.spawn() {
                    Ok(child) => break child,
                    Err(e) if e.raw_os_error() == Some(libc::ETXTBSY) && attempt < 5 => {
                        attempt += 1;
                        std::thread::sleep(std::time::Duration::from_millis(5));
                    }
                    Err(e) => return Err(format!("Could not start {}: {e}", binary.display())),
                }
            }
        };
        let pid = child.id().ok_or("The CLI exited immediately")?;
        let stdin = child.stdin.take();
        let (tx, lines) = mpsc::unbounded_channel();
        if let Some(stdout) = child.stdout.take() {
            tokio::spawn(async move {
                let mut reader = BufReader::new(stdout);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            if buf.ends_with(b"\n") {
                                buf.pop();
                            }
                            if buf.ends_with(b"\r") {
                                buf.pop();
                            }
                            let line = String::from_utf8_lossy(&buf).into_owned();
                            if tx.send(line).is_err() {
                                break;
                            }
                        }
                    }
                }
            });
        }
        let stderr = Arc::new(Mutex::new(VecDeque::new()));
        if let Some(err) = child.stderr.take() {
            let tail = stderr.clone();
            tokio::spawn(async move {
                let mut reader = BufReader::new(err);
                let mut buf = Vec::new();
                loop {
                    buf.clear();
                    match reader.read_until(b'\n', &mut buf).await {
                        Ok(0) | Err(_) => break,
                        Ok(_) => {
                            let line = String::from_utf8_lossy(&buf).trim().to_owned();
                            if line.is_empty()
                                || line.starts_with("Reading additional input from stdin")
                            {
                                continue;
                            }
                            let mut tail = tail.lock().unwrap_or_else(|e| e.into_inner());
                            if tail.len() == 20 {
                                tail.pop_front();
                            }
                            tail.push_back(line);
                        }
                    }
                }
            });
        }
        Ok(CliProcess {
            child,
            pid,
            stdin,
            lines,
            stderr,
        })
    }

    /// The last lines the CLI wrote to stderr (capped at ~2 KB).
    pub fn stderr_tail(&self) -> String {
        let tail = self
            .stderr
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n");
        let skip = tail.chars().count().saturating_sub(2000);
        tail.chars().skip(skip).collect()
    }

    pub async fn write_line(&mut self, value: &Value) -> Result<(), String> {
        use tokio::io::AsyncWriteExt;
        let stdin = self.stdin.as_mut().ok_or("The CLI's input is closed")?;
        let mut data = serde_json::to_vec(value).map_err(|e| e.to_string())?;
        data.push(b'\n');
        stdin
            .write_all(&data)
            .await
            .map_err(|e| format!("The CLI stopped accepting input: {e}"))?;
        stdin.flush().await.map_err(|e| e.to_string())
    }

    pub fn alive(&mut self) -> bool {
        matches!(self.child.try_wait(), Ok(None))
    }

    /// Kills the whole process group and reaps the child.
    pub async fn kill(&mut self) {
        signal_group(self.pid, libc::SIGKILL);
        let _ = self.child.kill().await;
    }

    /// Text describing an unexpected exit, with the stderr tail.
    pub async fn exit_message(&mut self, what: &str) -> String {
        let status = tokio::time::timeout(std::time::Duration::from_secs(2), self.child.wait())
            .await
            .ok()
            .and_then(Result::ok);
        // Let the stderr reader drain.
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
        let code = match status.and_then(|s| s.code()) {
            Some(code) => format!(" (exit code {code})"),
            None => String::new(),
        };
        let tail = self.stderr_tail();
        if tail.is_empty() {
            format!("{what} exited unexpectedly{code}")
        } else {
            format!("{what} exited unexpectedly{code}:\n{tail}")
        }
    }
}

impl Drop for CliProcess {
    fn drop(&mut self) {
        signal_group(self.pid, libc::SIGKILL);
    }
}

/// Shortens text to `max` chars with an ellipsis, on one line.
pub fn one_line(text: &str, max: usize) -> String {
    let line = text
        .lines()
        .find(|l| !l.trim().is_empty())
        .unwrap_or("")
        .trim();
    let mut out: String = line.chars().take(max).collect();
    if out.len() < line.len() || text.trim().lines().count() > 1 {
        out.push('…');
    }
    out
}

/// A path shown relative to `cwd` when inside it.
pub fn rel(cwd: &Path, path: &str) -> String {
    Path::new(path)
        .strip_prefix(cwd)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}
