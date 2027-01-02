//! Built-in local Streamable HTTP MCP bridge (`http://127.0.0.1:<port>/mcp`).
//!
//! Exposes `list_agents` and `ask_agent` so any agent managed by Levity
//! (Antigravity, Claude Code, Codex, or Local) can delegate questions, code reviews,
//! or edits to another agent with depth limits, bearer-token authentication, and
//! read-only defaults (`allow_edits: false`). `open_pr` and `merge_pr` ship finished work
//! (see pull_request.rs).

use crate::{
    agy_cli::{self, AgyMapper},
    claude_cli::ClaudeMapper,
    cli::{self, CliOut, CliProcess},
    codex_cli::{self, CodexMapper},
    crew::{self, Assignment, Desk},
    pull_request,
    settings::Settings,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::{
        Arc, Mutex,
        atomic::{AtomicUsize, Ordering},
    },
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::{oneshot, watch},
};

pub const LIST_AGENTS: &str = "list_agents";
pub const ASK_AGENT: &str = "ask_agent";
pub const WAIT_AGENTS: &str = "wait_agents";
/// Sent by a caller that may not change files itself.
pub const READ_ONLY_HEADER: &str = "X-Levity-Read-Only";
pub const MAX_DELEGATION_DEPTH: u32 = 1;
const DEFAULT_TIMEOUT_SECS: u64 = 180;
const MIN_TIMEOUT_SECS: u64 = 15;
pub(crate) const MAX_TIMEOUT_SECS: u64 = 600;
/// How long an agent waits for the bridge: longer than the bridge waits for a helper. Their own
/// limits are 60 to 180 s, which cuts off a helper that is still working.
pub(crate) const CLIENT_TIMEOUT_SECS: u64 = MAX_TIMEOUT_SECS + 60;
/// A part of the work takes longer than an answer, and nobody blocks on it.
const TASK_TIMEOUT_SECS: u64 = 1800;
const MAX_TASK_TIMEOUT_SECS: u64 = 3600;
/// Below the five minutes after which some HTTP clients give up on a silent server.
const MAX_WAIT_SECS: u64 = 240;
const MAX_REQUEST_BYTES: usize = 2 * 1024 * 1024;
const MAX_RESPONSE_CHARS: usize = 32_000;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct DelegateRequest {
    pub target: String,
    pub prompt: String,
    pub cwd: PathBuf,
    pub allow_edits: bool,
    pub timeout: Duration,
    pub caller: Option<String>,
    pub depth: u32,
    /// The files it may change, when it works next to other writers.
    pub work: Option<Assignment>,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct AgentAvailability {
    pub id: String,
    pub name: String,
    pub available: bool,
    pub detail: String,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct McpBridgeInfo {
    pub running: bool,
    pub url: String,
    pub agy_synced: bool,
    pub agents: Vec<AgentAvailability>,
}

pub type DelegateFuture = Pin<Box<dyn Future<Output = Result<String, String>> + Send>>;

pub struct Routing {
    family: crate::team::Family,
    tier: crate::team::Tier,
    trace: crate::team::Trace,
    index: usize,
}
impl Routing {
    fn record(&self, model: &str) {
        crew::report(crew::Step::Model(model.into()));
        if let Some(call) = lock(&self.trace).calls.get_mut(self.index) {
            call.model = Some(model.into());
        }
    }
}

pub trait AgentDelegate: Send + Sync + 'static {
    fn list_agents(&self) -> Vec<AgentAvailability>;
    fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture;
    fn ask_agent_from(&self, req: DelegateRequest, _origin: Option<PathBuf>) -> DelegateFuture {
        self.ask_agent(req)
    }
    fn ask_routed(
        &self,
        req: DelegateRequest,
        origin: Option<PathBuf>,
        _routing: Option<Routing>,
    ) -> DelegateFuture {
        self.ask_agent_from(req, origin)
    }
    /// True while a delegated Antigravity child runs. Antigravity reads one shared MCP config,
    /// so its calls cannot carry a per-process depth.
    fn delegated_agy_running(&self) -> bool {
        false
    }
}

/// Counts one unit of running work until dropped (also when a future is cancelled).
struct Running(Arc<AtomicUsize>);

impl Running {
    fn new(count: &Arc<AtomicUsize>) -> Self {
        count.fetch_add(1, Ordering::SeqCst);
        Self(count.clone())
    }
}

impl Drop for Running {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::SeqCst);
    }
}

/// Normalizes agent names and aliases to canonical IDs.
pub fn normalize_agent(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude code" => Some("claude"),
        "agy" | "antigravity" | "gemini" => Some("agy"),
        "codex" => Some("codex"),
        "codex-api" => Some("codex-api"),
        "local" => Some("local"),
        _ => None,
    }
}

/// Default delegate backed by the locally installed `claude`, `agy`, and `codex` CLIs
/// plus an optional callback for the `local` model provider.
pub struct CliAgentDelegate {
    settings_fn: Arc<dyn Fn() -> Settings + Send + Sync>,
    local_fn: Option<Arc<dyn Fn(DelegateRequest) -> DelegateFuture + Send + Sync>>,
    agy_running: Arc<AtomicUsize>,
}

impl CliAgentDelegate {
    pub fn new(
        settings_fn: Arc<dyn Fn() -> Settings + Send + Sync>,
        local_fn: Option<Arc<dyn Fn(DelegateRequest) -> DelegateFuture + Send + Sync>>,
    ) -> Self {
        Self {
            settings_fn,
            local_fn,
            agy_running: Arc::new(AtomicUsize::new(0)),
        }
    }

    pub(crate) fn resolve_binary(name: &str, settings: &Settings) -> Result<PathBuf, String> {
        if name == "agy" && !settings.agy_path.trim().is_empty() {
            let p = crate::settings::expand_tilde(&settings.agy_path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!(
                "Configured agy binary not found at {}",
                p.display()
            ));
        }
        cli::discover(if name == "codex-api" { "codex" } else { name })
    }
}

pub(crate) fn check_team(settings: &Settings, target: &str, cwd: &Path) -> Result<(), String> {
    if !settings.team_enabled {
        return Err("Team Mode is off. Continue without delegating.".into());
    }
    if target == "codex-api" && settings.codex_key_ref.is_none() {
        return Err("Set the Codex API key in Models & agents.".into());
    }
    match settings.team_targets.get(target) {
        None => Ok(()),
        Some(Some(root))
            if root.is_absolute()
                && root
                    .canonicalize()
                    .is_ok_and(|path| cwd.canonicalize().is_ok_and(|dir| dir == path)) =>
        {
            Ok(())
        }
        _ => Err(format!(
            "Team Mode excludes {target} in this directory. Continue without it."
        )),
    }
}

impl AgentDelegate for CliAgentDelegate {
    fn list_agents(&self) -> Vec<AgentAvailability> {
        let settings = (self.settings_fn)();
        let claude = Self::resolve_binary("claude", &settings);
        let agy = Self::resolve_binary("agy", &settings);
        let codex = Self::resolve_binary("codex", &settings);
        let local_ready = self.local_fn.is_some()
            && !settings.default_provider.trim().is_empty()
            && !settings.default_model.trim().is_empty();
        let mut agents = vec![
            AgentAvailability {
                id: "claude".into(),
                name: "Claude Code".into(),
                available: claude.is_ok(),
                detail: match claude {
                    Ok(p) => p.to_string_lossy().into_owned(),
                    Err(e) => e,
                },
            },
            AgentAvailability {
                id: "agy".into(),
                name: "Antigravity".into(),
                available: agy.is_ok(),
                detail: match agy {
                    Ok(p) => p.to_string_lossy().into_owned(),
                    Err(e) => e,
                },
            },
            AgentAvailability {
                id: "codex".into(),
                name: "Codex".into(),
                available: codex.is_ok(),
                detail: match codex {
                    Ok(p) => p.to_string_lossy().into_owned(),
                    Err(e) => e,
                },
            },
        ];
        if settings.codex_key_ref.is_some() {
            agents.push(AgentAvailability {
                id: "codex-api".into(),
                name: "Codex · API".into(),
                available: Self::resolve_binary("codex", &settings).is_ok(),
                detail: "Claude Team Mode only · billed to OpenAI API".into(),
            });
        }
        // Without a callback the local agent can never run, so it is not listed at all.
        if self.local_fn.is_some() {
            agents.push(AgentAvailability {
                id: "local".into(),
                name: "Local model".into(),
                available: local_ready,
                detail: if local_ready {
                    format!("{}/{}", settings.default_provider, settings.default_model)
                } else {
                    "Configure a default local provider and model in Settings".into()
                },
            });
        }
        for agent in &mut agents {
            if !settings.team_enabled || matches!(settings.team_targets.get(&agent.id), Some(None))
            {
                agent.available = false;
                agent.detail = "Disabled in Team Mode".into();
            } else if settings.team_targets.contains_key(&agent.id) && agent.available {
                agent.detail = "Reserved for a specific project root".into();
            }
        }
        agents
    }

    fn delegated_agy_running(&self) -> bool {
        self.agy_running.load(Ordering::SeqCst) > 0
    }

    fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture {
        let root = req.cwd.clone();
        self.ask_agent_from(req, Some(root))
    }

    fn ask_agent_from(&self, req: DelegateRequest, caller_root: Option<PathBuf>) -> DelegateFuture {
        self.ask_routed(req, caller_root, None)
    }
    fn ask_routed(
        &self,
        req: DelegateRequest,
        caller_root: Option<PathBuf>,
        routing: Option<Routing>,
    ) -> DelegateFuture {
        let settings = (self.settings_fn)();
        let local_fn = self.local_fn.clone();
        let agy_running = self.agy_running.clone();
        let settings_fn = self.settings_fn.clone();
        Box::pin(async move {
            if req.depth >= MAX_DELEGATION_DEPTH {
                return Err(format!(
                    "Maximum agent delegation depth ({MAX_DELEGATION_DEPTH}) reached; delegated agents cannot delegate further."
                ));
            }
            if req.prompt.trim().is_empty() {
                return Err("prompt must not be empty".into());
            }
            let target = normalize_agent(&req.target).ok_or_else(|| {
                format!(
                    "Unsupported agent `{}`. Choose one of: claude, agy, codex, codex-api{}",
                    req.target,
                    if local_fn.is_some() { ", local" } else { "" }
                )
            })?;
            check_team(&settings, target, &req.cwd)?;
            // A caller cannot claim another project’s reservation by overriding cwd.
            if settings.team_targets.contains_key(target) {
                let origin = caller_root
                    .as_deref()
                    .ok_or("Reserved agents require a caller project root.")?;
                check_team(&settings, target, origin)?;
            }
            match target {
                "claude" => {
                    let bin = Self::resolve_binary("claude", &settings)?;
                    let model = routing.map(|r| {
                        let id = r.tier.claude();
                        r.record(id);
                        id
                    });
                    run_claude_once(&bin, &req, model).await
                }
                "agy" => {
                    let bin = Self::resolve_binary("agy", &settings)?;
                    let _running = Running::new(&agy_running);
                    if let Some(r) = routing {
                        let started = std::time::Instant::now();
                        let mut req = req;
                        let model =
                            tokio::time::timeout(req.timeout, hosted_model(&bin, r.tier, r.family))
                                .await
                                .map_err(|_| "Antigravity model discovery timed out.")??;
                        req.timeout = req
                            .timeout
                            .checked_sub(started.elapsed())
                            .ok_or("Antigravity model discovery timed out.")?;
                        check_team(&settings_fn(), "agy", &req.cwd)?;
                        r.record(&model);
                        run_agy_model(&bin, &req, &model).await
                    } else {
                        run_agy_once(&bin, &req).await
                    }
                }
                "codex" | "codex-api" => {
                    let key = if target == "codex-api" {
                        if routing.is_none() {
                            return Err("Codex API requires an enabled Claude team turn.".into());
                        }
                        Some(crate::credentials::codex_key(&settings).await?)
                    } else {
                        None
                    };
                    let bin = Self::resolve_binary("codex", &settings)?;
                    let effort = routing.map_or("", |r| {
                        let effort = r.tier.codex_effort();
                        r.record(&format!("default model, {effort} effort"));
                        effort
                    });
                    run_codex_once(&bin, &req, effort, key).await
                }
                "local" => {
                    let Some(f) = local_fn else {
                        return Err("Local agent delegation is unavailable".into());
                    };
                    f(req).await
                }
                _ => Err("Unsupported agent".into()),
            }
        })
    }
}

fn truncate_reply(text: &str) -> String {
    let trimmed = text.trim();
    if trimmed.chars().count() <= MAX_RESPONSE_CHARS {
        return trimmed.to_owned();
    }
    let prefix: String = trimmed.chars().take(MAX_RESPONSE_CHARS).collect();
    format!("{prefix}\n\n[truncated]")
}

/// Prefixes what the delegate had already written with why it did not finish.
fn partial_error(reason: String, partial: &str) -> String {
    let partial = truncate_reply(partial);
    if partial.is_empty() {
        reason
    } else {
        format!("{reason}\n\nPartial reply before that (incomplete):\n\n{partial}")
    }
}

fn timeout_message(what: &str, req: &DelegateRequest) -> String {
    format!("{what} timed out after {}s", req.timeout.as_secs())
}

/// Sends the prompt on stdin and closes it.
pub(crate) async fn send_prompt(stdin: Option<tokio::process::ChildStdin>, prompt: &str) {
    if let Some(mut stdin) = stdin {
        let _ = stdin.write_all(prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
}

pub(crate) async fn hosted_model(
    bin: &Path,
    tier: crate::team::Tier,
    family: crate::team::Family,
) -> Result<String, String> {
    type Catalog = Option<(PathBuf, std::time::Instant, Vec<String>)>;
    static CACHE: tokio::sync::Mutex<Catalog> = tokio::sync::Mutex::const_new(None);
    let mut cache = CACHE.lock().await;
    if cache
        .as_ref()
        .is_none_or(|(path, time, _)| path != bin || time.elapsed() >= Duration::from_secs(300))
    {
        let list = agy_cli::live_models(bin)
            .await
            .ok_or("Cannot verify Antigravity models. Continue locally.")?;
        *cache = Some((
            bin.to_owned(),
            std::time::Instant::now(),
            list.into_iter().map(|m| m.value).collect(),
        ));
    }
    tier.antigravity(family, cache.as_ref().unwrap().2.iter().map(String::as_str))
        .map(str::to_owned)
        .ok_or_else(|| {
            "No eligible Antigravity model for this family and tier. Continue locally.".into()
        })
}

/// Nobody can answer a permission prompt here: commands run without one, but cannot write outside
/// the project.
const CLAUDE_SANDBOX: &str = r#"{"sandbox":{"enabled":true,"autoAllowBashIfSandboxed":true,"allowUnsandboxedCommands":false}}"#;

async fn run_claude_once(
    bin: &Path,
    req: &DelegateRequest,
    model: Option<&str>,
) -> Result<String, String> {
    let mode = if req.allow_edits {
        "acceptEdits"
    } else {
        "plan"
    };
    let format = if req.work.is_some() {
        "stream-json"
    } else {
        "text"
    };
    let mut args = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        format.to_owned(),
        "--permission-mode".to_owned(),
        mode.to_owned(),
        "--strict-mcp-config".to_owned(),
    ];
    if let Some(model) = model {
        args.extend(["--model".to_owned(), model.to_owned()]);
    }
    if req.work.is_some() {
        args.extend([
            "--verbose".to_owned(),
            "--settings".to_owned(),
            CLAUDE_SANDBOX.to_owned(),
        ]);
        let proc = CliProcess::spawn(bin, &args, &req.cwd)?;
        let mut mapper = ClaudeMapper::new(&req.cwd);
        return collect_mapped("Claude", proc, req, true, |line| mapper.feed_line(line)).await;
    }
    let mut proc = CliProcess::spawn(bin, &args, &req.cwd)?;
    let stdin = proc.stdin.take();
    // Kept outside the timed future so a timeout does not lose it.
    let mut out = String::new();
    let finished = tokio::time::timeout(req.timeout, async {
        send_prompt(stdin, &req.prompt).await;
        while let Some(line) = proc.lines.recv().await {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
        proc.child.wait().await.map_err(|e| e.to_string())
    })
    .await;
    match finished {
        Ok(Ok(status)) if status.success() => Ok(truncate_reply(&out)),
        Ok(Ok(_)) => Err(partial_error(proc.exit_message("Claude").await, &out)),
        Ok(Err(e)) => Err(partial_error(e, &out)),
        Err(_) => {
            proc.kill().await;
            Err(partial_error(timeout_message("Claude", req), &out))
        }
    }
}

/// Runs a CLI with a line-based protocol mapper to the end of its output.
async fn collect_mapped(
    what: &str,
    mut proc: CliProcess,
    req: &DelegateRequest,
    stdin_prompt: bool,
    mut map: impl FnMut(&str) -> Vec<CliOut>,
) -> Result<String, String> {
    let stdin = proc.stdin.take();
    let mut text = String::new();
    let mut turn_error: Option<String> = None;
    let mut edits = Edits::new(req.work.as_ref());
    let finished = tokio::time::timeout(req.timeout, async {
        if stdin_prompt {
            send_prompt(stdin, &brief(req, true)).await;
        } else {
            drop(stdin);
        }
        while let Some(line) = proc.lines.recv().await {
            for out in map(&line) {
                edits.see(&out);
                if let CliOut::ToolCall {
                    summary,
                    parent: None,
                    ..
                } = &out
                {
                    crew::report(crew::Step::Tool(summary.clone()));
                }
                match out {
                    CliOut::Text(chunk) => text.push_str(&chunk),
                    CliOut::TurnDone(Some(err)) => turn_error = Some(err),
                    _ => {}
                }
            }
        }
        proc.child.wait().await.ok()
    })
    .await;
    let reply = match finished {
        Ok(status) => {
            if let Some(err) = turn_error {
                Err(partial_error(err, &text))
            } else if status.is_some_and(|s| s.success()) {
                Ok(truncate_reply(&text))
            } else {
                Err(partial_error(proc.exit_message(what).await, &text))
            }
        }
        Err(_) => {
            proc.kill().await;
            Err(partial_error(timeout_message(what, req), &text))
        }
    };
    match edits.warning() {
        Some(warning) => reply
            .map(|text| format!("{text}\n\n{warning}"))
            .map_err(|text| format!("{text}\n\n{warning}")),
        None => reply,
    }
}

/// The prompt a helper gets: with its files and the rules of the team if it writes next to others.
fn brief(req: &DelegateRequest, can_run: bool) -> String {
    match &req.work {
        Some(work) => work.brief(&req.prompt, can_run),
        None => req.prompt.clone(),
    }
}

/// Notices when a helper changes files that belong to somebody else.
struct Edits<'a> {
    work: Option<&'a Assignment>,
    open: HashMap<String, Vec<String>>,
    strays: std::collections::BTreeSet<String>,
}

impl<'a> Edits<'a> {
    fn new(work: Option<&'a Assignment>) -> Self {
        Self {
            work,
            open: HashMap::new(),
            strays: Default::default(),
        }
    }

    fn see(&mut self, out: &CliOut) {
        let Some(work) = self.work else { return };
        match out {
            CliOut::ToolCall {
                call_id,
                name,
                args,
                ..
            } => {
                self.open.insert(call_id.clone(), edited(name, args));
            }
            CliOut::ToolResult {
                call_id,
                status: crate::chat::ToolStatus::Ok,
                ..
            } => {
                let files = self.open.remove(call_id).unwrap_or_default();
                self.strays
                    .extend(files.iter().filter_map(|file| work.stray(file)));
            }
            _ => {}
        }
    }

    fn warning(&self) -> Option<String> {
        if self.strays.is_empty() {
            return None;
        }
        let files: Vec<_> = self.strays.iter().map(String::as_str).collect();
        Some(format!(
            "Levity: this helper also changed files that were not its own: {}. Check them.",
            files.join(", ")
        ))
    }
}

/// The files that an edit tool of any of the CLIs changes.
fn edited(name: &str, args: &Value) -> Vec<String> {
    match name {
        "apply_patch" => args["changes"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|change| change["path"].as_str().map(str::to_owned))
            .collect(),
        "Write"
        | "Edit"
        | "MultiEdit"
        | "NotebookEdit"
        | "write_file"
        | "edit_file"
        | "write_to_file"
        | "replace_file_content"
        | "multi_replace_file_content" => {
            ["file_path", "notebook_path", "Path", "path", "TargetFile"]
                .iter()
                .find_map(|key| args[key].as_str().map(str::to_owned))
                .into_iter()
                .collect()
        }
        _ => Vec::new(),
    }
}

const AGY_ANSWER_DIRECTLY: &str = "Another agent asks you the following and only sees your final message. Read and search files with your file tools as needed, but change nothing and do not run commands: a refused command ends your turn without an answer. If you need the output of a command, say which one. Put the complete answer in that message; do not write an implementation plan or any other file, and do not ask for approval.";

async fn run_agy_once(bin: &Path, req: &DelegateRequest) -> Result<String, String> {
    run_agy_model(bin, req, "").await
}

async fn run_agy_model(bin: &Path, req: &DelegateRequest, model: &str) -> Result<String, String> {
    let mode = if req.allow_edits { "auto" } else { "plan" };
    // Plan mode keeps it from editing, but left alone it answers with a plan file to approve.
    let commands = req.work.as_ref().is_none_or(|work| work.commands);
    let prompt = if req.allow_edits {
        brief(req, true)
    } else {
        format!("{AGY_ANSWER_DIRECTLY}\n\n{}", req.prompt)
    };
    let args = agy_cli::args(&agy_cli::AgyOptions {
        prompt: &prompt,
        conversation: None,
        model,
        // When unsandboxed commands are not allowed, `--mode auto --sandbox` still lets the
        // helper edit and run checks inside the project without aborting on command prompts.
        auto_approve: req.allow_edits && commands,
        sandbox: req.allow_edits && !commands,
        mode,
    });
    let proc = CliProcess::spawn(bin, &args, &req.cwd)?;
    let mut mapper = AgyMapper::new(&req.cwd, "mcp");
    let mut refused = false;
    let reply = collect_mapped("Antigravity", proc, req, false, |line| {
        refused |= was_refused(line);
        mapper.feed_line(line)
    })
    .await?;
    if reply.is_empty() && refused && req.allow_edits {
        return Err("Antigravity stopped without a report when it tried something it may not do here, such as running a command. What it changed so far is in the folder: check it and finish the part.".into());
    }
    if reply.is_empty() && refused {
        return Err("Antigravity gave no answer: it tried something it may not do while read-only, such as running a command. Put what it needs (for example the output of git diff) in the prompt and ask again.".into());
    }
    Ok(reply)
}

/// True for the last line of an `agy` turn in which a tool was refused.
fn was_refused(line: &str) -> bool {
    line.contains("denied_actions")
        && serde_json::from_str::<Value>(line).is_ok_and(|v| {
            v["result"]["denied_actions"]
                .as_array()
                .is_some_and(|denied| !denied.is_empty())
        })
}

async fn run_codex_once(
    bin: &Path,
    req: &DelegateRequest,
    effort: &str,
    key: Option<String>,
) -> Result<String, String> {
    let sandbox = if req.allow_edits {
        "workspace-write"
    } else {
        "read-only"
    };
    let mut args = codex_cli::args(&codex_cli::ExecOptions {
        compact: None,
        thread: None,
        sandbox,
        approval: "never",
        model: "",
        effort,
        images: &[],
        mcp_url: None,
        mcp_headers: &[],
        guidelines: None,
    });
    if key.is_some() {
        args.splice(
            1..1,
            [
                "-c".into(),
                r#"model_provider="openai""#.into(),
                "-c".into(),
                r#"openai_base_url="https://api.openai.com/v1""#.into(),
                "-c".into(),
                r#"shell_environment_policy.exclude=["CODEX_API_KEY"]"#.into(),
            ],
        );
    }
    let proc = CliProcess::spawn_with(bin, &args, &req.cwd, key.map(|k| ("CODEX_API_KEY", k)))?;
    let mut mapper = CodexMapper::new(&req.cwd, "mcp");
    collect_mapped("Codex", proc, req, true, |line| mapper.feed_line(line)).await
}

/// A lead's own credential, with the budget of its current message. Dropping it revokes both, even
/// on cancellation or spawn failure.
pub struct TeamLease {
    bridge: Arc<McpBridge>,
    pub authorization: String,
}

impl TeamLease {
    /// Replaces what is left of the previous message's budget.
    pub fn set(&self, budget: crate::team::Budget) {
        lock(&self.bridge.teams).insert(self.authorization.clone(), Some(budget));
    }
}

impl Drop for TeamLease {
    fn drop(&mut self) {
        lock(&self.bridge.teams).remove(&self.authorization);
    }
}

/// Running local MCP server handle. Dropping or calling `shutdown()` stops the listener
/// and cleans up any synced `~/.gemini/config/mcp_config.json` entry.
pub struct McpBridge {
    url: String,
    token: String,
    /// By credential. Without a budget, a credential works like the bridge's own token.
    teams: Mutex<HashMap<String, Option<crate::team::Budget>>>,
    delegate: Arc<dyn AgentDelegate>,
    desk: Desk,
    stop_tx: watch::Sender<bool>,
    /// Tool calls currently running.
    in_flight: Arc<AtomicUsize>,
    /// Tool calls that `notifications/cancelled` can stop, keyed by [`cancel_key`].
    cancels: Mutex<HashMap<String, oneshot::Sender<()>>>,
    agy_config_path: std::sync::Mutex<Option<PathBuf>>,
}

impl McpBridge {
    pub async fn start(delegate: Arc<dyn AgentDelegate>) -> Result<Arc<Self>, String> {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .map_err(|e| format!("Cannot start Levity MCP bridge: {e}"))?;
        let addr = listener
            .local_addr()
            .map_err(|e| format!("Cannot read MCP bridge address: {e}"))?;
        let token = format!(
            "{}{}",
            uuid::Uuid::new_v4().simple(),
            uuid::Uuid::new_v4().simple()
        );
        let url = format!("http://127.0.0.1:{}/mcp", addr.port());
        let (stop_tx, mut stop_rx) = watch::channel(false);

        let bridge = Arc::new(Self {
            url,
            token,
            teams: Mutex::new(HashMap::new()),
            delegate,
            desk: Desk::default(),
            stop_tx,
            in_flight: Arc::new(AtomicUsize::new(0)),
            cancels: Mutex::new(HashMap::new()),
            agy_config_path: std::sync::Mutex::new(None),
        });

        let server_bridge = bridge.clone();
        tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = stop_rx.changed() => {
                        if *stop_rx.borrow() {
                            break;
                        }
                    }
                    accepted = listener.accept() => {
                        match accepted {
                            Ok((stream, _)) => {
                                let b = server_bridge.clone();
                                tokio::spawn(async move {
                                    let _ = handle_connection(stream, b).await;
                                });
                            }
                            Err(_) => break,
                        }
                    }
                }
            }
        });

        Ok(bridge)
    }

    pub fn team_lease(self: &Arc<Self>) -> TeamLease {
        let authorization = format!("Bearer {}", uuid::Uuid::new_v4().simple());
        lock(&self.teams).insert(authorization.clone(), None);
        TeamLease {
            bridge: self.clone(),
            authorization,
        }
    }

    /// Every Antigravity process reads the same MCP config, so its calls cannot carry the credential
    /// of their chat. They belong to the Antigravity message running in that project. With several
    /// there, one that `fits` the call answers for it.
    fn agy_team(&self, cwd: &Path, fits: impl Fn(&crate::team::Budget) -> bool) -> Option<String> {
        let teams = lock(&self.teams);
        let running: Vec<_> = teams
            .iter()
            .filter_map(|(auth, budget)| Some((auth, budget.as_ref()?)))
            .filter(|(_, budget)| budget.leads("agy", cwd))
            .collect();
        running
            .iter()
            .find(|(_, budget)| fits(budget))
            .or(running.first())
            .map(|(auth, _)| (*auth).clone())
    }

    /// The credential of the lead that calls, if this call belongs to a team.
    fn lead(
        &self,
        headers: &HashMap<String, String>,
        cwd: &Path,
        fits: impl Fn(&crate::team::Budget) -> bool,
    ) -> Option<String> {
        headers
            .get("authorization")
            .filter(|auth| **auth != format!("Bearer {}", self.token))
            .cloned()
            .or_else(|| {
                (headers.get("x-levity-caller").map(String::as_str) == Some("agy"))
                    .then(|| self.agy_team(cwd, fits))
                    .flatten()
            })
    }

    /// A tool call of the local agent, which runs inside the app instead of calling over HTTP.
    pub async fn call_as_team(
        &self,
        name: &str,
        authorization: &str,
        cwd: &Path,
        args: &Value,
    ) -> Result<String, String> {
        let headers = HashMap::from([
            ("authorization".to_owned(), authorization.to_owned()),
            ("x-levity-caller".to_owned(), "local".to_owned()),
            (
                "x-levity-cwd".to_owned(),
                cwd.to_string_lossy().into_owned(),
            ),
        ]);
        let reply = dispatch_tool(self, name, args, &headers).await;
        let text = reply["content"][0]["text"]
            .as_str()
            .unwrap_or_default()
            .to_owned();
        if reply["isError"] == true {
            Err(text)
        } else {
            Ok(text)
        }
    }

    pub fn url(&self) -> &str {
        &self.url
    }

    pub fn token(&self) -> &str {
        &self.token
    }

    pub fn delegate(&self) -> &Arc<dyn AgentDelegate> {
        &self.delegate
    }

    pub fn info(&self) -> McpBridgeInfo {
        let agy_synced = self
            .agy_config_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .is_some();
        McpBridgeInfo {
            running: !*self.stop_tx.borrow(),
            url: self.url.clone(),
            agy_synced,
            agents: self.delegate.list_agents(),
        }
    }

    /// Builds an inline JSON string for Claude Code's `--mcp-config`.
    pub fn claude_mcp_config(&self, cwd: &Path) -> String {
        self.claude_mcp_config_as(&format!("Bearer {}", self.token), cwd)
    }

    pub fn claude_mcp_config_as(&self, authorization: &str, cwd: &Path) -> String {
        json!({
            "mcpServers": {
                "levity": {
                    "type": "http",
                    "url": self.url,
                    "timeout": CLIENT_TIMEOUT_SECS * 1000,
                    "headers": {
                        "Authorization": authorization,
                        "X-Levity-Caller": "claude",
                        "X-Levity-Cwd": cwd.to_string_lossy(),
                        "X-Levity-Depth": "0"
                    }
                }
            }
        })
        .to_string()
    }

    /// Returns `(key, value)` HTTP headers for Codex's `-c mcp_servers.levity.http_headers=...`.
    pub fn codex_mcp_headers(&self, cwd: &Path) -> Vec<(String, String)> {
        vec![
            ("Authorization".into(), format!("Bearer {}", self.token)),
            ("X-Levity-Caller".into(), "codex".into()),
            ("X-Levity-Cwd".into(), cwd.to_string_lossy().into_owned()),
            ("X-Levity-Depth".into(), "0".into()),
        ]
    }

    /// Registers `"levity"` in `~/.gemini/config/mcp_config.json` (preserving existing entries)
    /// so Antigravity CLI sessions can call `ask_agent` / `list_agents` seamlessly.
    pub fn sync_agy_config(&self) -> Result<(), String> {
        let Some(home) = std::env::var_os("HOME") else {
            return Err("Home directory unavailable".into());
        };
        let path = PathBuf::from(home).join(".gemini/config/mcp_config.json");
        self.sync_agy_config_at(&path)
    }

    pub fn sync_agy_config_at(&self, path: &Path) -> Result<(), String> {
        register_agy_mcp_at(path, &self.url, &self.token)?;
        *self
            .agy_config_path
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = Some(path.to_path_buf());
        Ok(())
    }

    /// Stops the listener, cancels running tool calls (which kills their child processes) and
    /// waits briefly for that, since the app may exit right after.
    pub fn shutdown(&self) {
        self.stop_tx.send_replace(true);
        for _ in 0..100 {
            if self.in_flight.load(Ordering::SeqCst) == 0 {
                break;
            }
            std::thread::sleep(Duration::from_millis(10));
        }
        let path = self
            .agy_config_path
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .take();
        if let Some(p) = path {
            let _ = unregister_agy_mcp_at(&p);
        }
    }
}

/// Inserts or updates ONLY the `mcpServers.levity` entry in `mcp_config.json`, preserving all others.
pub fn register_agy_mcp_at(path: &Path, url: &str, token: &str) -> Result<(), String> {
    let mut root = match std::fs::read_to_string(path) {
        Ok(raw) if !raw.trim().is_empty() => {
            serde_json::from_str::<Value>(&raw).unwrap_or_else(|_| json!({}))
        }
        _ => json!({}),
    };
    if !root.is_object() {
        root = json!({});
    }
    let servers = root
        .as_object_mut()
        .unwrap()
        .entry("mcpServers")
        .or_insert_with(|| json!({}));
    if !servers.is_object() {
        *servers = json!({});
    }
    servers.as_object_mut().unwrap().insert(
        "levity".into(),
        json!({
            "url": url,
            "timeoutSeconds": CLIENT_TIMEOUT_SECS,
            "headers": {
                "Authorization": format!("Bearer {token}"),
                "X-Levity-Caller": "agy",
                "X-Levity-Depth": "0"
            }
        }),
    );
    let bytes = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
    crate::chat::write_atomic(path, &bytes)
}

/// Removes ONLY the `mcpServers.levity` entry from `mcp_config.json`.
pub fn unregister_agy_mcp_at(path: &Path) -> Result<(), String> {
    let Ok(raw) = std::fs::read_to_string(path) else {
        return Ok(());
    };
    let Ok(mut root) = serde_json::from_str::<Value>(&raw) else {
        return Ok(());
    };
    let removed = root
        .get_mut("mcpServers")
        .and_then(Value::as_object_mut)
        .and_then(|m| m.remove("levity"))
        .is_some();
    if removed {
        let bytes = serde_json::to_vec_pretty(&root).map_err(|e| e.to_string())?;
        crate::chat::write_atomic(path, &bytes)?;
    }
    Ok(())
}

/// Adds the `cwd` argument that Antigravity must send (its config is shared by all folders).
fn with_cwd(mut properties: Value) -> Value {
    properties["cwd"] = json!({
        "type": "string",
        "description": "Absolute path of the project folder. Defaults to the caller's workspace; Antigravity must send it."
    });
    properties
}

pub const WAIT_DESCRIPTION: &str = "Team Mode: wait for the helpers you started in the background. Returns as soon as one is done, with its report and who is still working. Do your own part first, and call it until nobody is working before you finish.";

pub fn wait_properties() -> Value {
    json!({
        "timeout_seconds": {
            "type": "integer",
            "description": "Maximum seconds to wait (default and maximum 240). Call again to go on waiting."
        }
    })
}

fn tool_definitions(local: bool) -> Value {
    let (names, local_name, local_help) = if local {
        (
            "claude, agy/Antigravity, codex, codex-api, local",
            ", or local",
            ", 'local' for Local model",
        )
    } else {
        ("claude, agy/Antigravity, codex, codex-api", "", "")
    };
    let mut agent_ids = vec!["claude", "agy", "antigravity", "codex", "codex-api"];
    if local {
        agent_ids.push("local");
    }
    json!([
        {
            "name": LIST_AGENTS,
            "description": format!("List coding agents available through Levity ({names}) and whether each is installed."),
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": ASK_AGENT,
            "description": format!("Delegate a question, code review, research task, or edit to another coding agent managed by Levity (claude, agy/Antigravity, codex, codex-api{local_name}). Runs in read-only plan mode by default unless allow_edits is true. In Team Mode a helper with allow_edits works in the background on the `files` you give it; collect its result with wait_agents. Antigravity callers must pass `cwd` (an absolute path)."),
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "enum": agent_ids,
                        "description": format!("Target agent to invoke (e.g. 'claude' for Claude Code, 'agy' or 'antigravity' for Antigravity, 'codex' for the usual Codex login, 'codex-api' only when your team offers it and the user requests separate API billing{local_help}).")
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Clear, self-contained task, question, or review request for the target agent."
                    },
                    "hosted_family": {
                        "type":"string","enum":["auto","gemini","claude","gpt"],
                        "description":"Only for agy in Team Mode. Choose a model family on the Antigravity account. Omit for direct agents."
                    },
                    "model_tier": {
                        "type":"string", "enum":["fast","standard","deep"],
                        "description":"Team Mode only. Default fast for small checks, standard for analysis, deep for difficult reasoning."
                    },
                    "allow_edits": {
                        "type": "boolean",
                        "description": "Allow the target agent to edit files or run mutating commands. Defaults to false (read-only plan mode)."
                    },
                    "title": {
                        "type": "string",
                        "description": "Team Mode: this part in 2 to 6 plain words, shown to the user, e.g. Login form or Review of the parser."
                    },
                    "files": {
                        "type": "array",
                        "items": {"type": "string"},
                        "description": "Team Mode, required with allow_edits: every file or folder this helper may create, change or delete, relative to the project. Nobody else changes them until it is done."
                    },
                    "background": {
                        "type": "boolean",
                        "description": "Team Mode only: return at once and collect the answer with wait_agents. Always on with allow_edits."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Absolute path of the project directory to work in. Defaults to the caller's workspace when the client sends it; required when it does not (Antigravity)."
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "description": "Maximum seconds to wait for a response (default 180, range 15-600; in the background default 1800, up to 3600)."
                    }
                },
                "required": ["agent", "prompt"],
                "additionalProperties": false
            }
        },
        {
            "name": WAIT_AGENTS,
            "description": WAIT_DESCRIPTION,
            "inputSchema": {
                "type": "object",
                "properties": with_cwd(wait_properties()),
                "additionalProperties": false
            }
        },
        {
            "name": pull_request::OPEN_PR,
            "description": pull_request::open_pr_description(),
            "inputSchema": {
                "type": "object",
                "properties": with_cwd(pull_request::open_pr_properties()),
                "required": ["title", "body", "files"],
                "additionalProperties": false
            }
        },
        {
            "name": pull_request::MERGE_PR,
            "description": pull_request::merge_pr_description(),
            "inputSchema": {
                "type": "object",
                "properties": with_cwd(pull_request::merge_pr_properties()),
                "additionalProperties": false
            }
        }
    ])
}

async fn handle_connection(stream: TcpStream, bridge: Arc<McpBridge>) -> Result<(), String> {
    let (read_half, mut write_half) = stream.into_split();
    let mut reader = BufReader::new(read_half);

    let mut request_line = String::new();
    let n = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut request_line))
        .await
        .map_err(|_| "timeout".to_owned())?
        .map_err(|e| e.to_string())?;
    if n == 0 {
        return Ok(());
    }
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");

    let mut headers: HashMap<String, String> = HashMap::new();
    let mut header_count = 0usize;
    loop {
        let mut line = String::new();
        let n = tokio::time::timeout(Duration::from_secs(10), reader.read_line(&mut line))
            .await
            .map_err(|_| "timeout".to_owned())?
            .map_err(|e| e.to_string())?;
        if n == 0 || line == "\r\n" || line == "\n" {
            break;
        }
        header_count += 1;
        if header_count > 128 {
            send_http(&mut write_half, 400, "Bad Request", &[], b"").await?;
            return Ok(());
        }
        if let Some((k, v)) = line.split_once(':') {
            headers.insert(k.trim().to_ascii_lowercase(), v.trim().to_owned());
        }
    }

    if path != "/mcp" {
        send_http(&mut write_half, 404, "Not Found", &[], b"Not Found").await?;
        return Ok(());
    }

    let expected_auth = format!("Bearer {}", bridge.token);
    if !headers
        .get("authorization")
        .is_some_and(|auth| auth == &expected_auth || lock(&bridge.teams).contains_key(auth))
    {
        send_http(&mut write_half, 401, "Unauthorized", &[], b"Unauthorized").await?;
        return Ok(());
    }

    match method {
        "DELETE" => {
            send_http(&mut write_half, 200, "OK", &[], b"").await?;
            return Ok(());
        }
        "GET" => {
            send_http(
                &mut write_half,
                405,
                "Method Not Allowed",
                &[("Allow", "POST, DELETE")],
                b"",
            )
            .await?;
            return Ok(());
        }
        "POST" => {}
        _ => {
            send_http(
                &mut write_half,
                405,
                "Method Not Allowed",
                &[("Allow", "POST, DELETE")],
                b"",
            )
            .await?;
            return Ok(());
        }
    }

    let content_len: usize = headers
        .get("content-length")
        .and_then(|s| s.parse().ok())
        .unwrap_or(0);
    if content_len > MAX_REQUEST_BYTES {
        send_http(
            &mut write_half,
            413,
            "Payload Too Large",
            &[],
            b"Payload too large",
        )
        .await?;
        return Ok(());
    }
    let mut body = vec![0u8; content_len];
    if content_len > 0 {
        tokio::time::timeout(Duration::from_secs(10), reader.read_exact(&mut body))
            .await
            .map_err(|_| "timeout".to_owned())?
            .map_err(|e| e.to_string())?;
    }

    let rpc: Value = match serde_json::from_slice(&body) {
        Ok(v) => v,
        Err(e) => {
            let err = json!({
                "jsonrpc": "2.0",
                "id": Value::Null,
                "error": { "code": -32700, "message": format!("Parse error: {e}") }
            });
            send_json(&mut write_half, 400, &err, None).await?;
            return Ok(());
        }
    };

    let mut id = rpc.get("id").cloned();
    let rpc_method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    let session = headers.get("mcp-session-id").map(String::as_str);
    if rpc_method == "notifications/cancelled" {
        if let Some(key) = cancel_key(session, params.get("requestId")) {
            let sender = lock(&bridge.cancels).remove(&key);
            if let Some(sender) = sender {
                let _ = sender.send(());
            }
        }
        id = None;
    }

    // Notifications (no `id`) get HTTP 202 Accepted with empty body per Streamable HTTP spec.
    if id.is_none() || rpc_method.starts_with("notifications/") {
        send_http(&mut write_half, 202, "Accepted", &[], b"").await?;
        return Ok(());
    }
    let id = id.unwrap();

    let (response, session_id) = match rpc_method {
        "initialize" => {
            let sid = uuid::Uuid::new_v4().simple().to_string();
            let reply = json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": {
                    "protocolVersion": "2025-03-26",
                    "capabilities": { "tools": {} },
                    "instructions": pull_request::MCP_INSTRUCTIONS,
                    "serverInfo": {
                        "name": "levity",
                        "version": env!("CARGO_PKG_VERSION")
                    }
                }
            });
            (reply, Some(sid))
        }
        "ping" => (json!({ "jsonrpc": "2.0", "id": id, "result": {} }), None),
        "tools/list" => (
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions(local_available(&bridge)) }
            }),
            None,
        ),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params
                .get("arguments")
                .cloned()
                .unwrap_or_else(|| json!({}));
            let key = cancel_key(session, Some(&id));
            let (cancel_tx, cancel_rx) = oneshot::channel();
            if let Some(key) = &key {
                lock(&bridge.cancels).insert(key.clone(), cancel_tx);
            }
            let mut stop = bridge.stop_tx.subscribe();
            // Dropped after the `select!`, once the dispatch future (and its child) is gone.
            let _running = Running::new(&bridge.in_flight);
            // Every branch but the first drops the dispatch future, which kills the child.
            let tool_result = tokio::select! {
                result = dispatch_tool(&bridge, name, &args, &headers) => Some(result),
                _ = client_gone(&mut reader) => None,
                _ = async { let _ = stop.wait_for(|stopped| *stopped).await; } => None,
                _ = async {
                    if cancel_rx.await.is_err() {
                        std::future::pending::<()>().await;
                    }
                } => Some(json!({
                    "content": [{ "type": "text", "text": "Cancelled by the client" }],
                    "isError": true
                })),
            };
            if let Some(key) = &key {
                lock(&bridge.cancels).remove(key);
            }
            let Some(tool_result) = tool_result else {
                return Ok(());
            };
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": tool_result
                }),
                None,
            )
        }
        _ => (
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": { "code": -32601, "message": format!("Method not found: {rpc_method}") }
            }),
            None,
        ),
    };

    send_json(&mut write_half, 200, &response, session_id.as_deref()).await
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// Request ids are only unique within one MCP session, so without a session there is no key.
fn cancel_key(session: Option<&str>, id: Option<&Value>) -> Option<String> {
    Some(format!("{} {}", session?, id?))
}

/// Resolves once the client has closed its side of the connection (EOF or a read error).
///
/// A FIN from a half-close looks the same as a full close until something is written, so both
/// count as gone. The HTTP clients of the CLIs (Node fetch, hyper, Go `net/http`) keep their
/// write side open while they wait for a response, and close the socket to abort; hyper and Go
/// servers treat EOF the same way. Extra (pipelined) bytes are discarded: every response closes
/// the connection.
async fn client_gone(reader: &mut (impl tokio::io::AsyncRead + Unpin)) {
    let mut sink = [0u8; 1024];
    while matches!(reader.read(&mut sink).await, Ok(n) if n > 0) {}
}

fn local_available(bridge: &McpBridge) -> bool {
    bridge
        .delegate
        .list_agents()
        .iter()
        .any(|a| a.id == "local" && a.available)
}

async fn dispatch_tool(
    bridge: &McpBridge,
    name: &str,
    args: &Value,
    headers: &HashMap<String, String>,
) -> Value {
    match name {
        LIST_AGENTS => {
            let agents = bridge.delegate.list_agents();
            let text = serde_json::to_string_pretty(&agents).unwrap_or_else(|_| "[]".into());
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            })
        }
        ASK_AGENT => {
            let target = args
                .get("agent")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let prompt = args
                .get("prompt")
                .and_then(Value::as_str)
                .unwrap_or("")
                .to_owned();
            let allow_edits = args
                .get("allow_edits")
                .and_then(Value::as_bool)
                .unwrap_or(false);
            if allow_edits && headers.contains_key(&READ_ONLY_HEADER.to_ascii_lowercase()) {
                return tool_error(
                    "You are read-only, so the agent you ask is too. Call the tool again without allow_edits.".into(),
                );
            }
            let caller = headers.get("x-levity-caller").cloned();
            let depth = headers
                .get("x-levity-depth")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            if caller.as_deref() == Some("agy") && bridge.delegate.delegated_agy_running() {
                return tool_error(format!(
                    "Maximum agent delegation depth ({MAX_DELEGATION_DEPTH}) reached: a delegated Antigravity agent is running, so Antigravity calls count as nested and cannot delegate. Answer the task yourself, or retry after that agent finishes."
                ));
            }
            let cwd = match requested_cwd(args, headers) {
                Ok(cwd) => cwd,
                Err(message) => return tool_error(message),
            };
            let mut origin = headers.get("x-levity-cwd").map(PathBuf::from);
            if allow_edits
                && caller.as_deref() == Some("agy")
                && lock(&bridge.teams)
                    .values()
                    .flatten()
                    .any(|budget| budget.leads("agy", &cwd) && !budget.crew.rights().write)
            {
                // Which chat calls is unknown, so the strictest one counts.
                return tool_error("An Antigravity chat that may only read is working in this project, so helpers only read. Ask without allow_edits.".into());
            }
            let mut allowance = None;
            {
                let scoped = bridge.lead(headers, &cwd, |budget| budget.offers(&target));
                let mut teams = lock(&bridge.teams);
                let budget = match scoped.map(|auth| teams.get_mut(&auth)) {
                    Some(None) => return tool_error("This team turn has ended.".into()),
                    Some(Some(budget)) => budget.as_mut(),
                    None => None,
                };
                if let Some(budget) = budget {
                    origin.get_or_insert_with(|| budget.root().to_owned());
                    match claim(budget, &bridge.desk, args, &target, &cwd, &prompt) {
                        Ok(claimed) => allowance = Some(claimed),
                        Err(error) => return tool_error(error),
                    }
                }
            }
            let background = allowance.as_ref().is_some_and(|a| {
                a.reserved.is_some() || args["background"].as_bool().unwrap_or(false)
            });
            let (usual, most) = match (background, allow_edits) {
                (true, true) => (TASK_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS),
                (true, false) => (DEFAULT_TIMEOUT_SECS, MAX_TASK_TIMEOUT_SECS),
                _ => (DEFAULT_TIMEOUT_SECS, MAX_TIMEOUT_SECS),
            };
            let timeout_secs = args
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(usual)
                .clamp(MIN_TIMEOUT_SECS, most);
            let mut req = DelegateRequest {
                target,
                prompt,
                cwd,
                allow_edits,
                timeout: Duration::from_secs(timeout_secs),
                caller,
                depth,
                work: None,
            };
            let answer = match allowance {
                None => bridge.delegate.ask_routed(req, origin, None).await,
                Some(Allowance {
                    crew,
                    helper,
                    reserved,
                    call,
                    routing,
                }) => {
                    let mut files = String::new();
                    let reserved = reserved.map(|(work, reserved)| {
                        files = work.list();
                        req.work = Some(work);
                        reserved
                    });
                    let title = args["title"]
                        .as_str()
                        .into_iter()
                        .chain(req.prompt.lines())
                        .map(str::trim)
                        .find(|line| !line.is_empty())
                        .unwrap_or_default();
                    let part = crew::Part {
                        helper: helper.into(),
                        title: title.chars().take(120).collect(),
                        files,
                    };
                    let delegate = bridge.delegate.clone();
                    let asked = async move {
                        let started = std::time::Instant::now();
                        let answer = delegate.ask_routed(req, origin, Some(routing)).await;
                        // The parent may have finalized its report on cancellation.
                        if let Some(call) = lock(&call.0).calls.get_mut(call.1) {
                            call.elapsed_ms = Some(started.elapsed().as_millis() as u64);
                            call.success = Some(answer.is_ok());
                        }
                        answer
                            .map(crate::team::compact_reply)
                            .map_err(crate::team::compact_reply)
                    };
                    if background {
                        let in_flight = bridge.in_flight.clone();
                        let mut stop = bridge.stop_tx.subscribe();
                        // Counted from now on: closing the app waits until the helper is gone.
                        let running = Running::new(&in_flight);
                        crew.start(part, async move {
                            let _running = running;
                            let _reserved = reserved;
                            tokio::select! {
                                biased;
                                _ = async { let _ = stop.wait_for(|stopped| *stopped).await; } => {
                                    Err("Levity is closing.".into())
                                }
                                answer = asked => answer,
                            }
                        })
                        .map(|task| format!(
                            "{task} started. Go on with your own part and collect the result with {WAIT_AGENTS}."
                        ))
                    } else {
                        let shown = crew.follow(part);
                        let answer = shown.shown(asked).await;
                        shown.done(answer.clone());
                        answer
                    }
                }
            };
            match answer {
                Ok(text) if text.is_empty() => tool_text("(empty reply)".into()),
                Ok(text) => tool_text(text),
                Err(err) => tool_error(err),
            }
        }
        WAIT_AGENTS => {
            let root = args["cwd"]
                .as_str()
                .or(headers.get("x-levity-cwd").map(String::as_str))
                .map(crate::settings::expand_tilde)
                .unwrap_or_default();
            let crew = bridge
                .lead(headers, &root, |budget| budget.crew.busy())
                .and_then(|auth| Some(lock(&bridge.teams).get(&auth)?.as_ref()?.crew.clone()));
            let Some(crew) = crew else {
                return tool_error("No helper is working for you. Go on alone.".into());
            };
            let limit = args["timeout_seconds"]
                .as_u64()
                .unwrap_or(MAX_WAIT_SECS)
                .clamp(1, MAX_WAIT_SECS);
            tool_text(crew.wait(Duration::from_secs(limit)).await)
        }
        pull_request::OPEN_PR | pull_request::MERGE_PR => {
            // The agent that delegated the work ships it.
            let nested = headers.get("x-levity-depth").is_some_and(|d| d != "0")
                || (headers.get("x-levity-caller").map(String::as_str) == Some("agy")
                    && bridge.delegate.delegated_agy_running());
            if nested {
                return tool_error(format!(
                    "A delegated agent cannot use {name}. Report your changes; the agent that asked you will ship them."
                ));
            }
            let result = match requested_cwd(args, headers) {
                Ok(cwd) => pull_request::call(name, args, &cwd).await,
                Err(message) => Err(message),
            };
            match result {
                Ok(text) => json!({
                    "content": [{ "type": "text", "text": text }],
                    "isError": false
                }),
                Err(err) => tool_error(err),
            }
        }
        other => tool_error(format!("Unknown tool: {other}")),
    }
}

/// What a team's lead gets for one request to a helper.
struct Allowance {
    crew: Arc<crate::crew::Crew>,
    helper: &'static str,
    reserved: Option<(Assignment, crate::crew::Reserved)>,
    /// Where the call is recorded.
    call: (crate::team::Trace, usize),
    routing: Routing,
}

fn claim(
    budget: &mut crate::team::Budget,
    desk: &Desk,
    args: &Value,
    target: &str,
    cwd: &Path,
    prompt: &str,
) -> Result<Allowance, String> {
    let helper = normalize_agent(target).ok_or("Unknown helper.")?;
    let family = budget.family(target, args["hosted_family"].as_str())?;
    let tier = budget.tier(args["model_tier"].as_str())?;
    let edits = args["allow_edits"].as_bool().unwrap_or(false);
    if budget.crew.resting() && (edits || args["background"].as_bool().unwrap_or(false)) {
        return Err("Your message has ended, so no helper can start in the background now.".into());
    }
    // Put back at once if the budget refuses.
    let reserved = if edits {
        let files: Vec<String> = args["files"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|file| file.as_str().map(str::to_owned))
            .collect();
        let commands = budget.crew.rights().commands;
        let work = Assignment::new(budget.root(), &files, commands)?;
        let reserved = desk.reserve(helper, &work)?;
        Some((work, reserved))
    } else {
        None
    };
    budget.claim(target, cwd, edits, prompt)?;
    let trace = budget.trace.clone();
    let index = {
        let mut report = lock(&trace);
        report.calls.push(crate::team::Call {
            helper: helper.into(),
            model: None,
            prompt_chars: prompt.chars().count(),
            elapsed_ms: None,
            success: None,
        });
        report.calls.len() - 1
    };
    Ok(Allowance {
        crew: budget.crew.clone(),
        helper,
        reserved,
        call: (trace.clone(), index),
        routing: Routing {
            family,
            tier,
            trace,
            index,
        },
    })
}

fn tool_text(text: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": text }],
        "isError": false
    })
}

fn tool_error(message: String) -> Value {
    json!({
        "content": [{ "type": "text", "text": message }],
        "isError": true
    })
}

/// The `cwd` argument, else the caller's `X-Levity-Cwd`. There is deliberately no fallback:
/// an agent must never work in `$HOME` (or the app's directory) by accident.
fn requested_cwd(args: &Value, headers: &HashMap<String, String>) -> Result<PathBuf, String> {
    let given = |value: Option<&str>| {
        value
            .filter(|s| !s.trim().is_empty())
            .map(crate::settings::expand_tilde)
    };
    let header = given(headers.get("x-levity-cwd").map(String::as_str));
    let cwd = match (given(args.get("cwd").and_then(Value::as_str)), header) {
        (Some(arg), Some(base)) => base.join(arg),
        (Some(arg), None) if arg.is_absolute() => arg,
        (None, Some(header)) => header,
        _ => {
            return Err("No working directory: your client did not send one. Call the tool again with the `cwd` argument set to the absolute path of the project directory.".into());
        }
    };
    if !cwd.is_dir() {
        return Err(format!(
            "Working directory does not exist: {}",
            cwd.display()
        ));
    }
    Ok(cwd)
}

async fn send_json(
    write: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    body: &Value,
    session_id: Option<&str>,
) -> Result<(), String> {
    let bytes = serde_json::to_vec(body).map_err(|e| e.to_string())?;
    let reason = match status {
        200 => "OK",
        400 => "Bad Request",
        _ => "Error",
    };
    let mut extra: Vec<(&str, &str)> = vec![("Content-Type", "application/json")];
    if let Some(sid) = session_id {
        extra.push(("Mcp-Session-Id", sid));
    }
    send_http(write, status, reason, &extra, &bytes).await
}

async fn send_http(
    write: &mut tokio::net::tcp::OwnedWriteHalf,
    status: u16,
    reason: &str,
    headers: &[(&str, &str)],
    body: &[u8],
) -> Result<(), String> {
    let mut head = format!(
        "HTTP/1.1 {status} {reason}\r\nContent-Length: {}\r\nConnection: close\r\n",
        body.len()
    );
    for (k, v) in headers {
        head.push_str(&format!("{k}: {v}\r\n"));
    }
    head.push_str("\r\n");
    write
        .write_all(head.as_bytes())
        .await
        .map_err(|e| e.to_string())?;
    if !body.is_empty() {
        write.write_all(body).await.map_err(|e| e.to_string())?;
    }
    write.flush().await.map_err(|e| e.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::crew::Rights;
    use std::sync::Mutex;

    struct FakeDelegate {
        seen: Mutex<Vec<DelegateRequest>>,
    }

    impl AgentDelegate for FakeDelegate {
        fn list_agents(&self) -> Vec<AgentAvailability> {
            vec![
                AgentAvailability {
                    id: "claude".into(),
                    name: "Claude Code".into(),
                    available: true,
                    detail: "/usr/local/bin/claude".into(),
                },
                AgentAvailability {
                    id: "agy".into(),
                    name: "Antigravity".into(),
                    available: true,
                    detail: "/usr/local/bin/agy".into(),
                },
            ]
        }

        fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture {
            let depth = req.depth;
            let target = req.target.clone();
            let allow_edits = req.allow_edits;
            self.seen.lock().unwrap().push(req);
            Box::pin(async move {
                if depth >= MAX_DELEGATION_DEPTH {
                    return Err("Maximum agent delegation depth reached".into());
                }
                Ok(format!("reply from {target} (allow_edits={allow_edits})"))
            })
        }
    }

    #[tokio::test]
    async fn team_lease_scopes_calls_and_expires() {
        let fake = Arc::new(FakeDelegate {
            seen: Mutex::default(),
        });
        let bridge = Arc::new(McpBridge {
            url: String::new(),
            token: "regular".into(),
            delegate: fake.clone(),
            desk: Desk::default(),
            teams: Mutex::default(),
            stop_tx: watch::channel(false).0,
            in_flight: Arc::default(),
            cancels: Mutex::default(),
            agy_config_path: Mutex::default(),
        });
        let root = tempfile::tempdir().unwrap();
        let choice: crate::team::TeamChoice = serde_json::from_value(json!({
            "helpers": ["claude", "agy"], "mode": "balanced"
        }))
        .unwrap();
        let lease = bridge.team_lease();
        lease.set(
            choice
                .prepare(
                    "codex",
                    &crate::settings::Settings::default(),
                    root.path(),
                    Rights::ALL,
                )
                .0,
        );
        let headers = HashMap::from([
            ("authorization".to_string(), lease.authorization.clone()),
            (
                "x-levity-cwd".to_string(),
                root.path().to_string_lossy().into_owned(),
            ),
        ]);
        let a = json!({"agent":"agy","prompt":"Review the tests"});
        let b = json!({"agent":"claude","prompt":"Inspect the implementation"});
        let (first, second) = tokio::join!(
            dispatch_tool(&bridge, "ask_agent", &a, &headers),
            dispatch_tool(&bridge, "ask_agent", &b, &headers)
        );
        assert_eq!(first["isError"], false);
        assert_eq!(second["isError"], false);
        assert_eq!(
            dispatch_tool(&bridge, "ask_agent", &a, &headers).await["isError"],
            true
        );
        {
            let teams = lock(&bridge.teams);
            let report = lock(&teams[&lease.authorization].as_ref().unwrap().trace);
            assert_eq!(report.calls.len(), 2);
            assert!(
                report
                    .calls
                    .iter()
                    .all(|c| c.elapsed_ms.is_some() && c.success == Some(true))
            );
            assert!(
                !serde_json::to_string(&*report)
                    .unwrap()
                    .contains("Review the tests")
            );
        }
        drop(lease);
        assert!(lock(&bridge.teams).is_empty());
        assert_eq!(
            dispatch_tool(&bridge, "ask_agent", &b, &headers).await["isError"],
            true
        );
        assert_eq!(fake.seen.lock().unwrap().len(), 2);

        // Antigravity only has the shared token: its project finds the running message.
        let choice: crate::team::TeamChoice = serde_json::from_value(json!({
            "helpers": ["claude", "codex"], "mode": "parallel"
        }))
        .unwrap();
        let prepare = || {
            choice
                .prepare(
                    "agy",
                    &crate::settings::Settings::default(),
                    root.path(),
                    Rights::ALL,
                )
                .0
        };
        let shared = HashMap::from([
            ("authorization".to_string(), "Bearer regular".to_string()),
            ("x-levity-caller".to_string(), "agy".to_string()),
        ]);
        let ask = |agent: &str, cwd: &Path, edits: bool| json!({"agent": agent, "prompt": format!("Check {agent}"), "cwd": cwd, "allow_edits": edits});
        let call = async |args: Value| dispatch_tool(&bridge, "ask_agent", &args, &shared).await;
        let lease = bridge.team_lease();
        lease.set(prepare());
        assert_eq!(
            call(ask("claude", root.path(), true)).await["isError"],
            true
        );
        assert_eq!(
            call(ask("claude", root.path(), false)).await["isError"],
            false
        );
        assert_eq!(
            call(ask("claude", root.path(), false)).await["isError"],
            true
        );
        // Antigravity can hand out work and collect it, too.
        let part = json!({"agent": "codex", "prompt": "Build it", "cwd": root.path(), "allow_edits": true, "files": ["a.rs"]});
        assert_eq!(call(part.clone()).await["isError"], false);
        let wait = json!({"cwd": root.path()});
        let report = dispatch_tool(&bridge, WAIT_AGENTS, &wait, &shared).await;
        assert!(
            report
                .to_string()
                .contains("reply from codex (allow_edits=true)")
        );
        // Between two messages nobody could stop a helper that writes.
        let crew = lock(&bridge.teams)[&lease.authorization]
            .as_ref()
            .unwrap()
            .crew
            .clone();
        crew.rest(true);
        let late = json!({"agent": "codex", "prompt": "Late", "cwd": root.path(), "allow_edits": true, "files": ["a.rs"]});
        assert!(
            call(late.clone())
                .await
                .to_string()
                .contains("message has ended")
        );
        crew.rest(false);
        assert_eq!(call(late).await["isError"], false);
        // The next message starts afresh, on the same credential.
        lease.set(prepare());
        assert_eq!(
            call(ask("claude", root.path(), false)).await["isError"],
            false
        );
        // Other projects, and Antigravity outside a Levity chat, are not part of this team.
        let other = tempfile::tempdir().unwrap();
        assert_eq!(
            call(ask("claude", other.path(), true)).await["isError"],
            false
        );
        drop(lease);
        assert_eq!(
            call(ask("claude", root.path(), true)).await["isError"],
            false
        );

        // The local agent calls from inside the app.
        let lease = bridge.team_lease();
        lease.set(
            choice
                .prepare(
                    "local",
                    &crate::settings::Settings::default(),
                    root.path(),
                    Rights::ALL,
                )
                .0,
        );
        let local = async || {
            bridge
                .call_as_team(
                    ASK_AGENT,
                    &lease.authorization,
                    root.path(),
                    &ask("codex", root.path(), false),
                )
                .await
        };
        assert!(local().await.unwrap().contains("reply from codex"));
        assert!(local().await.is_err());
    }

    #[tokio::test]
    async fn streamable_http_mcp_auth_tools_list_and_ask_agent() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(FakeDelegate {
            seen: Mutex::new(Vec::new()),
        });
        let bridge = McpBridge::start(fake.clone()).await.unwrap();
        // Claude would give up on a helper after a minute.
        let config: Value =
            serde_json::from_str(&bridge.claude_mcp_config(Path::new("/work"))).unwrap();
        assert_eq!(config["mcpServers"]["levity"]["timeout"], 660_000);
        let client = reqwest::Client::new();

        // Unauthenticated call is rejected.
        let unauth = client
            .post(bridge.url())
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap();
        assert_eq!(unauth.status(), 401);

        // Initialize succeeds with bearer token.
        let init = client
            .post(bridge.url())
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "initialize"}))
            .send()
            .await
            .unwrap();
        assert_eq!(init.status(), 200);
        assert!(init.headers().contains_key("mcp-session-id"));
        let init_json: Value = init.json().await.unwrap();
        assert_eq!(init_json["result"]["serverInfo"]["name"], "levity");

        assert!(
            init_json["result"]["instructions"]
                .as_str()
                .unwrap()
                .contains("open_pr")
        );

        // tools/list advertises the agent bridge and the pull request tools.
        let list: Value = client
            .post(bridge.url())
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .json(&json!({"jsonrpc": "2.0", "id": 2, "method": "tools/list"}))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        let names: Vec<&str> = list["result"]["tools"]
            .as_array()
            .unwrap()
            .iter()
            .filter_map(|t| t["name"].as_str())
            .collect();
        assert_eq!(
            names,
            vec![
                "list_agents",
                "ask_agent",
                "wait_agents",
                "open_pr",
                "merge_pr"
            ]
        );

        // tools/call ask_agent defaults to allow_edits=false and passes caller headers.
        let call: Value = client
            .post(bridge.url())
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .header("X-Levity-Caller", "agy")
            .header("X-Levity-Cwd", dir.path().to_string_lossy().as_ref())
            .header("X-Levity-Depth", "0")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 3,
                "method": "tools/call",
                "params": {
                    "name": "ask_agent",
                    "arguments": {
                        "agent": "claude",
                        "prompt": "Review this diff"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(call["result"]["isError"], false);
        assert_eq!(
            call["result"]["content"][0]["text"],
            "reply from claude (allow_edits=false)"
        );
        {
            let seen = fake.seen.lock().unwrap();
            assert_eq!(seen.len(), 1);
            assert_eq!(seen[0].caller.as_deref(), Some("agy"));
            assert_eq!(seen[0].cwd, dir.path());
            assert!(!seen[0].allow_edits);
        }

        // A read-only caller may ask, but not have files edited for it.
        for (allow_edits, refused) in [(true, true), (false, false)] {
            let reply: Value = client
                .post(bridge.url())
                .header("Authorization", format!("Bearer {}", bridge.token()))
                .header("X-Levity-Cwd", dir.path().to_string_lossy().as_ref())
                .header(READ_ONLY_HEADER, "1")
                .json(&json!({
                    "jsonrpc": "2.0",
                    "id": 6,
                    "method": "tools/call",
                    "params": {
                        "name": ASK_AGENT,
                        "arguments": {
                            "agent": "agy",
                            "prompt": "Fix it",
                            "allow_edits": allow_edits
                        }
                    }
                }))
                .send()
                .await
                .unwrap()
                .json()
                .await
                .unwrap();
            assert_eq!(reply["result"]["isError"], refused, "{reply}");
        }
        assert_eq!(fake.seen.lock().unwrap().len(), 2);

        // Depth limit blocks recursive delegation.
        let blocked: Value = client
            .post(bridge.url())
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .header("X-Levity-Cwd", dir.path().to_string_lossy().as_ref())
            .header("X-Levity-Depth", "1")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 4,
                "method": "tools/call",
                "params": {
                    "name": "ask_agent",
                    "arguments": {
                        "agent": "agy",
                        "prompt": "Loop forever"
                    }
                }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(blocked["result"]["isError"], true);
        assert!(
            blocked["result"]["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("depth")
        );

        // A delegated agent leaves shipping to its caller.
        let nested: Value = client
            .post(bridge.url())
            .header("Authorization", format!("Bearer {}", bridge.token()))
            .header("X-Levity-Cwd", dir.path().to_string_lossy().as_ref())
            .header("X-Levity-Depth", "1")
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 5,
                "method": "tools/call",
                "params": { "name": "open_pr", "arguments": { "title": "x", "body": "", "files": [] } }
            }))
            .send()
            .await
            .unwrap()
            .json()
            .await
            .unwrap();
        assert_eq!(nested["result"]["isError"], true);
        assert!(nested.to_string().contains("delegated agent"));

        bridge.shutdown();
    }

    #[tokio::test]
    async fn read_only_antigravity_answers_directly_or_says_why_not() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let bin = dir.path().join("agy");
        let result = |response: &str, denied: &str| {
            format!(
                "#!/bin/sh\necho \"$2\" > prompt\necho \"$*\" > args\necho '{{\"event\":\"result\",\"result\":{{\"status\":\"SUCCESS\",\"response\":\"{response}\",\"denied_actions\":[{denied}]}}}}'\n"
            )
        };
        let install = |script: String| {
            // A new file each time: a running script cannot be overwritten on Linux.
            let _ = std::fs::remove_file(&bin);
            std::fs::write(&bin, script).unwrap();
            std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        };
        let mut req = DelegateRequest {
            target: "agy".into(),
            prompt: "Review calc.py".into(),
            cwd: dir.path().to_owned(),
            allow_edits: false,
            timeout: Duration::from_secs(20),
            caller: None,
            depth: 0,
            work: None,
        };
        let read = |name: &str| std::fs::read_to_string(dir.path().join(name)).unwrap();

        install(result("", "{\"action\":\"command\"}"));
        let refused = run_agy_once(&bin, &req).await.unwrap_err();
        assert!(refused.contains("read-only"), "{refused}");
        assert!(read("prompt").contains("do not write an implementation plan"));
        assert!(read("prompt").trim_end().ends_with("Review calc.py"));
        assert!(!read("args").contains("--dangerously-skip-permissions"));

        req.allow_edits = true;
        install(result("", ""));
        assert_eq!(run_agy_once(&bin, &req).await.unwrap(), "");
        assert_eq!(read("prompt").trim_end(), "Review calc.py");
    }

    #[test]
    fn agy_mcp_config_registration_preserves_existing_servers_and_cleans_up() {
        let dir = tempfile::tempdir().unwrap();
        let cfg = dir.path().join("mcp_config.json");
        std::fs::write(
            &cfg,
            r#"{"mcpServers":{"colab-mcp":{"command":"uvx","args":["colab"]}}}"#,
        )
        .unwrap();

        register_agy_mcp_at(&cfg, "http://127.0.0.1:43210/mcp", "tok-123").unwrap();
        let after_add: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(after_add["mcpServers"]["colab-mcp"]["command"], "uvx");
        assert_eq!(
            after_add["mcpServers"]["levity"]["url"],
            "http://127.0.0.1:43210/mcp"
        );
        assert_eq!(
            after_add["mcpServers"]["levity"]["headers"]["Authorization"],
            "Bearer tok-123"
        );
        assert_eq!(after_add["mcpServers"]["levity"]["timeoutSeconds"], 660);

        unregister_agy_mcp_at(&cfg).unwrap();
        let after_rm: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(after_rm["mcpServers"]["colab-mcp"]["command"], "uvx");
        assert!(after_rm["mcpServers"].get("levity").is_none());
    }

    /// A delegate that never answers; counts the calls still alive.
    #[derive(Default)]
    struct HangingDelegate {
        started: Arc<AtomicUsize>,
        alive: Arc<AtomicUsize>,
    }

    impl AgentDelegate for HangingDelegate {
        fn list_agents(&self) -> Vec<AgentAvailability> {
            Vec::new()
        }

        fn ask_agent(&self, _: DelegateRequest) -> DelegateFuture {
            self.started.fetch_add(1, Ordering::SeqCst);
            let running = Running::new(&self.alive);
            Box::pin(async move {
                let _running = running;
                std::future::pending().await
            })
        }
    }

    async fn eventually(what: &str, mut done: impl FnMut() -> bool) {
        for _ in 0..300 {
            if done() {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("timed out waiting for {what}");
    }

    fn ask_body(id: u32, cwd: &Path) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "tools/call", "params": {
            "name": "ask_agent",
            "arguments": {"agent": "claude", "prompt": "hi", "cwd": cwd}
        }})
    }

    /// Sends one `tools/call` on a raw socket and returns it still open.
    async fn raw_ask(bridge: &McpBridge, cwd: &Path, trailing: &str) -> TcpStream {
        let body = ask_body(1, cwd).to_string();
        let addr = bridge
            .url()
            .trim_start_matches("http://")
            .trim_end_matches("/mcp");
        let mut stream = TcpStream::connect(addr).await.unwrap();
        let request = format!(
            "POST /mcp HTTP/1.1\r\nHost: {addr}\r\nAuthorization: Bearer {}\r\nContent-Length: {}\r\n\r\n{body}{trailing}",
            bridge.token(),
            body.len()
        );
        stream.write_all(request.as_bytes()).await.unwrap();
        stream
    }

    #[tokio::test]
    async fn disconnecting_cancels_the_delegation_but_extra_bytes_do_not() {
        let dir = tempfile::tempdir().unwrap();
        let hanging = Arc::new(HangingDelegate::default());
        let (started, alive) = (hanging.started.clone(), hanging.alive.clone());
        let bridge = McpBridge::start(hanging).await.unwrap();

        let mut stream = raw_ask(&bridge, dir.path(), "").await;
        eventually("dispatch", || started.load(Ordering::SeqCst) == 1).await;
        stream
            .write_all(b"GET /mcp HTTP/1.1\r\n\r\n")
            .await
            .unwrap();
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert_eq!(alive.load(Ordering::SeqCst), 1);

        drop(stream);
        eventually("cancellation", || alive.load(Ordering::SeqCst) == 0).await;
        bridge.shutdown();
    }

    #[tokio::test(flavor = "multi_thread")]
    async fn shutdown_cancels_running_delegations_before_returning() {
        let dir = tempfile::tempdir().unwrap();
        let hanging = Arc::new(HangingDelegate::default());
        let (started, alive) = (hanging.started.clone(), hanging.alive.clone());
        let bridge = McpBridge::start(hanging).await.unwrap();

        let _stream = raw_ask(&bridge, dir.path(), "").await;
        eventually("dispatch", || started.load(Ordering::SeqCst) == 1).await;
        bridge.shutdown();
        assert_eq!(alive.load(Ordering::SeqCst), 0);
    }

    #[tokio::test]
    async fn cancelled_notification_stops_only_its_own_session() {
        let dir = tempfile::tempdir().unwrap();
        let hanging = Arc::new(HangingDelegate::default());
        let (started, alive) = (hanging.started.clone(), hanging.alive.clone());
        let bridge = McpBridge::start(hanging).await.unwrap();
        let client = reqwest::Client::new();
        let post = |session: &str, body: Value| {
            client
                .post(bridge.url())
                .header("Authorization", format!("Bearer {}", bridge.token()))
                .header("Mcp-Session-Id", session)
                .json(&body)
                .send()
        };
        let call = tokio::spawn(post("one", ask_body(7, dir.path())));
        eventually("dispatch", || started.load(Ordering::SeqCst) == 1).await;

        let cancel = json!({"jsonrpc": "2.0", "method": "notifications/cancelled", "params": {"requestId": 7}});
        assert_eq!(post("two", cancel.clone()).await.unwrap().status(), 202);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert_eq!(alive.load(Ordering::SeqCst), 1);

        assert_eq!(post("one", cancel).await.unwrap().status(), 202);
        let reply: Value = call.await.unwrap().unwrap().json().await.unwrap();
        assert_eq!(reply["result"]["isError"], true);
        assert_eq!(alive.load(Ordering::SeqCst), 0);
        bridge.shutdown();
    }

    #[tokio::test]
    async fn a_call_without_a_working_directory_is_refused() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("sub")).unwrap();
        let fake = Arc::new(FakeDelegate {
            seen: Mutex::new(Vec::new()),
        });
        let bridge = McpBridge::start(fake.clone()).await.unwrap();
        let ask = |args: Value, header: Option<&Path>| {
            let bridge = bridge.clone();
            let headers: HashMap<String, String> = header
                .map(|h| ("x-levity-cwd".into(), h.to_string_lossy().into_owned()))
                .into_iter()
                .collect();
            async move { dispatch_tool(&bridge, "ask_agent", &args, &headers).await }
        };
        for args in [
            json!({"agent": "claude", "prompt": "x"}),
            json!({"agent": "claude", "prompt": "x", "cwd": "  "}),
            json!({"agent": "claude", "prompt": "x", "cwd": "sub"}),
        ] {
            let reply = ask(args, None).await;
            assert_eq!(reply["isError"], true);
            assert!(
                reply["content"][0]["text"]
                    .as_str()
                    .unwrap()
                    .contains("`cwd`")
            );
        }
        assert!(fake.seen.lock().unwrap().is_empty());

        let relative = json!({"agent": "claude", "prompt": "x", "cwd": "sub"});
        assert_eq!(ask(relative, Some(dir.path())).await["isError"], false);
        assert_eq!(fake.seen.lock().unwrap()[0].cwd, dir.path().join("sub"));
        bridge.shutdown();
    }

    #[test]
    fn local_is_only_advertised_when_it_can_run() {
        let settings: Arc<dyn Fn() -> Settings + Send + Sync> = Arc::new(Settings::default);
        let without = CliAgentDelegate::new(settings, None);
        assert!(without.list_agents().iter().all(|a| a.id != "local"));
        let listed = tool_definitions(false).to_string();
        assert!(!listed.to_lowercase().contains("local"), "{listed}");
        assert!(
            tool_definitions(true)[1]["inputSchema"]["properties"]["agent"]["enum"]
                .as_array()
                .unwrap()
                .contains(&json!("local"))
        );
    }

    /// A delegate whose Antigravity binary is a shell script running `body`.
    fn fake_agy(dir: &Path, body: &str) -> Arc<CliAgentDelegate> {
        use std::os::unix::fs::PermissionsExt;
        use std::sync::atomic::{AtomicUsize, Ordering};
        static NEXT_SCRIPT: AtomicUsize = AtomicUsize::new(1);
        let script = dir.join(format!(
            "agy-{}",
            NEXT_SCRIPT.fetch_add(1, Ordering::Relaxed)
        ));
        std::fs::write(&script, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).unwrap();
        let settings = Settings {
            agy_path: script.to_string_lossy().into_owned(),
            ..Settings::default()
        };
        Arc::new(CliAgentDelegate::new(
            Arc::new(move || settings.clone()),
            None,
        ))
    }

    const SAY_HALF: &str = r#"echo '{"event":"step_update","step_update":{"conversation_id":"c","step_index":1,"state":"ACTIVE","step_type":"agent_response","text_delta":"half an answer"}}'"#;

    fn agy_request(cwd: &Path, timeout: Duration) -> DelegateRequest {
        DelegateRequest {
            target: "agy".into(),
            prompt: "x".into(),
            cwd: cwd.to_owned(),
            allow_edits: false,
            timeout,
            caller: None,
            depth: 0,
            work: None,
        }
    }

    /// Works on every request until it is released.
    #[derive(Default)]
    struct SlowDelegate {
        seen: Mutex<Vec<DelegateRequest>>,
        release: Arc<tokio::sync::Notify>,
    }

    impl AgentDelegate for SlowDelegate {
        fn list_agents(&self) -> Vec<AgentAvailability> {
            Vec::new()
        }
        fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture {
            let release = self.release.clone();
            let reply = format!("{} is done", req.target);
            self.seen.lock().unwrap().push(req);
            Box::pin(async move {
                release.notified().await;
                Ok(reply)
            })
        }
    }

    #[tokio::test]
    async fn team_helpers_write_at_the_same_time_in_their_own_files() {
        let root = tempfile::tempdir().unwrap();
        let slow = Arc::new(SlowDelegate::default());
        let bridge = McpBridge::start(slow.clone()).await.unwrap();
        let choice: crate::team::TeamChoice = serde_json::from_value(json!({
            "helpers": ["codex", "agy"], "mode": "parallel"
        }))
        .unwrap();
        let lease = bridge.team_lease();
        lease.set(
            choice
                .prepare("claude", &Settings::default(), root.path(), Rights::ALL)
                .0,
        );
        let headers = HashMap::from([
            ("authorization".to_owned(), lease.authorization.clone()),
            (
                "x-levity-cwd".to_owned(),
                root.path().to_string_lossy().into_owned(),
            ),
        ]);
        let call = async |name: &str, args: Value| {
            let reply = dispatch_tool(&bridge, name, &args, &headers).await;
            let text = reply["content"][0]["text"].as_str().unwrap().to_owned();
            (reply["isError"] == false, text)
        };
        let part = |agent: &str, files: &[&str]| json!({"agent": agent, "prompt": format!("Build {files:?}"), "allow_edits": true, "files": files});

        assert!(!call(ASK_AGENT, part("codex", &[])).await.0);
        // Both start at once, and the lead is free to go on.
        let (ok, text) = call(ASK_AGENT, part("codex", &["ui"])).await;
        assert!(ok && text.contains("codex (task 1, ui) started"), "{text}");
        assert!(call(ASK_AGENT, part("agy", &["src/a.rs"])).await.0);
        eventually("both", || slow.seen.lock().unwrap().len() == 2).await;
        let (ok, text) = call(ASK_AGENT, part("agy", &["ui/b.ts"])).await;
        assert!(!ok && text.contains("codex is changing ui"), "{text}");
        {
            let seen = slow.seen.lock().unwrap();
            assert!(seen.iter().all(|r| r.allow_edits && r.work.is_some()));
            assert_eq!(seen[0].timeout, Duration::from_secs(TASK_TIMEOUT_SECS));
        }
        let (_, text) = call(WAIT_AGENTS, json!({"timeout_seconds": 1})).await;
        assert!(text.starts_with("Still working: codex"), "{text}");
        slow.release.notify_waiters();
        let mut heard = String::new();
        while !heard.contains("No other helper is working") {
            heard += &call(WAIT_AGENTS, json!({})).await.1;
        }
        assert!(heard.contains("codex is done") && heard.contains("agy is done"));

        // The same helper goes on, and the files are free again.
        assert!(call(ASK_AGENT, part("agy", &["ui/b.ts"])).await.0);
        eventually("third", || slow.seen.lock().unwrap().len() == 3).await;
        assert_eq!(bridge.in_flight.load(Ordering::SeqCst), 1);
        // The end of the team ends its work.
        drop(lease);
        eventually("the end", || bridge.in_flight.load(Ordering::SeqCst) == 0).await;
        assert!(!call(WAIT_AGENTS, json!({})).await.0);
        bridge.shutdown();
    }

    #[tokio::test]
    async fn a_writing_helper_is_briefed_and_reports_stray_edits() {
        let dir = tempfile::tempdir().unwrap();
        let delegate = fake_agy(
            dir.path(),
            r#"
printf '%s\n' "$@" > args
edit() { echo '{"event":"step_update","step_update":{"conversation_id":"c","step_index":'$1',"state":"'$3'","step_type":"tool","tool_name":"write_file","tool_info":{"name":"write_file","parameters":{"Path":"'$2'"}}}}'; }
edit 1 docs/a.md ACTIVE; edit 1 docs/a.md DONE
edit 2 src/other.rs ACTIVE; edit 2 src/other.rs DONE
edit 3 src/refused.rs ACTIVE; edit 3 src/refused.rs ERROR
echo '{"event":"result","result":{"response":"OK"}}'
"#,
        );
        for commands in [true, false] {
            let mut request = agy_request(dir.path(), Duration::from_secs(10));
            request.allow_edits = true;
            request.work =
                Some(Assignment::new(dir.path(), &["docs".to_owned()], commands).unwrap());
            let reply = delegate.ask_agent(request).await.unwrap();
            assert!(reply.contains("not its own: src/other.rs."), "{reply}");
            let args = std::fs::read_to_string(dir.path().join("args")).unwrap();
            assert!(args.contains("change or delete only: docs") && args.contains("auto"));
            assert_eq!(args.contains("--dangerously-skip-permissions"), commands);
            assert_eq!(args.contains("--sandbox"), !commands);
            assert!(!args.contains("Do not run commands"));
        }
    }

    #[tokio::test]
    async fn codex_api_is_scoped_to_an_opted_in_claude_turn() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path();
        let choice: crate::team::TeamChoice = serde_json::from_value(json!({
            "helpers":["codex","codex-api"], "mode":"balanced"
        }))
        .unwrap();
        let mut settings = Settings::default();
        let budget = |lead, settings: &Settings| {
            choice
                .prepare(lead, settings, root, crate::crew::Rights::ALL)
                .0
        };
        assert!(!budget("claude", &settings).offers("codex-api"));
        settings.codex_key_ref = Some("missing".into());
        assert!(!budget("agy", &settings).offers("codex-api"));
        let team = budget("claude", &settings);
        assert!(team.offers("codex-api") && team.offers("codex"));
        let delegate = CliAgentDelegate::new(Arc::new(move || settings.clone()), None);
        let mut req = agy_request(root, Duration::from_secs(5));
        req.target = "codex-api".into();
        assert!(
            delegate
                .ask_agent(req.clone())
                .await
                .unwrap_err()
                .contains("team turn")
        );

        let bin = root.join("codex");
        use std::os::unix::fs::PermissionsExt;
        std::fs::write(
            &bin,
            r#"#!/bin/sh
cat >/dev/null
case "$*" in *demo-secret*) exit 1;; esac
if [ "$CODEX_API_KEY" = demo-secret ]; then result=api; else result=default; fi
printf '{"type":"item.completed","item":{"type":"agent_message","id":"1","text":"%s"}}\n' "$result"
"#,
        )
        .unwrap();
        std::fs::set_permissions(&bin, std::fs::Permissions::from_mode(0o755)).unwrap();
        for (key, expected) in [(Some("demo-secret".into()), "api"), (None, "default")] {
            assert_eq!(run_codex_once(&bin, &req, "", key).await.unwrap(), expected);
        }
    }

    #[tokio::test]
    async fn team_helpers_receive_explicit_models() {
        let dir = tempfile::tempdir().unwrap();
        let delegate = fake_agy(
            dir.path(),
            r#"
if [ "$1" = models ]; then
  echo "gemini-4-neon-high  Neon"
  echo "gemini-4-helium  Helium"
  echo "claude-sonnet-5-medium  Hosted Claude"
  echo "gpt-oss-120b  Hosted GPT"
  exit 0
fi
echo "$@" > args
echo '{"event":"result","result":{"response":"OK"}}'
"#,
        );
        let trace = crate::team::Trace::default();
        lock(&trace).calls.push(crate::team::Call {
            helper: "agy".into(),
            model: None,
            prompt_chars: 1,
            elapsed_ms: None,
            success: None,
        });
        let request = agy_request(dir.path(), Duration::from_secs(10));
        let routing = Routing {
            tier: crate::team::Tier::Fast,
            family: crate::team::Family::Gemini,
            index: 0,
            trace: trace.clone(),
        };
        delegate
            .ask_routed(request.clone(), Some(dir.path().into()), Some(routing))
            .await
            .unwrap();
        assert_eq!(
            lock(&trace).calls[0].model.as_deref(),
            Some("gemini-4-helium")
        );
        let args = || std::fs::read_to_string(dir.path().join("args")).unwrap();
        assert!(args().contains("--model gemini-4-helium"));
        for (family, expected) in [
            (crate::team::Family::Claude, "claude-sonnet-5-medium"),
            (crate::team::Family::Gpt, "gpt-oss-120b"),
        ] {
            let routing = Routing {
                tier: crate::team::Tier::Standard,
                family,
                index: 0,
                trace: trace.clone(),
            };
            delegate
                .ask_routed(request.clone(), Some(dir.path().into()), Some(routing))
                .await
                .unwrap();
            assert!(args().contains(&format!("--model {expected}")));
            assert_eq!(lock(&trace).calls[0].model.as_deref(), Some(expected));
        }
        run_claude_once(&dir.path().join("agy"), &request, Some("sonnet"))
            .await
            .unwrap();
        assert!(args().contains("--model sonnet"));
        run_claude_once(&dir.path().join("agy"), &request, None)
            .await
            .unwrap();
        assert!(!args().contains("--model"));
    }

    #[tokio::test]
    async fn team_rules_apply_before_launch_and_after_alias_resolution() {
        let root = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        let mut settings: Settings = serde_json::from_str("{}").unwrap();
        assert!(check_team(&settings, "agy", root.path()).is_ok());
        settings
            .team_targets
            .insert("agy".into(), Some(root.path().into()));
        assert!(check_team(&settings, "agy", &root.path().join(".")).is_ok());
        assert!(check_team(&settings, "agy", other.path()).is_err());
        let reserved = settings.clone();
        let delegate = CliAgentDelegate::new(Arc::new(move || reserved.clone()), None);
        for origin in [None, Some(other.path().to_owned())] {
            let req = agy_request(root.path(), Duration::from_secs(1));
            let error = delegate.ask_agent_from(req, origin).await.unwrap_err();
            assert!(error.contains("excludes") || error.contains("caller project"));
        }
        settings.team_targets.insert("agy".into(), None);
        let saved = serde_json::to_string(&settings).unwrap();
        let delegate = CliAgentDelegate::new(
            Arc::new(move || serde_json::from_str(&saved).unwrap()),
            None,
        );
        let mut request = agy_request(root.path(), Duration::from_secs(1));
        request.target = "Gemini".into();
        request.allow_edits = true;
        assert!(
            delegate
                .ask_agent(request)
                .await
                .unwrap_err()
                .contains("excludes agy")
        );
        settings.team_enabled = false;
        assert!(check_team(&settings, "codex", root.path()).is_err());
    }

    #[tokio::test]
    async fn partial_text_survives_a_timeout_and_a_failed_exit() {
        let dir = tempfile::tempdir().unwrap();
        let slow = fake_agy(dir.path(), &format!("{SAY_HALF}\nexec sleep 30"));
        let err = slow
            .ask_agent(agy_request(dir.path(), Duration::from_secs(2)))
            .await
            .unwrap_err();
        assert!(err.contains("timed out after 2s"), "{err}");
        assert!(err.ends_with("half an answer"), "{err}");

        let failing = fake_agy(dir.path(), &format!("{SAY_HALF}\necho boom >&2\nexit 3"));
        let err = failing
            .ask_agent(agy_request(dir.path(), Duration::from_secs(20)))
            .await
            .unwrap_err();
        assert!(err.contains("exit code 3") && err.contains("boom"), "{err}");
        assert!(err.ends_with("half an answer"), "{err}");
    }

    #[tokio::test]
    async fn a_running_delegated_agy_cannot_delegate_and_dies_with_its_caller() {
        let dir = tempfile::tempdir().unwrap();
        let pid_file = dir.path().join("pid");
        let delegate = fake_agy(
            dir.path(),
            &format!("echo $$ > '{}'\nexec sleep 30", pid_file.display()),
        );
        let bridge = McpBridge::start(delegate.clone()).await.unwrap();
        let from_agy: HashMap<String, String> =
            [("x-levity-caller".to_owned(), "agy".to_owned())].into();
        let args = json!({"agent": "nobody", "prompt": "x", "cwd": dir.path()});

        let call =
            tokio::spawn(delegate.ask_agent(agy_request(dir.path(), Duration::from_secs(20))));
        let pid = || {
            std::fs::read_to_string(&pid_file)
                .ok()
                .and_then(|s| s.trim().parse::<i32>().ok())
        };
        eventually("the child", || pid().is_some()).await;
        let reply = dispatch_tool(&bridge, "ask_agent", &args, &from_agy).await;
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("depth")
        );

        // Dropping the delegation future kills the child and lifts the limit.
        call.abort();
        let pid = pid().unwrap();
        // SAFETY: signal 0 only checks that the process exists.
        eventually("the child to die", || unsafe { libc::kill(pid, 0) != 0 }).await;
        assert!(!delegate.delegated_agy_running());
        let reply = dispatch_tool(&bridge, "ask_agent", &args, &from_agy).await;
        assert!(
            reply["content"][0]["text"]
                .as_str()
                .unwrap()
                .contains("Unsupported agent")
        );
        bridge.shutdown();
    }
}
