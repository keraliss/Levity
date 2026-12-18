//! Native chat sessions: agent loop, events, approvals and persistence.

use crate::agy_cli::{self, AgyMapper};
use crate::claude_cli::{self, ClaudeMapper};
use crate::cli::{AgentUsage, CliModel, CliOut, CliProcess};
use crate::codex_cli::{self, CodexMapper};
use crate::providers::{self, Chunk, Image, Message, RequestOptions, ThinkSplitter, ToolCall};
use crate::runtime::{self, LlamaRuntime, RuntimeConfig};
use crate::settings::{Approval, Provider, ProviderKind, Settings};
use crate::tools::{self, ToolContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};
use tokio::sync::{mpsc, oneshot};
use tokio_util::sync::CancellationToken;

pub const MAX_MODEL_CALLS: usize = 60;
pub const DENIED: &str = "User denied this tool call";
/// How long a Claude tool call is held back waiting for a permission prompt, so the UI sees
/// `approval` before `tool_call` (the CLI asks right after announcing the tool).
const APPROVAL_GRACE: std::time::Duration = std::time::Duration::from_millis(300);
const STOP_GRACE: std::time::Duration = std::time::Duration::from_secs(3);

/// Which agent runs a chat: Levity's own loop, or the official Claude / Codex / Antigravity CLI.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Agent {
    #[default]
    Local,
    Claude,
    Codex,
    Agy,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct ChatConfig {
    #[serde(default)]
    pub provider: String,
    #[serde(default)]
    pub model: String,
    #[serde(default)]
    pub tools: bool,
    #[serde(default)]
    pub approval: Approval,
    #[serde(default)]
    pub agent: Agent,
    /// Ask the model to think (local providers only).
    #[serde(default)]
    pub think: bool,
    /// Claude permission mode for this chat; `""` = `Settings.claudePermissionMode`.
    #[serde(default)]
    pub permission_mode: String,
    /// Reasoning effort (Claude `--effort`, Codex `model_reasoning_effort`); `""` = CLI default.
    #[serde(default)]
    pub effort: String,
    /// Codex sandbox for this chat; `""` = `Settings.codexSandbox`.
    #[serde(default)]
    pub sandbox: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum ToolStatus {
    Pending,
    Running,
    Ok,
    Error,
    Denied,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Level {
    Info,
    Error,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum SessionState {
    Idle,
    Working,
    Waiting,
    Error,
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(
    tag = "type",
    rename_all = "lowercase",
    rename_all_fields = "camelCase"
)]
pub enum ChatItem {
    User {
        text: String,
        #[serde(default, skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    Assistant {
        id: String,
        text: String,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        thinking: Option<String>,
    },
    Tool {
        call_id: String,
        name: String,
        args: Value,
        summary: String,
        status: ToolStatus,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        output: Option<String>,
        /// The Task/Agent call whose subagent made this call (Claude).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
        /// Text written by the subagent of this Task/Agent call (Claude).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        subagent_text: Option<String>,
    },
    Notice {
        level: Level,
        text: String,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(
    tag = "type",
    rename_all = "snake_case",
    rename_all_fields = "camelCase"
)]
pub enum ChatEvent {
    State {
        state: SessionState,
    },
    User {
        text: String,
        #[serde(skip_serializing_if = "Vec::is_empty")]
        images: Vec<Image>,
    },
    AssistantStart {
        id: String,
    },
    Delta {
        id: String,
        text: String,
    },
    Thinking {
        id: String,
        text: String,
    },
    AssistantEnd {
        id: String,
    },
    ToolCall {
        call_id: String,
        name: String,
        args: Value,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    Approval {
        call_id: String,
        name: String,
        args: Value,
        summary: String,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    ToolResult {
        call_id: String,
        output: String,
        status: ToolStatus,
        #[serde(skip_serializing_if = "Option::is_none")]
        parent: Option<String>,
    },
    /// Text written by a subagent; appended to the parent tool item's `subagentText`.
    SubagentText {
        parent: String,
        text: String,
    },
    Notice {
        level: Level,
        text: String,
    },
    /// Transient one-line progress of the running turn (e.g. an API retry); not stored.
    Status {
        text: String,
    },
    /// Subscription / account quota update for the agent (not stored).
    UsageLimit {
        usage: AgentUsage,
    },
    TurnEnd {
        #[serde(skip_serializing_if = "Option::is_none")]
        prompt_tokens: Option<u64>,
        #[serde(skip_serializing_if = "Option::is_none")]
        completion_tokens: Option<u64>,
        ms: u64,
        /// Reported by the Claude CLI.
        #[serde(skip_serializing_if = "Option::is_none")]
        cost_usd: Option<f64>,
        /// Prompt tokens of the last model call.
        #[serde(skip_serializing_if = "Option::is_none")]
        context_tokens: Option<u64>,
        /// Context window size, when known.
        #[serde(skip_serializing_if = "Option::is_none")]
        context_limit: Option<u64>,
    },
}

/// Receives `chat-event` payloads; Tauri emits them, tests collect them.
pub trait EventSink: Send + Sync + 'static {
    fn emit(&self, session: &str, event: ChatEvent);
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct StoredConversation {
    pub id: String,
    #[serde(default)]
    pub title: String,
    pub config: ChatConfig,
    #[serde(default)]
    pub items: Vec<ChatItem>,
    /// Provider-neutral model history (see `providers::Message`).
    #[serde(default)]
    pub messages: Vec<Message>,
    /// Claude CLI session id, for `--resume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub claude_session: Option<String>,
    /// Codex thread id, for `codex exec resume`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub codex_thread: Option<String>,
    /// Antigravity CLI conversation id, for `agy --conversation`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agy_conversation: Option<String>,
    /// Prompt tokens of the last model call (local agents), for auto-compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConversationSummary {
    pub id: String,
    pub title: String,
    pub model: String,
    pub agent: Agent,
    pub updated_at: u64,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conversation {
    pub id: String,
    pub title: String,
    pub config: ChatConfig,
    pub items: Vec<ChatItem>,
}

impl From<&StoredConversation> for Conversation {
    fn from(c: &StoredConversation) -> Self {
        Conversation {
            id: c.id.clone(),
            title: c.title.clone(),
            config: c.config.clone(),
            items: c.items.clone(),
        }
    }
}

pub fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or_default()
}

pub fn write_atomic(path: &Path, bytes: &[u8]) -> Result<(), String> {
    use std::io::Write as _;
    use std::os::unix::fs::{OpenOptionsExt as _, PermissionsExt as _};

    let parent = path
        .parent()
        .filter(|p| !p.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    std::fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    let existing_mode = std::fs::symlink_metadata(path)
        .ok()
        .filter(|m| m.is_file())
        .map(|m| m.permissions().mode() & 0o7777);
    let tmp = parent.join(format!(".levity-tmp-{}", uuid::Uuid::new_v4().simple()));
    let mut file = std::fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .mode(0o600)
        .open(&tmp)
        .map_err(|e| e.to_string())?;
    let write_res = file.write_all(bytes).and_then(|_| file.flush());
    if let Err(e) = write_res {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if let Some(mode) = existing_mode
        && let Err(e) = file.set_permissions(std::fs::Permissions::from_mode(mode))
    {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    drop(file);
    std::fs::rename(&tmp, path).map_err(|e| {
        let _ = std::fs::remove_file(&tmp);
        e.to_string()
    })
}

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

pub fn make_title(text: &str) -> String {
    let flat = text.split_whitespace().collect::<Vec<_>>().join(" ");
    flat.chars().take(60).collect()
}

fn valid_id(id: &str) -> Result<(), String> {
    if id.is_empty()
        || !id
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_')
    {
        return Err("Invalid conversation id".into());
    }
    Ok(())
}

struct Session {
    id: String,
    data: Mutex<StoredConversation>,
    turn: Mutex<Option<CancellationToken>>,
    approvals: Mutex<HashMap<String, oneshot::Sender<bool>>>,
    /// The long-lived `claude -p` process of a Claude chat (killed when dropped).
    claude: tokio::sync::Mutex<Option<ClaudeProcess>>,
    /// Signalled by `ChatManager::update`, so a running Claude turn applies the new
    /// permission mode / model to its process right away.
    config_changed: tokio::sync::Notify,
    /// The "can't reach the network" notice was shown (once per session).
    network_warned: AtomicBool,
}

struct ClaudeProcess {
    proc: CliProcess,
    /// Lives as long as the process: subagents can outlive a turn.
    mapper: ClaudeMapper,
    /// Binary, cwd and effort; a change restarts the process with `--resume`. Permission mode
    /// and model are switched on the live process instead (see [`LiveOptions`]).
    key: Vec<String>,
    resumed: bool,
    live: LiveOptions,
}

/// Permission mode and model a Claude process currently runs with.
struct LiveOptions {
    mode: String,
    model: String,
    requests: u64,
}

impl LiveOptions {
    /// Sends `set_permission_mode` / `set_model` for whatever differs (works mid-turn).
    async fn sync(&mut self, proc: &mut CliProcess, mode: &str, model: &str) -> Result<(), String> {
        if self.mode != mode {
            self.requests += 1;
            let id = format!("levity-set-mode-{}", self.requests);
            proc.write_line(&claude_cli::set_permission_mode(&id, mode))
                .await?;
            self.mode = mode.to_owned();
        }
        if self.model != model {
            self.requests += 1;
            let id = format!("levity-set-model-{}", self.requests);
            proc.write_line(&claude_cli::set_model(&id, model)).await?;
            self.model = model.to_owned();
        }
        Ok(())
    }
}

/// The permission mode and model a Claude chat should run with.
fn claude_wants(config: &ChatConfig, settings: &Settings) -> (String, String) {
    let mode = [
        config.permission_mode.trim(),
        settings.claude_permission_mode.trim(),
    ]
    .into_iter()
    .find(|m| !m.is_empty())
    .unwrap_or("auto")
    .to_owned();
    (mode, config.model.trim().to_owned())
}

pub const CLAUDE_HOST: &str = "api.anthropic.com:443";
pub const CODEX_HOST: &str = "chatgpt.com:443";
pub const AGY_HOST: &str = "antigravity.google:443";

fn default_api_host(agent: Agent) -> Option<&'static str> {
    match agent {
        Agent::Claude => Some(CLAUDE_HOST),
        Agent::Codex => Some(CODEX_HOST),
        Agent::Agy => Some(AGY_HOST),
        Agent::Local => None,
    }
}

pub fn network_hint(host: &str) -> String {
    let host = host.rsplit_once(':').map_or(host, |(h, _)| h);
    format!(
        "Levity can't reach the network (DNS lookup for {host} failed). A per-app firewall such as \
         TripMode, Little Snitch or LuLu may be blocking Levity and the CLIs it starts — allow \
         Levity there."
    )
}

/// Appends [`network_hint`] to a CLI turn error that looks like a blocked network.
pub fn with_network_hint(agent: Agent, error: String) -> String {
    const MARKERS: [&str; 6] = [
        "ENOTFOUND",
        "Could not resolve",
        "getaddrinfo",
        "routing discovery timed out",
        "Can't reach the API",
        "Can’t reach the API",
    ];
    match default_api_host(agent) {
        Some(host) if MARKERS.iter().any(|m| error.contains(m)) && !error.contains("TripMode") => {
            format!("{error}\n\n{}", network_hint(host))
        }
        _ => error,
    }
}

/// Per-turn mutable state shared between the running loop and cleanup after cancel/error.
#[derive(Default)]
struct TurnProgress {
    open_assistant: Option<String>,
    partial: String,
    prompt_tokens: Option<u64>,
    completion_tokens: Option<u64>,
    cost_usd: Option<f64>,
    context_tokens: Option<u64>,
    context_limit: Option<u64>,
}

struct Turn {
    session: Arc<Session>,
    sink: Arc<dyn EventSink>,
    settings: Settings,
    cwd: PathBuf,
    has_folder: bool,
    client: reqwest::Client,
    runtime: LlamaRuntime,
    progress: Mutex<TurnProgress>,
    cli_overrides: HashMap<String, PathBuf>,
    /// Test hook: host probed by the network check, per agent name.
    net_overrides: HashMap<String, String>,
    /// Optional built-in Levity MCP bridge for agent-to-agent delegation.
    mcp: Option<Arc<crate::mcp::McpBridge>>,
    /// Shared per-agent quota cache (updated by stream events like Claude `rate_limit_event`).
    usage_cache: Arc<Mutex<HashMap<String, AgentUsage>>>,
    /// Snapshot of known context windows by `(agent, model)` from `model_cache`.
    model_windows: HashMap<(String, String), u64>,
}

impl Turn {
    fn emit(&self, event: ChatEvent) {
        self.sink.emit(&self.session.id, event);
    }
    fn data(&self) -> MutexGuard<'_, StoredConversation> {
        lock(&self.session.data)
    }
    fn set_tool(&self, call_id: &str, new_status: ToolStatus, new_output: Option<String>) {
        for item in self.data().items.iter_mut().rev() {
            if let ChatItem::Tool {
                call_id: id,
                status,
                output,
                ..
            } = item
                && id == call_id
            {
                *status = new_status;
                if new_output.is_some() {
                    *output = new_output;
                }
                return;
            }
        }
    }
    fn notice(&self, level: Level, text: String) {
        self.data().items.push(ChatItem::Notice {
            level,
            text: text.clone(),
        });
        self.emit(ChatEvent::Notice { level, text });
    }

    /// Appends streamed text to the open assistant message, opening one if needed.
    fn chunk(&self, chunk: Chunk) {
        let (text, is_thinking) = match &chunk {
            Chunk::Content(t) => (t, false),
            Chunk::Thinking(t) => (t, true),
        };
        let mut progress = lock(&self.progress);
        let blank = text.trim().is_empty();
        if blank && progress.open_assistant.is_none() {
            return; // e.g. the "\n\n" after an empty <think></think>
        }
        let id = match &progress.open_assistant {
            Some(id) => id.clone(),
            None => {
                let id = uuid::Uuid::new_v4().to_string();
                progress.open_assistant = Some(id.clone());
                self.data().items.push(ChatItem::Assistant {
                    id: id.clone(),
                    text: String::new(),
                    thinking: None,
                });
                self.emit(ChatEvent::AssistantStart { id: id.clone() });
                id
            }
        };
        let mut data = self.data();
        let Some(ChatItem::Assistant {
            text: item_text,
            thinking,
            ..
        }) = data
            .items
            .iter_mut()
            .rev()
            .find(|i| matches!(i, ChatItem::Assistant { id: x, .. } if *x == id))
        else {
            return;
        };
        let event = if is_thinking {
            if blank && thinking.is_none() {
                return;
            }
            thinking.get_or_insert_with(String::new).push_str(text);
            ChatEvent::Thinking {
                id,
                text: text.clone(),
            }
        } else {
            item_text.push_str(text);
            progress.partial.push_str(text);
            ChatEvent::Delta {
                id,
                text: text.clone(),
            }
        };
        drop(data);
        drop(progress);
        self.emit(event);
    }

    /// Closes the open assistant message, if any.
    fn end_assistant(&self) {
        let mut progress = lock(&self.progress);
        if let Some(id) = progress.open_assistant.take() {
            if !progress.partial.is_empty() && !progress.partial.ends_with('\n') {
                progress.partial.push_str("\n\n");
            }
            drop(progress);
            self.emit(ChatEvent::AssistantEnd { id });
        }
    }

    /// Adds a tool item, or updates the existing one with this call id.
    fn upsert_tool(
        &self,
        call_id: &str,
        name: &str,
        args: &Value,
        summary: &str,
        status: ToolStatus,
        parent: Option<&String>,
    ) {
        let mut data = self.data();
        let existing = data.items.iter_mut().rev().find_map(|item| match item {
            ChatItem::Tool {
                call_id: id,
                status,
                ..
            } if id == call_id => Some(status),
            _ => None,
        });
        match existing {
            Some(s) => *s = status,
            None => data.items.push(ChatItem::Tool {
                call_id: call_id.to_owned(),
                name: name.to_owned(),
                args: args.clone(),
                summary: summary.to_owned(),
                status,
                output: None,
                parent: parent.cloned(),
                subagent_text: None,
            }),
        }
    }

    fn subagent_text(&self, parent: &str, text: &str) {
        let mut data = self.data();
        if let Some(ChatItem::Tool { subagent_text, .. }) = data
            .items
            .iter_mut()
            .rev()
            .find(|i| matches!(i, ChatItem::Tool { call_id, .. } if call_id == parent))
        {
            let buffer = subagent_text.get_or_insert_with(String::new);
            if !buffer.is_empty() && !buffer.ends_with('\n') {
                buffer.push_str("\n\n");
            }
            buffer.push_str(text);
        }
    }

    fn has_tool(&self, call_id: &str) -> bool {
        self.data()
            .items
            .iter()
            .any(|i| matches!(i, ChatItem::Tool { call_id: id, .. } if id == call_id))
    }

    fn cli_binary(&self, name: &str) -> Result<PathBuf, String> {
        if let Some(path) = self.cli_overrides.get(name) {
            return Ok(path.clone());
        }
        if name == "agy" && !self.settings.agy_path.trim().is_empty() {
            let p = crate::settings::expand_tilde(&self.settings.agy_path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!("Configured agy path not found: {}", p.display()));
        }
        crate::cli::discover(name)
    }

    /// `host:port` the network check resolves for this agent (none for local agents and,
    /// unless overridden, in tests).
    fn api_host(&self, agent: Agent) -> Option<String> {
        let name = match agent {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
            Agent::Local => return None,
        };
        if let Some(host) = self.net_overrides.get(name) {
            return Some(host.clone());
        }
        if cfg!(test) {
            return None;
        }
        default_api_host(agent).map(str::to_owned)
    }

    /// Applies one mapped CLI output to the transcript and the event stream.
    fn apply_cli(&self, agent: Agent, out: CliOut) {
        match out {
            CliOut::Text(t) => self.chunk(Chunk::Content(t)),
            CliOut::Thinking(t) => self.chunk(Chunk::Thinking(t)),
            CliOut::EndMessage => self.end_assistant(),
            CliOut::ToolCall {
                call_id,
                name,
                args,
                summary,
                parent,
            } => {
                // Subagent calls run alongside the main answer; they don't split it.
                if parent.is_none() {
                    self.end_assistant();
                }
                self.upsert_tool(
                    &call_id,
                    &name,
                    &args,
                    &summary,
                    ToolStatus::Running,
                    parent.as_ref(),
                );
                self.emit(ChatEvent::ToolCall {
                    call_id,
                    name,
                    args,
                    summary,
                    parent,
                });
            }
            CliOut::ToolResult {
                call_id,
                output,
                status,
                parent,
            } => {
                if !self.has_tool(&call_id) {
                    self.upsert_tool(
                        &call_id,
                        "tool",
                        &Value::Null,
                        "Tool",
                        status,
                        parent.as_ref(),
                    );
                }
                self.set_tool(&call_id, status, Some(output.clone()));
                self.emit(ChatEvent::ToolResult {
                    call_id,
                    output,
                    status,
                    parent,
                });
            }
            CliOut::Approval {
                call_id,
                name,
                args,
                summary,
                parent,
                ..
            } => {
                if parent.is_none() {
                    self.end_assistant();
                }
                self.upsert_tool(
                    &call_id,
                    &name,
                    &args,
                    &summary,
                    ToolStatus::Pending,
                    parent.as_ref(),
                );
                self.emit(ChatEvent::Approval {
                    call_id,
                    name,
                    args,
                    summary,
                    parent,
                });
                self.emit(ChatEvent::State {
                    state: SessionState::Waiting,
                });
            }
            CliOut::SubagentText { parent, text } => {
                self.subagent_text(&parent, &text);
                self.emit(ChatEvent::SubagentText { parent, text });
            }
            CliOut::Session(id) => {
                let mut data = self.data();
                match agent {
                    Agent::Claude => data.claude_session = Some(id),
                    Agent::Codex => data.codex_thread = Some(id),
                    Agent::Agy => data.agy_conversation = Some(id),
                    Agent::Local => {}
                }
            }
            CliOut::Usage {
                prompt,
                completion,
                cost_usd,
                context,
                context_limit,
            } => {
                let mut progress = lock(&self.progress);
                add(&mut progress.prompt_tokens, prompt);
                add(&mut progress.completion_tokens, completion);
                if let Some(cost) = cost_usd {
                    progress.cost_usd = Some(progress.cost_usd.unwrap_or(0.0) + cost);
                }
                if context.is_some() {
                    progress.context_tokens = context;
                }
                if context_limit.is_some() {
                    progress.context_limit = context_limit;
                }
            }
            CliOut::RateLimit(window) => {
                let agent_key = match self.data().config.agent {
                    Agent::Claude => "claude",
                    Agent::Codex => "codex",
                    Agent::Agy => "agy",
                    Agent::Local => "local",
                };
                let snapshot = {
                    let mut cache = lock(&self.usage_cache);
                    let entry = cache
                        .entry(agent_key.to_owned())
                        .or_insert_with(|| AgentUsage {
                            agent: agent_key.to_owned(),
                            ..Default::default()
                        });
                    if let Some(existing) = entry
                        .windows
                        .iter_mut()
                        .find(|w| w.label == window.label)
                    {
                        *existing = window;
                    } else {
                        entry.windows.push(window);
                    }
                    entry.note = None;
                    entry.updated_at = now_ms();
                    entry.clone()
                };
                self.emit(ChatEvent::UsageLimit { usage: snapshot });
            }
            CliOut::Notice(level, text) => {
                if !text.trim().is_empty() {
                    self.notice(level, text);
                }
            }
            CliOut::Status(text) => {
                if !text.trim().is_empty() {
                    self.emit(ChatEvent::Status { text });
                }
            }
            CliOut::TurnDone(_) => self.end_assistant(),
        }
    }
}

pub struct ChatManager {
    dir: PathBuf,
    settings_path: PathBuf,
    settings: Mutex<Settings>,
    sessions: Mutex<HashMap<String, Arc<Session>>>,
    client: reqwest::Client,
    runtime: LlamaRuntime,
    /// Test hook: fixed paths for the `claude` / `codex` binaries.
    cli_overrides: Mutex<HashMap<String, PathBuf>>,
    /// Test hook: hosts for the network check.
    net_overrides: Mutex<HashMap<String, String>>,
    /// `cli_models` results per agent, kept for the app's lifetime.
    model_cache: tokio::sync::Mutex<HashMap<String, Vec<CliModel>>>,
    /// Cached subscription / account quota per agent.
    usage_cache: Arc<Mutex<HashMap<String, AgentUsage>>>,
    /// Optional built-in Levity MCP bridge shared across agent turns.
    mcp: Mutex<Option<Arc<crate::mcp::McpBridge>>>,
}

impl ChatManager {
    pub fn new(app_data_dir: &Path) -> Self {
        let settings_path = app_data_dir.join("settings.json");
        let settings = Settings::load(&settings_path);
        let runtime = LlamaRuntime::default();
        runtime.set_idle(RuntimeConfig::from_settings(&settings).idle);
        ChatManager {
            dir: app_data_dir.join("conversations"),
            settings: Mutex::new(settings),
            settings_path,
            sessions: Mutex::new(HashMap::new()),
            client: providers::client(),
            runtime,
            cli_overrides: Mutex::new(HashMap::new()),
            net_overrides: Mutex::new(HashMap::new()),
            model_cache: tokio::sync::Mutex::new(HashMap::new()),
            usage_cache: Arc::new(Mutex::new(HashMap::new())),
            mcp: Mutex::new(None),
        }
    }

    pub fn set_mcp_bridge(&self, bridge: Arc<crate::mcp::McpBridge>) {
        *lock(&self.mcp) = Some(bridge);
    }

    #[cfg(test)]
    fn set_cli_path(&self, name: &str, path: PathBuf) {
        lock(&self.cli_overrides).insert(name.to_owned(), path);
    }

    #[cfg(test)]
    fn set_api_host(&self, agent: &str, host: &str) {
        lock(&self.net_overrides).insert(agent.to_owned(), host.to_owned());
    }

    fn find_cli(&self, name: &str) -> Result<PathBuf, String> {
        if let Some(path) = lock(&self.cli_overrides).get(name) {
            return Ok(path.clone());
        }
        if name == "agy" {
            let configured = self.settings().agy_path;
            if !configured.trim().is_empty() {
                let p = crate::settings::expand_tilde(&configured);
                if p.is_file() {
                    return Ok(p);
                }
            }
        }
        crate::cli::discover(name)
    }

    /// The exact model list of the `claude` / `codex` / `agy` CLI, cached for the app's lifetime
    /// (`refresh` asks again). Claude falls back to its aliases when it can't be asked.
    pub async fn cli_models(&self, agent: &str, refresh: bool) -> Result<Vec<CliModel>, String> {
        if !matches!(agent, "claude" | "codex" | "agy") {
            return Err(format!("Unknown agent `{agent}`"));
        }
        let mut cache = self.model_cache.lock().await;
        if !refresh && let Some(models) = cache.get(agent) {
            return Ok(models.clone());
        }
        let binary = self.find_cli(agent);
        let fresh = if agent == "claude" {
            let home = std::env::var_os("HOME")
                .map(PathBuf::from)
                .unwrap_or_else(|| PathBuf::from("/"));
            match binary {
                Ok(binary) => claude_cli::cli_models(&binary, &home).await.ok(),
                Err(_) => None,
            }
        } else if agent == "agy" {
            Some(agy_cli::cli_models(binary.ok()).await).filter(|m| m.len() > 1)
        } else {
            Some(codex_cli::cli_models(binary.ok()).await).filter(|m| m.len() > 1)
        };
        Ok(match fresh {
            Some(models) => {
                cache.insert(agent.to_owned(), models.clone());
                models
            }
            None => match cache.get(agent) {
                Some(models) => models.clone(),
                None if agent == "claude" => claude_cli::fallback_models(),
                None if agent == "agy" => agy_cli::fallback_models(),
                None => codex_cli::cli_models(None).await,
            },
        })
    }

    /// Subscription / account quota usage for `claude` / `codex` / `agy`.
    /// Cached for 60s unless `refresh` is true.
    pub async fn cli_usage(&self, agent: &str, refresh: bool) -> Result<AgentUsage, String> {
        if !matches!(agent, "claude" | "codex" | "agy") {
            return Err(format!("Unknown agent `{agent}`"));
        }
        let now = now_ms();
        {
            let cache = lock(&self.usage_cache);
            if let Some(cached) = cache.get(agent) {
                if agent == "claude" {
                    return Ok(cached.clone());
                }
                if !refresh
                    && !cached.windows.is_empty()
                    && now.saturating_sub(cached.updated_at) < 60_000
                {
                    return Ok(cached.clone());
                }
            }
        }
        let fresh = match agent {
            "claude" => AgentUsage {
                agent: "claude".into(),
                windows: Vec::new(),
                plan: None,
                note: Some("Updates automatically during Claude turns".into()),
                updated_at: now,
            },
            "codex" => codex_cli::cli_usage(self.find_cli("codex").ok()).await,
            "agy" => agy_cli::cli_usage(self.find_cli("agy").ok()).await,
            _ => unreachable!(),
        };
        if !fresh.windows.is_empty() {
            lock(&self.usage_cache).insert(agent.to_owned(), fresh.clone());
        } else if let Some(prev) = lock(&self.usage_cache).get(agent).cloned()
            && !prev.windows.is_empty()
        {
            return Ok(prev);
        }
        Ok(fresh)
    }

    /// The managed `llama-server` runtime used by the `local` provider.
    pub fn runtime(&self) -> &LlamaRuntime {
        &self.runtime
    }

    /// GGUF files found in `Settings.modelDirs`.
    pub fn local_models(&self) -> Vec<runtime::LocalModel> {
        runtime::local_models(&self.settings().model_dirs_expanded())
    }

    pub fn settings(&self) -> Settings {
        lock(&self.settings).clone()
    }

    pub fn set_settings(&self, settings: Settings) -> Result<(), String> {
        let settings = settings.normalized();
        settings.save(&self.settings_path)?;
        self.runtime
            .set_idle(RuntimeConfig::from_settings(&settings).idle);
        *lock(&self.settings) = settings;
        Ok(())
    }

    pub async fn models(&self, provider_id: &str) -> Result<Vec<String>, String> {
        match provider_id {
            "claude" => return Ok(claude_cli::models()),
            "codex" => {
                return Ok(codex_cli::models(self.find_cli("codex").ok()).await);
            }
            "agy" => return Ok(agy_cli::models(self.find_cli("agy").ok()).await),
            _ => {}
        }
        let provider = self
            .settings()
            .provider(provider_id)
            .cloned()
            .ok_or_else(|| format!("Unknown provider `{provider_id}`"))?;
        if provider.kind == ProviderKind::Managed {
            return Ok(self.local_models().into_iter().map(|m| m.path).collect());
        }
        providers::list_models(&self.client, &provider).await
    }

    fn session(&self, id: &str) -> Result<Arc<Session>, String> {
        lock(&self.sessions)
            .get(id)
            .cloned()
            .ok_or_else(|| "Chat session is not open".into())
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn read_stored(&self, id: &str) -> Result<StoredConversation, String> {
        valid_id(id)?;
        let bytes =
            std::fs::read(self.path(id)).map_err(|_| format!("Conversation {id} not found"))?;
        serde_json::from_slice(&bytes).map_err(|e| format!("Conversation {id} is corrupt: {e}"))
    }

    /// Opens a session. With `resume`, the saved conversation is loaded and `config` replaces
    /// its saved config (the UI passes the selection it wants to continue with).
    pub fn start(&self, config: ChatConfig, resume: Option<String>) -> Result<String, String> {
        let stored = match resume {
            Some(id) => {
                if let Ok(live) = self.session(&id) {
                    lock(&live.data).config = config;
                    return Ok(id);
                }
                let mut stored = self.read_stored(&id)?;
                stored.config = config;
                stored
            }
            None => {
                let now = now_ms();
                StoredConversation {
                    id: uuid::Uuid::new_v4().to_string(),
                    title: String::new(),
                    config,
                    items: Vec::new(),
                    messages: Vec::new(),
                    claude_session: None,
                    codex_thread: None,
                    agy_conversation: None,
                    context_tokens: None,
                    created_at: now,
                    updated_at: now,
                }
            }
        };
        let id = stored.id.clone();
        lock(&self.sessions).insert(
            id.clone(),
            Arc::new(Session {
                id: id.clone(),
                data: Mutex::new(stored),
                turn: Mutex::new(None),
                approvals: Mutex::new(HashMap::new()),
                claude: tokio::sync::Mutex::new(None),
                config_changed: tokio::sync::Notify::new(),
                network_warned: AtomicBool::new(false),
            }),
        );
        Ok(id)
    }

    /// Starts a turn in the background. `cwd` is the open folder, if any.
    pub fn send(
        &self,
        id: &str,
        text: String,
        images: Vec<Image>,
        folder: Option<PathBuf>,
        sink: Arc<dyn EventSink>,
    ) -> Result<(), String> {
        let session = self.session(id)?;
        if text.trim().is_empty() && images.is_empty() {
            return Err("Message is empty".into());
        }
        if let Some(bad) = images
            .iter()
            .find(|i| i.data.is_empty() || !i.mime.starts_with("image/"))
        {
            return Err(format!(
                "Unsupported attachment {} ({})",
                bad.name.as_deref().unwrap_or("image"),
                bad.mime
            ));
        }
        let cancel = CancellationToken::new();
        {
            let mut turn = lock(&session.turn);
            if turn.is_some() {
                return Err("The agent is still working; stop it or wait".into());
            }
            *turn = Some(cancel.clone());
        }
        let turn = self.turn(session, folder, sink);
        let path = self.path(id);
        tauri::async_runtime::spawn(async move {
            let started = Instant::now();
            begin_turn(&turn, &text, &images, &path);
            let agent = turn.data().config.agent;
            probe_network(&turn, agent);
            let outcome = match agent {
                Agent::Local => tokio::select! {
                    result = run_turn(&turn, &path) => result.map_err(Some),
                    _ = cancel.cancelled() => Err(None),
                },
                // The CLIs are interrupted through their protocol, not by dropping the future.
                Agent::Claude => claude_turn(&turn, &text, &images, &cancel).await,
                Agent::Codex => codex_turn(&turn, &text, &images, &cancel).await,
                Agent::Agy => agy_turn(&turn, &text, &images, &cancel).await,
            };
            finish_turn(&turn, outcome, started, &path);
        });
        Ok(())
    }

    fn turn(
        &self,
        session: Arc<Session>,
        folder: Option<PathBuf>,
        sink: Arc<dyn EventSink>,
    ) -> Arc<Turn> {
        let has_folder = folder.is_some();
        let cwd = folder
            .or_else(|| std::env::var_os("HOME").map(PathBuf::from))
            .unwrap_or_else(|| PathBuf::from("/"));
        let model_windows = self
            .model_cache
            .try_lock()
            .ok()
            .map(|cache| {
                let mut map = HashMap::new();
                for (agent_name, models) in cache.iter() {
                    for m in models {
                        if let Some(w) = m.context_window {
                            map.insert((agent_name.clone(), m.value.clone()), w);
                        }
                    }
                }
                map
            })
            .unwrap_or_default();
        Arc::new(Turn {
            session,
            sink,
            settings: self.settings(),
            cwd,
            has_folder,
            client: self.client.clone(),
            runtime: self.runtime.clone(),
            progress: Mutex::new(TurnProgress::default()),
            cli_overrides: lock(&self.cli_overrides).clone(),
            net_overrides: lock(&self.net_overrides).clone(),
            mcp: lock(&self.mcp).clone(),
            usage_cache: self.usage_cache.clone(),
            model_windows,
        })
    }

    /// Summarizes older history now. Claude gets `/compact` as a message; Codex can't.
    pub async fn compact(
        &self,
        id: &str,
        folder: Option<PathBuf>,
        sink: Arc<dyn EventSink>,
    ) -> Result<(), String> {
        let session = self.session(id)?;
        let agent = lock(&session.data).config.agent;
        match agent {
            Agent::Codex => return Err("Codex conversations can't be compacted".into()),
            Agent::Claude => return self.send(id, "/compact".into(), Vec::new(), folder, sink),
            Agent::Agy => return self.send(id, "/compact".into(), Vec::new(), folder, sink),
            Agent::Local => {}
        }
        let cancel = CancellationToken::new();
        {
            let mut turn = lock(&session.turn);
            if turn.is_some() {
                return Err("The agent is still working; stop it or wait".into());
            }
            *turn = Some(cancel.clone());
        }
        let turn = self.turn(session, folder, sink);
        let path = self.path(id);
        turn.emit(ChatEvent::State {
            state: SessionState::Working,
        });
        let result = tokio::select! {
            result = force_compact(&turn, &path) => result,
            _ = cancel.cancelled() => Err("Compaction stopped".into()),
        };
        *lock(&turn.session.turn) = None;
        turn.emit(ChatEvent::State {
            state: SessionState::Idle,
        });
        result
    }

    /// Drops the user message at `index` and everything after it (transcript and model
    /// history), so the UI can send an edited version.
    pub fn rewind(&self, id: &str, index: usize) -> Result<(), String> {
        let live = self.session(id).ok();
        let mut stored = match &live {
            Some(session) => {
                if lock(&session.turn).is_some() {
                    return Err("Stop the agent before editing a message".into());
                }
                lock(&session.data).clone()
            }
            None => self.read_stored(id)?,
        };
        if stored.config.agent != Agent::Local {
            return Err("Edit isn't supported for this agent yet".into());
        }
        rewind_conversation(&mut stored, index)?;
        stored.updated_at = now_ms();
        let json = serde_json::to_vec_pretty(&stored).map_err(|e| e.to_string())?;
        write_atomic(&self.path(id), &json)?;
        if let Some(session) = live {
            *lock(&session.data) = stored;
        }
        Ok(())
    }

    pub fn stop(&self, id: &str) -> Result<(), String> {
        if let Some(cancel) = lock(&self.session(id)?.turn).as_ref() {
            cancel.cancel();
        }
        Ok(())
    }

    pub fn approve(&self, id: &str, call_id: &str, allow: bool) -> Result<(), String> {
        if let Some(tx) = lock(&self.session(id)?.approvals).remove(call_id) {
            let _ = tx.send(allow);
        }
        Ok(())
    }

    /// Replaces the chat's config. For Claude, a new permission mode or model is applied to
    /// the live CLI process at once, even during a turn (no restart).
    pub fn update(&self, id: &str, config: ChatConfig) -> Result<(), String> {
        let session = self.session(id)?;
        let agent = config.agent;
        lock(&session.data).config = config;
        if agent == Agent::Claude {
            // A running turn holds the process; it re-reads the config when notified.
            session.config_changed.notify_one();
            let settings = self.settings();
            tauri::async_runtime::spawn(async move {
                let mut slot = session.claude.lock().await;
                let Some(claude) = slot.as_mut() else { return };
                if !claude.proc.alive() {
                    return;
                }
                let config = lock(&session.data).config.clone();
                if config.agent != Agent::Claude {
                    return;
                }
                let (mode, model) = claude_wants(&config, &settings);
                if claude
                    .live
                    .sync(&mut claude.proc, &mode, &model)
                    .await
                    .is_err()
                {
                    // The next turn starts a fresh process.
                    claude.proc.kill().await;
                    *slot = None;
                }
            });
        }
        Ok(())
    }

    pub fn close(&self, id: &str) -> Result<(), String> {
        let Some(session) = lock(&self.sessions).remove(id) else {
            return Ok(());
        };
        let running = lock(&session.turn).clone();
        match running {
            // The cancelled task persists the conversation itself when it winds down.
            Some(cancel) => cancel.cancel(),
            None => persist(&lock(&session.data), &self.path(id))?,
        }
        Ok(())
    }

    pub fn close_all(&self) {
        let ids: Vec<String> = lock(&self.sessions).keys().cloned().collect();
        for id in ids {
            let _ = self.close(&id);
        }
    }

    pub fn history(&self) -> Vec<ConversationSummary> {
        let mut list: Vec<ConversationSummary> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| {
                let c: StoredConversation =
                    serde_json::from_slice(&std::fs::read(e.path()).ok()?).ok()?;
                let model = match (c.config.agent, c.config.model.is_empty()) {
                    (Agent::Claude, true) => "claude".to_owned(),
                    (Agent::Codex, true) => "codex".to_owned(),
                    (Agent::Agy, true) => "antigravity".to_owned(),
                    _ => c.config.model,
                };
                Some(ConversationSummary {
                    id: c.id,
                    title: c.title,
                    agent: c.config.agent,
                    model,
                    updated_at: c.updated_at,
                })
            })
            .collect();
        list.sort_by(|a, b| b.updated_at.cmp(&a.updated_at));
        list
    }

    pub fn load(&self, id: &str) -> Result<Conversation, String> {
        if let Ok(live) = self.session(id) {
            return Ok(Conversation::from(&*lock(&live.data)));
        }
        Ok(Conversation::from(&self.read_stored(id)?))
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        valid_id(id)?;
        if let Some(session) = lock(&self.sessions).remove(id)
            && let Some(cancel) = lock(&session.turn).as_ref()
        {
            cancel.cancel();
        }
        match std::fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

fn persist(data: &StoredConversation, path: &Path) -> Result<(), String> {
    if data.items.is_empty() {
        return Ok(());
    }
    let json = serde_json::to_vec_pretty(data).map_err(|e| e.to_string())?;
    write_atomic(path, &json)
}

fn save(turn: &Turn, path: &Path) {
    let mut data = turn.data();
    data.updated_at = now_ms();
    if let Err(e) = persist(&data, path) {
        drop(data);
        turn.emit(ChatEvent::Notice {
            level: Level::Error,
            text: format!("Could not save conversation: {e}"),
        });
    }
}

/// Make the history valid again after an interrupted turn: every tool call needs a result.
fn repair_history(messages: &mut Vec<Message>) {
    let Some(start) = messages.iter().rposition(
        |m| matches!(m, Message::Assistant { tool_calls, .. } if !tool_calls.is_empty()),
    ) else {
        return;
    };
    let Message::Assistant { tool_calls, .. } = &messages[start] else {
        return;
    };
    let answered: Vec<&str> = messages[start + 1..]
        .iter()
        .filter_map(|m| match m {
            Message::Tool { tool_call_id, .. } => Some(tool_call_id.as_str()),
            _ => None,
        })
        .collect();
    let missing: Vec<Message> = tool_calls
        .iter()
        .filter(|c| !answered.contains(&c.id.as_str()))
        .map(|c| Message::Tool {
            tool_call_id: c.id.clone(),
            name: c.name.clone(),
            content: "Interrupted: the user stopped this turn before the tool ran.".into(),
        })
        .collect();
    messages.extend(missing);
}

fn finish_turn(turn: &Turn, outcome: Result<(), Option<String>>, started: Instant, path: &Path) {
    let progress = std::mem::take(&mut *lock(&turn.progress));
    if let Some(id) = &progress.open_assistant {
        turn.emit(ChatEvent::AssistantEnd { id: id.clone() });
    }
    let mut unfinished = Vec::new();
    {
        let mut data = turn.data();
        let partial = progress.partial.trim_end();
        if !partial.is_empty() {
            data.messages.push(Message::Assistant {
                content: partial.to_owned(),
                tool_calls: Vec::new(),
            });
        }
        if outcome.is_err() {
            repair_history(&mut data.messages);
            for item in data.items.iter_mut() {
                if let ChatItem::Tool {
                    call_id,
                    status,
                    output,
                    parent,
                    ..
                } = item
                    && matches!(status, ToolStatus::Pending | ToolStatus::Running)
                {
                    *status = ToolStatus::Error;
                    *output = Some("Stopped".into());
                    unfinished.push((call_id.clone(), parent.clone()));
                }
            }
        }
        if data.config.agent == Agent::Local && progress.context_tokens.is_some() {
            data.context_tokens = progress.context_tokens;
        }
    }
    lock(&turn.session.approvals).clear();
    for (call_id, parent) in unfinished {
        turn.emit(ChatEvent::ToolResult {
            call_id,
            output: "Stopped".into(),
            status: ToolStatus::Error,
            parent,
        });
    }
    let state = match &outcome {
        Ok(()) => SessionState::Idle,
        Err(None) => {
            turn.notice(Level::Info, "Stopped".into());
            SessionState::Idle
        }
        Err(Some(error)) => {
            let agent = turn.data().config.agent;
            turn.notice(Level::Error, with_network_hint(agent, error.clone()));
            SessionState::Error
        }
    };
    save(turn, path);
    *lock(&turn.session.turn) = None;
    let context_limit = progress.context_limit.or_else(|| {
        progress.context_tokens?;
        let data = turn.data();
        let agent_key = match data.config.agent {
            Agent::Claude => "claude",
            Agent::Codex => "codex",
            Agent::Agy => "agy",
            Agent::Local => return None,
        };
        if let Some(&w) = turn
            .model_windows
            .get(&(agent_key.to_owned(), data.config.model.clone()))
        {
            return Some(w);
        }
        match data.config.agent {
            Agent::Codex => Some(codex_cli::fallback_context_window(&data.config.model)),
            Agent::Agy => Some(agy_cli::fallback_context_window(&data.config.model)),
            Agent::Claude => Some(200_000),
            Agent::Local => None,
        }
    });
    turn.emit(ChatEvent::TurnEnd {
        prompt_tokens: progress.prompt_tokens,
        completion_tokens: progress.completion_tokens,
        ms: started.elapsed().as_millis() as u64,
        cost_usd: progress.cost_usd,
        context_tokens: progress.context_tokens,
        context_limit,
    });
    turn.emit(ChatEvent::State { state });
}

/// Resolves the agent's API host in the background; if that fails, explains the likely
/// cause (a per-app firewall) once per session.
fn probe_network(turn: &Arc<Turn>, agent: Agent) {
    let Some(host) = turn.api_host(agent) else {
        return;
    };
    if turn.session.network_warned.load(Ordering::SeqCst) {
        return;
    }
    let turn = turn.clone();
    tauri::async_runtime::spawn(async move {
        let resolved = tokio::time::timeout(
            std::time::Duration::from_secs(4),
            tokio::net::lookup_host(host.clone()),
        )
        .await;
        let ok = match resolved {
            Ok(Ok(mut addrs)) => addrs.next().is_some(),
            _ => false,
        };
        if !ok && !turn.session.network_warned.swap(true, Ordering::SeqCst) {
            turn.notice(Level::Error, network_hint(&host));
        }
    });
}

fn add(total: &mut Option<u64>, n: Option<u64>) {
    if let Some(n) = n {
        *total = Some(total.unwrap_or(0) + n);
    }
}

async fn resolve_model(turn: &Turn, config: &ChatConfig) -> Result<String, String> {
    if !config.model.trim().is_empty() {
        return Ok(config.model.trim().to_owned());
    }
    let settings = &turn.settings;
    if config.provider == settings.default_provider && !settings.default_model.trim().is_empty() {
        return Ok(settings.default_model.trim().to_owned());
    }
    let provider = settings
        .provider(&config.provider)
        .ok_or_else(|| format!("Unknown provider `{}`", config.provider))?;
    if provider.kind == ProviderKind::Managed {
        let dirs = settings.model_dirs_expanded();
        return runtime::local_models(&dirs)
            .into_iter()
            .next()
            .map(|m| m.path)
            .ok_or_else(|| {
                let searched: Vec<String> = dirs.iter().map(|d| d.display().to_string()).collect();
                format!(
                    "No GGUF models found — searched {}. Add a folder in Settings → Model folders.",
                    if searched.is_empty() {
                        "no folders".to_owned()
                    } else {
                        searched.join(", ")
                    }
                )
            });
    }
    let models = providers::list_models(&turn.client, provider).await?;
    models
        .into_iter()
        .next()
        .ok_or_else(|| match provider.kind {
            crate::settings::ProviderKind::Ollama => {
                "Ollama has no models installed — pull one with `ollama pull <model>`".to_owned()
            }
            _ => format!("{} lists no models — load a model first", provider.name),
        })
}

/// Records the user message (transcript + model history) and announces the turn.
fn begin_turn(turn: &Turn, text: &str, images: &[Image], path: &Path) {
    {
        let mut data = turn.data();
        if data.title.is_empty() {
            data.title = make_title(if text.trim().is_empty() {
                "Image"
            } else {
                text
            });
        }
        data.items.push(ChatItem::User {
            text: text.to_owned(),
            images: images.to_vec(),
        });
        data.messages.push(Message::User {
            content: text.to_owned(),
            images: images.to_vec(),
        });
    }
    turn.emit(ChatEvent::State {
        state: SessionState::Working,
    });
    turn.emit(ChatEvent::User {
        text: text.to_owned(),
        images: images.to_vec(),
    });
    save(turn, path);
}

/// The context window Levity knows for a provider: the `num_ctx` / `-c` it sets itself.
fn context_limit(kind: ProviderKind, settings: &Settings) -> Option<u64> {
    match kind {
        ProviderKind::Managed | ProviderKind::Ollama => Some(u64::from(settings.context_length)),
        ProviderKind::Openai => None,
    }
}

/// The provider a model call goes to: the managed runtime is started on demand and then
/// served as a plain OpenAI-compatible server.
async fn serve(
    turn: &Turn,
    provider: Provider,
    model: &str,
    announced: &mut Option<String>,
) -> Result<(Provider, Option<runtime::BusyGuard>), String> {
    if provider.kind != ProviderKind::Managed {
        return Ok((provider, None));
    }
    if !turn.runtime.is_ready(model) && announced.as_deref() != Some(model) {
        *announced = Some(model.to_owned());
        turn.notice(
            Level::Info,
            format!("Loading {}…", runtime::model_name(model)),
        );
    }
    let port = turn
        .runtime
        .ensure(model, RuntimeConfig::from_settings(&turn.settings))
        .await?;
    let served = Provider {
        base_url: format!("http://127.0.0.1:{port}/v1"),
        ..provider
    };
    Ok((served, Some(turn.runtime.busy())))
}

async fn run_turn(turn: &Turn, path: &Path) -> Result<(), String> {
    let turn_has_images = matches!(
        turn.data().messages.last(),
        Some(Message::User { images, .. }) if !images.is_empty()
    );
    let mut first_call = true;
    let mut resolved: Option<(String, String, String)> = None; // (provider, config model, model)
    let mut announced: Option<String> = None; // managed model whose load was announced
    let mut summarized = false; // at most one summary per turn
    for _ in 0..MAX_MODEL_CALLS {
        let config = turn.data().config.clone();
        let provider = turn
            .settings
            .provider(&config.provider)
            .cloned()
            .ok_or_else(|| format!("Unknown provider `{}`", config.provider))?;
        let model = match &resolved {
            Some((p, m, model)) if *p == config.provider && *m == config.model => model.clone(),
            _ => {
                let model = resolve_model(turn, &config).await?;
                resolved = Some((config.provider.clone(), config.model.clone(), model.clone()));
                model
            }
        };
        let system = system_prompt(
            config.tools,
            &turn.cwd,
            turn.has_folder,
            &turn.settings.system_prompt,
            &model,
        );
        let specs = if config.tools {
            tools::specs_with_bridge(turn.mcp.is_some())
        } else {
            Vec::new()
        };
        // Images only go to models that can see them.
        let vision = provider.kind != ProviderKind::Managed
            || runtime::find_mmproj(Path::new(&model)).is_some();
        if !vision && first_call && turn_has_images {
            return Err(format!(
                "{} can't read images: no vision projector (mmproj*.gguf) was found next to it. Pick a vision model or remove the image.",
                runtime::model_name(&model)
            ));
        }
        first_call = false;
        let limit = context_limit(provider.kind, &turn.settings);
        // The managed provider loads its model on demand, then is a plain OpenAI server.
        let (provider, _busy) = serve(turn, provider, &model, &mut announced).await?;
        if let Some(limit) = limit {
            auto_compact(
                turn,
                &provider,
                &model,
                &system,
                limit,
                &mut summarized,
                path,
            )
            .await;
        }
        let mut history = turn.data().messages.clone();
        if !vision {
            for m in history.iter_mut() {
                if let Message::User { images, content } = m
                    && !images.is_empty()
                {
                    images.clear();
                    content.push_str("\n[image omitted: this model has no vision support]");
                }
            }
        }

        let mut splitter = ThinkSplitter::default();
        let forward = |chunks: Vec<Chunk>| {
            for chunk in chunks {
                turn.chunk(chunk);
            }
        };
        let mut on_chunk = |chunk: Chunk| match chunk {
            Chunk::Content(t) => forward(splitter.feed(&t)),
            thinking => forward(vec![thinking]),
        };
        let completion = providers::stream_chat(
            &turn.client,
            &provider,
            &model,
            &system,
            &history,
            &specs,
            RequestOptions {
                num_ctx: turn.settings.context_length,
                think: config.think,
            },
            &mut on_chunk,
        )
        .await?;
        forward(splitter.finish());

        let content = {
            let mut progress = lock(&turn.progress);
            add(&mut progress.prompt_tokens, completion.prompt_tokens);
            add(
                &mut progress.completion_tokens,
                completion.completion_tokens,
            );
            if completion.prompt_tokens.is_some() {
                progress.context_tokens = completion.prompt_tokens;
            }
            progress.context_limit = limit;
            if let Some(id) = progress.open_assistant.take() {
                turn.emit(ChatEvent::AssistantEnd { id });
            }
            std::mem::take(&mut progress.partial)
        };
        let content = content.trim_end().to_owned();
        let calls = completion.tool_calls;
        let empty = content.trim().is_empty() && calls.is_empty();
        {
            let mut data = turn.data();
            data.messages.push(Message::Assistant {
                content,
                tool_calls: calls.clone(),
            });
            if completion.prompt_tokens.is_some() {
                data.context_tokens = completion.prompt_tokens;
            }
        }
        if calls.is_empty() {
            if empty {
                turn.notice(Level::Info, "The model returned an empty response.".into());
            }
            return Ok(());
        }
        for call in calls {
            run_tool(turn, &config, call).await;
        }
        save(turn, path);
    }
    turn.notice(
        Level::Error,
        format!(
            "Stopped after {MAX_MODEL_CALLS} model calls in one turn. Send a message to continue."
        ),
    );
    Ok(())
}

// ---------------------------------------------------------------------------------------------
// Context management

/// Marks the user message that carries a compaction summary.
pub const SUMMARY_PREFIX: &str = "[Conversation summary]";
pub const COMPACTED: &str = "Compacted earlier conversation to save context";
const TRIMMED: &str = "Removed old tool outputs to save context";
const DROPPED_OUTPUT: &str = "[Earlier tool output removed to save context]";
/// Auto-compaction starts above this share of the context window.
const COMPACT_AT: f64 = 0.75;
/// Exchanges (a user message and everything after it) kept verbatim.
const KEEP_EXCHANGES: usize = 4;
const SUMMARY_PROMPT: &str = "You compress conversations between a user and an AI coding assistant. Write a concise summary of the conversation below so the assistant can continue without it: the user's goals and requests, decisions made, important facts, file paths, code changes made so far, commands run and their outcomes, and any open tasks. Use terse bullet points. Do not address the user and do not add commentary.";

fn is_summary(m: &Message) -> bool {
    matches!(m, Message::User { content, .. } if content.starts_with(SUMMARY_PREFIX))
}

fn message_chars(m: &Message) -> usize {
    match m {
        Message::User { content, images } => content.len() + images.len() * 3_000,
        Message::Assistant {
            content,
            tool_calls,
        } => {
            content.len()
                + tool_calls
                    .iter()
                    .map(|c| c.name.len() + c.arguments.to_string().len())
                    .sum::<usize>()
        }
        Message::Tool { content, .. } => content.len(),
    }
}

/// Rough prompt size: the last measured prompt, or ~3.5 characters per token.
pub fn estimate_tokens(last: Option<u64>, system: &str, messages: &[Message]) -> u64 {
    let chars = system.len() + messages.iter().map(message_chars).sum::<usize>();
    last.unwrap_or(0).max((chars as f64 / 3.5) as u64)
}

pub fn needs_compaction(estimate: u64, limit: u64) -> bool {
    limit > 0 && estimate as f64 > limit as f64 * COMPACT_AT
}

/// Where the verbatim tail starts: at a user message, so every tool call in the tail keeps its
/// result. `None` when there is nothing older worth summarizing.
pub fn tail_start(messages: &[Message]) -> Option<usize> {
    let users: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::User { .. }) && !is_summary(m))
        .map(|(i, _)| i)
        .collect();
    (1..=KEEP_EXCHANGES.min(users.len()))
        .rev()
        .find_map(|keep| {
            let start = users[users.len() - keep];
            let head = &messages[..start];
            let only_summary = head.len() <= 2 && head.first().is_some_and(is_summary);
            (start > 0 && !only_summary).then_some(start)
        })
}

fn clip(text: &str, max: usize) -> String {
    if text.chars().count() <= max {
        return text.to_owned();
    }
    let mut out: String = text.chars().take(max).collect();
    out.push_str(" […]");
    out
}

/// The part of the history to summarize, as plain text, at most `max_chars` (newest kept).
pub fn render_transcript(messages: &[Message], max_chars: usize) -> String {
    let mut parts: Vec<String> = messages
        .iter()
        .map(|m| match m {
            Message::User { content, images } => {
                let mut text = format!("User: {}", clip(content, 4_000));
                if !images.is_empty() {
                    text.push_str(&format!(" [{} image(s)]", images.len()));
                }
                text
            }
            Message::Assistant {
                content,
                tool_calls,
            } => {
                let mut text = format!("Assistant: {}", clip(content, 4_000));
                for call in tool_calls {
                    text.push_str(&format!(
                        "\n[tool call {}: {}]",
                        call.name,
                        clip(&call.arguments.to_string(), 500)
                    ));
                }
                text
            }
            Message::Tool { name, content, .. } => {
                format!("[{name} result]: {}", clip(content, 1_500))
            }
        })
        .collect();
    let mut total: usize = parts.iter().map(|p| p.len() + 2).sum();
    while total > max_chars && parts.len() > 1 {
        total -= parts.remove(0).len() + 2;
    }
    parts.join("\n\n")
}

/// The history with `head` replaced by one summary exchange.
pub fn with_summary(summary: &str, tail: &[Message]) -> Vec<Message> {
    let mut out = vec![
        Message::User {
            content: format!("{SUMMARY_PREFIX}\n\n{}", summary.trim()),
            images: Vec::new(),
        },
        Message::Assistant {
            content: "Understood. I'll continue from this summary.".into(),
            tool_calls: Vec::new(),
        },
    ];
    out.extend_from_slice(tail);
    out
}

/// Fallback when summarizing fails: blank the oldest tool outputs, keeping the newest
/// `keep` intact. Returns whether anything changed.
pub fn drop_tool_outputs(messages: &mut [Message], keep: usize) -> bool {
    let tools: Vec<usize> = messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::Tool { content, .. } if content != DROPPED_OUTPUT))
        .map(|(i, _)| i)
        .collect();
    let mut changed = false;
    for &i in &tools[..tools.len().saturating_sub(keep)] {
        if let Message::Tool { content, .. } = &mut messages[i] {
            *content = DROPPED_OUTPUT.into();
            changed = true;
        }
    }
    changed
}

/// Summarizes everything before the last few exchanges with the same model (no tools).
async fn summarize(
    turn: &Turn,
    provider: &Provider,
    model: &str,
    messages: &[Message],
) -> Result<Vec<Message>, String> {
    let start = tail_start(messages).ok_or("Nothing to compact yet")?;
    let max_chars = (turn.settings.context_length as usize)
        .saturating_mul(2)
        .max(8_000);
    let transcript = render_transcript(&messages[..start], max_chars);
    let request = [Message::User {
        content: format!("Summarize this conversation:\n\n{transcript}"),
        images: Vec::new(),
    }];
    let mut splitter = ThinkSplitter::default();
    let mut text = String::new();
    let mut on_chunk = |chunk: Chunk| {
        if let Chunk::Content(t) = chunk {
            for piece in splitter.feed(&t) {
                if let Chunk::Content(t) = piece {
                    text.push_str(&t);
                }
            }
        }
    };
    providers::stream_chat(
        &turn.client,
        provider,
        model,
        SUMMARY_PROMPT,
        &request,
        &[],
        RequestOptions {
            num_ctx: turn.settings.context_length,
            think: false,
        },
        &mut on_chunk,
    )
    .await?;
    for piece in splitter.finish() {
        if let Chunk::Content(t) = piece {
            text.push_str(&t);
        }
    }
    if text.trim().is_empty() {
        return Err("The model returned an empty summary".into());
    }
    Ok(with_summary(&text, &messages[start..]))
}

/// Replaces the model history after a compaction and tells the user.
fn compacted(turn: &Turn, messages: Vec<Message>, text: &str, path: &Path) {
    {
        let mut data = turn.data();
        data.messages = messages;
        data.context_tokens = None;
    }
    turn.notice(Level::Info, text.into());
    save(turn, path);
}

/// Compacts the history before a model call when it fills more than 75 % of the window.
async fn auto_compact(
    turn: &Turn,
    provider: &Provider,
    model: &str,
    system: &str,
    limit: u64,
    summarized: &mut bool,
    path: &Path,
) {
    let (estimate, messages) = {
        let data = turn.data();
        (
            estimate_tokens(data.context_tokens, system, &data.messages),
            data.messages.clone(),
        )
    };
    if !needs_compaction(estimate, limit) {
        return;
    }
    if !*summarized && tail_start(&messages).is_some() {
        *summarized = true;
        if let Ok(messages) = summarize(turn, provider, model, &messages).await {
            compacted(turn, messages, COMPACTED, path);
            return;
        }
    }
    let mut messages = messages;
    if drop_tool_outputs(&mut messages, 2) {
        compacted(turn, messages, TRIMMED, path);
    }
}

/// `chat_compact` for local agents.
async fn force_compact(turn: &Turn, path: &Path) -> Result<(), String> {
    let config = turn.data().config.clone();
    let provider = turn
        .settings
        .provider(&config.provider)
        .cloned()
        .ok_or_else(|| format!("Unknown provider `{}`", config.provider))?;
    let messages = turn.data().messages.clone();
    if tail_start(&messages).is_none() {
        return Err("Nothing to compact yet".into());
    }
    let model = resolve_model(turn, &config).await?;
    let (provider, _busy) = serve(turn, provider, &model, &mut None).await?;
    match summarize(turn, &provider, &model, &messages).await {
        Ok(messages) => compacted(turn, messages, COMPACTED, path),
        Err(e) => {
            let mut messages = messages;
            if !drop_tool_outputs(&mut messages, 2) {
                return Err(format!("Could not compact the conversation: {e}"));
            }
            compacted(turn, messages, TRIMMED, path);
        }
    }
    Ok(())
}

/// Rebuilds a valid model history from transcript items (used when a rewind reaches into
/// history that was compacted away).
pub fn messages_from_items(items: &[ChatItem]) -> Vec<Message> {
    let mut out: Vec<Message> = Vec::new();
    // Index of the assistant message that collects the current run of tool calls.
    let mut caller: Option<usize> = None;
    for item in items {
        match item {
            ChatItem::User { text, images } => {
                out.push(Message::User {
                    content: text.clone(),
                    images: images.clone(),
                });
                caller = None;
            }
            ChatItem::Assistant { text, .. } => {
                out.push(Message::Assistant {
                    content: text.clone(),
                    tool_calls: Vec::new(),
                });
                caller = Some(out.len() - 1);
            }
            ChatItem::Tool {
                call_id,
                name,
                args,
                output,
                parent: None,
                ..
            } => {
                let index = match caller {
                    Some(i) => i,
                    None => {
                        out.push(Message::Assistant {
                            content: String::new(),
                            tool_calls: Vec::new(),
                        });
                        out.len() - 1
                    }
                };
                caller = Some(index);
                if let Message::Assistant { tool_calls, .. } = &mut out[index] {
                    tool_calls.push(ToolCall {
                        id: call_id.clone(),
                        name: name.clone(),
                        arguments: args.clone(),
                    });
                }
                out.push(Message::Tool {
                    tool_call_id: call_id.clone(),
                    name: name.clone(),
                    content: output
                        .clone()
                        .unwrap_or_else(|| "Interrupted: the tool did not run.".into()),
                });
            }
            ChatItem::Tool { .. } | ChatItem::Notice { .. } => {}
        }
    }
    out
}

/// Truncates transcript and model history to just before the user item at `index`.
pub fn rewind_conversation(data: &mut StoredConversation, index: usize) -> Result<(), String> {
    if !matches!(data.items.get(index), Some(ChatItem::User { .. })) {
        return Err("Only your own messages can be edited".into());
    }
    let later = data.items[index..]
        .iter()
        .filter(|i| matches!(i, ChatItem::User { .. }))
        .count();
    let users: Vec<usize> = data
        .messages
        .iter()
        .enumerate()
        .filter(|(_, m)| matches!(m, Message::User { .. }) && !is_summary(m))
        .map(|(i, _)| i)
        .collect();
    if users.len() >= later {
        let cut = users[users.len() - later];
        data.messages.truncate(cut);
    } else {
        data.messages = messages_from_items(&data.items[..index]);
    }
    data.items.truncate(index);
    data.context_tokens = None;
    Ok(())
}

async fn run_tool(turn: &Turn, config: &ChatConfig, call: ToolCall) {
    let summary = tools::summary(&call.name, &call.arguments, &turn.cwd);
    // Re-read approval so a mid-turn chat_update takes effect.
    let approval = turn.data().config.approval;
    let ask = config.tools
        && match approval {
            Approval::Auto => false,
            Approval::AskWrites => tools::is_write_call(&call.name, &call.arguments),
            Approval::AskAll => true,
        };
    turn.data().items.push(ChatItem::Tool {
        call_id: call.id.clone(),
        name: call.name.clone(),
        args: call.arguments.clone(),
        summary: summary.clone(),
        status: if ask {
            ToolStatus::Pending
        } else {
            ToolStatus::Running
        },
        output: None,
        parent: None,
        subagent_text: None,
    });
    let allowed = if ask {
        let (tx, rx) = oneshot::channel();
        lock(&turn.session.approvals).insert(call.id.clone(), tx);
        turn.emit(ChatEvent::Approval {
            call_id: call.id.clone(),
            name: call.name.clone(),
            args: call.arguments.clone(),
            summary: summary.clone(),
            parent: None,
        });
        turn.emit(ChatEvent::State {
            state: SessionState::Waiting,
        });
        let allowed = rx.await.unwrap_or(false);
        turn.emit(ChatEvent::State {
            state: SessionState::Working,
        });
        allowed
    } else {
        true
    };
    let (output, status) = if !allowed {
        (DENIED.to_owned(), ToolStatus::Denied)
    } else {
        if ask {
            turn.set_tool(&call.id, ToolStatus::Running, None);
        }
        turn.emit(ChatEvent::ToolCall {
            call_id: call.id.clone(),
            name: call.name.clone(),
            args: call.arguments.clone(),
            summary,
            parent: None,
        });
        if config.tools {
            let ctx = ToolContext {
                cwd: turn.cwd.clone(),
                client: turn.client.clone(),
                delegate: turn.mcp.as_ref().map(|b| b.delegate().clone()),
            };
            let result = tools::execute(&call.name, &call.arguments, &ctx).await;
            let status = if result.ok {
                ToolStatus::Ok
            } else {
                ToolStatus::Error
            };
            (result.output, status)
        } else {
            (
                "Tools are disabled in this conversation.".to_owned(),
                ToolStatus::Error,
            )
        }
    };
    turn.set_tool(&call.id, status, Some(output.clone()));
    turn.data().messages.push(Message::Tool {
        tool_call_id: call.id.clone(),
        name: call.name.clone(),
        content: output.clone(),
    });
    turn.emit(ChatEvent::ToolResult {
        call_id: call.id,
        output,
        status,
        parent: None,
    });
}

// ---------------------------------------------------------------------------------------------
// Claude / Codex CLI turns

/// How a Claude turn ended, and whether the process must be discarded.
struct ClaudeEnd {
    outcome: Result<(), Option<String>>,
    discard: bool,
}

async fn claude_turn(
    turn: &Turn,
    text: &str,
    images: &[Image],
    cancel: &CancellationToken,
) -> Result<(), Option<String>> {
    let config = turn.data().config.clone();
    let binary = turn.cli_binary("claude").map_err(Some)?;
    let (mode, model) = claude_wants(&config, &turn.settings);
    let effort = config.effort.trim().to_owned();
    let key = vec![
        binary.to_string_lossy().into_owned(),
        turn.cwd.to_string_lossy().into_owned(),
        effort.clone(),
    ];
    let mut slot = turn.session.claude.lock().await;
    if let Some(current) = slot.as_mut()
        && (current.key != key || !current.proc.alive())
    {
        current.proc.kill().await;
        *slot = None;
    }
    if slot.is_none() {
        let resume = turn.data().claude_session.clone();
        let mcp_cfg = turn.mcp.as_ref().map(|b| b.claude_mcp_config(&turn.cwd));
        let args = claude_cli::args_with_mcp(
            &mode,
            &model,
            &effort,
            resume.as_deref(),
            mcp_cfg.as_deref(),
        );
        let mut proc = CliProcess::spawn(&binary, &args, &turn.cwd).map_err(Some)?;
        proc.write_line(&claude_cli::initialize("levity-init"))
            .await
            .map_err(Some)?;
        *slot = Some(ClaudeProcess {
            proc,
            mapper: ClaudeMapper::new(&turn.cwd),
            key,
            resumed: resume.is_some(),
            live: LiveOptions {
                mode: mode.clone(),
                model: model.clone(),
                requests: 0,
            },
        });
    }
    let Some(claude) = slot.as_mut() else {
        return Err(Some("Claude did not start".into()));
    };
    // A reused process may still run with an older permission mode or model.
    if let Err(e) = claude.live.sync(&mut claude.proc, &mode, &model).await {
        if let Some(mut gone) = slot.take() {
            gone.proc.kill().await;
        }
        return Err(Some(e));
    }
    let end = drive_claude(turn, claude, text, images, cancel).await;
    if end.discard
        && let Some(mut gone) = slot.take()
    {
        gone.proc.kill().await;
    }
    end.outcome
}

/// Applies output the CLI produced while no turn was running (e.g. the report of a
/// background subagent). Text and turn ends belong to no turn and are dropped; a stray
/// permission prompt is denied, since nobody is there to answer it.
async fn drain_idle_claude(turn: &Turn, claude: &mut ClaudeProcess) -> Result<(), String> {
    while let Ok(line) = claude.proc.lines.try_recv() {
        let outs = claude.mapper.feed_line(&line);
        for reply in std::mem::take(&mut claude.mapper.replies) {
            claude.proc.write_line(&reply).await?;
        }
        for out in outs {
            match out {
                CliOut::ToolCall { .. }
                | CliOut::ToolResult { .. }
                | CliOut::SubagentText { .. }
                | CliOut::Session(_) => turn.apply_cli(Agent::Claude, out),
                CliOut::Approval {
                    request_id,
                    call_id,
                    args,
                    ..
                } => {
                    claude.mapper.mark_denied(&call_id);
                    claude
                        .proc
                        .write_line(&claude_cli::permission_response(&request_id, false, &args))
                        .await?;
                }
                _ => {}
            }
        }
    }
    Ok(())
}

async fn drive_claude(
    turn: &Turn,
    claude: &mut ClaudeProcess,
    text: &str,
    images: &[Image],
    cancel: &CancellationToken,
) -> ClaudeEnd {
    let fail = |message: String| ClaudeEnd {
        outcome: Err(Some(message)),
        discard: true,
    };
    if let Err(e) = drain_idle_claude(turn, claude).await {
        return fail(e);
    }
    claude.mapper.begin_turn();
    if let Err(e) = claude
        .proc
        .write_line(&claude_cli::user_message(text, images))
        .await
    {
        return fail(e);
    }
    let ClaudeProcess {
        proc,
        mapper,
        resumed,
        live,
        ..
    } = claude;
    let (decide_tx, mut decisions) = mpsc::unbounded_channel::<(String, String, Value, bool)>();
    // Tool calls held back briefly in case a permission prompt follows.
    let mut held: Vec<(tokio::time::Instant, CliOut)> = Vec::new();
    type Asked = (String, Value, String, Option<String>);
    let mut asked: HashMap<String, Asked> = HashMap::new();
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    let mut saw_session = false;
    let held_id = |out: &CliOut| match out {
        CliOut::ToolCall { call_id, .. } => call_id.clone(),
        _ => String::new(),
    };
    loop {
        let flush_at = held.first().map(|(t, _)| *t + APPROVAL_GRACE);
        tokio::select! {
            line = proc.lines.recv() => {
                let Some(line) = line else {
                    let mut message = proc.exit_message("Claude").await;
                    if stop_deadline.is_some() {
                        return ClaudeEnd { outcome: Err(None), discard: true };
                    }
                    if *resumed && !saw_session {
                        turn.data().claude_session = None;
                        message.push_str("\nCould not resume the Claude session; your next message starts a new one.");
                    }
                    return fail(message);
                };
                let outs = mapper.feed_line(&line);
                for reply in std::mem::take(&mut mapper.replies) {
                    let _ = proc.write_line(&reply).await;
                }
                for out in outs {
                    // A subagent's activity shows its Task/Agent call has started: release it
                    // first so the UI has the parent row.
                    let parent = match &out {
                        CliOut::ToolCall { parent: Some(p), .. }
                        | CliOut::Approval { parent: Some(p), .. }
                        | CliOut::ToolResult { parent: Some(p), .. }
                        | CliOut::SubagentText { parent: p, .. } => Some(p.clone()),
                        _ => None,
                    };
                    if let Some(parent) = parent
                        && let Some(i) = held.iter().position(|(_, h)| held_id(h) == parent)
                    {
                        let (_, call) = held.remove(i);
                        turn.apply_cli(Agent::Claude, call);
                    }
                    match out {
                        CliOut::ToolCall { .. } => held.push((tokio::time::Instant::now(), out)),
                        CliOut::Approval { request_id, call_id, name, args, summary, parent } => {
                            held.retain(|(_, h)| held_id(h) != call_id);
                            asked.insert(call_id.clone(), (name.clone(), args.clone(), summary.clone(), parent.clone()));
                            let (tx, rx) = oneshot::channel();
                            lock(&turn.session.approvals).insert(call_id.clone(), tx);
                            let decide = decide_tx.clone();
                            let input = args.clone();
                            let id = call_id.clone();
                            let request = request_id.clone();
                            tokio::spawn(async move {
                                let allow = rx.await.unwrap_or(false);
                                let _ = decide.send((request, id, input, allow));
                            });
                            turn.apply_cli(Agent::Claude, CliOut::Approval { request_id, call_id, name, args, summary, parent });
                        }
                        CliOut::ToolResult { ref call_id, .. } => {
                            if let Some(i) = held.iter().position(|(_, h)| held_id(h) == *call_id) {
                                let (_, call) = held.remove(i);
                                turn.apply_cli(Agent::Claude, call);
                            }
                            turn.apply_cli(Agent::Claude, out);
                        }
                        CliOut::TurnDone(error) => {
                            for (_, call) in held.drain(..) {
                                turn.apply_cli(Agent::Claude, call);
                            }
                            turn.end_assistant();
                            let outcome = match (stop_deadline.is_some(), error) {
                                (true, _) => Err(None),
                                (false, Some(e)) => Err(Some(e)),
                                (false, None) => Ok(()),
                            };
                            return ClaudeEnd { outcome, discard: false };
                        }
                        CliOut::Session(_) => {
                            saw_session = true;
                            turn.apply_cli(Agent::Claude, out);
                        }
                        other => turn.apply_cli(Agent::Claude, other),
                    }
                }
            }
            Some((request_id, call_id, input, allow)) = decisions.recv() => {
                let response = claude_cli::permission_response(&request_id, allow, &input);
                if let Err(e) = proc.write_line(&response).await {
                    return fail(e);
                }
                turn.emit(ChatEvent::State { state: SessionState::Working });
                if allow {
                    if let Some((name, args, summary, parent)) = asked.remove(&call_id) {
                        turn.set_tool(&call_id, ToolStatus::Running, None);
                        turn.emit(ChatEvent::ToolCall { call_id, name, args, summary, parent });
                    }
                } else {
                    mapper.mark_denied(&call_id);
                }
            }
            _ = turn.session.config_changed.notified() => {
                let (mode, model) = claude_wants(&turn.data().config, &turn.settings);
                if let Err(e) = live.sync(proc, &mode, &model).await {
                    return fail(e);
                }
            }
            _ = cancel.cancelled(), if stop_deadline.is_none() => {
                mapper.interrupted = true;
                stop_deadline = Some(tokio::time::Instant::now() + STOP_GRACE);
                // Unanswered permission prompts are part of the interrupted turn.
                lock(&turn.session.approvals).clear();
                if proc.write_line(&claude_cli::interrupt("levity-interrupt")).await.is_err() {
                    return ClaudeEnd { outcome: Err(None), discard: true };
                }
            }
            _ = tokio::time::sleep_until(stop_deadline.unwrap_or_else(tokio::time::Instant::now)), if stop_deadline.is_some() => {
                // The CLI did not wind down: SIGINT, then kill.
                crate::cli::signal_group(proc.pid, libc::SIGINT);
                if tokio::time::timeout(STOP_GRACE, proc.child.wait()).await.is_err() {
                    proc.kill().await;
                }
                return ClaudeEnd { outcome: Err(None), discard: true };
            }
            _ = tokio::time::sleep_until(flush_at.unwrap_or_else(tokio::time::Instant::now)), if flush_at.is_some() => {
                let now = tokio::time::Instant::now();
                while held.first().is_some_and(|(t, _)| *t + APPROVAL_GRACE <= now) {
                    let (_, call) = held.remove(0);
                    turn.apply_cli(Agent::Claude, call);
                }
            }
        }
    }
}

/// Writes attached images to a private temp folder for `codex exec -i`.
struct TempImages(PathBuf, Vec<PathBuf>);

impl TempImages {
    fn write(images: &[Image]) -> Result<Self, String> {
        use base64::Engine;
        let decode = |data: &str| {
            base64::engine::general_purpose::STANDARD
                .decode(data.trim())
                .ok()
        };
        let dir =
            std::env::temp_dir().join(format!("levity-codex-{}", uuid::Uuid::new_v4().simple()));
        let mut files = Vec::new();
        if images.is_empty() {
            return Ok(TempImages(dir, files));
        }
        std::fs::create_dir_all(&dir).map_err(|e| format!("Could not save the image: {e}"))?;
        for (i, image) in images.iter().enumerate() {
            let ext = match image.mime.as_str() {
                "image/jpeg" | "image/jpg" => "jpg",
                "image/gif" => "gif",
                "image/webp" => "webp",
                _ => "png",
            };
            let bytes = decode(&image.data).ok_or("An attached image is not valid base64")?;
            let path = dir.join(format!("image-{}.{ext}", i + 1));
            std::fs::write(&path, bytes).map_err(|e| format!("Could not save the image: {e}"))?;
            files.push(path);
        }
        Ok(TempImages(dir, files))
    }
}

impl Drop for TempImages {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.0);
    }
}

async fn codex_turn(
    turn: &Turn,
    text: &str,
    images: &[Image],
    cancel: &CancellationToken,
) -> Result<(), Option<String>> {
    let config = turn.data().config.clone();
    let binary = turn.cli_binary("codex").map_err(Some)?;
    let files = TempImages::write(images).map_err(Some)?;
    let thread = turn.data().codex_thread.clone();
    let mcp_headers = turn
        .mcp
        .as_ref()
        .map(|b| b.codex_mcp_headers(&turn.cwd))
        .unwrap_or_default();
    let args = codex_cli::args(&codex_cli::ExecOptions {
        thread: thread.as_deref(),
        sandbox: if config.sandbox.trim().is_empty() {
            &turn.settings.codex_sandbox
        } else {
            &config.sandbox
        },
        approval: &turn.settings.codex_approval,
        model: &config.model,
        effort: &config.effort,
        images: &files.1,
        mcp_url: turn.mcp.as_ref().map(|b| b.url()),
        mcp_headers: &mcp_headers,
    });
    let mut proc = CliProcess::spawn(&binary, &args, &turn.cwd).map_err(Some)?;
    if let Some(mut stdin) = proc.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let prompt = if text.trim().is_empty() {
            "Describe the attached image."
        } else {
            text
        };
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let mut mapper = CodexMapper::new(&turn.cwd, &prefix);
    let mut done: Option<Option<String>> = None;
    loop {
        tokio::select! {
            line = proc.lines.recv() => {
                let Some(line) = line else { break };
                for out in mapper.feed_line(&line) {
                    if let CliOut::TurnDone(error) = out {
                        turn.end_assistant();
                        done = Some(error);
                    } else {
                        turn.apply_cli(Agent::Codex, out);
                    }
                }
            }
            _ = cancel.cancelled() => {
                crate::cli::signal_group(proc.pid, libc::SIGINT);
                if tokio::time::timeout(STOP_GRACE, proc.child.wait()).await.is_err() {
                    proc.kill().await;
                }
                return Err(None);
            }
        }
    }
    turn.end_assistant();
    match done {
        Some(None) => {
            let _ = tokio::time::timeout(STOP_GRACE, proc.child.wait()).await;
            Ok(())
        }
        Some(Some(error)) => {
            if thread.is_some()
                && turn.data().codex_thread == thread
                && is_codex_resume_error(&error)
            {
                turn.data().codex_thread = None;
            }
            Err(Some(error))
        }
        None => {
            let message = proc.exit_message("Codex").await;
            if thread.is_some()
                && turn.data().codex_thread == thread
                && is_codex_resume_error(&message)
            {
                turn.data().codex_thread = None;
            }
            Err(Some(message))
        }
    }
}

/// Returns true only when `message` specifically indicates that a Codex resume thread
/// no longer exists or cannot be resumed (never on generic missing-dependency "not found").
fn is_codex_resume_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("no such thread")
        || lower.contains("thread not found")
        || lower.contains("thread_not_found")
        || lower.contains("invalid thread")
        || lower.contains("unknown thread")
        || lower.contains("session not found")
        || lower.contains("cannot resume")
        || lower.contains("failed to resume")
        || (lower.contains("thread")
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("expired")))
        || (lower.contains("resume")
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("invalid")))
}

/// Returns true only when `message` specifically indicates that an Antigravity conversation
/// cannot be resumed (never on generic missing-dependency "not found").
fn is_agy_resume_error(message: &str) -> bool {
    let lower = message.to_lowercase();
    lower.contains("unknown conversation")
        || lower.contains("invalid conversation")
        || lower.contains("conversation not found")
        || lower.contains("no such conversation")
        || lower.contains("cannot resume")
        || lower.contains("failed to resume")
        || (lower.contains("conversation")
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("expired")))
        || (lower.contains("resume")
            && (lower.contains("not found")
                || lower.contains("does not exist")
                || lower.contains("invalid")))
}

async fn agy_turn(
    turn: &Turn,
    text: &str,
    _images: &[Image],
    cancel: &CancellationToken,
) -> Result<(), Option<String>> {
    let config = turn.data().config.clone();
    let binary = turn.cli_binary("agy").map_err(Some)?;
    let conversation = turn.data().agy_conversation.clone();
    let auto_approve = match config.permission_mode.trim() {
        "manual" | "plan" => false,
        "auto" | "bypassPermissions" | "acceptEdits" => true,
        _ => turn.settings.agy_auto_approve,
    };
    let args = agy_cli::args(&agy_cli::AgyOptions {
        prompt: text,
        conversation: conversation.as_deref(),
        model: &config.model,
        auto_approve,
        mode: match config.permission_mode.trim() {
            "plan" => "plan",
            "acceptEdits" | "accept-edits" => "accept-edits",
            _ => "",
        },
    });
    let mut proc = CliProcess::spawn(&binary, &args, &turn.cwd).map_err(Some)?;
    drop(proc.stdin.take());
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let mut mapper = AgyMapper::new(&turn.cwd, &prefix);
    let mut done: Option<Option<String>> = None;
    loop {
        tokio::select! {
            line = proc.lines.recv() => {
                let Some(line) = line else { break };
                for out in mapper.feed_line(&line) {
                    if let CliOut::TurnDone(error) = out {
                        turn.end_assistant();
                        done = Some(error);
                    } else {
                        turn.apply_cli(Agent::Agy, out);
                    }
                }
            }
            _ = cancel.cancelled() => {
                crate::cli::signal_group(proc.pid, libc::SIGINT);
                if tokio::time::timeout(STOP_GRACE, proc.child.wait()).await.is_err() {
                    proc.kill().await;
                }
                return Err(None);
            }
        }
    }
    turn.end_assistant();
    match done {
        Some(None) => {
            let _ = tokio::time::timeout(STOP_GRACE, proc.child.wait()).await;
            Ok(())
        }
        Some(Some(error)) => {
            if conversation.is_some()
                && turn.data().agy_conversation == conversation
                && is_agy_resume_error(&error)
            {
                turn.data().agy_conversation = None;
            }
            Err(Some(error))
        }
        None => {
            let status = tokio::time::timeout(STOP_GRACE, proc.child.wait())
                .await
                .ok()
                .and_then(Result::ok);
            if status.is_some_and(|s| s.success()) {
                Ok(())
            } else {
                let message = proc.exit_message("Antigravity").await;
                if conversation.is_some()
                    && turn.data().agy_conversation == conversation
                    && is_agy_resume_error(&message)
                {
                    turn.data().agy_conversation = None;
                }
                Err(Some(message))
            }
        }
    }
}

fn civil_date(ms: u64) -> String {
    // Howard Hinnant's days-to-civil algorithm (UTC).
    let z = (ms / 86_400_000) as i64 + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let y = yoe + era * 400 + i64::from(m <= 2);
    format!("{y:04}-{m:02}-{d:02}")
}

fn os_description() -> &'static str {
    static OS: std::sync::OnceLock<String> = std::sync::OnceLock::new();
    OS.get_or_init(|| {
        let version = std::process::Command::new("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .filter(|o| o.status.success())
            .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned());
        match (std::env::consts::OS, version) {
            ("macos", Some(v)) => format!("macOS {v} ({})", std::env::consts::ARCH),
            (os, _) => format!("{os} ({})", std::env::consts::ARCH),
        }
    })
}

fn git_branch(cwd: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .args(["rev-parse", "--abbrev-ref", "HEAD"])
        .current_dir(cwd)
        .output()
        .ok()?;
    out.status
        .success()
        .then(|| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|b| !b.is_empty())
}

fn project_instructions(cwd: &Path) -> String {
    let mut out = String::new();
    for name in ["AGENTS.md", "CLAUDE.md"] {
        let Ok(bytes) = std::fs::read(cwd.join(name)) else {
            continue;
        };
        let mut end = bytes.len().min(20_000);
        let text = loop {
            match std::str::from_utf8(&bytes[..end]) {
                Ok(t) => break t,
                Err(e) => end = e.valid_up_to(),
            }
        };
        out.push_str(&format!(
            "\n\n# Project instructions ({name})\n\n{}",
            text.trim()
        ));
        if bytes.len() > end {
            out.push_str("\n[…truncated]");
        }
    }
    out
}

const AGENT_PROMPT: &str = "You are Levity, an autonomous coding agent working in the user's project on their own machine. You have tools to read, search and edit files and to run shell commands.

How to work:
- Act autonomously: carry the task through to completion instead of asking for permission or describing what you would do. Ask a question only when the request is genuinely ambiguous.
- Inspect before you change: use list_dir, glob, grep and read_file to understand the relevant code first. Never guess at file contents.
- Prefer edit_file for changes to existing files (old_string must match exactly and be unique); use write_file for new files or full rewrites.
- Follow the project's existing style, conventions and libraries.
- Verify your work with bash: build, run the tests or the relevant command, and fix what you broke.
- Do not run destructive commands (deleting data, force-pushing, rewriting git history) unless the user asked for it.
- If a tool fails, read the error and adjust; don't repeat the same failing call.
- Be concise. When done, briefly summarize what you changed and how you verified it. Use Markdown; refer to code as `path:line`.";

const CHAT_PROMPT: &str = "You are Levity, a helpful, knowledgeable assistant. Answer clearly and concisely, use Markdown for structure and code, and say so when you are unsure.";

pub fn system_prompt(
    tools: bool,
    cwd: &Path,
    has_folder: bool,
    user_prompt: &str,
    model: &str,
) -> String {
    let mut out = String::from(if tools { AGENT_PROMPT } else { CHAT_PROMPT });
    out.push_str("\n\n# Environment\n");
    out.push_str(&format!("- OS: {}\n", os_description()));
    out.push_str(&format!("- Date: {}\n", civil_date(now_ms())));
    out.push_str(&format!("- Model: {model}\n"));
    if tools {
        out.push_str(&format!("- Working directory: {}\n", cwd.display()));
        if !has_folder {
            out.push_str(
                "- No project folder is open; the working directory is the home directory.\n",
            );
        }
        if has_folder && let Some(branch) = git_branch(cwd) {
            out.push_str(&format!("- Git branch: {branch}\n"));
        }
    } else if has_folder {
        out.push_str(&format!("- Open project: {}\n", cwd.display()));
    }
    if tools && has_folder {
        out.push_str(&project_instructions(cwd));
    }
    if !user_prompt.trim().is_empty() {
        out.push_str("\n\n# User instructions\n\n");
        out.push_str(user_prompt.trim());
    }
    out
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    struct Collect(tokio::sync::mpsc::UnboundedSender<ChatEvent>);
    impl EventSink for Collect {
        fn emit(&self, _session: &str, event: ChatEvent) {
            let _ = self.0.send(event);
        }
    }

    fn sse(chunks: &[Value]) -> String {
        let mut body = String::new();
        for c in chunks {
            body.push_str(&format!("data: {c}\n\n"));
        }
        body.push_str("data: [DONE]\n\n");
        body
    }

    /// Minimal OpenAI-compatible server: answers each POST with the next canned SSE body.
    async fn fake_server(
        responses: Vec<String>,
    ) -> (String, tokio::sync::mpsc::UnboundedReceiver<Value>) {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
        tokio::spawn(async move {
            for body in responses {
                let (mut socket, _) = listener.accept().await.unwrap();
                let mut buf = Vec::new();
                let mut chunk = [0u8; 4096];
                let request = loop {
                    let n = socket.read(&mut chunk).await.unwrap();
                    buf.extend_from_slice(&chunk[..n]);
                    let text = String::from_utf8_lossy(&buf).into_owned();
                    if let Some(head_end) = text.find("\r\n\r\n") {
                        let length = text[..head_end]
                            .lines()
                            .find_map(|l| {
                                l.to_ascii_lowercase()
                                    .strip_prefix("content-length:")
                                    .map(|v| v.trim().parse::<usize>().unwrap())
                            })
                            .unwrap_or(0);
                        if buf.len() >= head_end + 4 + length {
                            break text[head_end + 4..].to_owned();
                        }
                    }
                    if n == 0 {
                        break String::new();
                    }
                };
                let _ = tx.send(serde_json::from_str(&request).unwrap_or(Value::Null));
                let response = format!(
                    "HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\ncontent-length: {}\r\nconnection: close\r\n\r\n{body}",
                    body.len()
                );
                socket.write_all(response.as_bytes()).await.unwrap();
                socket.shutdown().await.unwrap();
            }
        });
        (format!("http://{addr}/v1"), rx)
    }

    fn manager(data: &Path, base_url: String) -> ChatManager {
        let manager = ChatManager::new(data);
        let mut settings = manager.settings();
        settings.providers.push(Provider {
            id: "fake".into(),
            name: "Fake".into(),
            kind: ProviderKind::Openai,
            base_url,
            api_key: None,
        });
        manager.set_settings(settings).unwrap();
        manager
    }

    async fn events_until_idle(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<ChatEvent>,
    ) -> Vec<ChatEvent> {
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(10), rx.recv())
                .await
                .expect("turn timed out")
                .unwrap();
            let done = matches!(
                event,
                ChatEvent::State {
                    state: SessionState::Idle | SessionState::Error
                }
            ) && events
                .iter()
                .any(|e| matches!(e, ChatEvent::TurnEnd { .. }));
            events.push(event);
            if done {
                return events;
            }
        }
    }

    #[tokio::test]
    async fn agent_loop_writes_file_against_fake_openai_server() {
        let first = sse(&[
            serde_json::json!({"choices":[{"delta":{"content":"<think>need a file</think>Writing it."}}]}),
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"call_1","type":"function","function":{"name":"write_file","arguments":"{\"path\":\"out/hello.txt\","}}]}}]}),
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"function":{"arguments":"\"content\":\"hi there\\n\"}"}}]}}]}),
            serde_json::json!({"choices":[],"usage":{"prompt_tokens":10,"completion_tokens":5}}),
        ]);
        let second = sse(&[
            serde_json::json!({"choices":[{"delta":{"content":"Done: wrote "}}]}),
            serde_json::json!({"choices":[{"delta":{"content":"`out/hello.txt`."}}]}),
            serde_json::json!({"choices":[],"usage":{"prompt_tokens":20,"completion_tokens":3}}),
        ]);
        let (base, mut requests) = fake_server(vec![first, second]).await;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("AGENTS.md"), "Use tabs.").unwrap();
        let manager = manager(data.path(), base);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let id = manager
            .start(
                ChatConfig {
                    provider: "fake".into(),
                    model: "test-model".into(),
                    tools: true,
                    approval: Approval::Auto,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        manager
            .send(
                &id,
                "Create out/hello.txt".into(),
                vec![],
                Some(project.path().to_owned()),
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let events = events_until_idle(&mut rx).await;

        assert_eq!(
            std::fs::read_to_string(project.path().join("out/hello.txt")).unwrap(),
            "hi there\n"
        );
        let first_request = requests.recv().await.unwrap();
        assert_eq!(first_request["model"], "test-model");
        assert_eq!(first_request["stream"], true);
        assert_eq!(first_request["tools"].as_array().unwrap().len(), 8);
        let system = first_request["messages"][0]["content"].as_str().unwrap();
        assert!(system.contains("Use tabs.") && system.contains("Working directory"));
        let second_request = requests.recv().await.unwrap();
        let msgs = second_request["messages"].as_array().unwrap();
        assert_eq!(msgs[2]["tool_calls"][0]["id"], "call_1");
        assert_eq!(msgs[3]["role"], "tool");
        assert_eq!(msgs[3]["tool_call_id"], "call_1");

        let kinds: Vec<&str> = events
            .iter()
            .map(|e| match e {
                ChatEvent::State { .. } => "state",
                ChatEvent::User { .. } => "user",
                ChatEvent::AssistantStart { .. } => "start",
                ChatEvent::Delta { .. } => "delta",
                ChatEvent::Thinking { .. } => "thinking",
                ChatEvent::AssistantEnd { .. } => "end",
                ChatEvent::ToolCall { .. } => "tool_call",
                ChatEvent::Approval { .. } => "approval",
                ChatEvent::ToolResult { .. } => "tool_result",
                ChatEvent::Notice { .. } => "notice",
                ChatEvent::TurnEnd { .. } => "turn_end",
                ChatEvent::SubagentText { .. } => "subagent_text",
                ChatEvent::Status { .. } => "status",
                ChatEvent::UsageLimit { .. } => "usage_limit",
            })
            .collect();
        assert_eq!(
            kinds,
            [
                "state",
                "user",
                "start",
                "thinking",
                "delta",
                "end",
                "tool_call",
                "tool_result",
                "start",
                "delta",
                "delta",
                "end",
                "turn_end",
                "state"
            ]
        );
        assert!(events.contains(&ChatEvent::TurnEnd {
            prompt_tokens: Some(30),
            completion_tokens: Some(8),
            ms: match events[events.len() - 2] {
                ChatEvent::TurnEnd { ms, .. } => ms,
                _ => unreachable!(),
            },
            cost_usd: None,
            context_tokens: Some(20),
            context_limit: None,
        }));
        let event_json = serde_json::to_value(&events[6]).unwrap();
        assert_eq!(event_json["type"], "tool_call");
        assert_eq!(event_json["callId"], "call_1");
        assert_eq!(event_json["summary"], "Write out/hello.txt");

        let conversation = manager.load(&id).unwrap();
        assert_eq!(conversation.title, "Create out/hello.txt");
        let items = &conversation.items;
        assert_eq!(items.len(), 4, "{items:#?}");
        assert_eq!(
            items[0],
            ChatItem::User {
                text: "Create out/hello.txt".into(),
                images: vec![],
            }
        );
        assert!(
            matches!(&items[1], ChatItem::Assistant { text, thinking: Some(t), .. }
            if text == "Writing it." && t == "need a file")
        );
        assert!(
            matches!(&items[2], ChatItem::Tool { call_id, name, status: ToolStatus::Ok, summary, .. }
            if call_id == "call_1" && name == "write_file" && summary == "Write out/hello.txt")
        );
        assert!(
            matches!(&items[3], ChatItem::Assistant { text, thinking: None, .. }
            if text == "Done: wrote `out/hello.txt`.")
        );

        // Persisted and listed; survives closing the live session.
        manager.close(&id).unwrap();
        let history = manager.history();
        assert_eq!(history.len(), 1);
        assert_eq!(history[0].model, "test-model");
        assert_eq!(serde_json::to_value(&history[0]).unwrap()["agent"], "local");
        let stored = manager.read_stored(&id).unwrap();
        assert_eq!(stored.messages.len(), 4);
        assert_eq!(manager.load(&id).unwrap().items, *items);
        let item_json = serde_json::to_value(&stored.items[2]).unwrap();
        assert_eq!(item_json["type"], "tool");
        assert_eq!(item_json["status"], "ok");
        let resumed = manager
            .start(conversation.config.clone(), Some(id.clone()))
            .unwrap();
        assert_eq!(resumed, id);
        manager.delete(&id).unwrap();
        assert!(manager.history().is_empty());
        assert!(manager.load(&id).is_err());
    }

    #[tokio::test]
    async fn approval_denial_and_stop() {
        let call = sse(&[
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c9","function":{"name":"bash","arguments":"{\"command\":\"touch denied.txt\"}"}}]}}]}),
        ]);
        let answer = sse(&[serde_json::json!({"choices":[{"delta":{"content":"OK, skipped."}}]})]);
        let long = sse(&[
            serde_json::json!({"choices":[{"delta":{"tool_calls":[{"index":0,"id":"c10","function":{"name":"bash","arguments":"{\"command\":\"sleep 30\"}"}}]}}]}),
        ]);
        let (base, _requests) = fake_server(vec![call, answer, long]).await;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = manager(data.path(), base);
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let config = ChatConfig {
            provider: "fake".into(),
            model: "m".into(),
            tools: true,
            approval: Approval::AskWrites,
            ..Default::default()
        };
        let id = manager.start(config.clone(), None).unwrap();
        manager
            .send(
                &id,
                "touch it".into(),
                vec![],
                Some(project.path().to_owned()),
                sink.clone(),
            )
            .unwrap();
        loop {
            if let ChatEvent::Approval { call_id, .. } = rx.recv().await.unwrap() {
                assert_eq!(call_id, "c9");
                break;
            }
        }
        assert!(
            manager
                .send(&id, "again".into(), vec![], None, sink.clone())
                .is_err()
        );
        manager.approve(&id, "c9", false).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "c9".into(),
            output: DENIED.into(),
            status: ToolStatus::Denied,
            parent: None,
        }));
        assert!(!project.path().join("denied.txt").exists());

        // Second turn: auto approval, a long bash call that gets stopped.
        manager
            .update(
                &id,
                ChatConfig {
                    approval: Approval::Auto,
                    ..config
                },
            )
            .unwrap();
        manager
            .send(
                &id,
                "sleep".into(),
                vec![],
                Some(project.path().to_owned()),
                sink,
            )
            .unwrap();
        loop {
            if let ChatEvent::ToolCall { call_id, .. } = rx.recv().await.unwrap() {
                assert_eq!(call_id, "c10");
                break;
            }
        }
        let started = Instant::now();
        manager.stop(&id).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(started.elapsed().as_secs() < 5);
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "c10".into(),
            output: "Stopped".into(),
            status: ToolStatus::Error,
            parent: None,
        }));
        let stored = manager.read_stored(&id).unwrap();
        // History stays valid: the interrupted call got a result.
        assert!(
            matches!(stored.messages.last(), Some(Message::Tool { tool_call_id, .. }) if tool_call_id == "c10")
        );
        assert!(
            matches!(stored.items.last(), Some(ChatItem::Notice { level: Level::Info, text }) if text == "Stopped")
        );
    }

    #[tokio::test]
    async fn managed_provider_runs_a_turn_through_fake_llama_server() {
        use crate::runtime::{
            RuntimeState,
            tests::{alive, fake_server},
        };
        let data = tempfile::tempdir().unwrap();
        let models = tempfile::tempdir().unwrap();
        let server = fake_server(data.path());
        std::fs::write(models.path().join("tiny-Q4_K_M.gguf"), "fake model").unwrap();
        std::fs::write(models.path().join("mmproj-tiny.gguf"), "projector").unwrap();
        let manager = ChatManager::new(data.path());
        let mut settings = manager.settings();
        assert_eq!(settings.default_provider, "local");
        settings.model_dirs = vec![models.path().to_string_lossy().into_owned()];
        settings.llama_server_path = server.to_string_lossy().into_owned();
        settings.context_length = 2048;
        manager.set_settings(settings).unwrap();
        let listed = manager.models("local").await.unwrap();
        assert_eq!(listed.len(), 1);
        assert!(listed[0].ends_with("tiny-Q4_K_M.gguf"));

        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let id = manager
            .start(
                ChatConfig {
                    provider: "local".into(),
                    model: String::new(), // first discovered model
                    tools: false,
                    approval: Approval::Auto,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        manager
            .send(&id, "hi".into(), vec![], None, sink.clone())
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert_eq!(
            events[0],
            ChatEvent::State {
                state: SessionState::Working
            }
        );
        assert!(events.contains(&ChatEvent::Notice {
            level: Level::Info,
            text: "Loading tiny-Q4_K_M…".into()
        }));
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Hello from fake llama");
        assert!(matches!(
            events.last(),
            Some(ChatEvent::State {
                state: SessionState::Idle
            })
        ));
        let args = std::fs::read_to_string(models.path().join("tiny-Q4_K_M.gguf.args")).unwrap();
        assert!(args.contains("-c 2048"), "{args}");

        // Second turn reuses the loaded server: no new notice, no new spawn.
        manager
            .send(&id, "again".into(), vec![], None, sink)
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(!events.iter().any(|e| matches!(e, ChatEvent::Notice { .. })));
        let args = std::fs::read_to_string(models.path().join("tiny-Q4_K_M.gguf.args")).unwrap();
        assert_eq!(args.lines().count(), 1);

        let status = manager.runtime().status();
        assert_eq!(status.state, RuntimeState::Ready);
        let port = status.port.unwrap();
        let pid = {
            let out = std::process::Command::new("lsof")
                .args(["-t", "-sTCP:LISTEN", &format!("-iTCP:{port}")])
                .output()
                .unwrap();
            String::from_utf8_lossy(&out.stdout)
                .trim()
                .parse::<u32>()
                .ok()
        };
        manager.runtime().stop().await;
        assert_eq!(manager.runtime().status().state, RuntimeState::Stopped);
        if let Some(pid) = pid {
            assert!(!alive(pid));
        }

        // No models -> a clear error naming the folders.
        let mut settings = manager.settings();
        settings.model_dirs = vec!["/nonexistent/levity-models".into()];
        manager.set_settings(settings).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(&id, "hi".into(), vec![], None, Arc::new(Collect(tx)))
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(events.iter().any(|e| matches!(e,
            ChatEvent::Notice { level: Level::Error, text }
            if text.contains("No GGUF models found") && text.contains("/nonexistent/levity-models"))));
    }

    #[test]
    fn titles_dates_and_prompts() {
        assert_eq!(make_title("  hello\n  world "), "hello world");
        assert_eq!(make_title(&"x".repeat(100)).len(), 60);
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(1_763_164_800_000), "2025-11-15");
        let dir = tempfile::tempdir().unwrap();
        let chat = system_prompt(false, dir.path(), false, "Be terse.", "m");
        assert!(chat.contains("helpful") && chat.ends_with("Be terse."));
        assert!(!chat.contains("edit_file"));
        let agent = system_prompt(true, dir.path(), false, "", "m");
        assert!(agent.contains("edit_file") && agent.contains("home directory"));
    }

    fn script(dir: &Path, name: &str, body: &str) -> PathBuf {
        use std::os::unix::fs::PermissionsExt;
        let path = dir.join(name);
        let text = format!("#!{}\n{body}", crate::runtime::tests::python());
        std::fs::write(&path, text).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    /// A fake `claude -p` stream-json CLI with the message shapes of the real 2.1.325 output.
    const FAKE_CLAUDE: &str = r#"
import sys, json, os, time, select
open(os.path.join(os.path.dirname(sys.argv[0]), "claude.args"), "a").write(" ".join(sys.argv[1:]) + "\n")
def out(v):
    sys.stdout.write(json.dumps(v) + "\n"); sys.stdout.flush()
def readline():
    line = sys.stdin.readline()
    return json.loads(line) if line.strip() else None
def text_msg(mid, text):
    out({"type":"stream_event","event":{"type":"message_start","message":{"id":mid}},"parent_tool_use_id":None})
    for piece in text.split("|"):
        out({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":piece}},"parent_tool_use_id":None})
    out({"type":"assistant","message":{"id":mid,"content":[{"type":"text","text":text.replace("|","")}]},"parent_tool_use_id":None})
def result(sub="success"):
    out({"type":"result","subtype":sub,"is_error":sub!="success","total_cost_usd":0.01,"usage":{"input_tokens":3,"cache_read_input_tokens":10,"output_tokens":2}})
while True:
    msg = readline()
    if msg is None:
        break
    if msg.get("type") == "control_request":
        open(os.path.join(os.path.dirname(sys.argv[0]), "claude.ctl"), "a").write(json.dumps(msg["request"]) + "\n")
        response = {}
        if msg["request"]["subtype"] == "initialize":
            response = {"models":[{"value":"default","resolvedModel":"claude-opus-5-5","displayName":"Default (recommended)","supportedEffortLevels":["low","high"]},
                                  {"value":"claude-haiku-4-5","resolvedModel":"claude-haiku-4-5","displayName":"Haiku 4.5"}]}
        out({"type":"control_response","response":{"subtype":"success","request_id":msg["request_id"],"response":response}})
        continue
    content = msg["message"]["content"]
    blocks = content if isinstance(content, list) else [{"type":"text","text":content}]
    text = " ".join(b.get("text","") for b in blocks if b["type"] == "text")
    images = [b for b in blocks if b["type"] == "image"]
    out({"type":"system","subtype":"init","session_id":"sess-1"})
    if images:
        text_msg("m0", "Saw %d %s" % (len(images), images[0]["source"]["media_type"]))
        result()
    elif text == "hello":
        text_msg("m1", "Hi |there")
        result()
    elif text == "offline":
        out({"type":"system","subtype":"api_retry","attempt":1,"max_retries":10,"retry_delay_ms":500,"error_status":None,"error":"Can't reach the API server (ENOTFOUND)"})
        out({"type":"result","subtype":"success","is_error":True,"result":"API Error: Can't reach the API server — check your internet or DNS (ENOTFOUND)","usage":{}})
    elif text == "write":
        path = os.path.join(os.getcwd(), "x.txt")
        out({"type":"assistant","message":{"id":"m2","content":[{"type":"tool_use","id":"toolu_w","name":"Write","input":{"file_path":path,"content":"hi"}}]},"parent_tool_use_id":None})
        out({"type":"control_request","request_id":"req-1","request":{"subtype":"can_use_tool","tool_name":"Write","input":{"file_path":path,"content":"hi"},"tool_use_id":"toolu_w"}})
        reply = readline()
        allow = reply["response"]["response"]["behavior"] == "allow"
        if allow:
            open(path, "w").write("hi")
            out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_w","content":"File created"}]},"parent_tool_use_id":None})
        else:
            out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_w","content":reply["response"]["response"]["message"],"is_error":True}]},"parent_tool_use_id":None})
        out({"type":"assistant","message":{"id":"m3","content":[{"type":"text","text":"done"}]},"parent_tool_use_id":None})
        result()
    elif text == "read":
        out({"type":"assistant","message":{"id":"m4","content":[{"type":"tool_use","id":"toolu_r","name":"Read","input":{"file_path":os.path.join(os.getcwd(),"a.txt")}}]},"parent_tool_use_id":None})
        time.sleep(0.6)
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_r","content":[{"type":"text","text":"1\tline"}]}]},"parent_tool_use_id":None})
        text_msg("m5", "read it")
        result()
    elif text == "subagent":
        text_msg("m7", "Delegating|.")
        out({"type":"assistant","message":{"id":"m8","content":[{"type":"tool_use","id":"toolu_a","name":"Agent","input":{"description":"find files","subagent_type":"Explore","prompt":"list"}}]},"parent_tool_use_id":None})
        out({"type":"system","subtype":"task_started","task_id":"ag1","tool_use_id":"toolu_a","description":"find files","subagent_type":"Explore","is_backgrounded":False})
        out({"type":"user","message":{"content":[{"type":"text","text":"list"}]},"parent_tool_use_id":"toolu_a","agent_id":"ag1"})
        out({"type":"assistant","message":{"id":"m9","content":[{"type":"tool_use","id":"toolu_b","name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":"toolu_a","agent_id":"ag1"})
        out({"type":"control_request","request_id":"req-2","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"ls"},"tool_use_id":"toolu_b","agent_id":"ag1"}})
        reply = readline()
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_b","content":"a.txt"}]},"parent_tool_use_id":"toolu_a","agent_id":"ag1"})
        out({"type":"assistant","message":{"id":"m10","content":[{"type":"text","text":"Found a.txt"}]},"parent_tool_use_id":"toolu_a","agent_id":"ag1"})
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_a","content":[{"type":"text","text":"[Subagent hand-back] wrapped"}]}]},"parent_tool_use_id":None,"tool_use_result":{"status":"completed","content":[{"type":"text","text":"a.txt"}]}})
        text_msg("m11", "There is a.txt")
        result()
    elif text == "slow":
        out({"type":"stream_event","event":{"type":"message_start","message":{"id":"m6"}},"parent_tool_use_id":None})
        for i in range(300):
            out({"type":"stream_event","event":{"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":"%d\n" % i}},"parent_tool_use_id":None})
            r, _, _ = select.select([sys.stdin], [], [], 0.05)
            if r:
                req = readline()
                open(os.path.join(os.path.dirname(sys.argv[0]), "claude.ctl"), "a").write(json.dumps(req["request"]) + "\n")
                out({"type":"control_response","response":{"subtype":"success","request_id":req["request_id"],"response":{}}})
                if req["request"]["subtype"] == "interrupt":
                    out({"type":"user","message":{"content":[{"type":"text","text":"[Request interrupted by user]"}]},"parent_tool_use_id":None})
                    break
        result("error_during_execution")
"#;

    const FAKE_CODEX: &str = r#"
import sys, json, os, time
args = sys.argv[1:]
open(os.path.join(os.path.dirname(sys.argv[0]), "codex.args"), "a").write(" ".join(args) + "\n")
prompt = sys.stdin.read()
def out(v):
    sys.stdout.write(json.dumps(v) + "\n"); sys.stdout.flush()
out({"type":"thread.started","thread_id":"th-1"})
out({"type":"turn.started"})
images = [args[i + 1] for i, a in enumerate(args) if a == "-i"]
if prompt == "slow":
    time.sleep(30)
if images:
    ok = all(os.path.exists(p) and open(p, "rb").read(4) == b"\x89PNG" for p in images)
    out({"type":"item.completed","item":{"id":"item_0","type":"agent_message","text":"images:%d ok:%s" % (len(images), ok)}})
else:
    out({"type":"item.started","item":{"id":"item_0","type":"command_execution","command":"/bin/zsh -lc 'ls'","aggregated_output":"","exit_code":None,"status":"in_progress"}})
    out({"type":"item.completed","item":{"id":"item_0","type":"command_execution","command":"/bin/zsh -lc 'ls'","aggregated_output":"a.txt\n","exit_code":0,"status":"completed"}})
    out({"type":"item.completed","item":{"id":"item_1","type":"agent_message","text":"done: " + prompt}})
out({"type":"turn.completed","usage":{"input_tokens":7,"cached_input_tokens":0,"output_tokens":3}})
"#;

    fn kinds(events: &[ChatEvent]) -> Vec<&'static str> {
        events
            .iter()
            .map(|e| match e {
                ChatEvent::State { .. } => "state",
                ChatEvent::User { .. } => "user",
                ChatEvent::AssistantStart { .. } => "start",
                ChatEvent::Delta { .. } => "delta",
                ChatEvent::Thinking { .. } => "thinking",
                ChatEvent::AssistantEnd { .. } => "end",
                ChatEvent::ToolCall { .. } => "tool_call",
                ChatEvent::Approval { .. } => "approval",
                ChatEvent::ToolResult { .. } => "tool_result",
                ChatEvent::Notice { .. } => "notice",
                ChatEvent::TurnEnd { .. } => "turn_end",
                ChatEvent::SubagentText { .. } => "subagent_text",
                ChatEvent::Status { .. } => "status",
                ChatEvent::UsageLimit { .. } => "usage_limit",
            })
            .collect()
    }

    fn png_b64() -> String {
        use base64::Engine;
        base64::engine::general_purpose::STANDARD.encode(crate::chat::tests::red_png(2, 2))
    }

    /// A solid red RGB PNG, encoded by hand (stored zlib blocks).
    pub(crate) fn red_png(w: u32, h: u32) -> Vec<u8> {
        fn crc32(data: &[u8]) -> u32 {
            let mut crc = 0xffff_ffffu32;
            for &b in data {
                crc ^= u32::from(b);
                for _ in 0..8 {
                    crc = if crc & 1 != 0 {
                        (crc >> 1) ^ 0xedb8_8320
                    } else {
                        crc >> 1
                    };
                }
            }
            !crc
        }
        fn chunk(out: &mut Vec<u8>, kind: &[u8], data: &[u8]) {
            out.extend((data.len() as u32).to_be_bytes());
            let mut body = kind.to_vec();
            body.extend(data);
            out.extend(&body);
            out.extend(crc32(&body).to_be_bytes());
        }
        let mut raw = Vec::new();
        let row: Vec<u8> = std::iter::once(0u8)
            .chain((0..w).flat_map(|_| [255u8, 0, 0]))
            .collect();
        for _ in 0..h {
            raw.extend(&row);
        }
        // zlib with stored (uncompressed) deflate blocks.
        let mut z = vec![0x78, 0x01];
        for (i, block) in raw.chunks(65_535).enumerate() {
            let last = (i + 1) * 65_535 >= raw.len();
            z.push(u8::from(last));
            let len = block.len() as u16;
            z.extend(len.to_le_bytes());
            z.extend((!len).to_le_bytes());
            z.extend(block);
        }
        let (mut a, mut b) = (1u32, 0u32);
        for &x in &raw {
            a = (a + u32::from(x)) % 65_521;
            b = (b + a) % 65_521;
        }
        z.extend(((b << 16) | a).to_be_bytes());
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        let mut ihdr = Vec::new();
        ihdr.extend(w.to_be_bytes());
        ihdr.extend(h.to_be_bytes());
        ihdr.extend([8, 2, 0, 0, 0]);
        chunk(&mut png, b"IHDR", &ihdr);
        chunk(&mut png, b"IDAT", &z);
        chunk(&mut png, b"IEND", &[]);
        png
    }

    #[tokio::test]
    async fn claude_agent_streams_approves_interrupts_and_resumes() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let project_path = project.path().canonicalize().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", script(bin.path(), "claude", FAKE_CLAUDE));
        let config = ChatConfig {
            agent: Agent::Claude,
            model: "haiku".into(),
            ..Default::default()
        };
        let id = manager.start(config.clone(), None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let folder = Some(project_path.clone());
        let send = |text: &str, images: Vec<Image>| {
            manager
                .send(&id, text.into(), images, folder.clone(), sink.clone())
                .unwrap()
        };

        send("hello", vec![]);
        let events = events_until_idle(&mut rx).await;
        assert_eq!(
            kinds(&events),
            [
                "state", "user", "start", "delta", "delta", "end", "turn_end", "state"
            ]
        );
        assert!(
            matches!(&events[6], ChatEvent::TurnEnd { prompt_tokens: Some(13), completion_tokens: Some(2), cost_usd: Some(c), .. } if *c > 0.0)
        );
        let json = serde_json::to_value(&events[6]).unwrap();
        assert_eq!(json["costUsd"], 0.01);
        assert_eq!(
            lock(&manager.session(&id).unwrap().data)
                .claude_session
                .as_deref(),
            Some("sess-1")
        );

        // A permission prompt: approval first, then the call runs once allowed.
        send("write", vec![]);
        let call = loop {
            match rx.recv().await.unwrap() {
                ChatEvent::Approval {
                    call_id, summary, ..
                } => break (call_id, summary),
                ChatEvent::ToolCall { .. } => panic!("tool_call before approval"),
                _ => {}
            }
        };
        assert_eq!(call, ("toolu_w".to_owned(), "Write x.txt".to_owned()));
        manager.approve(&id, "toolu_w", true).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert_eq!(
            kinds(&events),
            [
                "state",
                "state",
                "tool_call",
                "tool_result",
                "start",
                "delta",
                "end",
                "turn_end",
                "state"
            ]
        );
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "toolu_w".into(),
            output: "File created".into(),
            status: ToolStatus::Ok,
            parent: None,
        }));
        assert!(project_path.join("x.txt").exists());
        std::fs::remove_file(project_path.join("x.txt")).unwrap();

        send("write", vec![]);
        loop {
            if let ChatEvent::Approval { .. } = rx.recv().await.unwrap() {
                break;
            }
        }
        manager.approve(&id, "toolu_w", false).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "toolu_w".into(),
            output: DENIED.into(),
            status: ToolStatus::Denied,
            parent: None,
        }));
        assert!(!project_path.join("x.txt").exists());

        // No prompt: the held-back call is released after the grace period, before its result.
        send("read", vec![]);
        let events = events_until_idle(&mut rx).await;
        assert_eq!(
            kinds(&events),
            [
                "state",
                "user",
                "tool_call",
                "tool_result",
                "start",
                "delta",
                "end",
                "turn_end",
                "state"
            ]
        );
        assert!(
            matches!(&events[2], ChatEvent::ToolCall { summary, .. } if summary == "Read a.txt")
        );

        // Images go as base64 blocks.
        send(
            "",
            vec![Image {
                mime: "image/png".into(),
                data: png_b64(),
                name: Some("red.png".into()),
            }],
        );
        let events = events_until_idle(&mut rx).await;
        let text: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "Saw 1 image/png");
        assert!(matches!(&events[1], ChatEvent::User { images, .. } if images.len() == 1));

        // Interrupt through the protocol: the process survives.
        send("slow", vec![]);
        loop {
            if let ChatEvent::Delta { .. } = rx.recv().await.unwrap() {
                break;
            }
        }
        let started = Instant::now();
        manager.stop(&id).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(started.elapsed().as_secs() < 2);
        assert!(events.contains(&ChatEvent::Notice {
            level: Level::Info,
            text: "Stopped".into()
        }));
        assert!(!events.iter().any(|e| matches!(
            e,
            ChatEvent::Notice {
                level: Level::Error,
                ..
            }
        )));
        let args = std::fs::read_to_string(bin.path().join("claude.args")).unwrap();
        assert_eq!(args.lines().count(), 1, "one process for all turns: {args}");
        assert!(
            args.contains("--permission-prompt-tool stdio --permission-mode auto --model haiku")
        );
        assert!(!args.contains("--resume"));

        // Reopened after an app restart: resumes the CLI session.
        manager.close(&id).unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", bin.path().join("claude"));
        let id = manager.start(config, Some(id)).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(
                &id,
                "hello".into(),
                vec![],
                Some(project_path.clone()),
                Arc::new(Collect(tx)),
            )
            .unwrap();
        events_until_idle(&mut rx).await;
        let args = std::fs::read_to_string(bin.path().join("claude.args")).unwrap();
        assert!(
            args.lines().nth(1).unwrap().ends_with("--resume sess-1"),
            "{args}"
        );
        let stored = manager.read_stored(&id).unwrap();
        assert!(matches!(&stored.items[0], ChatItem::User { text, .. } if text == "hello"));
        // The model history keeps the text so the chat can continue with a local model.
        assert!(
            stored
                .messages
                .iter()
                .any(|m| matches!(m, Message::Assistant { content, .. } if content == "Hi there"))
        );
        manager.close(&id).unwrap();
    }

    fn control_requests(bin: &Path) -> Vec<Value> {
        std::fs::read_to_string(bin.join("claude.ctl"))
            .unwrap_or_default()
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect()
    }

    async fn wait_for(mut done: impl FnMut() -> bool) {
        for _ in 0..100 {
            if done() {
                return;
            }
            tokio::time::sleep(std::time::Duration::from_millis(30)).await;
        }
        panic!("timed out");
    }

    #[tokio::test]
    async fn claude_mode_and_model_switch_live_and_effort_restarts() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", script(bin.path(), "claude", FAKE_CLAUDE));
        let mut config = ChatConfig {
            agent: Agent::Claude,
            permission_mode: "plan".into(),
            ..Default::default()
        };
        let id = manager.start(config.clone(), None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let folder = Some(project.path().to_owned());
        let send = |text: &str| {
            manager
                .send(&id, text.into(), vec![], folder.clone(), sink.clone())
                .unwrap()
        };
        send("hello");
        events_until_idle(&mut rx).await;
        let args = std::fs::read_to_string(bin.path().join("claude.args")).unwrap();
        assert!(args.contains("--permission-mode plan"), "{args}");
        assert!(!args.contains("--model") && !args.contains("--effort"));

        // While idle: applied to the running process right away.
        config.permission_mode = "acceptEdits".into();
        config.model = "sonnet".into();
        manager.update(&id, config.clone()).unwrap();
        wait_for(|| control_requests(bin.path()).len() >= 3).await;
        let ctl = control_requests(bin.path());
        assert_eq!(ctl[0]["subtype"], "initialize");
        assert_eq!(
            ctl[1],
            serde_json::json!({"subtype":"set_permission_mode","mode":"acceptEdits"})
        );
        assert_eq!(
            ctl[2],
            serde_json::json!({"subtype":"set_model","model":"sonnet"})
        );

        // During a turn: applied mid-turn, without interrupting it.
        send("slow");
        loop {
            if let ChatEvent::Delta { .. } = rx.recv().await.unwrap() {
                break;
            }
        }
        config.model = String::new();
        manager.update(&id, config.clone()).unwrap();
        wait_for(|| control_requests(bin.path()).len() >= 4).await;
        assert_eq!(
            control_requests(bin.path())[3],
            serde_json::json!({"subtype":"set_model","model":"default"})
        );
        manager.stop(&id).unwrap();
        events_until_idle(&mut rx).await;
        // Nothing left to sync at the next turn; still one process.
        send("hello");
        events_until_idle(&mut rx).await;
        let ctl = control_requests(bin.path());
        assert_eq!(ctl.len(), 5, "{ctl:?}");
        assert_eq!(ctl[4]["subtype"], "interrupt");
        let args = std::fs::read_to_string(bin.path().join("claude.args")).unwrap();
        assert_eq!(args.lines().count(), 1, "{args}");

        // Effort is a launch option: the process restarts with --resume.
        config.effort = "high".into();
        manager.update(&id, config.clone()).unwrap();
        send("hello");
        events_until_idle(&mut rx).await;
        let args = std::fs::read_to_string(bin.path().join("claude.args")).unwrap();
        assert_eq!(
            args.lines().nth(1).unwrap(),
            "-p --input-format stream-json --output-format stream-json --include-partial-messages \
             --verbose --permission-prompt-tool stdio --permission-mode acceptEdits --effort high \
             --resume sess-1"
        );

        // Retries show as transient status; a DNS failure gets the firewall hint.
        send("offline");
        let events = events_until_idle(&mut rx).await;
        assert!(events.contains(&ChatEvent::Status {
            text:
                "Retrying API request (attempt 1/10): Can't reach the API server (ENOTFOUND)".into()
        }));
        let error = events
            .iter()
            .find_map(|e| match e {
                ChatEvent::Notice {
                    level: Level::Error,
                    text,
                } => Some(text.clone()),
                _ => None,
            })
            .unwrap();
        assert!(error.starts_with("Claude: API Error"), "{error}");
        assert!(error.ends_with(&network_hint(CLAUDE_HOST)), "{error}");
        assert!(error.contains("DNS lookup for api.anthropic.com failed"));
        let stored = lock(&manager.session(&id).unwrap().data).clone();
        assert!(
            !serde_json::to_string(&stored.items)
                .unwrap()
                .contains("Retrying"),
            "status is not stored"
        );

        // The model list comes from `initialize`, cached until refreshed.
        let models = manager.cli_models("claude", false).await.unwrap();
        assert_eq!(
            models.iter().map(|m| m.label.as_str()).collect::<Vec<_>>(),
            ["Default (claude-opus-5-5)", "Haiku 4.5"]
        );
        assert_eq!(models[0].value, "");
        assert_eq!(models[0].efforts, ["low", "high"]);
        let inits = |bin: &Path| {
            control_requests(bin)
                .iter()
                .filter(|r| r["subtype"] == "initialize")
                .count()
        };
        let before = inits(bin.path());
        assert_eq!(manager.cli_models("claude", false).await.unwrap(), models);
        assert_eq!(inits(bin.path()), before, "served from the cache");
        manager.set_cli_path("claude", bin.path().join("missing"));
        assert_eq!(manager.cli_models("claude", true).await.unwrap(), models);
        let fresh = ChatManager::new(data.path());
        fresh.set_cli_path("claude", bin.path().join("missing"));
        assert_eq!(
            fresh
                .cli_models("claude", false)
                .await
                .unwrap()
                .iter()
                .map(|m| m.value.as_str())
                .collect::<Vec<_>>(),
            ["", "opus", "sonnet", "haiku", "fable"]
        );
        assert!(manager.cli_models("local", false).await.is_err());
        manager.close(&id).unwrap();
    }

    #[tokio::test]
    async fn unresolvable_api_host_warns_once_per_session() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("codex", script(bin.path(), "codex", FAKE_CODEX));
        manager.set_api_host("codex", "levity-test.invalid:443");
        let id = manager
            .start(
                ChatConfig {
                    agent: Agent::Codex,
                    sandbox: "read-only".into(),
                    effort: "low".into(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let mut warnings = 0;
        for _ in 0..2 {
            manager
                .send(&id, "slowish".into(), vec![], None, sink.clone())
                .unwrap();
            let events = events_until_idle(&mut rx).await;
            warnings += events
                .iter()
                .filter(|e| matches!(e, ChatEvent::Notice { level: Level::Error, text } if text.contains("TripMode")))
                .count();
        }
        // The lookup runs beside the turn; give a slow resolver time to answer.
        wait_for(|| {
            lock(&manager.session(&id).unwrap().data)
                .items
                .iter()
                .any(|i| matches!(i, ChatItem::Notice { text, .. } if text.contains("levity-test.invalid")))
        })
        .await;
        while let Ok(e) = rx.try_recv() {
            if matches!(&e, ChatEvent::Notice { text, .. } if text.contains("TripMode")) {
                warnings += 1;
            }
        }
        assert_eq!(warnings, 1);
        let args = std::fs::read_to_string(bin.path().join("codex.args")).unwrap();
        assert!(
            args.lines().next().unwrap().starts_with(
                "exec --json --skip-git-repo-check -s read-only -c approval_policy=\"never\" -c model_reasoning_effort=\"low\""
            ),
            "{args}"
        );
        manager.close(&id).unwrap();
    }

    #[test]
    fn old_configs_load_and_hints_match() {
        let old: StoredConversation = serde_json::from_str(
            r#"{"id":"a","title":"t","config":{"provider":"","model":"haiku","tools":true,
               "approval":"auto","agent":"claude","think":false},"items":[],"messages":[]}"#,
        )
        .unwrap();
        assert_eq!(old.config.model, "haiku");
        assert_eq!(old.config.permission_mode, "");
        assert_eq!(old.config.effort, "");
        assert_eq!(old.config.sandbox, "");
        let json = serde_json::to_value(ChatConfig {
            permission_mode: "plan".into(),
            effort: "high".into(),
            sandbox: "read-only".into(),
            ..Default::default()
        })
        .unwrap();
        assert_eq!(json["permissionMode"], "plan");
        assert_eq!(json["effort"], "high");
        assert_eq!(json["sandbox"], "read-only");
        assert_eq!(
            serde_json::to_value(ChatEvent::Status { text: "x".into() }).unwrap(),
            serde_json::json!({"type":"status","text":"x"})
        );
        let settings = Settings::default();
        let config = ChatConfig::default();
        assert_eq!(
            claude_wants(&config, &settings),
            ("auto".to_owned(), String::new())
        );
        let hinted = with_network_hint(
            Agent::Codex,
            "Codex: Reconnecting... 5/5 (workspace routing discovery timed out)".into(),
        );
        assert!(hinted.contains("DNS lookup for chatgpt.com failed"));
        assert_eq!(
            with_network_hint(Agent::Claude, "Claude: quota".into()),
            "Claude: quota"
        );
        assert_eq!(
            with_network_hint(Agent::Local, "getaddrinfo".into()),
            "getaddrinfo"
        );
    }

    #[tokio::test]
    async fn codex_agent_runs_exec_resumes_and_passes_images() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("codex", script(bin.path(), "codex", FAKE_CODEX));
        let id = manager
            .start(
                ChatConfig {
                    agent: Agent::Codex,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let folder = Some(project.path().to_owned());
        manager
            .send(&id, "list".into(), vec![], folder.clone(), sink.clone())
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert_eq!(
            kinds(&events),
            [
                "state",
                "user",
                "tool_call",
                "tool_result",
                "start",
                "delta",
                "end",
                "turn_end",
                "state"
            ]
        );
        assert!(
            matches!(&events[2], ChatEvent::ToolCall { summary, name, .. } if summary == "$ ls" && name == "bash")
        );
        assert!(matches!(&events[5], ChatEvent::Delta { text, .. } if text == "done: list"));
        assert!(matches!(
            &events[7],
            ChatEvent::TurnEnd {
                prompt_tokens: Some(7),
                completion_tokens: Some(3),
                ..
            }
        ));
        assert_eq!(
            lock(&manager.session(&id).unwrap().data)
                .codex_thread
                .as_deref(),
            Some("th-1")
        );

        manager
            .send(
                &id,
                String::new(),
                vec![Image {
                    mime: "image/png".into(),
                    data: png_b64(),
                    name: None,
                }],
                folder.clone(),
                sink.clone(),
            )
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(
            events
                .iter()
                .any(|e| matches!(e, ChatEvent::Delta { text, .. } if text == "images:1 ok:True")),
            "{events:?}"
        );
        let args = std::fs::read_to_string(bin.path().join("codex.args")).unwrap();
        let lines: Vec<&str> = args.lines().collect();
        assert_eq!(
            lines[0],
            "exec --json --skip-git-repo-check -s workspace-write -c approval_policy=\"never\" -- -"
        );
        assert!(lines[1].starts_with(
            "exec resume th-1 --json --skip-git-repo-check -c sandbox_mode=\"workspace-write\""
        ));
        let image = lines[1]
            .split(" -i ")
            .nth(1)
            .unwrap()
            .split(' ')
            .next()
            .unwrap();
        assert!(
            !Path::new(image).exists(),
            "temp image is removed after the turn"
        );

        manager
            .send(&id, "slow".into(), vec![], folder, sink)
            .unwrap();
        loop {
            if let ChatEvent::User { .. } = rx.recv().await.unwrap() {
                break;
            }
        }
        tokio::time::sleep(std::time::Duration::from_millis(300)).await;
        let started = Instant::now();
        manager.stop(&id).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(started.elapsed().as_secs() < 5);
        assert!(events.contains(&ChatEvent::Notice {
            level: Level::Info,
            text: "Stopped".into()
        }));
        assert_eq!(
            manager.models("claude").await.unwrap(),
            ["", "opus", "sonnet", "haiku"]
        );
    }

    #[tokio::test]
    async fn images_need_a_vision_model_and_think_flag_is_sent() {
        let data = tempfile::tempdir().unwrap();
        let models = tempfile::tempdir().unwrap();
        let server = crate::runtime::tests::fake_server(data.path());
        std::fs::write(models.path().join("blind-Q4_K_M.gguf"), "fake model").unwrap();
        let manager = ChatManager::new(data.path());
        let mut settings = manager.settings();
        settings.model_dirs = vec![models.path().to_string_lossy().into_owned()];
        settings.llama_server_path = server.to_string_lossy().into_owned();
        manager.set_settings(settings).unwrap();
        let id = manager
            .start(
                ChatConfig {
                    provider: "local".into(),
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(
                &id,
                "what is it".into(),
                vec![Image {
                    mime: "image/png".into(),
                    data: png_b64(),
                    name: None,
                }],
                None,
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(events.iter().any(|e| matches!(e, ChatEvent::Notice { level: Level::Error, text } if text.contains("can't read images"))), "{events:?}");
        assert!(
            manager
                .send(
                    &id,
                    String::new(),
                    vec![],
                    None,
                    Arc::new(Collect(tokio::sync::mpsc::unbounded_channel().0))
                )
                .is_err()
        );
        let bad = Image {
            mime: "text/plain".into(),
            data: "eA==".into(),
            name: None,
        };
        assert!(
            manager
                .send(
                    &id,
                    "x".into(),
                    vec![bad],
                    None,
                    Arc::new(Collect(tokio::sync::mpsc::unbounded_channel().0))
                )
                .is_err()
        );
        manager.runtime().stop().await;
    }

    /// Real model + projector: run with
    /// `cargo test --manifest-path src-tauri/Cargo.toml real_vision -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn real_vision_turn_with_managed_runtime() {
        let model = crate::settings::expand_tilde(
            "~/models/Qwen3.5-9B-Uncensored-HauhauCS-Aggressive-Q4_K_M.gguf",
        );
        let projector = crate::runtime::find_mmproj(&model).expect("mmproj next to the model");
        println!(
            "projector: {} ({} bytes)",
            projector.display(),
            std::fs::metadata(&projector).unwrap().len()
        );
        let data = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        let mut settings = manager.settings();
        settings.context_length = 4096;
        manager.set_settings(settings).unwrap();
        let id = manager
            .start(
                ChatConfig {
                    provider: "local".into(),
                    model: model.to_string_lossy().into_owned(),
                    think: false,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let started = Instant::now();
        let load = manager
            .runtime()
            .ensure(
                &model.to_string_lossy(),
                RuntimeConfig::from_settings(&manager.settings()),
            )
            .await
            .unwrap();
        let load_time = started.elapsed();
        let _ = load;
        use base64::Engine;
        let image = Image {
            mime: "image/png".into(),
            data: base64::engine::general_purpose::STANDARD.encode(red_png(32, 32)),
            name: Some("red.png".into()),
        };
        let started = Instant::now();
        manager
            .send(
                &id,
                "What color is this image? One word.".into(),
                vec![image],
                None,
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let mut events = Vec::new();
        loop {
            let event = tokio::time::timeout(std::time::Duration::from_secs(300), rx.recv())
                .await
                .unwrap()
                .unwrap();
            let done = matches!(
                event,
                ChatEvent::State {
                    state: SessionState::Idle | SessionState::Error
                }
            ) && events
                .iter()
                .any(|e| matches!(e, ChatEvent::TurnEnd { .. }));
            events.push(event);
            if done {
                break;
            }
        }
        let turn_time = started.elapsed();
        let answer: String = events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        let thinking = events
            .iter()
            .filter(|e| matches!(e, ChatEvent::Thinking { .. }))
            .count();
        let status = manager.runtime().status();
        let rss = status.port.and(manager.runtime().status().memory_bytes);
        let pid_rss = manager.runtime().pid().and_then(crate::runtime::rss_bytes);
        println!(
            "load {:.1} s, turn {:.1} s, answer {answer:?}, thinking events {thinking}",
            load_time.as_secs_f64(),
            turn_time.as_secs_f64()
        );
        println!(
            "memoryBytes (footprint) {:.0} MiB, RSS {:.0} MiB, modelBytes {:.0} MiB",
            rss.unwrap_or(0) as f64 / 1048576.0,
            pid_rss.unwrap_or(0) as f64 / 1048576.0,
            status.model_bytes.unwrap_or(0) as f64 / 1048576.0
        );
        manager.runtime().stop().await;
        assert!(
            answer.to_lowercase().contains("red"),
            "{answer:?} {events:?}"
        );
        assert_eq!(thinking, 0);
        assert!(status.model_bytes.unwrap() > 5_000_000_000);
        assert!(rss.unwrap() > 1_000_000_000);
    }

    #[tokio::test]
    async fn unreachable_server_reports_clearly() {
        let data = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        let mut settings = manager.settings();
        let ollama = settings
            .providers
            .iter_mut()
            .find(|p| p.id == "ollama")
            .unwrap();
        ollama.base_url = "http://127.0.0.1:9".into();
        manager.set_settings(settings).unwrap();
        let err = manager.models("ollama").await.unwrap_err();
        assert!(
            err.contains("Ollama is not running at http://127.0.0.1:9"),
            "{err}"
        );
        assert!(manager.models("nope").await.is_err());
    }

    #[tokio::test]
    async fn claude_subagent_calls_nest_under_their_task() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", script(bin.path(), "claude", FAKE_CLAUDE));
        let id = manager
            .start(
                ChatConfig {
                    agent: Agent::Claude,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(
                &id,
                "subagent".into(),
                vec![],
                Some(project.path().to_owned()),
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let mut before = Vec::new();
        loop {
            let event = rx.recv().await.unwrap();
            let done = matches!(&event, ChatEvent::Approval { .. });
            before.push(event);
            if done {
                break;
            }
        }
        // The parent row exists before its subagent's permission prompt.
        let task = before
            .iter()
            .position(|e| {
                matches!(e, ChatEvent::ToolCall { call_id, summary, parent: None, .. }
                if call_id == "toolu_a" && summary == "Explore: find files")
            })
            .expect("Agent call announced");
        assert!(task < before.len() - 1);
        assert_eq!(
            before.last(),
            Some(&ChatEvent::Approval {
                call_id: "toolu_b".into(),
                name: "Bash".into(),
                args: serde_json::json!({"command": "ls"}),
                summary: "$ ls".into(),
                parent: Some("toolu_a".into()),
            })
        );
        let json = serde_json::to_value(before.last().unwrap()).unwrap();
        assert_eq!(json["parent"], "toolu_a");
        manager.approve(&id, "toolu_b", true).unwrap();
        let events = events_until_idle(&mut rx).await;
        assert!(events.contains(&ChatEvent::ToolCall {
            call_id: "toolu_b".into(),
            name: "Bash".into(),
            args: serde_json::json!({"command": "ls"}),
            summary: "$ ls".into(),
            parent: Some("toolu_a".into()),
        }));
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "toolu_b".into(),
            output: "a.txt".into(),
            status: ToolStatus::Ok,
            parent: Some("toolu_a".into()),
        }));
        assert!(events.contains(&ChatEvent::SubagentText {
            parent: "toolu_a".into(),
            text: "Found a.txt".into(),
        }));
        assert!(events.contains(&ChatEvent::ToolResult {
            call_id: "toolu_a".into(),
            output: "a.txt".into(),
            status: ToolStatus::Ok,
            parent: None,
        }));
        let main: String = before
            .iter()
            .chain(&events)
            .filter_map(|e| match e {
                ChatEvent::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(main, "Delegating.There is a.txt");
        let stored = manager.load(&id).unwrap();
        let tool = |id: &str| {
            stored
                .items
                .iter()
                .find(|i| matches!(i, ChatItem::Tool { call_id, .. } if call_id == id))
                .unwrap()
                .clone()
        };
        let task = serde_json::to_value(tool("toolu_a")).unwrap();
        assert_eq!(task["subagentText"], "Found a.txt");
        assert_eq!(task["args"]["subagent_type"], "Explore");
        assert!(task.get("parent").is_none());
        let inner = serde_json::to_value(tool("toolu_b")).unwrap();
        assert_eq!(inner["parent"], "toolu_a");
        assert_eq!(inner["status"], "ok");
        // Edit and compaction rules for CLI agents.
        assert_eq!(
            manager.rewind(&id, 0).unwrap_err(),
            "Edit isn't supported for this agent yet"
        );
        manager.close(&id).unwrap();
    }

    fn ndjson(content: &str, prompt: u64) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({"message":{"role":"assistant","content":content},"done":false}),
            serde_json::json!({"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":prompt,"eval_count":1})
        )
    }

    fn ndjson_tool(name: &str, prompt: u64) -> String {
        format!(
            "{}\n{}\n",
            serde_json::json!({"message":{"role":"assistant","content":"","tool_calls":[{"function":{"name":name,"arguments":{}}}]},"done":false}),
            serde_json::json!({"message":{"role":"assistant","content":""},"done":true,"prompt_eval_count":prompt,"eval_count":1})
        )
    }

    /// Every tool result answers a call made earlier in the history.
    fn assert_pairs_valid(messages: &[Message]) {
        let mut open: Vec<String> = Vec::new();
        for m in messages {
            match m {
                Message::Assistant { tool_calls, .. } => {
                    assert!(open.is_empty(), "unanswered calls {open:?}");
                    open = tool_calls.iter().map(|c| c.id.clone()).collect();
                }
                Message::Tool { tool_call_id, .. } => {
                    let i = open
                        .iter()
                        .position(|c| c == tool_call_id)
                        .unwrap_or_else(|| panic!("orphan tool result {tool_call_id}"));
                    open.remove(i);
                }
                Message::User { .. } => assert!(open.is_empty(), "unanswered calls {open:?}"),
            }
        }
    }

    #[tokio::test]
    async fn context_is_reported_compacted_persisted_and_rewound() {
        let responses = vec![
            ndjson_tool("list_dir", 100), // turn 1
            ndjson("done one", 150),
            ndjson("done two", 200),      // turn 2
            ndjson("done three", 300),    // turn 3
            ndjson_tool("list_dir", 350), // turn 4
            ndjson("done four", 400),
            ndjson("done five", 800),   // turn 5: above 75 % of 1000
            ndjson("SUMMARY-TEXT", 50), // turn 6: the summary call
            ndjson("done six", 300),
        ];
        let (base, mut requests) = fake_server(responses).await;
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        std::fs::write(project.path().join("a.txt"), "x").unwrap();
        let manager = ChatManager::new(data.path());
        let mut settings = manager.settings();
        settings.context_length = 1000;
        settings.providers.push(Provider {
            id: "fake-ollama".into(),
            name: "Fake Ollama".into(),
            kind: ProviderKind::Ollama,
            base_url: base.trim_end_matches("/v1").to_owned(),
            api_key: None,
        });
        manager.set_settings(settings).unwrap();
        let id = manager
            .start(
                ChatConfig {
                    provider: "fake-ollama".into(),
                    model: "m".into(),
                    tools: true,
                    ..Default::default()
                },
                None,
            )
            .unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let mut last = Vec::new();
        for text in ["one", "two", "three", "four", "five", "six"] {
            manager
                .send(
                    &id,
                    text.into(),
                    vec![],
                    Some(project.path().to_owned()),
                    sink.clone(),
                )
                .unwrap();
            last = events_until_idle(&mut rx).await;
            let turn_end = last
                .iter()
                .find(|e| matches!(e, ChatEvent::TurnEnd { .. }))
                .unwrap();
            let json = serde_json::to_value(turn_end).unwrap();
            assert_eq!(json["contextLimit"], 1000, "{json}");
            if text == "five" {
                assert_eq!(json["contextTokens"], 800);
                assert!(
                    !last.iter().any(|e| matches!(e, ChatEvent::Notice { .. })),
                    "no compaction below the threshold"
                );
            }
        }
        // Turn 6 compacted first.
        assert!(last.contains(&ChatEvent::Notice {
            level: Level::Info,
            text: COMPACTED.into()
        }));
        assert!(matches!(
            last.iter().find(|e| matches!(e, ChatEvent::TurnEnd { .. })),
            Some(ChatEvent::TurnEnd {
                context_tokens: Some(300),
                context_limit: Some(1000),
                ..
            })
        ));
        let mut all = Vec::new();
        while let Ok(r) = requests.try_recv() {
            all.push(r);
        }
        assert_eq!(all.len(), 9);
        assert_eq!(all[0]["options"]["num_ctx"], 1000);
        let summary_request = &all[7];
        assert!(summary_request.get("tools").is_none());
        assert_eq!(summary_request["messages"][0]["content"], SUMMARY_PROMPT);
        let transcript = summary_request["messages"][1]["content"].as_str().unwrap();
        assert!(transcript.contains("User: one") && transcript.contains("User: two"));
        assert!(transcript.contains("[list_dir result]"));
        assert!(!transcript.contains("User: three"), "{transcript}");
        let after = all[8]["messages"].as_array().unwrap();
        let summary = after[1]["content"].as_str().unwrap();
        assert!(summary.starts_with(SUMMARY_PREFIX) && summary.contains("SUMMARY-TEXT"));
        assert_eq!(after[2]["role"], "assistant");
        assert_eq!(after[3]["content"], "three");
        assert!(!after.iter().any(|m| m["content"] == "one"));

        // Persisted: summary + the last four exchanges, tool pairs intact; transcript complete.
        manager.close(&id).unwrap();
        let stored = manager.read_stored(&id).unwrap();
        assert!(is_summary(&stored.messages[0]));
        assert_pairs_valid(&stored.messages);
        assert!(
            stored
                .messages
                .iter()
                .any(|m| matches!(m, Message::Tool { .. })),
            "turn 4's tool pair is kept"
        );
        assert_eq!(stored.context_tokens, Some(300));
        let users = |items: &[ChatItem]| {
            items
                .iter()
                .filter_map(|i| match i {
                    ChatItem::User { text, .. } => Some(text.clone()),
                    _ => None,
                })
                .collect::<Vec<_>>()
        };
        assert_eq!(
            users(&stored.items),
            ["one", "two", "three", "four", "five", "six"]
        );

        // Rewind inside the kept tail: both histories end before "four".
        let index_of = |items: &[ChatItem], text: &str| {
            items
                .iter()
                .position(|i| matches!(i, ChatItem::User { text: t, .. } if t == text))
                .unwrap()
        };
        assert!(manager.rewind(&id, 1).is_err(), "not a user message");
        manager
            .rewind(&id, index_of(&stored.items, "four"))
            .unwrap();
        let stored = manager.read_stored(&id).unwrap();
        assert_eq!(users(&stored.items), ["one", "two", "three"]);
        assert!(is_summary(&stored.messages[0]));
        assert!(
            matches!(stored.messages.last(), Some(Message::Assistant { content, .. }) if content == "done three")
        );
        assert_eq!(stored.context_tokens, None);
        assert_pairs_valid(&stored.messages);

        // Rewind into the compacted part: the history is rebuilt from the transcript.
        let id = manager.start(stored.config.clone(), Some(id)).unwrap();
        manager.rewind(&id, index_of(&stored.items, "two")).unwrap();
        let live = manager.load(&id).unwrap();
        assert_eq!(users(&live.items), ["one"]);
        let stored = manager.read_stored(&id).unwrap();
        assert!(!stored.messages.iter().any(is_summary));
        assert_pairs_valid(&stored.messages);
        assert!(matches!(&stored.messages[0], Message::User { content, .. } if content == "one"));
        assert!(
            matches!(&stored.messages[1], Message::Assistant { tool_calls, .. } if tool_calls.len() == 1)
        );
        assert!(
            matches!(stored.messages.last(), Some(Message::Assistant { content, .. }) if content == "done one")
        );
        // One exchange left: nothing to compact.
        let err = manager.compact(&id, None, sink.clone()).await.unwrap_err();
        assert_eq!(err, "Nothing to compact yet");
    }

    #[test]
    fn compaction_helpers() {
        let user = |t: &str| Message::User {
            content: t.into(),
            images: vec![],
        };
        let answer = |t: &str| Message::Assistant {
            content: t.into(),
            tool_calls: vec![],
        };
        let call = |id: &str| Message::Assistant {
            content: String::new(),
            tool_calls: vec![ToolCall {
                id: id.into(),
                name: "bash".into(),
                arguments: serde_json::json!({"command": "ls"}),
            }],
        };
        let result = |id: &str, out: &str| Message::Tool {
            tool_call_id: id.into(),
            name: "bash".into(),
            content: out.into(),
        };
        assert!(needs_compaction(751, 1000));
        assert!(!needs_compaction(750, 1000));
        assert!(!needs_compaction(5000, 0));
        assert_eq!(estimate_tokens(Some(900), "", &[user("hi")]), 900);
        assert_eq!(estimate_tokens(None, "", &[user(&"x".repeat(350))]), 100);

        let mut history = vec![
            user("u1"),
            call("c1"),
            result("c1", "big output"),
            answer("a1"),
        ];
        // One exchange: nothing older to summarize.
        assert_eq!(tail_start(&history), None);
        for i in 2..=6 {
            history.push(user(&format!("u{i}")));
            history.push(call(&format!("c{i}")));
            history.push(result(&format!("c{i}"), "out"));
            history.push(answer(&format!("a{i}")));
        }
        let start = tail_start(&history).unwrap();
        assert_eq!(history[start], user("u3"));
        let compacted = with_summary("facts", &history[start..]);
        assert!(is_summary(&compacted[0]));
        assert_pairs_valid(&compacted);
        // A compacted history with few exchanges is not compacted again.
        let short = with_summary("facts", &history[history.len() - 4..]);
        assert_eq!(tail_start(&short), None);
        // Fallback: old tool outputs are blanked, the newest kept, pairs stay valid.
        let mut trimmed = history.clone();
        assert!(drop_tool_outputs(&mut trimmed, 2));
        assert_pairs_valid(&trimmed);
        let outputs: Vec<&str> = trimmed
            .iter()
            .filter_map(|m| match m {
                Message::Tool { content, .. } => Some(content.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(outputs[..4], [DROPPED_OUTPUT; 4]);
        assert_eq!(outputs[4..], ["out", "out"]);
        assert!(!drop_tool_outputs(&mut trimmed, 2), "idempotent");
        // The transcript keeps the newest parts within its budget.
        let text = render_transcript(&history, 60);
        assert!(text.contains("a6") && !text.contains("u1"));
    }

    #[test]
    fn resume_error_classifiers_ignore_generic_not_found() {
        // Generic missing dependencies / files must NOT clear a saved resume id.
        for generic in [
            "sh: node: command not found",
            "Error: ENOENT: file not found",
            "ModuleNotFoundError: No module named foo (not found)",
        ] {
            assert!(!is_codex_resume_error(generic), "codex misclassified: {generic}");
            assert!(!is_agy_resume_error(generic), "agy misclassified: {generic}");
        }
        // Provider-specific resume failures MUST be classified as resume errors.
        for codex_err in [
            "Error: no such thread thr_123",
            "thread_not_found",
            "Cannot resume session: invalid thread id",
            "Thread thr_9 does not exist",
        ] {
            assert!(is_codex_resume_error(codex_err), "codex missed: {codex_err}");
        }
        for agy_err in [
            "Error: unknown conversation conv-1",
            "Conversation conv-1 not found",
            "Cannot resume expired conversation",
            "invalid conversation id",
        ] {
            assert!(is_agy_resume_error(agy_err), "agy missed: {agy_err}");
        }
    }
}
