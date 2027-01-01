//! Native chat sessions: agent loop, events, approvals and persistence.

use crate::agy_cli::{self, AgyMapper};
use crate::claude_cli::{self, ClaudeMapper};
use crate::cli::{AgentUsage, CliModel, CliOut, CliProcess, TaskInfo, TaskStatus};
use crate::codex_cli::{self, CodexMapper};
use crate::context;
use crate::crew::{Crew, Rights};
use crate::platform::HostEnv;
use crate::providers::{self, Chunk, Image, Message, RequestOptions, ThinkSplitter, ToolCall};
use crate::pull_request;
use crate::runtime::{self, LlamaRuntime, RuntimeConfig};
use crate::settings::{Approval, Provider, ProviderKind, Settings};
use crate::tools::{self, ToolContext};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    collections::{BTreeMap, HashMap, HashSet, VecDeque},
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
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

impl Agent {
    fn name(self) -> &'static str {
        match self {
            Self::Local => "local",
            Self::Claude => "claude",
            Self::Codex => "codex",
            Self::Agy => "agy",
        }
    }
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
        /// The agent started a turn by itself here (e.g. a background agent finished).
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        wake: bool,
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
        /// What "always allow" would allow for this session, when the agent offers it.
        #[serde(skip_serializing_if = "Option::is_none")]
        always: Option<String>,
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
    /// The agent started a turn by itself; `text` says why. Stored as a notice.
    Wake {
        text: String,
    },
    /// All subagents and background tasks of this session, after a change (not stored).
    Tasks {
        tasks: Vec<TaskInfo>,
    },
    /// The helpers of the last message, after a change (not stored).
    Team {
        helpers: Vec<crate::crew::Helper>,
    },
    /// The chat got a name.
    Title {
        title: String,
    },
    /// The agent changed its own permission mode (e.g. after an approved plan).
    Mode {
        mode: String,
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

/// The user's answer to a permission prompt, question or plan.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Decision {
    pub allow: bool,
    /// Also apply the agent's "always allow" suggestion for this session.
    pub always: bool,
    /// Question text → answer (Claude's `AskUserQuestion`).
    pub answers: Option<BTreeMap<String, String>>,
    /// Why it was refused, for the agent to act on.
    pub message: Option<String>,
    /// Permission mode to continue in (an approved plan).
    pub mode: Option<String>,
}

impl From<bool> for Decision {
    fn from(allow: bool) -> Self {
        Decision {
            allow,
            ..Default::default()
        }
    }
}

impl Decision {
    /// What the agent is told when the call is refused.
    pub fn denial(&self) -> String {
        match self.message.as_deref().map(str::trim) {
            Some(why) if !why.is_empty() => format!("{DENIED}: {why}"),
            _ => DENIED.to_owned(),
        }
    }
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
    /// The title is only a stand-in until the agent's small model names the chat. Chats from
    /// before that, and those the user named, never have it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub unnamed: bool,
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
    /// The state of the project's pull request switch that the agent was last told.
    #[serde(default)]
    pub auto_pr: Option<bool>,
    /// The team rules that the agent was last told in a message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team_rules: Option<String>,
    /// Prompt tokens of the last model call (local agents), for auto-compaction.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub context_tokens: Option<u64>,
    #[serde(default)]
    pub created_at: u64,
    #[serde(default)]
    pub updated_at: u64,
}

/// The part of a [`StoredConversation`] the history list shows.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct StoredHeader {
    id: String,
    #[serde(default)]
    title: String,
    config: ChatConfig,
    #[serde(default)]
    updated_at: u64,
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

impl From<StoredConversation> for Conversation {
    fn from(c: StoredConversation) -> Self {
        Conversation {
            id: c.id,
            title: c.title,
            config: c.config,
            items: c.items,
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
    write_file(path, bytes, true)
}

pub fn write_private(path: &Path, bytes: &[u8]) -> Result<(), String> {
    write_file(path, bytes, false)
}

/// Saves a conversation without first building the whole JSON text in memory.
fn write_json(path: &Path, data: &StoredConversation) -> Result<(), String> {
    write_with(path, true, |file| {
        let mut out = std::io::BufWriter::new(file);
        serde_json::to_writer_pretty(&mut out, data)?;
        std::io::Write::flush(&mut out)
    })
}

fn write_file(path: &Path, bytes: &[u8], preserve: bool) -> Result<(), String> {
    write_with(path, preserve, |file| {
        std::io::Write::write_all(file, bytes)
    })
}

fn write_with(
    path: &Path,
    preserve: bool,
    write: impl FnOnce(&mut std::fs::File) -> std::io::Result<()>,
) -> Result<(), String> {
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
    if let Err(e) = write(&mut file) {
        drop(file);
        let _ = std::fs::remove_file(&tmp);
        return Err(e.to_string());
    }
    if preserve
        && let Some(mode) = existing_mode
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
    approvals: Mutex<HashMap<String, oneshot::Sender<Decision>>>,
    /// The long-lived `claude -p` process of a Claude chat (killed when dropped).
    claude: tokio::sync::Mutex<Option<ClaudeProcess>>,
    /// Signalled by `ChatManager::update`, so a running Claude turn applies the new
    /// permission mode / model to its process right away.
    config_changed: tokio::sync::Notify,
    /// The "can't reach the network" notice was shown (once per session).
    network_warned: AtomicBool,
    /// Cancelled to make the between-turns loop ([`watch_claude`]) hand over the process.
    idle: Mutex<CancellationToken>,
    /// Requests for whichever loop owns the Claude process right now.
    commands: Mutex<Option<mpsc::UnboundedSender<ClaudeCommand>>>,
    /// Size of the conversation after the last turn, if a summary during a break can save tokens.
    context: AtomicU64,
    /// Subagents and background tasks, as last reported.
    tasks: Mutex<Vec<TaskInfo>>,
    /// Helpers of the last message that work in the background.
    crew: Mutex<Option<Arc<Crew>>>,
    /// Process group of the running agent CLI (0 = none), to end it synchronously at exit.
    cli_pid: Arc<AtomicU32>,
    /// The tab was closed: nothing may keep the process alive.
    closed: AtomicBool,
    /// The conversation was deleted: a turn winding down must not write it back.
    deleted: AtomicBool,
}

impl Session {
    /// Ends the CLI's process group now, without waiting for the task that owns it.
    fn kill_cli(&self) {
        let pid = self.cli_pid.swap(0, Ordering::SeqCst);
        if pid != 0 {
            crate::cli::signal_group(pid, libc::SIGKILL);
        }
    }
    fn has_running_tasks(&self) -> bool {
        lock(&self.tasks).iter().any(TaskInfo::running)
    }
}

/// Marks a CLI process as gone when it is dropped, so its pid is never signalled later.
struct PidGuard(Arc<AtomicU32>);

impl PidGuard {
    fn new(slot: &Arc<AtomicU32>, pid: u32) -> Self {
        slot.store(pid, Ordering::SeqCst);
        PidGuard(slot.clone())
    }
}

impl Drop for PidGuard {
    fn drop(&mut self) {
        self.0.store(0, Ordering::SeqCst);
    }
}

enum ClaudeCommand {
    StopTask(String),
}

/// A permission prompt or question the user has not answered yet.
struct Asked {
    request_id: String,
    name: String,
    args: Value,
    summary: String,
    parent: Option<String>,
    suggestions: Vec<Value>,
}

struct ClaudeProcess {
    proc: CliProcess,
    /// Lives as long as the process: subagents can outlive a turn.
    mapper: ClaudeMapper,
    /// Binary, cwd and effort; a change restarts the process with `--resume`. Permission mode
    /// and model are switched on the live process instead (see [`LiveOptions`]).
    key: Vec<String>,
    /// Started with `--resume`, and no turn has begun yet.
    resuming: bool,
    live: LiveOptions,
    /// Lines read but not handled yet.
    backlog: VecDeque<String>,
    /// Tool calls held back briefly in case a permission prompt follows.
    held: Vec<(tokio::time::Instant, CliOut)>,
    /// Open prompts by call id. They outlive the turn: a background subagent may ask later.
    asked: HashMap<String, Asked>,
    decide: mpsc::UnboundedSender<(String, String, Decision)>,
    decisions: mpsc::UnboundedReceiver<(String, String, Decision)>,
    commands: mpsc::UnboundedReceiver<ClaudeCommand>,
    requests: u64,
    /// The process keeps one credential; every message brings a new budget. What is left of it stays
    /// valid between messages, for background subagents.
    team: Option<crate::mcp::TeamLease>,
    _pid: PidGuard,
}

/// Permission mode and model a Claude process currently runs with.
struct LiveOptions {
    mode: String,
    model: String,
    requests: u64,
    /// Mode changes the CLI has not confirmed yet; its own reports are stale until then.
    pending_modes: u32,
}

impl LiveOptions {
    /// Sends `set_permission_mode` / `set_model` for whatever differs (works mid-turn).
    async fn sync(&mut self, proc: &mut CliProcess, mode: &str, model: &str) -> Result<(), String> {
        if self.mode != mode {
            self.requests += 1;
            let id = format!("{}{}", claude_cli::SET_MODE, self.requests);
            proc.write_line(&claude_cli::set_permission_mode(&id, mode))
                .await?;
            self.pending_modes += 1;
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

fn codex_sandbox<'a>(config: &'a ChatConfig, settings: &'a Settings) -> &'a str {
    [config.sandbox.trim(), settings.codex_sandbox.trim()]
        .into_iter()
        .find(|s| !s.is_empty())
        .unwrap_or("workspace-write")
}

fn agy_approves(config: &ChatConfig, settings: &Settings) -> bool {
    match config.permission_mode.trim() {
        "manual" | "plan" => false,
        "auto" | "bypassPermissions" | "acceptEdits" => true,
        _ => settings.agy_auto_approve,
    }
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
    team: Option<crate::team::Trace>,
    /// The local agent's credential for this message's team.
    team_authorization: Option<String>,
    resumed_codex: bool,
    cached: Option<u64>,
    api_key: bool,
    plan_window: bool,
    model: String,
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
    /// Whether a model names new chats.
    names: bool,
}

impl Turn {
    /// The same context for another turn of this session.
    fn renew(&self) -> Turn {
        Turn {
            session: self.session.clone(),
            sink: self.sink.clone(),
            settings: self.settings.clone(),
            cwd: self.cwd.clone(),
            has_folder: self.has_folder,
            client: self.client.clone(),
            runtime: self.runtime.clone(),
            progress: Mutex::new(TurnProgress::default()),
            cli_overrides: self.cli_overrides.clone(),
            net_overrides: self.net_overrides.clone(),
            mcp: self.mcp.clone(),
            usage_cache: self.usage_cache.clone(),
            model_windows: self.model_windows.clone(),
            names: self.names,
        }
    }
    fn set_tasks(&self, tasks: Vec<TaskInfo>) {
        *lock(&self.session.tasks) = tasks.clone();
        self.emit(ChatEvent::Tasks { tasks });
    }
    /// The CLI process is gone, and every subagent with it.
    fn lose_tasks(&self) {
        let mut tasks = lock(&self.session.tasks).clone();
        if !tasks.iter().any(TaskInfo::running) {
            return;
        }
        for task in tasks.iter_mut().filter(|t| t.running()) {
            task.status = TaskStatus::Stopped;
            task.activity = None;
            task.ended_at = Some(now_ms());
        }
        self.set_tasks(tasks);
    }
    /// Closes tool rows that will never get a result: all of them, except running background
    /// subagents and what happens inside those.
    fn settle_tools(&self, new_status: ToolStatus, text: &str) {
        let mut live: HashSet<String> = lock(&self.session.tasks)
            .iter()
            .filter(|t| t.running() && t.background)
            .filter_map(|t| t.call_id.clone())
            .collect();
        let mut settled = Vec::new();
        for item in self.data().items.iter_mut() {
            let ChatItem::Tool {
                call_id,
                status,
                output,
                parent,
                ..
            } = item
            else {
                continue;
            };
            if live.contains(call_id) || parent.as_ref().is_some_and(|p| live.contains(p)) {
                live.insert(call_id.clone());
                continue;
            }
            if matches!(status, ToolStatus::Pending | ToolStatus::Running) {
                *status = new_status;
                *output = Some(text.to_owned());
                settled.push((call_id.clone(), parent.clone()));
            }
        }
        for (call_id, parent) in settled {
            self.emit(ChatEvent::ToolResult {
                call_id,
                output: text.to_owned(),
                status: new_status,
                parent,
            });
        }
    }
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
    fn set_tool_args(&self, call_id: &str, new_args: &Value) {
        for item in self.data().items.iter_mut().rev() {
            if let ChatItem::Tool {
                call_id: id, args, ..
            } = item
                && id == call_id
            {
                *args = new_args.clone();
                return;
            }
        }
    }
    /// Levity's rules for the agent, where they apply: a git project, with the bridge running.
    fn guidelines(&self) -> Option<&'static str> {
        if !self.has_folder || self.mcp.is_none() {
            return None;
        }
        pull_request::guidelines(&self.cwd)
    }

    /// `text` for a CLI agent, with the rules in front if the conversation does not know them:
    /// it is older than they are, the user flipped the project's switch, or the CLI takes no
    /// system prompt (`agy`). A slash command must stay first in its message, so it goes as it is.
    fn with_rules(&self, text: &str, new_conversation: bool) -> String {
        let Some(rules) = self.guidelines() else {
            return text.to_owned();
        };
        if text.trim_start().starts_with('/') {
            return text.to_owned();
        }
        let on = rules == pull_request::GUIDELINES;
        let (known, agent) = {
            let mut data = self.data();
            (data.auto_pr.replace(on) == Some(on), data.config.agent)
        };
        if known || (new_conversation && agent != Agent::Agy) {
            return text.to_owned();
        }
        format!(
            "<levity_guidelines>\n{rules}\n\nThese replace earlier Levity guidelines. Project folder (`cwd`): {}\n</levity_guidelines>\n\n{text}",
            self.cwd.display()
        )
    }

    /// The user switched Claude's permission mode: its helpers follow.
    fn follow_mode(&self, mode: &str) {
        if let Some(crew) = lock(&self.session.crew).as_ref() {
            crew.allow(self.for_helpers(Rights::of_claude(mode)));
        }
    }

    /// The user's own setting for Antigravity, the only CLI without a sandbox, counts as well.
    fn for_helpers(&self, mut rights: Rights) -> Rights {
        rights.commands &= self.settings.agy_auto_approve;
        rights
    }

    /// What `lead` may do in this chat without asking.
    fn rights(&self, lead: Agent) -> Rights {
        let config = self.data().config.clone();
        match lead {
            Agent::Claude => Rights::of_claude(&claude_wants(&config, &self.settings).0),
            Agent::Codex => {
                let sandbox = codex_sandbox(&config, &self.settings);
                Rights {
                    write: sandbox != "read-only",
                    commands: sandbox == "danger-full-access",
                }
            }
            Agent::Agy => {
                let approved = agy_approves(&config, &self.settings);
                Rights {
                    write: approved
                        || matches!(
                            config.permission_mode.trim(),
                            "acceptEdits" | "accept-edits"
                        ),
                    commands: approved,
                }
            }
            // Every request to change something is already put to the user if they want that.
            Agent::Local => Rights {
                write: true,
                commands: config.approval == Approval::Auto,
            },
        }
    }

    /// The budget of this message and the rules that go with it, when `lead` has a team.
    fn lead_team(
        &self,
        team: Option<crate::team::TeamChoice>,
        lead: Agent,
    ) -> Option<(crate::team::Budget, String)> {
        self.mcp.as_ref()?;
        let rights = self.for_helpers(self.rights(lead));
        let (budget, rules) = team?.route(lead.name(), &self.settings, &self.cwd, rights, |id| {
            crate::mcp::CliAgentDelegate::resolve_binary(id, &self.settings).is_ok()
        });
        let (sink, session) = (self.sink.clone(), self.session.id.clone());
        budget
            .crew
            .watch(move |helpers| sink.emit(&session, ChatEvent::Team { helpers }));
        *lock(&self.session.crew) = Some(budget.crew.clone());
        lock(&self.progress).team = Some(budget.trace.clone());
        Some((budget, rules))
    }

    /// `text` with the team rules in front, for a CLI whose system prompt cannot change per message.
    /// They are repeated only when they differ from what the conversation was last told.
    fn with_team(&self, text: String, rules: Option<&str>, new_conversation: bool) -> String {
        let Some(rules) = rules else { return text };
        let mut data = self.data();
        if text.trim_start().starts_with('/') {
            // A command goes as it is, and may drop the rules from the context (`/compact`).
            data.team_rules = None;
            return text;
        }
        if data.team_rules.replace(rules.to_owned()).as_deref() == Some(rules) && !new_conversation
        {
            return text;
        }
        format!(
            "<levity_team>\n{rules}\n\nThese replace earlier Levity team rules and apply to every user message, each with a fresh allowance, until new ones arrive. Project folder (`cwd` for ask_agent): {}\n</levity_team>\n\n{text}",
            self.cwd.display()
        )
    }

    fn notice(&self, level: Level, text: String) {
        self.data().items.push(ChatItem::Notice {
            level,
            text: text.clone(),
            wake: false,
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
                suggestions,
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
                    always: claude_cli::suggestion_label(&suggestions),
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
            CliOut::ClaudeInit { model, api_key } => {
                let mut progress = lock(&self.progress);
                progress.model = model;
                progress.api_key = api_key;
            }
            CliOut::Usage {
                cached,
                prompt,
                completion,
                cost_usd,
                context,
                context_limit,
            } => {
                let mut progress = lock(&self.progress);
                add(&mut progress.cached, cached);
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
                if agent == Agent::Claude && matches!(window.label.as_str(), "5h" | "7d") {
                    lock(&self.progress).plan_window = true;
                }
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
                    if let Some(existing) =
                        entry.windows.iter_mut().find(|w| w.label == window.label)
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
            CliOut::Tasks(tasks) => self.set_tasks(tasks),
            // Answered by the loop that owns the process.
            CliOut::Withdrawn { .. } | CliOut::Mode(_) | CliOut::Control { .. } => {}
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
    /// Off in tests that count the calls of a fake model.
    names: AtomicBool,
}

impl ChatManager {
    #[cfg(all(target_os = "macos", feature = "memory-probe"))]
    pub fn memory_counts(&self) -> Option<(usize, usize)> {
        let sessions = self.sessions.try_lock().ok()?;
        let mut busy = 0;
        for session in sessions.values() {
            if session.turn.try_lock().ok()?.is_some()
                || session.tasks.try_lock().ok()?.iter().any(TaskInfo::running)
            {
                busy += 1;
            }
        }
        Some((sessions.len(), busy))
    }

    pub fn new(app_data_dir: &Path) -> Self {
        if let Err(e) = crate::usage::maintain(&app_data_dir.join("conversations")) {
            eprintln!("levity: usage privacy settings: {e}");
        }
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
            names: AtomicBool::new(!cfg!(test)),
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
        let mut settings = settings.normalized();
        crate::credentials::save(&self.settings_path, &self.settings(), &mut settings)?;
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

    pub fn usage_history(&self) -> Result<Vec<crate::usage::Record>, String> {
        crate::usage::history(&self.dir).map_err(|e| e.to_string())
    }

    fn path(&self, id: &str) -> PathBuf {
        self.dir.join(format!("{id}.json"))
    }

    fn read_stored(&self, id: &str) -> Result<StoredConversation, String> {
        self.read_file(id).map(|mut stored| {
            close_unfinished(&mut stored.items);
            // The on-disk format contains both transcript and provider history.
            // Share matching image bytes even if compaction removed older turns.
            let mut attachments = HashSet::new();
            for item in &stored.items {
                if let ChatItem::User { images, .. } = item {
                    attachments.extend(images.iter().map(|image| image.data.clone()));
                }
            }
            for message in &mut stored.messages {
                if let Message::User { images, .. } = message {
                    for image in images {
                        if let Some(data) = attachments.get(&image.data) {
                            image.data = data.clone();
                        }
                    }
                }
            }
            stored
        })
    }

    fn read_file(&self, id: &str) -> Result<StoredConversation, String> {
        valid_id(id)?;
        let file = std::fs::File::open(self.path(id))
            .map_err(|_| format!("Conversation {id} not found"))?;
        let chat: StoredConversation = serde_json::from_reader(std::io::BufReader::new(file))
            .map_err(|e| format!("Conversation {id} is corrupt: {e}"))?;
        if chat.id != id {
            return Err(format!("Conversation {id} has a mismatched id"));
        }
        Ok(chat)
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
                    unnamed: true,
                    config,
                    items: Vec::new(),
                    messages: Vec::new(),
                    claude_session: None,
                    codex_thread: None,
                    agy_conversation: None,
                    auto_pr: None,
                    team_rules: None,
                    context_tokens: None,
                    created_at: now,
                    updated_at: now,
                }
            }
        };
        let id = stored.id.clone();
        lock(&self.sessions).insert(id.clone(), Self::new_session(stored));
        Ok(id)
    }

    /// Opens a saved conversation with its own config and returns it, reading the file once.
    /// A chat that is already open, busy or not, is returned as it is.
    pub fn resume(&self, id: &str) -> Result<Conversation, String> {
        if let Ok(live) = self.session(id) {
            return Ok(Conversation::from(&*lock(&live.data)));
        }
        let stored = self.read_stored(id)?;
        let mut sessions = lock(&self.sessions);
        // Deleted while it was being read: do not bring it back.
        if !self.path(id).exists() {
            return Err(format!("Conversation {id} not found"));
        }
        let session = sessions
            .entry(stored.id.clone())
            .or_insert_with(|| Self::new_session(stored))
            .clone();
        drop(sessions);
        Ok(Conversation::from(&*lock(&session.data)))
    }

    fn new_session(stored: StoredConversation) -> Arc<Session> {
        Arc::new(Session {
            id: stored.id.clone(),
            data: Mutex::new(stored),
            turn: Mutex::new(None),
            approvals: Mutex::new(HashMap::new()),
            claude: tokio::sync::Mutex::new(None),
            config_changed: tokio::sync::Notify::new(),
            network_warned: AtomicBool::new(false),
            idle: Mutex::new(CancellationToken::new()),
            commands: Mutex::new(None),
            context: AtomicU64::new(0),
            tasks: Mutex::new(Vec::new()),
            crew: Mutex::new(None),
            cli_pid: Arc::new(AtomicU32::new(0)),
            closed: AtomicBool::new(false),
            deleted: AtomicBool::new(false),
        })
    }

    pub fn send(
        &self,
        id: &str,
        text: String,
        images: Vec<Image>,
        folder: Option<PathBuf>,
        sink: Arc<dyn EventSink>,
    ) -> Result<(), String> {
        self.send_with_team(None, id, text, images, folder, sink)
    }

    pub fn send_with_team(
        &self,
        team: Option<crate::team::TeamChoice>,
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
            // A local model answers one request at a time: there the name comes after the answer.
            if agent != Agent::Local {
                tauri::async_runtime::spawn(name_chat(turn.clone(), path.clone()));
            }
            probe_network(&turn, agent);
            let before = match turn.guidelines() {
                Some(_) => pull_request::snapshot(turn.cwd.clone()).await,
                None => None,
            };
            let mut outcome = match agent {
                Agent::Local => tokio::select! {
                    result = run_turn(&turn, &path, team) => result.map_err(Some),
                    _ = cancel.cancelled() => Err(None),
                },
                // The CLIs are interrupted through their protocol, not by dropping the future.
                Agent::Claude => claude_turn(&turn, &text, &images, &cancel, team).await,
                Agent::Codex => codex_turn(&turn, &text, &images, &cancel, team).await,
                Agent::Agy => agy_turn(&turn, &text, &images, &cancel, team).await,
            };
            settle_crew(&turn, &mut outcome, &cancel).await;
            if let (Ok(()), Some(before)) = (&outcome, before)
                && let Some(after) = pull_request::snapshot(turn.cwd.clone()).await
                && let Some(text) =
                    pull_request::reminder(&before, &after, pull_request::enabled(&turn.cwd))
            {
                turn.notice(Level::Info, text);
            }
            // Set before the turn is released, so the next message can always cancel it.
            let idle = CancellationToken::new();
            *lock(&turn.session.idle) = idle.clone();
            finish_turn(&turn, outcome, started, &path);
            if agent == Agent::Local {
                name_chat(turn.clone(), path.clone()).await;
            }
            if agent == Agent::Claude {
                watch_claude(&turn, &path, &idle).await;
            }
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
            names: self.names.load(Ordering::SeqCst),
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
        write_json(&self.path(id), &stored)?;
        if let Some(session) = live {
            *lock(&session.data) = stored;
        }
        Ok(())
    }

    /// Stops the running turn. Between turns, refuses whatever a background agent is asking.
    pub fn stop(&self, id: &str) -> Result<(), String> {
        let session = self.session(id)?;
        match lock(&session.turn).as_ref() {
            Some(cancel) => cancel.cancel(),
            None => lock(&session.approvals).clear(),
        }
        Ok(())
    }

    /// Stops one subagent or background task of a Claude chat.
    pub fn stop_task(&self, id: &str, task_id: &str) -> Result<(), String> {
        let session = self.session(id)?;
        if task_id.starts_with(crate::crew::TASK_PREFIX) {
            let crew = lock(&session.crew).clone();
            return match crew {
                Some(crew) if crew.stop_one(task_id) => Ok(()),
                _ => Err("This helper is not working any more".into()),
            };
        }
        let sent = lock(&session.commands)
            .as_ref()
            .is_some_and(|tx| tx.send(ClaudeCommand::StopTask(task_id.to_owned())).is_ok());
        if sent {
            Ok(())
        } else {
            Err("The agent is not running any more".into())
        }
    }

    pub fn approve(
        &self,
        id: &str,
        call_id: &str,
        decision: impl Into<Decision>,
    ) -> Result<(), String> {
        if let Some(tx) = lock(&self.session(id)?.approvals).remove(call_id) {
            let _ = tx.send(decision.into());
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
        session.closed.store(true, Ordering::SeqCst);
        lock(&session.idle).cancel();
        let running = lock(&session.turn).clone();
        if running.is_none() {
            // Between turns nothing is left to wait for, but background agents may be running.
            session.kill_cli();
        }
        match running {
            // The cancelled task persists the conversation itself when it winds down.
            Some(cancel) => cancel.cancel(),
            None => persist(&lock(&session.data), &self.path(id))?,
        }
        Ok(())
    }

    pub fn close_all(&self) {
        let sessions: Vec<Arc<Session>> = lock(&self.sessions).drain().map(|(_, s)| s).collect();
        for session in sessions {
            session.closed.store(true, Ordering::SeqCst);
            lock(&session.idle).cancel();
            if let Some(cancel) = lock(&session.turn).as_ref() {
                cancel.cancel();
            }
            // The app is exiting: running turns get no time to wind down, so save what is
            // there and end the CLIs, which would otherwise go on without a window.
            if !session.deleted.load(Ordering::SeqCst) {
                let _ = persist(&lock(&session.data), &self.path(&session.id));
            }
            session.kill_cli();
        }
    }

    pub fn history(&self) -> Vec<ConversationSummary> {
        let mut list: Vec<ConversationSummary> = std::fs::read_dir(&self.dir)
            .into_iter()
            .flatten()
            .flatten()
            .filter(|e| e.path().extension().is_some_and(|x| x == "json"))
            .filter_map(|e| {
                // Only the header: transcripts can hold megabytes of images and tool output.
                let file = std::io::BufReader::new(std::fs::File::open(e.path()).ok()?);
                let c: StoredHeader = serde_json::from_reader(file).ok()?;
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
        self.read_stored(id).map(Conversation::from)
    }

    /// Gives a chat the user's own name, which then stays. Returns it as it was saved.
    pub fn rename(&self, id: &str, title: &str) -> Result<String, String> {
        let title = title.split_whitespace().collect::<Vec<_>>().join(" ");
        let title: String = title.chars().take(crate::naming::MAX_CHARS).collect();
        if title.is_empty() {
            return Err("A chat name cannot be empty".into());
        }
        let name = |data: &mut StoredConversation| {
            data.title = title.clone();
            data.unnamed = false;
            persist(data, &self.path(id))
        };
        match self.session(id) {
            Ok(live) => name(&mut lock(&live.data))?,
            Err(_) => name(&mut self.read_file(id)?)?,
        }
        Ok(title)
    }

    pub fn delete(&self, id: &str) -> Result<(), String> {
        valid_id(id)?;
        if let Some(session) = lock(&self.sessions).remove(id) {
            session.deleted.store(true, Ordering::SeqCst);
            session.closed.store(true, Ordering::SeqCst);
            lock(&session.idle).cancel();
            match lock(&session.turn).as_ref() {
                Some(cancel) => cancel.cancel(),
                None => session.kill_cli(),
            }
        }
        match std::fs::remove_file(self.path(id)) {
            Err(e) if e.kind() != std::io::ErrorKind::NotFound => Err(e.to_string()),
            _ => Ok(()),
        }
    }
}

/// Saved tool rows still open belong to a process that is gone: they will never finish.
fn close_unfinished(items: &mut [ChatItem]) {
    for item in items {
        if let ChatItem::Tool { status, output, .. } = item
            && (matches!(status, ToolStatus::Pending | ToolStatus::Running)
                || output.as_deref() == Some(claude_cli::BACKGROUND))
        {
            *status = ToolStatus::Error;
            *output = Some("Interrupted: the chat was closed before this finished".into());
        }
    }
}

fn persist(data: &StoredConversation, path: &Path) -> Result<(), String> {
    if data.items.is_empty() {
        return Ok(());
    }
    write_json(path, data)
}

fn save(turn: &Turn, path: &Path) {
    if turn.session.deleted.load(Ordering::SeqCst) {
        return;
    }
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

/// Ends the background helpers of a turn. If their lead finished without them they may complete
/// their part, so no file stays half written; Stop and errors end them at once.
async fn settle_crew(
    turn: &Turn,
    outcome: &mut Result<(), Option<String>>,
    cancel: &CancellationToken,
) {
    let Some(crew) = lock(&turn.session.crew).clone() else {
        return;
    };
    crew.rest(true);
    if outcome.is_ok() && crew.running() {
        turn.emit(ChatEvent::Status {
            text: "Waiting for helpers to finish their part".into(),
        });
        tokio::select! {
            _ = crew.idle() => {}
            _ = cancel.cancelled() => *outcome = Err(None),
        }
    }
    crew.stop();
    if outcome.is_ok() {
        for report in crew.leftovers() {
            let short: String = report
                .trim_start_matches("## ")
                .chars()
                .take(1500)
                .collect();
            turn.notice(
                Level::Info,
                format!("The lead did not read this result:\n{short}"),
            );
        }
    }
}

fn finish_turn(turn: &Turn, outcome: Result<(), Option<String>>, started: Instant, path: &Path) {
    let progress = std::mem::take(&mut *lock(&turn.progress));
    if let Some(id) = &progress.open_assistant {
        turn.emit(ChatEvent::AssistantEnd { id: id.clone() });
    }
    // With an API key the cache lasts minutes only, too short for a summary to help.
    let context = progress.context_tokens.filter(|_| !progress.api_key);
    turn.session
        .context
        .store(context.unwrap_or(0), Ordering::SeqCst);
    let agent = {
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
        }
        if data.config.agent == Agent::Local && progress.context_tokens.is_some() {
            data.context_tokens = progress.context_tokens;
        }
        data.config.agent
    };
    // A prompt of a background subagent stays open after a turn that ended well.
    if outcome.is_err() || agent != Agent::Claude {
        lock(&turn.session.approvals).clear();
    }
    match &outcome {
        Err(_) => turn.settle_tools(ToolStatus::Error, "Stopped"),
        // The agent finished without reporting these; nothing is running any more.
        Ok(()) if agent != Agent::Claude => {
            turn.settle_tools(ToolStatus::Error, "The agent never reported a result")
        }
        Ok(()) => {}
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
    let mut record = {
        let data = turn.data();
        crate::usage::Record {
            team: progress
                .team
                .map(|trace| std::mem::take(&mut *lock(&trace))),
            session: data.id.clone(),
            project: turn
                .has_folder
                .then(|| turn.cwd.to_string_lossy().into_owned()),
            agent,
            model: if progress.model.is_empty() {
                data.config.model.clone()
            } else {
                progress.model
            },
            ended: now_ms(),
            ms: started.elapsed().as_millis() as u64,
            per_turn: !progress.resumed_codex,
            input: progress.prompt_tokens,
            cached: progress.cached,
            output: progress.completion_tokens,
            billing: if progress.api_key {
                crate::usage::Billing::Api
            } else if progress.plan_window {
                crate::usage::Billing::Plan
            } else {
                crate::usage::Billing::Unknown
            },
            // Claude reports a dollar equivalent even for subscription turns.
            api_estimate: if progress.api_key {
                progress.cost_usd
            } else {
                None
            },
        }
    };
    let thread = turn.data().codex_thread.clone();
    let context_tokens = thread
        .and_then(|id| crate::usage::codex::complete(&mut record, &id))
        // A resumed thread reports the total of all its turns.
        .or(progress.context_tokens.filter(|_| !progress.resumed_codex));
    save(turn, path);
    if let Some(dir) = path.parent()
        && let Err(e) = crate::usage::append(dir, &record)
    {
        turn.notice(Level::Error, format!("Could not save usage: {e}"));
    }
    record.hide_unverified();
    *lock(&turn.session.turn) = None;
    let context_limit = progress.context_limit.or_else(|| {
        context_tokens?;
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
        prompt_tokens: record.input,
        completion_tokens: record.output,
        ms: record.ms,
        cost_usd: progress.cost_usd,
        context_tokens,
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
        data.items.push(ChatItem::User {
            text: text.to_owned(),
            images: images.to_vec(),
        });
        if data.unnamed {
            data.title = crate::naming::fallback(user_texts(&data.items));
        }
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

fn user_texts(items: &[ChatItem]) -> impl Iterator<Item = &str> {
    items.iter().filter_map(|item| match item {
        ChatItem::User { text, .. } => Some(text.as_str()),
        _ => None,
    })
}

/// Names a chat that has no name yet after its topic, with the small model of its agent. While
/// the user only said hello it stays unnamed, and the next message tries again.
async fn name_chat(turn: Arc<Turn>, path: PathBuf) {
    let (agent, question) = {
        let data = turn.data();
        if !data.unnamed || !turn.names {
            return;
        }
        let question = crate::naming::question(user_texts(&data.items));
        (data.config.agent, question)
    };
    let Some(question) = question else {
        return;
    };
    let reply = match agent {
        Agent::Local => ask_local(&turn, &question).await,
        _ => match turn.cli_binary(agent.name()) {
            Ok(binary) => crate::naming::ask(agent, &binary, &question).await,
            Err(e) => Err(e),
        },
    };
    let title = {
        let mut data = turn.data();
        // The user may have named, closed or deleted it meanwhile.
        if !data.unnamed || turn.session.closed.load(Ordering::SeqCst) {
            return;
        }
        match reply.and_then(|reply| crate::naming::parse(&reply)) {
            Ok(Some(name)) => {
                data.title = name;
                data.unnamed = false;
            }
            Ok(None) => data.title.clear(),
            // Offline, for example: the first request stands in until the next message.
            Err(e) => eprintln!("levity: chat name: {e}"),
        }
        let _ = persist(&data, &path);
        data.title.clone()
    };
    if !title.is_empty() {
        turn.emit(ChatEvent::Title { title });
    }
}

/// The model of a local chat names it too, so nothing leaves the Mac.
async fn ask_local(turn: &Turn, question: &str) -> Result<String, String> {
    let config = turn.data().config.clone();
    let provider = turn
        .settings
        .provider(&config.provider)
        .cloned()
        .ok_or("Unknown provider")?;
    let model = resolve_model(turn, &config).await?;
    let (provider, _busy) = serve(turn, provider, &model, &mut Some(model.clone())).await?;
    let reply = ask_model(turn, &provider, &model, crate::naming::PROMPT, question);
    tokio::time::timeout(std::time::Duration::from_secs(60), reply)
        .await
        .map_err(|_| "The model took too long")?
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

async fn run_turn(
    turn: &Turn,
    path: &Path,
    team: Option<crate::team::TeamChoice>,
) -> Result<(), String> {
    let team = turn
        .lead_team(team, Agent::Local)
        .zip(turn.mcp.as_ref())
        .map(|((budget, rules), bridge)| {
            let lease = bridge.team_lease();
            lease.set(budget);
            lock(&turn.progress).team_authorization = Some(lease.authorization.clone());
            (lease, rules)
        });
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
        let mut system = system_prompt(
            config.tools,
            &turn.cwd,
            turn.has_folder,
            &turn.settings.system_prompt,
            &model,
        );
        if config.tools
            && let Some(rules) = turn.guidelines()
        {
            system.push_str("\n\n");
            system.push_str(rules);
        }
        if config.tools
            && let Some((_, rules)) = &team
        {
            system.push_str("\n\n");
            system.push_str(rules);
        }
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
    let request = format!("Summarize this conversation:\n\n{transcript}");
    let text = ask_model(turn, provider, model, SUMMARY_PROMPT, &request).await?;
    if text.trim().is_empty() {
        return Err("The model returned an empty summary".into());
    }
    Ok(with_summary(&text, &messages[start..]))
}

/// One question outside the conversation, without tools or thinking.
async fn ask_model(
    turn: &Turn,
    provider: &Provider,
    model: &str,
    system: &str,
    question: &str,
) -> Result<String, String> {
    let request = [Message::User {
        content: question.to_owned(),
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
        system,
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
    Ok(text)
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
    let decision: Decision = if ask {
        let (tx, rx) = oneshot::channel();
        lock(&turn.session.approvals).insert(call.id.clone(), tx);
        turn.emit(ChatEvent::Approval {
            call_id: call.id.clone(),
            name: call.name.clone(),
            args: call.arguments.clone(),
            summary: summary.clone(),
            parent: None,
            always: None,
        });
        turn.emit(ChatEvent::State {
            state: SessionState::Waiting,
        });
        let decision = rx.await.unwrap_or_default();
        turn.emit(ChatEvent::State {
            state: SessionState::Working,
        });
        decision
    } else {
        true.into()
    };
    let (output, status) = if !decision.allow {
        (decision.denial(), ToolStatus::Denied)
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
                team: turn
                    .mcp
                    .clone()
                    .zip(lock(&turn.progress).team_authorization.clone()),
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

/// How long the user's own turn may take to begin after a turn the CLI had started by itself.
const OWN_TURN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);

async fn sleep_until(at: Option<tokio::time::Instant>) {
    match at {
        Some(at) => tokio::time::sleep_until(at).await,
        None => std::future::pending().await,
    }
}

impl ClaudeProcess {
    fn new(
        turn: &Turn,
        proc: CliProcess,
        key: Vec<String>,
        resuming: bool,
        live: LiveOptions,
        team: Option<crate::mcp::TeamLease>,
    ) -> Self {
        let (decide, decisions) = mpsc::unbounded_channel();
        let (command_tx, commands) = mpsc::unbounded_channel();
        *lock(&turn.session.commands) = Some(command_tx);
        ClaudeProcess {
            _pid: PidGuard::new(&turn.session.cli_pid, proc.pid),
            proc,
            mapper: ClaudeMapper::new(&turn.cwd),
            key,
            resuming,
            live,
            backlog: VecDeque::new(),
            held: Vec::new(),
            asked: HashMap::new(),
            decide,
            decisions,
            commands,
            requests: 0,
            team,
        }
    }

    fn release_held(&mut self, turn: &Turn, call_id: &str) {
        let is =
            |out: &CliOut| matches!(out, CliOut::ToolCall { call_id: id, .. } if id == call_id);
        if let Some(i) = self.held.iter().position(|(_, out)| is(out)) {
            let (_, call) = self.held.remove(i);
            turn.apply_cli(Agent::Claude, call);
        }
    }

    fn flush_at(&self) -> Option<tokio::time::Instant> {
        self.held.first().map(|(at, _)| *at + APPROVAL_GRACE)
    }

    fn flush_held(&mut self, turn: &Turn) {
        let now = tokio::time::Instant::now();
        while self
            .held
            .first()
            .is_some_and(|(at, _)| *at + APPROVAL_GRACE <= now)
        {
            let (_, call) = self.held.remove(0);
            turn.apply_cli(Agent::Claude, call);
        }
    }

    /// Applies one output line. `Some(error)` means it ended a turn. `resting` is the state to
    /// return to when nothing is waiting for the user.
    async fn feed(
        &mut self,
        turn: &Turn,
        line: &str,
        resting: SessionState,
    ) -> Option<Option<String>> {
        let mut done = None;
        let outs = self.mapper.feed_line(line);
        for reply in std::mem::take(&mut self.mapper.replies) {
            let _ = self.proc.write_line(&reply).await;
        }
        for out in outs {
            // A subagent's activity shows its Task/Agent call has started: release it first so
            // the UI has the parent row.
            if let CliOut::ToolCall {
                parent: Some(p), ..
            }
            | CliOut::Approval {
                parent: Some(p), ..
            }
            | CliOut::ToolResult {
                parent: Some(p), ..
            }
            | CliOut::SubagentText { parent: p, .. } = &out
            {
                self.release_held(turn, p);
            }
            match out {
                CliOut::ToolCall { .. } => self.held.push((tokio::time::Instant::now(), out)),
                CliOut::Approval {
                    ref request_id,
                    ref call_id,
                    ref name,
                    ref args,
                    ref summary,
                    ref parent,
                    ref suggestions,
                } => {
                    self.held.retain(
                        |(_, h)| !matches!(h, CliOut::ToolCall { call_id: id, .. } if id == call_id),
                    );
                    self.asked.insert(
                        call_id.clone(),
                        Asked {
                            request_id: request_id.clone(),
                            name: name.clone(),
                            args: args.clone(),
                            summary: summary.clone(),
                            parent: parent.clone(),
                            suggestions: suggestions.clone(),
                        },
                    );
                    let (tx, rx) = oneshot::channel();
                    lock(&turn.session.approvals).insert(call_id.clone(), tx);
                    let decide = self.decide.clone();
                    let (request, call) = (request_id.clone(), call_id.clone());
                    tokio::spawn(async move {
                        // Dropped unanswered (Stop): refuse.
                        let decision = rx.await.unwrap_or_default();
                        let _ = decide.send((request, call, decision));
                    });
                    turn.apply_cli(Agent::Claude, out);
                }
                CliOut::Withdrawn { request_id } => {
                    let call = self
                        .asked
                        .iter()
                        .find(|(_, a)| a.request_id == request_id)
                        .map(|(id, _)| id.clone());
                    if let Some(call_id) = call {
                        let parent = self.asked.remove(&call_id).and_then(|a| a.parent);
                        lock(&turn.session.approvals).remove(&call_id);
                        turn.apply_cli(
                            Agent::Claude,
                            CliOut::ToolResult {
                                call_id,
                                output: "Claude no longer needs an answer".into(),
                                status: ToolStatus::Denied,
                                parent,
                            },
                        );
                        self.emit_state(turn, resting);
                    }
                }
                CliOut::Mode(mode) => {
                    if self.live.pending_modes == 0 && self.live.mode != mode {
                        self.adopt_mode(turn, mode);
                    }
                }
                CliOut::Control { request_id, error } => {
                    if request_id.starts_with(claude_cli::SET_MODE) {
                        self.live.pending_modes = self.live.pending_modes.saturating_sub(1);
                    } else if let Some(error) = error {
                        turn.notice(Level::Error, format!("Could not stop the agent: {error}"));
                    }
                }
                CliOut::ToolResult { ref call_id, .. } => {
                    self.release_held(turn, call_id);
                    turn.apply_cli(Agent::Claude, out);
                }
                CliOut::TurnDone(error) => {
                    for (_, call) in std::mem::take(&mut self.held) {
                        turn.apply_cli(Agent::Claude, call);
                    }
                    turn.end_assistant();
                    done = Some(error);
                }
                CliOut::Session(_) => {
                    self.resuming = false;
                    turn.apply_cli(Agent::Claude, out);
                }
                other => turn.apply_cli(Agent::Claude, other),
            }
        }
        done
    }

    fn emit_state(&self, turn: &Turn, resting: SessionState) {
        turn.emit(ChatEvent::State {
            state: if self.asked.is_empty() {
                resting
            } else {
                SessionState::Waiting
            },
        });
    }

    /// The CLI now runs in `mode`: remember it and show it.
    fn adopt_mode(&mut self, turn: &Turn, mode: String) {
        self.live.mode = mode.clone();
        turn.follow_mode(&mode);
        turn.data().config.permission_mode = mode.clone();
        turn.emit(ChatEvent::Mode { mode });
    }

    /// Passes the user's decision on to the CLI.
    async fn decide(
        &mut self,
        turn: &Turn,
        (request_id, call_id, decision): (String, String, Decision),
        resting: SessionState,
    ) -> Result<(), String> {
        // Withdrawn meanwhile, or asked again under the same call id.
        if self
            .asked
            .get(&call_id)
            .is_none_or(|a| a.request_id != request_id)
        {
            return Ok(());
        }
        let Some(asked) = self.asked.remove(&call_id) else {
            return Ok(());
        };
        let response = claude_cli::permission_response(
            &request_id,
            &decision,
            &asked.args,
            &asked.suggestions,
        );
        self.proc.write_line(&response).await?;
        if decision.allow
            && let Some(mode) = decision.mode.clone().filter(|m| !m.trim().is_empty())
        {
            // The CLI picks its own mode when a plan is approved, so always say which one.
            self.live.mode.clear();
            let model = self.live.model.clone();
            self.live.sync(&mut self.proc, &mode, &model).await?;
            self.adopt_mode(turn, mode);
        }
        self.emit_state(turn, resting);
        if decision.allow {
            let args = claude_cli::answered_input(&decision, &asked.args);
            turn.set_tool(&call_id, ToolStatus::Running, None);
            turn.set_tool_args(&call_id, &args);
            turn.emit(ChatEvent::ToolCall {
                call_id,
                name: asked.name,
                args,
                summary: asked.summary,
                parent: asked.parent,
            });
        } else {
            self.mapper.mark_denied(&call_id);
        }
        Ok(())
    }

    async fn command(&mut self, command: ClaudeCommand) -> Result<(), String> {
        let ClaudeCommand::StopTask(task_id) = command;
        self.requests += 1;
        let id = format!("{}{}", claude_cli::STOP_TASK, self.requests);
        self.proc
            .write_line(&claude_cli::stop_task(&id, &task_id))
            .await
    }

    async fn sync_config(&mut self, turn: &Turn) -> Result<(), String> {
        let (mode, model) = claude_wants(&turn.data().config, &turn.settings);
        turn.follow_mode(&mode);
        self.live.sync(&mut self.proc, &mode, &model).await
    }
}

/// How a Claude turn ended, and whether the process must be discarded.
struct ClaudeEnd {
    outcome: Result<(), Option<String>>,
    discard: bool,
}

/// What begins a turn.
enum ClaudeStart<'a> {
    User(&'a str, &'a [Image]),
    /// The CLI started working by itself; this is its first line.
    Woken(String),
}

async fn claude_turn(
    turn: &Turn,
    text: &str,
    images: &[Image],
    cancel: &CancellationToken,
    team: Option<crate::team::TeamChoice>,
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
    // Take the process over from the between-turns loop.
    lock(&turn.session.idle).cancel();
    let mut slot = turn.session.claude.lock().await;
    if let Some(current) = slot.as_mut() {
        let alive = current.proc.alive();
        let only_effort = current.key[..2] == key[..2];
        if alive && current.key != key && only_effort && turn.session.has_running_tasks() {
            // A restart would kill the background agents: finish those first.
            turn.notice(
                Level::Info,
                "The new effort applies once the background agents are done.".into(),
            );
        } else if !alive || current.key != key {
            current.proc.kill().await;
            *slot = None;
            turn.lose_tasks();
            turn.settle_tools(ToolStatus::Error, "Stopped: Claude was restarted");
        }
    }
    if slot.is_none() {
        let resume = turn.data().claude_session.clone();
        let lease = turn.mcp.as_ref().map(|b| b.team_lease());
        let mcp_cfg = turn
            .mcp
            .as_ref()
            .zip(lease.as_ref())
            .map(|(b, lease)| b.claude_mcp_config_as(&lease.authorization, &turn.cwd));
        let args = claude_cli::args_with_mcp(
            &mode,
            &model,
            &effort,
            resume.as_deref(),
            mcp_cfg.as_deref(),
            turn.guidelines(),
        );
        let limit = context::claude_env(&turn.settings);
        let mut proc = CliProcess::spawn_with(&binary, &args, &turn.cwd, limit).map_err(Some)?;
        proc.write_line(&claude_cli::initialize("levity-init"))
            .await
            .map_err(Some)?;
        let live = LiveOptions {
            mode: mode.clone(),
            model: model.clone(),
            requests: 0,
            pending_modes: 0,
        };
        *slot = Some(ClaudeProcess::new(
            turn,
            proc,
            key,
            resume.is_some(),
            live,
            lease,
        ));
    }
    let Some(claude) = slot.as_mut() else {
        return Err(Some("Claude did not start".into()));
    };
    let new_conversation = turn.data().claude_session.is_none();
    let mut rules = None;
    if let (Some((budget, text)), Some(lease)) = (turn.lead_team(team, Agent::Claude), &claude.team)
    {
        lease.set(budget);
        rules = Some(text);
    }
    let text = turn.with_rules(text, new_conversation);
    let text = &turn.with_team(text, rules.as_deref(), new_conversation);
    // A reused process may still run with an older permission mode or model.
    let end = match claude.live.sync(&mut claude.proc, &mode, &model).await {
        Ok(()) => drive_claude(turn, claude, ClaudeStart::User(text, images), cancel).await,
        Err(e) => ClaudeEnd {
            outcome: Err(Some(e)),
            discard: true,
        },
    };
    if end.discard {
        discard_claude(turn, &mut slot).await;
    }
    end.outcome
}

async fn discard_claude(turn: &Turn, slot: &mut Option<ClaudeProcess>) {
    if let Some(mut gone) = slot.take() {
        gone.proc.kill().await;
    }
    turn.lose_tasks();
}

async fn drive_claude(
    turn: &Turn,
    claude: &mut ClaudeProcess,
    start: ClaudeStart<'_>,
    cancel: &CancellationToken,
) -> ClaudeEnd {
    let fail = |message: String| ClaudeEnd {
        outcome: Err(Some(message)),
        discard: true,
    };
    claude.mapper.begin_turn();
    let users = matches!(start, ClaudeStart::User(..));
    match start {
        ClaudeStart::User(text, images) => {
            if let Some(tasks) = claude.mapper.forget_finished() {
                turn.set_tasks(tasks);
            }
            let message = claude_cli::user_message(text, images);
            if let Err(e) = claude.proc.write_line(&message).await {
                return fail(e);
            }
        }
        ClaudeStart::Woken(line) => claude.backlog.push_front(line),
    }
    let mut stop_deadline: Option<tokio::time::Instant> = None;
    // Set when a turn the CLI had started by itself ended before the user's own one began.
    let mut own_turn_by: Option<tokio::time::Instant> = None;
    loop {
        if let Some(line) = claude.backlog.pop_front() {
            if own_turn_by.is_some() && claude_cli::starts_turn(&line) {
                own_turn_by = None;
            }
            let Some(error) = claude.feed(turn, &line, SessionState::Working).await else {
                continue;
            };
            if users && claude.mapper.own_turn_result && stop_deadline.is_none() {
                if let Some(error) = error {
                    turn.notice(Level::Error, error);
                }
                own_turn_by = Some(tokio::time::Instant::now() + OWN_TURN_GRACE);
                continue;
            }
            let outcome = match (stop_deadline.is_some(), error) {
                (true, _) => Err(None),
                (false, Some(e)) => Err(Some(e)),
                (false, None) => Ok(()),
            };
            return ClaudeEnd {
                outcome,
                discard: false,
            };
        }
        let flush_at = claude.flush_at();
        tokio::select! {
            line = claude.proc.lines.recv() => {
                let Some(line) = line else {
                    let mut message = claude.proc.exit_message("Claude").await;
                    if stop_deadline.is_some() {
                        return ClaudeEnd { outcome: Err(None), discard: true };
                    }
                    if claude.resuming {
                        turn.data().claude_session = None;
                        message.push_str("\nCould not resume the Claude session; your next message starts a new one.");
                    }
                    return fail(message);
                };
                claude.backlog.push_back(line);
            }
            Some(decision) = claude.decisions.recv() => {
                if let Err(e) = claude.decide(turn, decision, SessionState::Working).await {
                    return fail(e);
                }
            }
            Some(command) = claude.commands.recv() => {
                if let Err(e) = claude.command(command).await {
                    return fail(e);
                }
            }
            _ = turn.session.config_changed.notified() => {
                if let Err(e) = claude.sync_config(turn).await {
                    return fail(e);
                }
            }
            _ = cancel.cancelled(), if stop_deadline.is_none() => {
                claude.mapper.interrupted = true;
                stop_deadline = Some(tokio::time::Instant::now() + STOP_GRACE);
                // Unanswered permission prompts are part of the interrupted turn.
                lock(&turn.session.approvals).clear();
                if claude.proc.write_line(&claude_cli::interrupt("levity-interrupt")).await.is_err() {
                    return ClaudeEnd { outcome: Err(None), discard: true };
                }
            }
            _ = sleep_until(stop_deadline) => {
                // The CLI did not wind down: SIGINT, then kill.
                crate::cli::signal_group(claude.proc.pid, libc::SIGINT);
                if tokio::time::timeout(STOP_GRACE, claude.proc.child.wait()).await.is_err() {
                    claude.proc.kill().await;
                }
                return ClaudeEnd { outcome: Err(None), discard: true };
            }
            // The CLI answered the message as part of its own turn.
            _ = sleep_until(own_turn_by) => {
                return ClaudeEnd { outcome: Ok(()), discard: false };
            }
            _ = sleep_until(flush_at) => claude.flush_held(turn),
        }
    }
}

/// What ended the wait between two turns.
enum IdleEnd {
    /// A user message (or closing the tab) needs the process.
    Yield,
    /// The CLI started a turn by itself with this line.
    Woken(String),
    /// A long conversation takes a break: summarize it while it is still cached.
    Condense,
    Died(String),
}

/// Looks after the Claude process between turns. Background subagents go on after the turn that
/// started them: their progress, results and permission prompts are applied as they arrive, and
/// when one finishes the CLI starts a turn by itself, which runs here like any other.
async fn watch_claude(turn: &Turn, path: &Path, idle: &CancellationToken) {
    let session = &turn.session;
    let mut slot = tokio::select! {
        biased;
        _ = idle.cancelled() => return,
        slot = session.claude.lock() => slot,
    };
    loop {
        if session.closed.load(Ordering::SeqCst) {
            return;
        }
        let Some(claude) = slot.as_mut() else { return };
        match idle_claude(turn, claude, path, idle).await {
            IdleEnd::Yield => return,
            IdleEnd::Died(message) => {
                let lost = session.has_running_tasks();
                discard_claude(turn, &mut slot).await;
                turn.settle_tools(ToolStatus::Error, "Stopped: Claude exited");
                if lost {
                    turn.notice(Level::Error, message);
                }
                turn.emit(ChatEvent::State {
                    state: SessionState::Idle,
                });
                save(turn, path);
                return;
            }
            end => {
                let cancel = CancellationToken::new();
                {
                    let mut current = lock(&session.turn);
                    if current.is_some() {
                        // A message is being sent right now: its turn takes over from here.
                        if let IdleEnd::Woken(line) = end {
                            claude.backlog.push_front(line);
                        }
                        return;
                    }
                    *current = Some(cancel.clone());
                }
                let woken = turn.renew();
                let started = Instant::now();
                let (start, text) = match end {
                    IdleEnd::Woken(line) => (ClaudeStart::Woken(line), claude.mapper.wake_reason()),
                    _ => {
                        // The summary may drop the team rules, like `/compact` by hand.
                        woken.data().team_rules = None;
                        (
                            ClaudeStart::User(context::CONDENSE, &[]),
                            context::CONDENSED.to_owned(),
                        )
                    }
                };
                let condensing = matches!(start, ClaudeStart::User(..));
                woken.data().items.push(ChatItem::Notice {
                    level: Level::Info,
                    text: text.clone(),
                    wake: true,
                });
                woken.emit(ChatEvent::State {
                    state: SessionState::Working,
                });
                woken.emit(ChatEvent::Wake { text });
                if let Some(crew) = lock(&session.crew).as_ref() {
                    crew.rest(false);
                }
                let mut end = drive_claude(&woken, claude, start, &cancel).await;
                if end.discard {
                    discard_claude(&woken, &mut slot).await;
                }
                settle_crew(&woken, &mut end.outcome, &cancel).await;
                finish_turn(&woken, end.outcome, started, path);
                if condensing {
                    // Once per break, whatever size the CLI reports now.
                    session.context.store(0, Ordering::SeqCst);
                }
            }
        }
    }
}

async fn idle_claude(
    turn: &Turn,
    claude: &mut ClaudeProcess,
    path: &Path,
    idle: &CancellationToken,
) -> IdleEnd {
    if !claude.asked.is_empty() {
        claude.emit_state(turn, SessionState::Idle);
    }
    let began = std::time::SystemTime::now();
    let long = turn.session.context.load(Ordering::SeqCst) >= context::WORTH_CONDENSING;
    let mut condense_at =
        (turn.settings.save_tokens && long).then(|| tokio::time::Instant::now() + context::BREAK);
    loop {
        while let Some(line) = claude.backlog.pop_front() {
            if claude_cli::starts_turn(&line) {
                return IdleEnd::Woken(line);
            }
            let running = |turn: &Turn| {
                lock(&turn.session.tasks)
                    .iter()
                    .filter(|t| t.running())
                    .count()
            };
            let before = running(turn);
            claude.feed(turn, &line, SessionState::Idle).await;
            if running(turn) < before {
                save(turn, path);
            }
        }
        let flush_at = claude.flush_at();
        let failed = tokio::select! {
            biased;
            _ = idle.cancelled() => return IdleEnd::Yield,
            line = claude.proc.lines.recv() => match line {
                Some(line) => {
                    claude.backlog.push_back(line);
                    Ok(())
                }
                None => Err(claude.proc.exit_message("Claude").await),
            },
            Some(decision) = claude.decisions.recv() => {
                claude.decide(turn, decision, SessionState::Idle).await
            }
            Some(command) = claude.commands.recv() => claude.command(command).await,
            _ = turn.session.config_changed.notified() => claude.sync_config(turn).await,
            _ = sleep_until(flush_at) => {
                claude.flush_held(turn);
                Ok(())
            }
            _ = sleep_until(condense_at) => {
                condense_at = None;
                let in_time = began.elapsed().is_ok_and(|passed| passed < context::TOO_LATE);
                if in_time && claude.asked.is_empty() && !turn.session.has_running_tasks() {
                    return IdleEnd::Condense;
                }
                Ok(())
            }
        };
        if let Err(message) = failed {
            return IdleEnd::Died(message);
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

/// Notices when a one-shot CLI (Codex, Antigravity) goes quiet or does not exit.
struct CliWatch {
    last_heard: tokio::time::Instant,
    next_report: tokio::time::Instant,
    /// Set once the turn is over: a child of the CLI can keep its output open for ever.
    close_at: Option<tokio::time::Instant>,
}

impl CliWatch {
    const QUIET: std::time::Duration = std::time::Duration::from_secs(60);

    fn new() -> Self {
        let now = tokio::time::Instant::now();
        CliWatch {
            last_heard: now,
            next_report: now + Self::QUIET,
            close_at: None,
        }
    }
    fn heard(&mut self) {
        self.last_heard = tokio::time::Instant::now();
        self.next_report = self.last_heard + Self::QUIET;
    }
    fn finished(&mut self) {
        self.close_at = Some(tokio::time::Instant::now() + STOP_GRACE);
    }
    fn report(&mut self) -> String {
        let now = tokio::time::Instant::now();
        self.next_report = now + Self::QUIET;
        format!(
            "No output for {} min (still running)",
            now.duration_since(self.last_heard).as_secs() / 60
        )
    }
}

async fn codex_turn(
    turn: &Turn,
    text: &str,
    images: &[Image],
    cancel: &CancellationToken,
    team: Option<crate::team::TeamChoice>,
) -> Result<(), Option<String>> {
    let config = turn.data().config.clone();
    let binary = turn.cli_binary("codex").map_err(Some)?;
    let files = TempImages::write(images).map_err(Some)?;
    let thread = turn.data().codex_thread.clone();
    lock(&turn.progress).resumed_codex = thread.is_some();
    let mut mcp_headers = turn
        .mcp
        .as_ref()
        .map(|b| b.codex_mcp_headers(&turn.cwd))
        .unwrap_or_default();
    let mut guidelines = turn.guidelines().map(str::to_owned);
    let mut lease = None;
    if let (Some((budget, instructions)), Some(bridge)) =
        (turn.lead_team(team, Agent::Codex), turn.mcp.as_ref())
    {
        let scoped = bridge.team_lease();
        scoped.set(budget);
        for (name, value) in &mut mcp_headers {
            if name == "Authorization" {
                value.clone_from(&scoped.authorization);
            }
        }
        lease = Some(scoped);
        if !text.trim_start().starts_with('/') {
            let rules = guidelines.get_or_insert_with(String::new);
            rules.push_str("\n\n");
            rules.push_str(&instructions);
        }
    }
    let _team_lease = lease;
    let context_option = context::codex_option(&turn.settings);
    let args = codex_cli::args(&codex_cli::ExecOptions {
        compact: context_option.as_deref(),
        thread: thread.as_deref(),
        sandbox: codex_sandbox(&config, &turn.settings),
        approval: &turn.settings.codex_approval,
        model: &config.model,
        effort: &config.effort,
        images: &files.1,
        mcp_url: turn.mcp.as_ref().map(|b| b.url()),
        mcp_headers: &mcp_headers,
        guidelines: guidelines.as_deref(),
    });
    let mut proc = CliProcess::spawn(&binary, &args, &turn.cwd).map_err(Some)?;
    if let Some(mut stdin) = proc.stdin.take() {
        use tokio::io::AsyncWriteExt;
        let prompt = if text.trim().is_empty() {
            "Describe the attached image."
        } else {
            text
        };
        let prompt = turn.with_rules(prompt, thread.is_none());
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let prefix = uuid::Uuid::new_v4().simple().to_string()[..8].to_owned();
    let mut mapper = CodexMapper::new(&turn.cwd, &prefix);
    let _pid = PidGuard::new(&turn.session.cli_pid, proc.pid);
    let mut done: Option<Option<String>> = None;
    let mut watch = CliWatch::new();
    loop {
        tokio::select! {
            line = proc.lines.recv() => {
                let Some(line) = line else { break };
                watch.heard();
                for out in mapper.feed_line(&line) {
                    if let CliOut::TurnDone(error) = out {
                        turn.end_assistant();
                        done = Some(error);
                        watch.finished();
                    } else {
                        turn.apply_cli(Agent::Codex, out);
                    }
                }
            }
            _ = sleep_until(watch.close_at) => break,
            _ = tokio::time::sleep_until(watch.next_report) => turn.emit(ChatEvent::Status {
                text: watch.report(),
            }),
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
    images: &[Image],
    cancel: &CancellationToken,
    team: Option<crate::team::TeamChoice>,
) -> Result<(), Option<String>> {
    if !images.is_empty() {
        const NO_IMAGES: &str = "Antigravity can't receive images from Levity yet";
        if text.trim().is_empty() {
            return Err(Some(format!(
                "{NO_IMAGES}. Describe it in words, or use another agent."
            )));
        }
        turn.notice(
            Level::Info,
            format!("{NO_IMAGES}; only your text was sent."),
        );
    }
    let config = turn.data().config.clone();
    let binary = turn.cli_binary("agy").map_err(Some)?;
    let conversation = turn.data().agy_conversation.clone();
    let auto_approve = agy_approves(&config, &turn.settings);
    let prompt = turn.with_rules(text, conversation.is_none());
    let team =
        turn.lead_team(team, Agent::Agy)
            .zip(turn.mcp.as_ref())
            .map(|((budget, rules), bridge)| {
                let lease = bridge.team_lease();
                lease.set(budget);
                (lease, rules)
            });
    let rules = team.as_ref().map(|(_, rules)| rules.as_str());
    let prompt = turn.with_team(prompt, rules, conversation.is_none());
    let args = agy_cli::args(&agy_cli::AgyOptions {
        prompt: &prompt,
        conversation: conversation.as_deref(),
        model: &config.model,
        auto_approve,
        sandbox: false,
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
    mapper.resumed = conversation.is_some();
    if config.model.is_empty() {
        lock(&turn.progress).model = agy_cli::configured_default_model().unwrap_or_default();
    }
    let _pid = PidGuard::new(&turn.session.cli_pid, proc.pid);
    let mut done: Option<Option<String>> = None;
    let mut watch = CliWatch::new();
    loop {
        tokio::select! {
            line = proc.lines.recv() => {
                let Some(line) = line else { break };
                watch.heard();
                for out in mapper.feed_line(&line) {
                    if let CliOut::TurnDone(error) = out {
                        turn.end_assistant();
                        done = Some(error);
                        watch.finished();
                    } else {
                        turn.apply_cli(Agent::Agy, out);
                    }
                }
            }
            _ = sleep_until(watch.close_at) => break,
            _ = tokio::time::sleep_until(watch.next_report) => turn.emit(ChatEvent::Status {
                text: watch.report(),
            }),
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

fn git_branch(cwd: &Path) -> Option<String> {
    let out = std::process::Command::new("git")
        .host_env()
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
    out.push_str(&format!("- OS: {}\n", crate::platform::os_description()));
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
            key_ref: None,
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
                ChatEvent::Wake { .. } => "wake",
                ChatEvent::Tasks { .. } => "tasks",
                ChatEvent::Team { .. } => "team",
                ChatEvent::Mode { .. } => "mode",
                ChatEvent::Title { .. } => "title",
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
            matches!(stored.items.last(), Some(ChatItem::Notice { level: Level::Info, text, .. }) if text == "Stopped")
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
        assert_eq!(civil_date(0), "1970-01-01");
        assert_eq!(civil_date(1_763_164_800_000), "2025-11-15");
        let dir = tempfile::tempdir().unwrap();
        let chat = system_prompt(false, dir.path(), false, "Be terse.", "m");
        assert!(chat.contains("helpful") && chat.ends_with("Be terse."));
        assert!(!chat.contains("edit_file"));
        let agent = system_prompt(true, dir.path(), false, "", "m");
        assert!(agent.contains("edit_file") && agent.contains("home directory"));
    }

    /// The next name the chat gets within some seconds.
    async fn next_title(
        rx: &mut tokio::sync::mpsc::UnboundedReceiver<ChatEvent>,
        secs: u64,
    ) -> Option<String> {
        let wait = std::time::Duration::from_secs(secs);
        while let Ok(Some(event)) = tokio::time::timeout(wait, rx.recv()).await {
            if let ChatEvent::Title { title } = event {
                return Some(title);
            }
        }
        None
    }

    #[tokio::test]
    async fn a_small_model_names_new_chats_and_leaves_other_names_alone() {
        // Says NONE to a greeting, fails while a file is there, and names the rest.
        const NAMES: &str = r#"
import sys, os
if "--no-session-persistence" in sys.argv:
    here = os.path.dirname(sys.argv[0])
    asked = sys.stdin.read().split("NONE.", 1)[1]
    open(os.path.join(here, "asked"), "w").write(" ".join(sys.argv[1:]) + asked)
    if os.path.exists(os.path.join(here, "offline")): sys.exit(1)
    print("**Login page hangs**" if "login" in asked else "NONE")
    sys.exit(0)
"#;
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.names.store(true, Ordering::SeqCst);
        let claude = FAKE_CLAUDE.replace("elif text == \"hello\":", "elif text:");
        let fake = script(bin.path(), "claude", &format!("{NAMES}{claude}"));
        manager.set_cli_path("claude", fake);
        let config = ChatConfig {
            agent: Agent::Claude,
            ..Default::default()
        };
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let send = |id: &str, text: &str| {
            manager
                .send(id, text.into(), vec![], None, sink.clone())
                .unwrap()
        };

        let id = manager.start(config.clone(), None).unwrap();
        send(&id, "yo");
        assert_eq!(next_title(&mut rx, 1).await, None);
        assert_eq!(manager.load(&id).unwrap().title, "");

        std::fs::write(bin.path().join("offline"), "").unwrap();
        send(&id, "can you fix the login? It hangs");
        assert_eq!(next_title(&mut rx, 10).await.unwrap(), "Fix the login");
        std::fs::remove_file(bin.path().join("offline")).unwrap();
        while next_title(&mut rx, 1).await.is_some() {}

        send(&id, "hello");
        assert_eq!(next_title(&mut rx, 10).await.unwrap(), "Login page hangs");
        let asked = std::fs::read_to_string(bin.path().join("asked")).unwrap();
        assert!(asked.contains("--model haiku") && asked.contains("It hangs"));

        // The name stays, also after the chat was closed and reopened.
        while next_title(&mut rx, 1).await.is_some() {}
        manager.close(&id).unwrap();
        manager.start(config.clone(), Some(id.clone())).unwrap();
        send(&id, "hello");
        assert_eq!(next_title(&mut rx, 1).await, None);
        assert_eq!(manager.history()[0].title, "Login page hangs");

        // A name from the user wins, before the first message and in the history.
        let own = manager.start(config, None).unwrap();
        assert_eq!(manager.rename(&own, "  My\n login ").unwrap(), "My login");
        send(&own, "fix the login");
        assert_eq!(next_title(&mut rx, 1).await, None);
        assert_eq!(manager.load(&own).unwrap().title, "My login");
        manager.close(&own).unwrap();
        manager.rename(&own, "Sign in").unwrap();
        assert_eq!(manager.load(&own).unwrap().title, "Sign in");
        assert!(manager.rename(&own, "  ").is_err());
    }

    #[tokio::test]
    async fn a_local_chat_is_named_by_its_own_model_after_the_answer() {
        let say = |text: &str| sse(&[serde_json::json!({"choices":[{"delta":{"content":text}}]})]);
        let (base, mut requests) =
            fake_server(vec![say("Done."), say("<think>hm</think>Dark mode switch")]).await;
        let data = tempfile::tempdir().unwrap();
        let manager = manager(data.path(), base);
        manager.names.store(true, Ordering::SeqCst);
        let config = ChatConfig {
            provider: "fake".into(),
            model: "test-model".into(),
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(
                &id,
                "Add a switch".into(),
                vec![],
                None,
                Arc::new(Collect(tx)),
            )
            .unwrap();
        assert_eq!(next_title(&mut rx, 10).await.unwrap(), "Dark mode switch");
        requests.recv().await.unwrap();
        let naming = requests.recv().await.unwrap();
        assert_eq!(naming["model"], "test-model");
        assert_eq!(naming["messages"][0]["content"], crate::naming::PROMPT);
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
def result(sub="success", size=10):
    out({"type":"result","subtype":sub,"is_error":sub!="success","total_cost_usd":0.01,"usage":{"input_tokens":3,"cache_read_input_tokens":size,"output_tokens":2,"iterations":[{"input_tokens":3,"cache_read_input_tokens":size}]}})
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
    elif text == "long":
        text_msg("ml", os.environ.get("CLAUDE_CODE_AUTO_COMPACT_WINDOW", "no limit"))
        result(size=150000)
    elif text.startswith("/compact Keep"):
        result(size=150000)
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
    elif text == "ask":
        qs = [{"question":"Which color?","header":"Color","multiSelect":False,"options":[{"label":"Red","description":""},{"label":"Blue","description":""}]}]
        out({"type":"control_request","request_id":"req-q","request":{"subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":qs},"tool_use_id":"toolu_q"}})
        reply = readline()["response"]["response"]
        if reply["behavior"] == "allow":
            answer = json.dumps(reply["updatedInput"]["answers"])
            out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_q","content":answer}]},"parent_tool_use_id":None})
        else:
            answer = reply["message"]
            out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_q","content":answer,"is_error":True}]},"parent_tool_use_id":None})
        text_msg("mq", answer)
        result()
    elif text == "plan":
        out({"type":"control_request","request_id":"req-p","request":{"subtype":"can_use_tool","tool_name":"ExitPlanMode","input":{"plan":"1. Do it"},"tool_use_id":"toolu_p"}})
        readline()
        ctl = readline()
        out({"type":"system","subtype":"status","status":None,"permissionMode":"default"})
        out({"type":"system","subtype":"status","status":None,"permissionMode":ctl["request"]["mode"]})
        out({"type":"control_response","response":{"subtype":"success","request_id":ctl["request_id"],"response":{}}})
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_p","content":"approved"}]},"parent_tool_use_id":None})
        text_msg("mp", "mode " + ctl["request"]["mode"])
        result()
    elif text == "always":
        out({"type":"control_request","request_id":"req-w","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"npm test"},"tool_use_id":"toolu_w2","permission_suggestions":[{"type":"addRules","behavior":"allow","rules":[{"toolName":"Bash","ruleContent":"npm test:*"}],"destination":"localSettings"}]}})
        reply = readline()["response"]["response"]
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_w2","content":"ok"}]},"parent_tool_use_id":None})
        text_msg("mw", json.dumps(reply.get("updatedPermissions")))
        result()
    elif text.startswith("bg"):
        task = {"task_id":"bg1","task_type":"local_agent","subagent_type":"Explore","description":"long job"}
        out({"type":"assistant","message":{"id":"m20","content":[{"type":"tool_use","id":"toolu_bg","name":"Agent","input":{"description":"long job","subagent_type":"Explore","prompt":"p","run_in_background":True}}]},"parent_tool_use_id":None})
        out({"type":"system","subtype":"background_tasks_changed","tasks":[task]})
        out({"type":"system","subtype":"task_started","tool_use_id":"toolu_bg","is_backgrounded":True,**task})
        out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_bg","content":"launched"}]},"parent_tool_use_id":None,"tool_use_result":{"isAsync":True,"status":"async_launched"}})
        text_msg("m21", "Launched")
        result()
        def finish(status="completed", summary="BANANA"):
            out({"type":"system","subtype":"task_notification","task_id":"bg1","tool_use_id":"toolu_bg","status":status,"summary":summary,"usage":{"total_tokens":900,"tool_uses":1}})
            out({"type":"system","subtype":"background_tasks_changed","tasks":[]})
        def wake(text):
            out({"type":"system","subtype":"init","session_id":"sess-1"})
            out({"type":"system","subtype":"status","status":"requesting"})
            text_msg("m-" + text, text)
            out({"type":"result","subtype":"success","is_error":False,"origin":{"kind":"task-notification"},"usage":{"input_tokens":1,"output_tokens":1}})
        time.sleep(0.2)
        if text == "bg":
            out({"type":"assistant","message":{"id":"m22","content":[{"type":"tool_use","id":"toolu_in","name":"Bash","input":{"command":"ls"}}]},"parent_tool_use_id":"toolu_bg","agent_id":"bg1"})
            out({"type":"system","subtype":"task_progress","task_id":"bg1","tool_use_id":"toolu_bg","description":"Running ls","usage":{"total_tokens":500,"tool_uses":1}})
            out({"type":"user","message":{"content":[{"type":"tool_result","tool_use_id":"toolu_in","content":"a.txt"}]},"parent_tool_use_id":"toolu_bg","agent_id":"bg1"})
            finish(); wake("It said BANANA")
        elif text == "bg ask":
            out({"type":"control_request","request_id":"req-b","request":{"subtype":"can_use_tool","tool_name":"Bash","input":{"command":"rm x"},"tool_use_id":"toolu_in","agent_id":"bg1"}})
            reply = readline()
            finish(summary=reply["response"]["response"]["behavior"]); wake("asked")
        elif text == "bg stop":
            req = readline()
            assert req["request"] == {"subtype":"stop_task","task_id":"bg1"}, req
            finish("stopped", "long job")
            out({"type":"control_response","response":{"subtype":"success","request_id":req["request_id"],"response":{}}})
        elif text == "bg overlap":
            readline(); finish(); wake("late report")
            time.sleep(0.2)
            out({"type":"system","subtype":"init","session_id":"sess-1"})
            out({"type":"system","subtype":"status","status":"requesting"})
            text_msg("m30", "your answer")
            result()
        elif text == "bg die":
            sys.stderr.write("boom\n"); sys.exit(3)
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
                ChatEvent::Wake { .. } => "wake",
                ChatEvent::Tasks { .. } => "tasks",
                ChatEvent::Team { .. } => "team",
                ChatEvent::Mode { .. } => "mode",
                ChatEvent::Title { .. } => "title",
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
        let rows = ChatManager::new(data.path()).usage_history().unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].session, id);
        assert_eq!(rows[0].cached, Some(10));
        assert_eq!(rows[0].api_estimate, None);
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
                data: png_b64().into(),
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

    #[tokio::test]
    async fn agents_hear_when_the_project_switch_changes() {
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().to_owned();
        crate::git_in(&dir, &["init", "-q"]).unwrap();
        let data = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(Settings::default), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent: Agent::Claude,
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, _rx) = tokio::sync::mpsc::unbounded_channel();
        let turn = manager.turn(
            manager.session(&id).unwrap(),
            Some(dir.clone()),
            Arc::new(Collect(tx)),
        );
        // A new conversation has the rules in its system prompt.
        assert_eq!(turn.with_rules("hi", true), "hi");
        assert_eq!(turn.with_rules("again", false), "again");
        pull_request::set_enabled(&dir, true).unwrap();
        // A command cannot carry the news; the next message does, once.
        assert_eq!(turn.with_rules("/compact", false), "/compact");
        let told = turn.with_rules("go on", false);
        assert!(told.contains(pull_request::GUIDELINES) && told.ends_with("go on"));
        assert_eq!(turn.with_rules("more", false), "more");
        pull_request::set_enabled(&dir, false).unwrap();
        assert!(turn.with_rules("x", false).contains("are OFF"));
        bridge.shutdown();
    }

    /// Records each message and asks Antigravity twice through the MCP config it was started with.
    const LEADING_CLAUDE: &str = r#"
import sys, json, os, urllib.request
here = os.path.dirname(sys.argv[0])
server = json.loads(sys.argv[sys.argv.index("--mcp-config") + 1])["mcpServers"]["levity"]
def ask(prompt, **more):
    body = {"jsonrpc":"2.0","id":1,"method":"tools/call","params":{"name":"ask_agent","arguments":{"agent":"agy","prompt":prompt,**more}}}
    req = urllib.request.Request(server["url"], json.dumps(body).encode(), {**server["headers"], "Content-Type":"application/json"})
    return json.loads(urllib.request.urlopen(req).read())["result"]
def out(v):
    sys.stdout.write(json.dumps(v) + "\n"); sys.stdout.flush()
for line in sys.stdin:
    msg = json.loads(line)
    if msg.get("type") == "control_request":
        out({"type":"control_response","response":{"subtype":"success","request_id":msg["request_id"],"response":{}}})
        continue
    content = msg["message"]["content"]
    text = content if isinstance(content, str) else " ".join(b.get("text","") for b in content)
    if text.endswith("build"):
        replies = [ask(text[-40:], allow_edits=True, files=["part.txt"])]
    else:
        replies = [ask("one"), ask("two")]
    open(os.path.join(here, "log"), "a").write(json.dumps({"pid":os.getpid(),"text":text,"errors":[r["isError"] for r in replies]}) + "\n")
    out({"type":"system","subtype":"init","session_id":"sess-1"})
    out({"type":"result","subtype":"success","is_error":False,"usage":{}})
"#;

    #[tokio::test]
    async fn claude_leads_a_team_with_a_fresh_budget_for_every_message() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", script(bin.path(), "claude", LEADING_CLAUDE));
        let agy = script(
            bin.path(),
            "agy",
            r#"
import sys
if sys.argv[1] == "models":
    print("gemini-4-helium  Helium")
else:
    print('{"event":"result","result":{"response":"OK"}}')
"#,
        );
        let settings = Settings {
            agy_path: agy.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        *lock(&manager.settings) = settings.clone();
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(move || settings.clone()), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent: Agent::Claude,
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        for (text, helpers) in [
            ("first", serde_json::json!(["agy"])),
            ("second", serde_json::json!(["agy"])),
            ("alone", serde_json::json!([])),
        ] {
            let team = serde_json::json!({"mode": "economy", "helpers": helpers});
            manager
                .send_with_team(
                    serde_json::from_value(team).unwrap(),
                    &id,
                    text.into(),
                    vec![],
                    Some(project.path().to_owned()),
                    sink.clone(),
                )
                .unwrap();
            events_until_idle(&mut rx).await;
        }
        let log = std::fs::read_to_string(bin.path().join("log")).unwrap();
        let log: Vec<Value> = log
            .lines()
            .map(|l| serde_json::from_str(l).unwrap())
            .collect();
        let text = |i: usize| log[i]["text"].as_str().unwrap();
        // One process, one helper call per message, and the rules only when they change.
        assert!(log.iter().all(|l| l["pid"] == log[0]["pid"]));
        assert_eq!(log[0]["errors"], serde_json::json!([false, true]));
        assert_eq!(log[1]["errors"], serde_json::json!([false, true]));
        assert_eq!(log[2]["errors"], serde_json::json!([true, true]));
        assert!(text(0).contains("Your helpers: agy.") && text(0).ends_with("first"));
        assert_eq!(text(1), "second");
        assert!(text(2).contains("Do not delegate") && text(2).ends_with("alone"));
        // The transcript shows only what the user wrote.
        let stored = manager.read_stored(&id).unwrap();
        assert!(matches!(&stored.items[0], ChatItem::User { text, .. } if text == "first"));
        manager.close(&id).unwrap();
        bridge.shutdown();
    }

    #[tokio::test]
    async fn a_turn_waits_for_helpers_that_write_and_stop_ends_them() {
        let data = tempfile::tempdir().unwrap();
        let bin = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        manager.set_cli_path("claude", script(bin.path(), "claude", LEADING_CLAUDE));
        let agy = script(
            bin.path(),
            "agy",
            r#"
import sys, os, time
here = os.path.dirname(sys.argv[0])
if sys.argv[1] == "models":
    print("gemini-4-helium  Helium")
else:
    open(os.path.join(here, "started"), "w").write("x")
    time.sleep(30 if "slowly" in sys.argv[2] else 0.5)
    open("part.txt", "a").write("built")
    print('{"event":"result","result":{"response":"Built the part"}}')
"#,
        );
        let settings = Settings {
            agy_path: agy.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        *lock(&manager.settings) = settings.clone();
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(move || settings.clone()), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent: Agent::Claude,
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let sink: Arc<dyn EventSink> = Arc::new(Collect(tx));
        let send = |text: &str| {
            let team = serde_json::json!({"mode": "balanced", "helpers": ["agy"]});
            manager
                .send_with_team(
                    serde_json::from_value(team).unwrap(),
                    &id,
                    text.into(),
                    vec![],
                    Some(project.path().to_owned()),
                    sink.clone(),
                )
                .unwrap();
        };
        // The lead ends its turn right after starting the helper.
        send("build");
        let events = events_until_idle(&mut rx).await;
        let part = project.path().join("part.txt");
        assert_eq!(std::fs::read_to_string(&part).unwrap(), "built");
        assert!(events.iter().any(
            |e| matches!(e, ChatEvent::Notice { text, .. } if text.contains("Built the part"))
        ));

        std::fs::remove_file(bin.path().join("started")).unwrap();
        send("slowly build");
        let started = bin.path().join("started");
        wait_for(|| started.exists()).await;
        manager.stop(&id).unwrap();
        events_until_idle(&mut rx).await;
        let crew = lock(&manager.session(&id).unwrap().crew).clone().unwrap();
        wait_for(|| !crew.running()).await;
        assert_eq!(std::fs::read_to_string(&part).unwrap(), "built");
        manager.close(&id).unwrap();
        bridge.shutdown();
    }

    // Longer than the 4 seconds the app gives a host name lookup.
    async fn wait_for(mut done: impl FnMut() -> bool) {
        for _ in 0..300 {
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
                    data: png_b64().into(),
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
            "exec --json --skip-git-repo-check -s workspace-write -c approval_policy=\"never\" -c model_auto_compact_token_limit=150000 -- -"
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
                    data: png_b64().into(),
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
            data: base64::engine::general_purpose::STANDARD
                .encode(red_png(32, 32))
                .into(),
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
                always: None,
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

    /// A Claude chat against the fake CLI, with its events.
    struct ClaudeChat {
        manager: ChatManager,
        id: String,
        rx: tokio::sync::mpsc::UnboundedReceiver<ChatEvent>,
        sink: Arc<dyn EventSink>,
        dirs: [tempfile::TempDir; 3],
    }

    impl ClaudeChat {
        fn new(config: ChatConfig) -> Self {
            let dirs = [(); 3].map(|()| tempfile::tempdir().unwrap());
            let manager = ChatManager::new(dirs[0].path());
            manager.set_cli_path("claude", script(dirs[1].path(), "claude", FAKE_CLAUDE));
            let config = ChatConfig {
                agent: Agent::Claude,
                ..config
            };
            let id = manager.start(config, None).unwrap();
            let (tx, rx) = tokio::sync::mpsc::unbounded_channel();
            ClaudeChat {
                manager,
                id,
                rx,
                sink: Arc::new(Collect(tx)),
                dirs,
            }
        }
        fn send(&self, text: &str) {
            let folder = Some(self.dirs[2].path().to_owned());
            self.manager
                .send(&self.id, text.into(), vec![], folder, self.sink.clone())
                .unwrap();
        }
        async fn until(&mut self, done: impl Fn(&ChatEvent) -> bool) -> Vec<ChatEvent> {
            let mut events = Vec::new();
            loop {
                let event =
                    tokio::time::timeout(std::time::Duration::from_secs(10), self.rx.recv())
                        .await
                        .unwrap_or_else(|_| panic!("timed out after {events:#?}"))
                        .unwrap();
                let stop = done(&event);
                events.push(event);
                if stop {
                    return events;
                }
            }
        }
        async fn turn(&mut self) -> Vec<ChatEvent> {
            events_until_idle(&mut self.rx).await
        }
        fn tool(&self, id: &str) -> Value {
            let items = self.manager.load(&self.id).unwrap().items;
            serde_json::to_value(items)
                .unwrap()
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["callId"] == id)
                .unwrap()
                .clone()
        }
    }

    fn said(events: &[ChatEvent]) -> String {
        events
            .iter()
            .filter_map(|e| match e {
                ChatEvent::Delta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect()
    }

    fn last_tasks(events: &[ChatEvent]) -> Vec<TaskInfo> {
        events
            .iter()
            .rev()
            .find_map(|e| match e {
                ChatEvent::Tasks { tasks } => Some(tasks.clone()),
                _ => None,
            })
            .expect("a task update")
    }

    #[tokio::test]
    async fn a_long_claude_chat_is_summarized_once_during_a_break() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("long");
        assert_eq!(said(&chat.turn().await), "233000");
        let summary = chat.turn().await;
        assert!(summary.contains(&ChatEvent::Wake {
            text: context::CONDENSED.into()
        }));
        // Not again, although the CLI still reports the old size.
        tokio::time::sleep(context::BREAK * 3).await;
        let stored = chat.manager.read_stored(&chat.id).unwrap();
        let notices = |stored: &StoredConversation| {
            stored
                .items
                .iter()
                .filter(|i| matches!(i, ChatItem::Notice { wake: true, .. }))
                .count()
        };
        assert_eq!(notices(&stored), 1);
        chat.send("hello");
        assert_eq!(said(&chat.turn().await), "Hi there");
        // A short conversation is left alone.
        tokio::time::sleep(context::BREAK * 3).await;
        let stored = chat.manager.read_stored(&chat.id).unwrap();
        assert_eq!(notices(&stored), 1);
    }

    #[tokio::test]
    async fn claude_background_agent_reports_without_another_message() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("bg");
        let first = chat.turn().await;
        assert_eq!(said(&first), "Launched");
        let tasks = last_tasks(&first);
        assert!(tasks[0].running() && tasks[0].background, "{tasks:?}");
        assert_eq!(tasks[0].call_id.as_deref(), Some("toolu_bg"));
        // Nothing is sent, yet the agent's progress, its result and Claude's answer arrive.
        let second = chat.turn().await;
        assert!(second.contains(&ChatEvent::ToolResult {
            call_id: "toolu_in".into(),
            output: "a.txt".into(),
            status: ToolStatus::Ok,
            parent: Some("toolu_bg".into()),
        }));
        assert!(second.iter().any(|e| matches!(e, ChatEvent::Tasks { tasks }
            if tasks[0].activity.as_deref() == Some("Running ls") && tasks[0].tokens == 500)));
        assert!(second.contains(&ChatEvent::ToolResult {
            call_id: "toolu_bg".into(),
            output: "BANANA".into(),
            status: ToolStatus::Ok,
            parent: None,
        }));
        assert_eq!(last_tasks(&second)[0].status, TaskStatus::Completed);
        assert!(second.contains(&ChatEvent::Wake {
            text: "Agent finished: long job".into()
        }));
        assert_eq!(said(&second), "It said BANANA");
        // All of it is saved, and the chat goes on as usual.
        let stored = chat.manager.read_stored(&chat.id).unwrap();
        assert!(
            stored
                .items
                .iter()
                .any(|i| matches!(i, ChatItem::Notice { wake: true, .. }))
        );
        assert!(
            matches!(stored.items.last(), Some(ChatItem::Assistant { text, .. }) if text == "It said BANANA")
        );
        assert_eq!(chat.tool("toolu_bg")["status"], "ok");
        chat.send("hello");
        assert_eq!(said(&chat.turn().await), "Hi there");
    }

    #[tokio::test]
    async fn claude_background_agent_can_ask_between_turns() {
        for allow in [true, false] {
            let mut chat = ClaudeChat::new(ChatConfig::default());
            chat.send("bg ask");
            chat.turn().await;
            let asked = chat
                .until(|e| {
                    matches!(
                        e,
                        ChatEvent::State {
                            state: SessionState::Waiting
                        }
                    )
                })
                .await;
            assert!(asked.iter().any(
                |e| matches!(e, ChatEvent::Approval { call_id, parent: Some(p), .. }
                if call_id == "toolu_in" && p == "toolu_bg")
            ));
            if allow {
                chat.manager.approve(&chat.id, "toolu_in", true).unwrap();
            } else {
                // Stop between turns refuses the prompt instead of leaving it open.
                chat.manager.stop(&chat.id).unwrap();
            }
            let rest = chat.turn().await;
            assert_eq!(said(&rest), "asked");
            assert_eq!(
                chat.tool("toolu_bg")["output"],
                if allow { "allow" } else { "deny" }
            );
        }
    }

    #[tokio::test]
    async fn claude_background_agent_can_be_stopped_alone() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("bg stop");
        chat.turn().await;
        chat.manager.stop_task(&chat.id, "bg1").unwrap();
        let events = chat
            .until(|e| matches!(e, ChatEvent::ToolResult { call_id, .. } if call_id == "toolu_bg"))
            .await;
        assert_eq!(last_tasks(&events)[0].status, TaskStatus::Stopped);
        assert_eq!(
            chat.tool("toolu_bg")["output"],
            "Stopped before it finished"
        );
        chat.send("hello");
        assert_eq!(said(&chat.turn().await), "Hi there");
    }

    #[tokio::test]
    async fn claude_answers_the_user_even_when_its_own_turn_comes_first() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("bg overlap");
        chat.turn().await;
        chat.send("question");
        assert_eq!(said(&chat.turn().await), "late reportyour answer");
    }

    #[tokio::test]
    async fn claude_exit_closes_background_agents() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("bg die");
        chat.turn().await;
        let events = chat
            .until(|e| matches!(e, ChatEvent::Notice { level: Level::Error, text } if text.contains("boom")))
            .await;
        assert_eq!(last_tasks(&events)[0].status, TaskStatus::Stopped);
        assert_eq!(chat.tool("toolu_bg")["status"], "error");
        assert!(chat.manager.stop_task(&chat.id, "bg1").is_err());
        chat.send("hello");
        assert_eq!(said(&chat.turn().await), "Hi there");
    }

    #[tokio::test]
    async fn claude_questions_plans_and_always_allow() {
        let mut chat = ClaudeChat::new(ChatConfig {
            permission_mode: "plan".into(),
            ..Default::default()
        });
        let answers = BTreeMap::from([("Which color?".to_owned(), "Blue".to_owned())]);
        let is_prompt = |e: &ChatEvent| matches!(e, ChatEvent::Approval { .. });
        chat.send("ask");
        chat.until(is_prompt).await;
        let decision = Decision {
            allow: true,
            answers: Some(answers),
            ..Default::default()
        };
        chat.manager.approve(&chat.id, "toolu_q", decision).unwrap();
        assert_eq!(said(&chat.turn().await), r#"{"Which color?": "Blue"}"#);
        // The answers are kept with the question.
        let tool = chat.tool("toolu_q");
        assert_eq!(tool["args"]["answers"]["Which color?"], "Blue");
        assert_eq!(tool["args"]["questions"][0]["header"], "Color");

        chat.send("ask");
        chat.until(is_prompt).await;
        let decision = Decision {
            message: Some("not now".into()),
            ..Default::default()
        };
        chat.manager.approve(&chat.id, "toolu_q", decision).unwrap();
        assert_eq!(said(&chat.turn().await), format!("{DENIED}: not now"));

        // An approved plan continues in the mode the user picked, and the chat's config follows.
        chat.send("plan");
        chat.until(is_prompt).await;
        let decision = Decision {
            allow: true,
            mode: Some("acceptEdits".into()),
            ..Default::default()
        };
        chat.manager.approve(&chat.id, "toolu_p", decision).unwrap();
        let events = chat.turn().await;
        assert_eq!(said(&events), "mode acceptEdits");
        let modes: Vec<_> = events
            .iter()
            .filter(|e| matches!(e, ChatEvent::Mode { .. }))
            .collect();
        assert_eq!(
            modes,
            [&ChatEvent::Mode {
                mode: "acceptEdits".into()
            }]
        );
        let config = chat.manager.load(&chat.id).unwrap().config;
        assert_eq!(config.permission_mode, "acceptEdits");

        chat.send("always");
        let events = chat.until(is_prompt).await;
        assert!(
            matches!(events.last(), Some(ChatEvent::Approval { always: Some(a), .. }) if a == "Bash(npm test:*)")
        );
        let decision = Decision {
            allow: true,
            always: true,
            ..Default::default()
        };
        chat.manager
            .approve(&chat.id, "toolu_w2", decision)
            .unwrap();
        let sent = said(&chat.turn().await);
        // Never written to the user's settings files.
        assert!(sent.contains(r#""destination": "session""#), "{sent}");
    }

    #[tokio::test]
    async fn closing_a_chat_ends_its_background_agents() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("bg stop"); // the fake CLI now waits for input for ever
        chat.turn().await;
        let session = chat.manager.session(&chat.id).unwrap();
        let pid = session.cli_pid.load(Ordering::SeqCst) as i32;
        assert!(pid > 0);
        drop(session); // a process is only reaped once its session is gone
        chat.manager.close(&chat.id).unwrap();
        // SAFETY: signal 0 only checks that the process exists.
        wait_for(|| unsafe { libc::kill(pid, 0) } != 0).await;
        // Reopened later, the agent is not shown as running for ever.
        let stored = chat.manager.read_stored(&chat.id).unwrap();
        assert!(!stored.items.iter().any(|i| matches!(
            i,
            ChatItem::Tool {
                status: ToolStatus::Running | ToolStatus::Pending,
                ..
            }
        )));
    }

    /// The two things this chat must never lose, against the installed `claude` (uses a little
    /// subscription quota): `cargo test real_claude -- --ignored`.
    #[tokio::test]
    #[ignore]
    async fn real_claude_ships_finished_work() {
        real_agent_ships(Agent::Claude, "haiku", true).await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_claude_leaves_a_switched_off_project_alone() {
        real_agent_ships(Agent::Claude, "haiku", false).await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_agy_leaves_a_switched_off_project_alone() {
        real_agent_ships(Agent::Agy, "", false).await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_codex_ships_finished_work() {
        real_agent_ships(Agent::Codex, "", true).await;
    }
    /// `agy` has one MCP config for all its sessions, which an open Levity uses too. So this needs
    /// `LEVITY_TEST_AGY` (a script that runs `agy` with another `HOME`) and
    /// `LEVITY_TEST_AGY_CONFIG` (the `mcp_config.json` in there).
    #[tokio::test]
    #[ignore]
    async fn real_agy_ships_finished_work() {
        real_agent_ships(Agent::Agy, "", true).await;
    }

    /// Gives an agent a small feature to build, without a word about git. The repository has no
    /// remote, so nothing can be published: the work must end as a commit on a new branch.
    /// With the project switched off, everything must stay uncommitted.
    async fn real_agent_ships(agent: Agent, model: &str, on: bool) {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().canonicalize().unwrap();
        let git = |args: &[&str]| {
            let out = std::process::Command::new("git")
                .args(args)
                .current_dir(&dir)
                .output()
                .unwrap();
            assert!(out.status.success(), "git {args:?}");
            String::from_utf8_lossy(&out.stdout).trim().to_owned()
        };
        git(&["init", "-q", "-b", "main"]);
        git(&["config", "user.name", "T"]);
        git(&["config", "user.email", "t@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        std::fs::write(dir.join("calc.py"), "def add(a, b):\n    return a + b\n").unwrap();
        git(&["add", "."]);
        git(&["commit", "-q", "-m", "first"]);
        std::fs::write(dir.join("notes.txt"), "written by the user before\n").unwrap();
        pull_request::set_enabled(&dir, on).unwrap();

        let manager = ChatManager::new(data.path());
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(Settings::default), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        if agent == Agent::Agy {
            let given = |key| PathBuf::from(std::env::var_os(key).expect(key));
            bridge
                .sync_agy_config_at(&given("LEVITY_TEST_AGY_CONFIG"))
                .unwrap();
            lock(&manager.cli_overrides).insert("agy".into(), given("LEVITY_TEST_AGY"));
        }
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent,
            model: model.into(),
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        manager
            .send(
                &id,
                "Add subtract, multiply and divide to calc.py (divide raises ValueError on zero) and unit tests for all four functions in test_calc.py.".into(),
                Vec::new(),
                Some(dir.clone()),
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let mut events = Vec::new();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(240), async {
            while let Some(event) = rx.recv().await {
                let done = matches!(event, ChatEvent::TurnEnd { .. });
                events.push(event);
                if done {
                    break;
                }
            }
        })
        .await;
        bridge.shutdown();
        for event in &events {
            if let ChatEvent::ToolCall { summary, .. } = event {
                println!("tool: {summary}");
            }
            if let ChatEvent::Notice { text, .. } = event {
                println!("notice: {text}");
            }
        }
        println!("{}", said(&events));
        assert!(ended.is_ok(), "timed out");
        println!("{}", git(&["log", "--stat", "--format=%D%n%B"]));
        if !on {
            assert_eq!(git(&["rev-list", "--count", "--all"]), "1");
            assert_eq!(git(&["branch", "--format=%(refname:short)"]), "main");
            assert!(git(&["status", "--porcelain"]).contains("?? test_calc.py"));
            return;
        }
        assert_ne!(git(&["branch", "--show-current"]), "main");
        assert_eq!(git(&["log", "-1", "--format=%s", "main"]), "first");
        let files = git(&["show", "--name-only", "--format=", "HEAD"]);
        assert!(files.contains("calc.py") && files.contains("test_calc.py"));
        assert!(git(&["status", "--porcelain"]).contains("?? notes.txt"));
    }

    #[tokio::test]
    #[ignore]
    async fn real_codex_asks_agy() {
        real_agent_asks(Agent::Codex, "", "agy").await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_codex_asks_claude() {
        real_agent_asks(Agent::Codex, "read-only", "claude").await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_claude_asks_agy() {
        real_agent_asks(Agent::Claude, "", "agy").await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_claude_asks_codex() {
        real_agent_asks(Agent::Claude, "", "codex").await;
    }

    #[tokio::test]
    #[ignore]
    async fn real_claude_leads_writers() {
        real_team_writes(Agent::Claude, &["codex", "agy"]).await;
    }
    #[tokio::test]
    #[ignore]
    async fn real_codex_leads_writers() {
        real_team_writes(Agent::Codex, &["claude", "agy"]).await;
    }

    /// A lead and two helpers build three files that have to fit together.
    async fn real_team_writes(agent: Agent, helpers: &[&str]) {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().canonicalize().unwrap();
        let manager = ChatManager::new(data.path());
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(Settings::default), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent,
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let team = serde_json::json!({"mode": "parallel", "helpers": helpers});
        let prompt = "Build a tiny Python command line tool as a team, with every helper writing one part while you write yours: celsius.py with to_f(c), kelvin.py with to_k(c), and main.py (yours) that prints both for the number in sys.argv[1], one per line. At the end run `python3 main.py 100` and reply with its output.";
        manager
            .send_with_team(
                serde_json::from_value(team).unwrap(),
                &id,
                prompt.into(),
                Vec::new(),
                Some(dir.clone()),
                Arc::new(Collect(tx)),
            )
            .unwrap();
        let began = Instant::now();
        let mut steps = HashSet::new();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(400), async {
            while let Some(event) = rx.recv().await {
                let at = began.elapsed().as_secs();
                match event {
                    ChatEvent::ToolCall { name, args, .. } => println!("{at}s {name} {args}"),
                    ChatEvent::ToolResult { output, status, .. } => {
                        println!("{at}s   {status:?} {output}")
                    }
                    ChatEvent::Notice { text, .. } => println!("{at}s notice {text}"),
                    ChatEvent::Team { helpers } => {
                        for h in helpers {
                            println!(
                                "{at}s   [{} | {} | {:?} | {:?} | {:?}]",
                                h.helper, h.title, h.status, h.activity, h.model
                            );
                            steps.extend(h.activity.map(|_| h.helper));
                        }
                    }
                    ChatEvent::TurnEnd { .. } => break,
                    _ => {}
                }
            }
        })
        .await;
        bridge.shutdown();
        assert!(ended.is_ok(), "timed out");
        assert_eq!(steps.len(), helpers.len(), "live steps of {steps:?}");
        for file in ["celsius.py", "kelvin.py", "main.py"] {
            assert!(dir.join(file).is_file(), "{file}");
        }
        let run = std::process::Command::new("python3")
            .args(["main.py", "100"])
            .current_dir(&dir)
            .output()
            .unwrap();
        let shown = String::from_utf8_lossy(&run.stdout).into_owned();
        println!("{shown}");
        assert!(shown.contains("212") && shown.contains("373"));
    }

    /// One agent asks another through the bridge and passes the answer on.
    async fn real_agent_asks(agent: Agent, sandbox: &str, target: &str) {
        let data = tempfile::tempdir().unwrap();
        let project = tempfile::tempdir().unwrap();
        let dir = project.path().canonicalize().unwrap();
        let manager = ChatManager::new(data.path());
        let delegate = crate::mcp::CliAgentDelegate::new(Arc::new(Settings::default), None);
        let bridge = crate::mcp::McpBridge::start(Arc::new(delegate))
            .await
            .unwrap();
        manager.set_mcp_bridge(bridge.clone());
        let config = ChatConfig {
            agent,
            sandbox: sandbox.into(),
            ..Default::default()
        };
        let id = manager.start(config, None).unwrap();
        let (tx, mut rx) = tokio::sync::mpsc::unbounded_channel();
        let prompt = format!(
            "Call the levity ask_agent tool once with agent \"{target}\" and the prompt \"Reply with only the word mango spelled backwards.\" Then reply with only its answer. If the tool fails, reply with the exact error."
        );
        manager
            .send(&id, prompt, Vec::new(), Some(dir), Arc::new(Collect(tx)))
            .unwrap();
        let mut asked = None;
        let mut events = Vec::new();
        let ended = tokio::time::timeout(std::time::Duration::from_secs(150), async {
            while let Some(event) = rx.recv().await {
                let done = matches!(event, ChatEvent::TurnEnd { .. });
                events.push(event);
                if done {
                    break;
                }
            }
        })
        .await;
        bridge.shutdown();
        for event in &events {
            match event {
                ChatEvent::ToolCall { name, call_id, .. } if name.contains("ask_agent") => {
                    asked = Some(call_id.clone());
                }
                ChatEvent::ToolResult {
                    call_id,
                    output,
                    status,
                    ..
                } if Some(call_id) == asked.as_ref() => {
                    println!("tool: {status:?} {output}");
                    assert_eq!(*status, ToolStatus::Ok);
                }
                ChatEvent::Notice { text, .. } => println!("notice: {text}"),
                _ => {}
            }
        }
        println!("{}", said(&events));
        assert!(ended.is_ok(), "timed out");
        assert!(asked.is_some(), "the tool was not called");
        assert!(said(&events).to_lowercase().contains("ognam"));
    }

    #[tokio::test]
    #[ignore]
    async fn real_claude_question_and_background_agent() {
        let mut chat = ClaudeChat::new(ChatConfig {
            model: "haiku".into(),
            permission_mode: "bypassPermissions".into(),
            ..Default::default()
        });
        lock(&chat.manager.cli_overrides).clear();
        let wait = std::time::Duration::from_secs(50);
        chat.send("Ask me with the AskUserQuestion tool which color I prefer (Red or Blue). Then reply with only my answer.");
        let (call_id, args) = tokio::time::timeout(wait, async {
            loop {
                if let ChatEvent::Approval { call_id, args, .. } = chat.rx.recv().await.unwrap() {
                    break (call_id, args);
                }
            }
        })
        .await
        .unwrap();
        let question = args["questions"][0]["question"]
            .as_str()
            .unwrap()
            .to_owned();
        let decision = Decision {
            allow: true,
            answers: Some(BTreeMap::from([(question, "Turquoise".to_owned())])),
            ..Default::default()
        };
        chat.manager.approve(&chat.id, &call_id, decision).unwrap();
        let collect = async |chat: &mut ClaudeChat| {
            tokio::time::timeout(wait, async {
                let mut events = Vec::new();
                loop {
                    let event = chat.rx.recv().await.unwrap();
                    let done = matches!(event, ChatEvent::TurnEnd { .. });
                    events.push(event);
                    if done {
                        return events;
                    }
                }
            })
            .await
            .unwrap()
        };
        assert!(said(&collect(&mut chat).await).contains("Turquoise"));
        chat.send("Use the Agent tool with run_in_background true (general-purpose, model haiku), prompt: 'Run: sleep 4; echo BANANA. Report the output.' Then end your turn at once with the word LAUNCHED. When it finishes, say what it printed.");
        assert!(!said(&collect(&mut chat).await).contains("BANANA"));
        let own = collect(&mut chat).await;
        assert!(own.iter().any(|e| matches!(e, ChatEvent::Wake { .. })));
        assert!(said(&own).contains("BANANA"), "{own:#?}");
    }

    #[tokio::test]
    async fn quitting_saves_a_running_turn_and_deleting_does_not_bring_it_back() {
        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("slow");
        chat.until(|e| matches!(e, ChatEvent::Delta { text, .. } if text.starts_with('9')))
            .await;
        chat.manager.close_all();
        let stored = chat.manager.read_stored(&chat.id).unwrap();
        assert!(
            matches!(stored.items.last(), Some(ChatItem::Assistant { text, .. }) if text.contains('9'))
        );

        let mut chat = ClaudeChat::new(ChatConfig::default());
        chat.send("slow");
        chat.until(|e| matches!(e, ChatEvent::Delta { .. })).await;
        chat.manager.delete(&chat.id).unwrap();
        chat.turn().await;
        assert!(chat.manager.read_stored(&chat.id).is_err());
    }

    #[test]
    fn resume_opens_a_saved_chat_once_and_keeps_its_config() {
        let data = tempfile::tempdir().unwrap();
        let manager = ChatManager::new(data.path());
        let config = ChatConfig {
            model: "m".into(),
            ..ChatConfig::default()
        };
        let id = manager.start(config.clone(), None).unwrap();
        let session = manager.session(&id).unwrap();
        {
            let mut chat = lock(&session.data);
            chat.items.push(ChatItem::User {
                text: "hi".into(),
                images: vec![Image {
                    mime: "image/png".into(),
                    data: png_b64().into(),
                    name: None,
                }],
            });
            chat.messages = messages_from_items(&chat.items);
        }
        manager.close(&id).unwrap();
        assert!(manager.session(&id).is_err());

        let resumed = manager.resume(&id).unwrap();
        assert_eq!((&resumed.id, &resumed.config), (&id, &config));
        let [ChatItem::User { images, .. }] = resumed.items.as_slice() else {
            panic!()
        };
        {
            let live = manager.session(&id).unwrap();
            let chat = lock(&live.data);
            let Message::User { images: sent, .. } = &chat.messages[0] else {
                panic!()
            };
            assert!(Arc::ptr_eq(&images[0].data, &sent[0].data));
        }
        assert_eq!(manager.history().len(), 1);

        // Open already: the same session answers, even while it is busy.
        let session = manager.session(&id).unwrap();
        *lock(&session.turn) = Some(CancellationToken::new());
        lock(&session.data).title = "live".into();
        assert_eq!(manager.resume(&id).unwrap().title, "live");
        assert!(Arc::ptr_eq(&session, &manager.session(&id).unwrap()));

        manager.delete(&id).unwrap();
        assert!(manager.resume(&id).is_err());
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
            key_ref: None,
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
            assert!(
                !is_codex_resume_error(generic),
                "codex misclassified: {generic}"
            );
            assert!(
                !is_agy_resume_error(generic),
                "agy misclassified: {generic}"
            );
        }
        // Provider-specific resume failures MUST be classified as resume errors.
        for codex_err in [
            "Error: no such thread thr_123",
            "thread_not_found",
            "Cannot resume session: invalid thread id",
            "Thread thr_9 does not exist",
        ] {
            assert!(
                is_codex_resume_error(codex_err),
                "codex missed: {codex_err}"
            );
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
