//! Built-in local Streamable HTTP MCP bridge (`http://127.0.0.1:<port>/mcp`).
//!
//! Exposes `list_agents` and `ask_agent` so any agent managed by Levity
//! (Antigravity, Claude Code, Codex, or Local) can delegate questions, code reviews,
//! or edits to another agent with depth limits, bearer-token authentication, and
//! read-only defaults (`allow_edits: false`).

use crate::{
    agy_cli::{self, AgyMapper},
    cli::{self, CliOut, CliProcess},
    codex_cli::{self, CodexMapper},
    settings::Settings,
};
use serde::Serialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    future::Future,
    path::{Path, PathBuf},
    pin::Pin,
    sync::Arc,
    time::Duration,
};
use tokio::{
    io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader},
    net::{TcpListener, TcpStream},
    sync::watch,
};

pub const MAX_DELEGATION_DEPTH: u32 = 1;
const DEFAULT_TIMEOUT_SECS: u64 = 180;
const MIN_TIMEOUT_SECS: u64 = 15;
const MAX_TIMEOUT_SECS: u64 = 600;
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

pub trait AgentDelegate: Send + Sync + 'static {
    fn list_agents(&self) -> Vec<AgentAvailability>;
    fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture;
}

/// Normalizes agent names and aliases to canonical IDs (`claude`, `agy`, `codex`, `local`).
pub fn normalize_agent(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "claude" | "claude-code" | "claude code" => Some("claude"),
        "agy" | "antigravity" | "gemini" => Some("agy"),
        "codex" => Some("codex"),
        "local" => Some("local"),
        _ => None,
    }
}

/// Default delegate backed by the locally installed `claude`, `agy`, and `codex` CLIs
/// plus an optional callback for the `local` model provider.
pub struct CliAgentDelegate {
    settings_fn: Arc<dyn Fn() -> Settings + Send + Sync>,
    local_fn: Option<Arc<dyn Fn(DelegateRequest) -> DelegateFuture + Send + Sync>>,
}

impl CliAgentDelegate {
    pub fn new(
        settings_fn: Arc<dyn Fn() -> Settings + Send + Sync>,
        local_fn: Option<Arc<dyn Fn(DelegateRequest) -> DelegateFuture + Send + Sync>>,
    ) -> Self {
        Self {
            settings_fn,
            local_fn,
        }
    }

    fn resolve_binary(name: &str, settings: &Settings) -> Result<PathBuf, String> {
        if name == "agy" && !settings.agy_path.trim().is_empty() {
            let p = crate::settings::expand_tilde(&settings.agy_path);
            if p.is_file() {
                return Ok(p);
            }
            return Err(format!("Configured agy binary not found at {}", p.display()));
        }
        cli::discover(name)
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
        vec![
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
            AgentAvailability {
                id: "local".into(),
                name: "Local model".into(),
                available: local_ready,
                detail: if local_ready {
                    format!("{}/{}", settings.default_provider, settings.default_model)
                } else {
                    "Configure a default local provider and model in Settings".into()
                },
            },
        ]
    }

    fn ask_agent(&self, req: DelegateRequest) -> DelegateFuture {
        let settings = (self.settings_fn)();
        let local_fn = self.local_fn.clone();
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
                    "Unsupported agent `{}`. Choose one of: claude, agy, codex, local",
                    req.target
                )
            })?;
            match target {
                "claude" => {
                    let bin = Self::resolve_binary("claude", &settings)?;
                    run_claude_once(&bin, &req).await
                }
                "agy" => {
                    let bin = Self::resolve_binary("agy", &settings)?;
                    run_agy_once(&bin, &req).await
                }
                "codex" => {
                    let bin = Self::resolve_binary("codex", &settings)?;
                    run_codex_once(&bin, &req).await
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

async fn run_claude_once(bin: &Path, req: &DelegateRequest) -> Result<String, String> {
    let mode = if req.allow_edits { "acceptEdits" } else { "plan" };
    let args = vec![
        "-p".to_owned(),
        "--output-format".to_owned(),
        "text".to_owned(),
        "--permission-mode".to_owned(),
        mode.to_owned(),
        "--strict-mcp-config".to_owned(),
    ];
    let mut proc = CliProcess::spawn(bin, &args, &req.cwd)?;
    if let Some(mut stdin) = proc.stdin.take() {
        let _ = stdin.write_all(req.prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let collect = async {
        let mut out = String::new();
        while let Some(line) = proc.lines.recv().await {
            if !out.is_empty() {
                out.push('\n');
            }
            out.push_str(&line);
        }
        let status = proc.child.wait().await.map_err(|e| e.to_string())?;
        if !status.success() && out.trim().is_empty() {
            return Err(proc.exit_message("Claude").await);
        }
        Ok::<String, String>(out)
    };
    match tokio::time::timeout(req.timeout, collect).await {
        Ok(Ok(text)) => Ok(truncate_reply(&text)),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            proc.kill().await;
            Err(format!("Claude timed out after {}s", req.timeout.as_secs()))
        }
    }
}

async fn run_agy_once(bin: &Path, req: &DelegateRequest) -> Result<String, String> {
    let mode = if req.allow_edits { "accept-edits" } else { "plan" };
    let args = agy_cli::args(&agy_cli::AgyOptions {
        prompt: &req.prompt,
        conversation: None,
        model: "",
        auto_approve: req.allow_edits,
        mode,
    });
    let mut proc = CliProcess::spawn(bin, &args, &req.cwd)?;
    drop(proc.stdin.take());
    let mut mapper = AgyMapper::new(&req.cwd, "mcp");
    let collect = async {
        let mut text = String::new();
        let mut turn_error: Option<String> = None;
        while let Some(line) = proc.lines.recv().await {
            for out in mapper.feed_line(&line) {
                match out {
                    CliOut::Text(chunk) => text.push_str(&chunk),
                    CliOut::TurnDone(err) => {
                        if err.is_some() {
                            turn_error = err;
                        }
                    }
                    _ => {}
                }
            }
        }
        let status = proc.child.wait().await.ok();
        if let Some(err) = turn_error {
            return Err(err);
        }
        if text.trim().is_empty() && !status.is_some_and(|s| s.success()) {
            return Err(proc.exit_message("Antigravity").await);
        }
        Ok::<String, String>(text)
    };
    match tokio::time::timeout(req.timeout, collect).await {
        Ok(Ok(text)) => Ok(truncate_reply(&text)),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            proc.kill().await;
            Err(format!(
                "Antigravity timed out after {}s",
                req.timeout.as_secs()
            ))
        }
    }
}

async fn run_codex_once(bin: &Path, req: &DelegateRequest) -> Result<String, String> {
    let sandbox = if req.allow_edits {
        "workspace-write"
    } else {
        "read-only"
    };
    let args = codex_cli::args(&codex_cli::ExecOptions {
        thread: None,
        sandbox,
        approval: "never",
        model: "",
        effort: "",
        images: &[],
        mcp_url: None,
        mcp_headers: &[],
    });
    let mut proc = CliProcess::spawn(bin, &args, &req.cwd)?;
    if let Some(mut stdin) = proc.stdin.take() {
        let _ = stdin.write_all(req.prompt.as_bytes()).await;
        let _ = stdin.shutdown().await;
    }
    let mut mapper = CodexMapper::new(&req.cwd, "mcp");
    let collect = async {
        let mut text = String::new();
        let mut turn_error: Option<String> = None;
        while let Some(line) = proc.lines.recv().await {
            for out in mapper.feed_line(&line) {
                match out {
                    CliOut::Text(chunk) => text.push_str(&chunk),
                    CliOut::TurnDone(err) => {
                        if err.is_some() {
                            turn_error = err;
                        }
                    }
                    _ => {}
                }
            }
        }
        let status = proc.child.wait().await.ok();
        if let Some(err) = turn_error {
            return Err(err);
        }
        if text.trim().is_empty() && !status.is_some_and(|s| s.success()) {
            return Err(proc.exit_message("Codex").await);
        }
        Ok::<String, String>(text)
    };
    match tokio::time::timeout(req.timeout, collect).await {
        Ok(Ok(text)) => Ok(truncate_reply(&text)),
        Ok(Err(e)) => Err(e),
        Err(_) => {
            proc.kill().await;
            Err(format!("Codex timed out after {}s", req.timeout.as_secs()))
        }
    }
}

/// Running local MCP server handle. Dropping or calling `shutdown()` stops the listener
/// and cleans up any synced `~/.gemini/config/mcp_config.json` entry.
pub struct McpBridge {
    url: String,
    token: String,
    delegate: Arc<dyn AgentDelegate>,
    stop_tx: watch::Sender<bool>,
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
            delegate,
            stop_tx,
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
        json!({
            "mcpServers": {
                "levity": {
                    "type": "http",
                    "url": self.url,
                    "headers": {
                        "Authorization": format!("Bearer {}", self.token),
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

    pub fn shutdown(&self) {
        let _ = self.stop_tx.send(true);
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

fn tool_definitions() -> Value {
    json!([
        {
            "name": "list_agents",
            "description": "List coding agents available through Levity (claude, agy/Antigravity, codex, local) and whether each is installed.",
            "inputSchema": {
                "type": "object",
                "properties": {},
                "additionalProperties": false
            }
        },
        {
            "name": "ask_agent",
            "description": "Delegate a question, code review, research task, or edit to another coding agent managed by Levity (claude, agy/Antigravity, codex, or local). Runs in read-only plan mode by default unless allow_edits is true.",
            "inputSchema": {
                "type": "object",
                "properties": {
                    "agent": {
                        "type": "string",
                        "enum": ["claude", "agy", "antigravity", "codex", "local"],
                        "description": "Target agent to invoke (e.g. 'claude' for Claude Code, 'agy' or 'antigravity' for Antigravity, 'codex' for Codex, 'local' for Local model)."
                    },
                    "prompt": {
                        "type": "string",
                        "description": "Clear, self-contained task, question, or review request for the target agent."
                    },
                    "allow_edits": {
                        "type": "boolean",
                        "description": "Allow the target agent to edit files or run mutating commands. Defaults to false (read-only plan mode)."
                    },
                    "cwd": {
                        "type": "string",
                        "description": "Optional working directory path; defaults to the caller's workspace."
                    },
                    "timeout_seconds": {
                        "type": "integer",
                        "description": "Maximum seconds to wait for a response (default 180, range 15-600)."
                    }
                },
                "required": ["agent", "prompt"],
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
    if headers.get("authorization").map(String::as_str) != Some(expected_auth.as_str()) {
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

    let id = rpc.get("id").cloned();
    let rpc_method = rpc.get("method").and_then(Value::as_str).unwrap_or("");
    let params = rpc.get("params").cloned().unwrap_or_else(|| json!({}));

    // Notifications (no `id`) get HTTP 202 Accepted with empty body per Streamable HTTP spec.
    if id.is_none() || rpc_method.starts_with("notifications/") {
        send_http(&mut write_half, 202, "Accepted", &[], b"").await?;
        return Ok(());
    }
    let id = id.unwrap();

    let (response, session_id) = match rpc_method {
        "initialize" => {
            let sid = uuid::Uuid::new_v4().simple().to_string();
            (
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "result": {
                        "protocolVersion": "2025-03-26",
                        "capabilities": { "tools": {} },
                        "serverInfo": {
                            "name": "levity",
                            "version": env!("CARGO_PKG_VERSION")
                        }
                    }
                }),
                Some(sid),
            )
        }
        "ping" => (json!({ "jsonrpc": "2.0", "id": id, "result": {} }), None),
        "tools/list" => (
            json!({
                "jsonrpc": "2.0",
                "id": id,
                "result": { "tools": tool_definitions() }
            }),
            None,
        ),
        "tools/call" => {
            let name = params.get("name").and_then(Value::as_str).unwrap_or("");
            let args = params.get("arguments").cloned().unwrap_or_else(|| json!({}));
            let tool_result = dispatch_tool(&bridge, name, &args, &headers).await;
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

async fn dispatch_tool(
    bridge: &McpBridge,
    name: &str,
    args: &Value,
    headers: &HashMap<String, String>,
) -> Value {
    match name {
        "list_agents" => {
            let agents = bridge.delegate.list_agents();
            let text = serde_json::to_string_pretty(&agents).unwrap_or_else(|_| "[]".into());
            json!({
                "content": [{ "type": "text", "text": text }],
                "isError": false
            })
        }
        "ask_agent" => {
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
            let timeout_secs = args
                .get("timeout_seconds")
                .and_then(Value::as_u64)
                .unwrap_or(DEFAULT_TIMEOUT_SECS)
                .clamp(MIN_TIMEOUT_SECS, MAX_TIMEOUT_SECS);
            let caller = headers.get("x-levity-caller").cloned();
            let depth = headers
                .get("x-levity-depth")
                .and_then(|s| s.parse::<u32>().ok())
                .unwrap_or(0);
            let raw_cwd = args
                .get("cwd")
                .and_then(Value::as_str)
                .filter(|s| !s.trim().is_empty())
                .map(str::to_owned)
                .or_else(|| headers.get("x-levity-cwd").cloned())
                .or_else(|| std::env::var("HOME").ok())
                .unwrap_or_else(|| ".".into());
            let cwd = crate::settings::expand_tilde(&raw_cwd);
            if !cwd.is_dir() {
                return json!({
                    "content": [{ "type": "text", "text": format!("Working directory does not exist: {}", cwd.display()) }],
                    "isError": true
                });
            }
            let req = DelegateRequest {
                target,
                prompt,
                cwd,
                allow_edits,
                timeout: Duration::from_secs(timeout_secs),
                caller,
                depth,
            };
            match bridge.delegate.ask_agent(req).await {
                Ok(text) => json!({
                    "content": [{ "type": "text", "text": if text.is_empty() { "(empty reply)".to_owned() } else { text } }],
                    "isError": false
                }),
                Err(err) => json!({
                    "content": [{ "type": "text", "text": err }],
                    "isError": true
                }),
            }
        }
        other => json!({
            "content": [{ "type": "text", "text": format!("Unknown tool: {other}") }],
            "isError": true
        }),
    }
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
    async fn streamable_http_mcp_auth_tools_list_and_ask_agent() {
        let dir = tempfile::tempdir().unwrap();
        let fake = Arc::new(FakeDelegate {
            seen: Mutex::new(Vec::new()),
        });
        let bridge = McpBridge::start(fake.clone()).await.unwrap();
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

        // tools/list advertises list_agents and ask_agent.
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
        assert_eq!(names, vec!["list_agents", "ask_agent"]);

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

        bridge.shutdown();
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

        unregister_agy_mcp_at(&cfg).unwrap();
        let after_rm: Value =
            serde_json::from_str(&std::fs::read_to_string(&cfg).unwrap()).unwrap();
        assert_eq!(after_rm["mcpServers"]["colab-mcp"]["command"], "uvx");
        assert!(after_rm["mcpServers"].get("levity").is_none());
    }
}
