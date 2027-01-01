//! Managed local runtime: discovers GGUF files and runs at most one `llama-server` child
//! (see "Managed local runtime" in docs/LOCAL_AGENT.md).

use crate::platform::HostEnv;
use crate::settings::{KV_CACHE_TYPES, Settings, expand_tilde};
use futures_util::FutureExt;
use futures_util::future::{BoxFuture, Shared};
use serde::Serialize;
use std::{
    collections::{HashSet, VecDeque},
    path::{Path, PathBuf},
    process::Stdio,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicU64, AtomicUsize, Ordering},
    },
    time::{Duration, Instant},
};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio_util::sync::CancellationToken;

const MAX_DEPTH: usize = 6;
const STDERR_LINES: usize = 20;
const CANCELLED: &str = "Model load was cancelled";
pub const NOT_FOUND: &str =
    "llama-server not found — install it with `brew install llama.cpp` or set its path in Settings";

fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

// ---------------------------------------------------------------------------------------------
// Discovery

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct LocalModel {
    pub path: String,
    pub name: String,
    pub size_bytes: u64,
    pub dir: String,
    /// A matching `mmproj*.gguf` projector sits next to it (image input).
    pub vision: bool,
}

/// Splits `name-00001-of-00003` into (`name`, 1).
fn shard(stem: &str) -> Option<(&str, u32)> {
    let n = stem.len();
    if n < 15 || !stem.is_char_boundary(n - 15) {
        return None;
    }
    let tail = &stem.as_bytes()[n - 15..];
    let digits = |r: std::ops::Range<usize>| tail[r].iter().all(u8::is_ascii_digit);
    if tail[0] == b'-' && digits(1..6) && &tail[6..10] == b"-of-" && digits(10..15) {
        let index = stem[n - 14..n - 9].parse().ok()?;
        return Some((&stem[..n - 15], index));
    }
    None
}

/// Whether `stem` ends with a precision/quant tag like `BF16`, `F16`, `Q8_0`, `IQ4_XS`.
fn is_quant_tag(tag: &str) -> bool {
    let t = tag.to_ascii_lowercase();
    let digits_after = |p: &str| {
        t.strip_prefix(p)
            .is_some_and(|r| r.starts_with(|c: char| c.is_ascii_digit()))
    };
    digits_after("f")
        || digits_after("bf")
        || digits_after("fp")
        || digits_after("q")
        || digits_after("iq")
}

/// The projector base name: `mmproj-Qwen3-8B-BF16` → `qwen3-8b`.
fn projector_base(stem: &str) -> String {
    let lower = stem.to_lowercase();
    let mut base = lower
        .strip_prefix("mmproj")
        .unwrap_or(&lower)
        .trim_start_matches(['-', '_', '.'])
        .to_owned();
    for sep in ['-', '.', '_'] {
        if let Some(pos) = base.rfind(sep)
            && is_quant_tag(&base[pos + 1..])
        {
            base.truncate(pos);
            break;
        }
    }
    base
}

/// The vision projector for a model: an `mmproj*.gguf` in the same folder whose base name is a
/// prefix of the model's stem (longest wins), or the only projector in that folder.
pub fn find_mmproj(model: &Path) -> Option<PathBuf> {
    let dir = model.parent()?;
    let stem = model.file_stem()?.to_string_lossy().to_lowercase();
    let mut projectors: Vec<PathBuf> = std::fs::read_dir(dir)
        .ok()?
        .flatten()
        .map(|e| e.path())
        .filter(|p| {
            p.file_name().is_some_and(|n| {
                let n = n.to_string_lossy().to_lowercase();
                n.starts_with("mmproj") && n.ends_with(".gguf")
            }) && p.is_file()
        })
        .collect();
    projectors.sort();
    let best = projectors
        .iter()
        .filter_map(|p| {
            let base = projector_base(&p.file_stem()?.to_string_lossy());
            (!base.is_empty() && stem.starts_with(&base)).then_some((base.len(), p))
        })
        .max_by_key(|(len, _)| *len)
        .map(|(_, p)| p.clone());
    best.or_else(|| (projectors.len() == 1).then(|| projectors[0].clone()))
}

/// Bytes the model occupies on disk: all shards plus the projector.
pub fn model_bytes(model: &str) -> Option<u64> {
    let path = Path::new(model);
    let mut total = std::fs::metadata(path).ok()?.len();
    let stem = path.file_stem()?.to_string_lossy().into_owned();
    if let Some((base, 1)) = shard(&stem)
        && let Some(dir) = path.parent()
    {
        let count: u32 = stem[stem.len() - 5..].parse().unwrap_or(1);
        for i in 2..=count {
            let sibling = dir.join(format!("{base}-{i:05}-of-{count:05}.gguf"));
            total += std::fs::metadata(sibling).map(|m| m.len()).unwrap_or(0);
        }
    }
    if let Some(projector) = find_mmproj(path) {
        total += std::fs::metadata(projector).map(|m| m.len()).unwrap_or(0);
    }
    Some(total)
}

/// Display name for a model path: the file stem without a shard suffix.
pub fn model_name(path: &str) -> String {
    let stem = Path::new(path)
        .file_stem()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_else(|| path.to_owned());
    match shard(&stem) {
        Some((base, _)) => base.to_owned(),
        None => stem,
    }
}

fn is_model_file(path: &Path) -> bool {
    let Some(name) = path.file_name().map(|n| n.to_string_lossy().to_lowercase()) else {
        return false;
    };
    let Some(stem) = name.strip_suffix(".gguf") else {
        return false;
    };
    !name.starts_with("mmproj") && shard(stem).is_none_or(|(_, index)| index == 1)
}

/// GGUF models under `dirs` (recursive, following symlinks such as the HF cache's
/// `snapshots/*`), sorted by name. Missing folders are skipped.
pub fn local_models(dirs: &[PathBuf]) -> Vec<LocalModel> {
    let mut visited = HashSet::new();
    let mut seen_files = HashSet::new();
    let mut out = Vec::new();
    for dir in dirs {
        walk(dir, 0, &mut visited, &mut seen_files, &mut out);
    }
    out.sort_by(|a, b| {
        a.name
            .to_lowercase()
            .cmp(&b.name.to_lowercase())
            .then_with(|| a.path.cmp(&b.path))
    });
    out
}

fn walk(
    dir: &Path,
    depth: usize,
    visited: &mut HashSet<PathBuf>,
    seen_files: &mut HashSet<PathBuf>,
    out: &mut Vec<LocalModel>,
) {
    let Ok(canonical) = dir.canonicalize() else {
        return;
    };
    if !visited.insert(canonical) {
        return; // symlink loop or folder listed twice
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let mut entries: Vec<PathBuf> = entries.flatten().map(|e| e.path()).collect();
    entries.sort();
    for path in entries {
        let hidden = path
            .file_name()
            .is_some_and(|n| n.to_string_lossy().starts_with('.'));
        // `metadata` follows symlinks.
        let Ok(meta) = std::fs::metadata(&path) else {
            continue;
        };
        if meta.is_dir() {
            if !hidden && depth < MAX_DEPTH {
                walk(&path, depth + 1, visited, seen_files, out);
            }
        } else if meta.is_file() && !hidden && is_model_file(&path) {
            let target = path.canonicalize().unwrap_or_else(|_| path.clone());
            if !seen_files.insert(target) {
                continue;
            }
            let path_str = path.to_string_lossy().into_owned();
            out.push(LocalModel {
                name: model_name(&path_str),
                size_bytes: meta.len(),
                dir: path
                    .parent()
                    .map(|p| p.to_string_lossy().into_owned())
                    .unwrap_or_default(),
                vision: find_mmproj(&path).is_some(),
                path: path_str,
            });
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Status

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum RuntimeState {
    #[default]
    Stopped,
    Loading,
    Ready,
    Error,
}

#[derive(Clone, Debug, Default, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct RuntimeStatus {
    pub state: RuntimeState,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub port: Option<u16>,
    /// Physical footprint of `llama-server` (what Activity Monitor shows).
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memory_bytes: Option<u64>,
    /// Model file(s) + projector size on disk.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model_bytes: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub error: Option<String>,
}

/// Receives `runtime-status` payloads; Tauri emits them, tests collect them.
pub trait StatusSink: Send + Sync + 'static {
    fn emit(&self, status: &RuntimeStatus);
}

impl<F: Fn(&RuntimeStatus) + Send + Sync + 'static> StatusSink for F {
    fn emit(&self, status: &RuntimeStatus) {
        self(status)
    }
}

/// Physical footprint of a process (`ri_phys_footprint`, what Activity Monitor shows). RSS misses
/// Metal/mmapped weight memory on macOS.
#[cfg(target_os = "macos")]
pub fn physical_footprint(pid: u32) -> Option<u64> {
    let mut info = std::mem::MaybeUninit::<libc::rusage_info_v2>::zeroed();
    // SAFETY: the buffer is a properly sized rusage_info_v2 for flavor RUSAGE_INFO_V2.
    let rc = unsafe {
        libc::proc_pid_rusage(
            pid as i32,
            libc::RUSAGE_INFO_V2,
            info.as_mut_ptr() as *mut libc::rusage_info_t,
        )
    };
    // SAFETY: proc_pid_rusage filled the struct on success.
    (rc == 0).then(|| unsafe { info.assume_init() }.ri_phys_footprint)
}

#[cfg(target_os = "macos")]
pub fn memory_bytes(pid: u32) -> Option<u64> {
    let Some(footprint) = physical_footprint(pid) else {
        return rss_bytes(pid);
    };
    // Footprint excludes the mmapped weight file, RSS includes it; report what is really resident.
    Some(footprint.max(rss_bytes(pid).unwrap_or(0)))
}

#[cfg(not(target_os = "macos"))]
pub fn memory_bytes(pid: u32) -> Option<u64> {
    rss_bytes(pid)
}

/// Resident memory of a process, via `ps` (works for any pid we own on macOS/Linux).
pub fn rss_bytes(pid: u32) -> Option<u64> {
    let out = std::process::Command::new("ps")
        .host_env()
        .args(["-o", "rss=", "-p", &pid.to_string()])
        .output()
        .ok()?;
    let kb: u64 = String::from_utf8_lossy(&out.stdout).trim().parse().ok()?;
    Some(kb * 1024)
}

// ---------------------------------------------------------------------------------------------
// Config

#[derive(Clone, Debug, PartialEq)]
pub struct RuntimeConfig {
    /// Raw `llamaServerPath` setting; empty = auto-discover.
    pub server_path: String,
    pub context_length: u32,
    pub kv_cache_type: String,
    /// `None` = never unload.
    pub idle: Option<Duration>,
    pub load_timeout: Duration,
}

impl RuntimeConfig {
    pub fn from_settings(s: &Settings) -> Self {
        RuntimeConfig {
            server_path: s.llama_server_path.clone(),
            context_length: s.context_length,
            kv_cache_type: s.kv_cache_type.clone(),
            idle: (s.idle_minutes > 0).then(|| Duration::from_secs(u64::from(s.idle_minutes) * 60)),
            load_timeout: Duration::from_secs(180),
        }
    }

    fn kv(&self) -> &str {
        let kv = self.kv_cache_type.trim();
        if KV_CACHE_TYPES.contains(&kv) {
            kv
        } else {
            "q8_0"
        }
    }

    /// Arguments passed to `llama-server` (verified against llama.cpp build 11669).
    pub fn args(&self, model: &str, port: u16, mmproj: Option<&Path>) -> Vec<String> {
        let kv = self.kv();
        let mut args: Vec<String> = [
            "-m",
            model,
            "-c",
            &self.context_length.to_string(),
            "-ngl",
            "99",
            "--jinja",
            "-ctk",
            kv,
            "-ctv",
            kv,
            "--host",
            "127.0.0.1",
            "--port",
            &port.to_string(),
            // One slot: the whole context serves the one user, and no KV for idle slots.
            "-np",
            "1",
            // The host-RAM prompt cache defaults to 8 GiB; memory matters more here.
            "--cache-ram",
            "0",
            "--no-webui",
        ]
        .map(String::from)
        .to_vec();
        if kv != "f16" {
            // A quantized V cache requires flash attention.
            args.extend(["-fa", "on"].map(String::from));
        }
        if let Some(mmproj) = mmproj {
            args.extend(["--mmproj".into(), mmproj.to_string_lossy().into_owned()]);
        }
        args
    }
}

/// Finds the `llama-server` binary: the configured path, else Homebrew, /usr/local, PATH.
pub fn resolve_server(configured: &str) -> Result<PathBuf, String> {
    if !configured.trim().is_empty() {
        let path = expand_tilde(configured);
        return if path.is_file() {
            Ok(path)
        } else {
            Err(format!("{NOT_FOUND} (no file at {})", path.display()))
        };
    }
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/bin/llama-server"),
        PathBuf::from("/usr/local/bin/llama-server"),
    ];
    if let Some(paths) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&paths).map(|p| p.join("llama-server")));
    }
    candidates
        .into_iter()
        .find(|p| p.is_file())
        .ok_or_else(|| NOT_FOUND.to_owned())
}

pub fn idle_expired(last_activity: Instant, now: Instant, idle: Option<Duration>) -> bool {
    idle.is_some_and(|idle| now.saturating_duration_since(last_activity) >= idle)
}

fn free_port() -> Result<u16, String> {
    let listener = std::net::TcpListener::bind("127.0.0.1:0")
        .map_err(|e| format!("No free local port: {e}"))?;
    listener
        .local_addr()
        .map(|a| a.port())
        .map_err(|e| e.to_string())
}

// ---------------------------------------------------------------------------------------------
// Runtime

type LoadFuture = Shared<BoxFuture<'static, Result<u16, String>>>;

/// A live `llama-server` process. Its supervisor task owns the `Child`.
#[derive(Clone)]
struct Proc {
    pid: u32,
    port: u16,
    kill: CancellationToken,
    exited: CancellationToken,
    done: Shared<BoxFuture<'static, ()>>,
    exit_reason: Arc<Mutex<Option<String>>>,
    tail: Arc<Mutex<VecDeque<String>>>,
}

impl Proc {
    async fn terminate(&self) {
        self.kill.cancel();
        self.done.clone().await;
    }
    fn tail(&self) -> String {
        lock(&self.tail)
            .iter()
            .cloned()
            .collect::<Vec<_>>()
            .join("\n")
    }
    fn died_message(&self) -> String {
        let reason = lock(&self.exit_reason)
            .clone()
            .unwrap_or_else(|| "exited".into());
        let tail = self.tail();
        if tail.is_empty() {
            format!("llama-server {reason}")
        } else {
            format!("llama-server {reason}:\n{tail}")
        }
    }
}

enum Phase {
    Stopped,
    Loading {
        model: String,
        generation: u64,
        cancel: CancellationToken,
        result: LoadFuture,
    },
    Ready {
        model: String,
        generation: u64,
        proc: Proc,
    },
}

enum Previous {
    None,
    Proc(Proc),
    Loading(LoadFuture),
}

struct Inner {
    phase: Mutex<Phase>,
    status: Mutex<RuntimeStatus>,
    sink: Mutex<Arc<dyn StatusSink>>,
    activity: Mutex<Instant>,
    idle: Mutex<Option<Duration>>,
    busy: AtomicUsize,
    generation: AtomicU64,
    /// Pids of children not yet reaped, for synchronous shutdown.
    live: Mutex<HashSet<u32>>,
    client: reqwest::Client,
}

/// Owns at most one `llama-server` child. Cheap to clone.
#[derive(Clone)]
pub struct LlamaRuntime {
    inner: Arc<Inner>,
}

impl Default for LlamaRuntime {
    fn default() -> Self {
        Self::new(Arc::new(|_: &RuntimeStatus| {}))
    }
}

/// Keeps the runtime from idling out while a request is in flight.
pub struct BusyGuard(Arc<Inner>);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0.touch();
        self.0.busy.fetch_sub(1, Ordering::SeqCst);
    }
}

impl Inner {
    fn touch(&self) {
        *lock(&self.activity) = Instant::now();
    }

    /// Call with the phase lock held so status order matches phase order.
    fn set_status(&self, status: RuntimeStatus) {
        *lock(&self.status) = status.clone();
        let sink = lock(&self.sink).clone();
        sink.emit(&status);
    }

    fn take_previous(phase: Phase) -> Previous {
        match phase {
            Phase::Stopped => Previous::None,
            Phase::Ready { proc, .. } => Previous::Proc(proc),
            Phase::Loading { cancel, result, .. } => {
                cancel.cancel();
                Previous::Loading(result)
            }
        }
    }

    /// Stops whatever runs if `only_gen` is None or matches the current generation.
    async fn stop(self: &Arc<Self>, only_gen: Option<u64>) {
        let previous = {
            let mut phase = lock(&self.phase);
            let current = match &*phase {
                Phase::Stopped => None,
                Phase::Loading { generation, .. } | Phase::Ready { generation, .. } => {
                    Some(*generation)
                }
            };
            if current.is_none() || (only_gen.is_some() && only_gen != current) {
                return;
            }
            Self::take_previous(std::mem::replace(&mut *phase, Phase::Stopped))
        };
        match previous {
            Previous::None => {}
            Previous::Proc(proc) => proc.terminate().await,
            Previous::Loading(result) => {
                let _ = result.await;
            }
        }
        let phase = lock(&self.phase);
        if matches!(*phase, Phase::Stopped) {
            self.set_status(RuntimeStatus::default());
        }
    }

    async fn healthy(&self, port: u16) -> bool {
        self.client
            .get(format!("http://127.0.0.1:{port}/health"))
            .timeout(Duration::from_secs(2))
            .send()
            .await
            .is_ok_and(|r| r.status().is_success())
    }

    async fn load(
        self: Arc<Self>,
        generation: u64,
        model: String,
        config: RuntimeConfig,
        cancel: CancellationToken,
        previous: Previous,
    ) -> Result<u16, String> {
        // Free the previous model's memory before starting the next one.
        match previous {
            Previous::None => {}
            Previous::Proc(proc) => proc.terminate().await,
            Previous::Loading(result) => {
                let _ = result.await;
            }
        }
        let result = if cancel.is_cancelled() {
            Err(CANCELLED.to_owned())
        } else {
            self.start(generation, &model, &config, &cancel).await
        };
        let memory_bytes = result.as_ref().ok().and_then(|p| memory_bytes(p.pid));
        let stale = {
            let mut phase = lock(&self.phase);
            let current =
                matches!(&*phase, Phase::Loading { generation: g, .. } if *g == generation);
            match result {
                Ok(proc) if current => {
                    let port = proc.port;
                    let bytes = model_bytes(&model);
                    *phase = Phase::Ready {
                        model: model.clone(),
                        generation,
                        proc,
                    };
                    self.touch();
                    self.set_status(RuntimeStatus {
                        state: RuntimeState::Ready,
                        model: Some(model),
                        port: Some(port),
                        memory_bytes,
                        model_bytes: bytes,
                        error: None,
                    });
                    tokio::spawn(self.clone().idle_watch(generation));
                    return Ok(port);
                }
                Ok(proc) => proc,
                Err(error) => {
                    if current {
                        *phase = Phase::Stopped;
                        self.set_status(RuntimeStatus {
                            state: RuntimeState::Error,
                            model: Some(model),
                            error: Some(error.clone()),
                            ..Default::default()
                        });
                    }
                    return Err(error);
                }
            }
        };
        // Superseded while starting (stopped or another model requested).
        stale.terminate().await;
        Err(CANCELLED.to_owned())
    }

    async fn start(
        self: &Arc<Self>,
        generation: u64,
        model: &str,
        config: &RuntimeConfig,
        cancel: &CancellationToken,
    ) -> Result<Proc, String> {
        let binary = resolve_server(&config.server_path)?;
        if !Path::new(model).is_file() {
            return Err(format!("Model file not found: {model}"));
        }
        let port = free_port()?;
        let mut command = tokio::process::Command::new(&binary);
        command
            .host_env()
            .args(config.args(model, port, find_mmproj(Path::new(model)).as_deref()))
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::piped())
            .kill_on_drop(true)
            // Own process group, so a group kill reaches anything it spawns.
            .process_group(0);
        let mut child = command
            .spawn()
            .map_err(|e| format!("Could not start {}: {e}", binary.display()))?;
        let pid = child.id().ok_or("llama-server exited immediately")?;
        lock(&self.live).insert(pid);

        let tail = Arc::new(Mutex::new(VecDeque::new()));
        let stderr = child.stderr.take();
        let reader = {
            let tail = tail.clone();
            tokio::spawn(async move {
                let Some(stderr) = stderr else { return };
                let mut lines = BufReader::new(stderr).lines();
                while let Ok(Some(line)) = lines.next_line().await {
                    if line.trim().is_empty() {
                        continue;
                    }
                    let mut tail = lock(&tail);
                    if tail.len() == STDERR_LINES {
                        tail.pop_front();
                    }
                    tail.push_back(line);
                }
            })
        };
        let kill = CancellationToken::new();
        let exited = CancellationToken::new();
        let exit_reason = Arc::new(Mutex::new(None));
        let supervisor = tokio::spawn(self.clone().supervise(
            child,
            pid,
            generation,
            kill.clone(),
            exited.clone(),
            exit_reason.clone(),
            reader,
            tail.clone(),
        ));
        let proc = Proc {
            pid,
            port,
            kill,
            exited,
            done: async move {
                let _ = supervisor.await;
            }
            .boxed()
            .shared(),
            exit_reason,
            tail,
        };

        let deadline = Instant::now() + config.load_timeout;
        loop {
            tokio::select! {
                healthy = self.healthy(port) => if healthy { return Ok(proc) },
                _ = cancel.cancelled() => {
                    proc.terminate().await;
                    return Err(CANCELLED.to_owned());
                }
                _ = proc.exited.cancelled() => {
                    proc.done.clone().await;
                    return Err(proc.died_message());
                }
            }
            tokio::select! {
                _ = tokio::time::sleep(Duration::from_millis(200)) => {}
                _ = cancel.cancelled() => {}
                _ = proc.exited.cancelled() => {}
            }
            if Instant::now() > deadline {
                proc.terminate().await;
                let tail = proc.tail();
                return Err(format!(
                    "llama-server did not become ready within {} s{}{tail}",
                    config.load_timeout.as_secs(),
                    if tail.is_empty() { "" } else { ":\n" }
                ));
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn supervise(
        self: Arc<Self>,
        mut child: tokio::process::Child,
        pid: u32,
        generation: u64,
        kill: CancellationToken,
        exited: CancellationToken,
        exit_reason: Arc<Mutex<Option<String>>>,
        reader: tokio::task::JoinHandle<()>,
        tail: Arc<Mutex<VecDeque<String>>>,
    ) {
        let natural = tokio::select! {
            status = child.wait() => Some(status),
            _ = kill.cancelled() => None,
        };
        let natural = match natural {
            Some(status) => Some(status),
            None => {
                signal_group(pid, libc::SIGTERM);
                if tokio::time::timeout(Duration::from_secs(3), child.wait())
                    .await
                    .is_err()
                {
                    signal_group(pid, libc::SIGKILL);
                    let _ = child.kill().await;
                }
                None
            }
        };
        lock(&self.live).remove(&pid);
        // Let the reader drain the last stderr lines before reporting.
        let _ = tokio::time::timeout(Duration::from_secs(1), reader).await;
        if let Some(status) = natural {
            let reason = match status {
                Ok(s) => match s.code() {
                    Some(code) => format!("exited with code {code}"),
                    None => format!("was terminated ({s})"),
                },
                Err(e) => format!("failed: {e}"),
            };
            *lock(&exit_reason) = Some(reason.clone());
            let mut phase = lock(&self.phase);
            if let Phase::Ready {
                generation: g,
                model,
                ..
            } = &*phase
                && *g == generation
            {
                let model = model.clone();
                *phase = Phase::Stopped;
                let tail = lock(&tail).iter().cloned().collect::<Vec<_>>().join("\n");
                self.set_status(RuntimeStatus {
                    state: RuntimeState::Error,
                    model: Some(model),
                    error: Some(if tail.is_empty() {
                        format!("llama-server {reason}")
                    } else {
                        format!("llama-server {reason}:\n{tail}")
                    }),
                    ..Default::default()
                });
            }
        }
        exited.cancel();
    }

    async fn idle_watch(self: Arc<Self>, generation: u64) {
        loop {
            let idle = *lock(&self.idle);
            let tick = idle
                .map(|d| (d / 4).clamp(Duration::from_millis(50), Duration::from_secs(15)))
                .unwrap_or(Duration::from_secs(15));
            tokio::time::sleep(tick).await;
            if !matches!(&*lock(&self.phase), Phase::Ready { generation: g, .. } if *g == generation)
            {
                return;
            }
            let idle = *lock(&self.idle);
            let last = *lock(&self.activity);
            if self.busy.load(Ordering::SeqCst) == 0 && idle_expired(last, Instant::now(), idle) {
                self.stop(Some(generation)).await;
                return;
            }
        }
    }
}

fn signal_group(pid: u32, signal: i32) {
    // SAFETY: plain syscalls on a pid (group) we spawned.
    unsafe {
        if libc::killpg(pid as i32, signal) != 0 {
            libc::kill(pid as i32, signal);
        }
    }
}

impl LlamaRuntime {
    pub fn new(sink: Arc<dyn StatusSink>) -> Self {
        LlamaRuntime {
            inner: Arc::new(Inner {
                phase: Mutex::new(Phase::Stopped),
                status: Mutex::new(RuntimeStatus::default()),
                sink: Mutex::new(sink),
                activity: Mutex::new(Instant::now()),
                idle: Mutex::new(None),
                busy: AtomicUsize::new(0),
                generation: AtomicU64::new(0),
                live: Mutex::new(HashSet::new()),
                client: crate::providers::client(),
            }),
        }
    }

    pub fn set_sink(&self, sink: Arc<dyn StatusSink>) {
        *lock(&self.inner.sink) = sink;
    }

    pub fn set_idle(&self, idle: Option<Duration>) {
        *lock(&self.inner.idle) = idle;
    }

    pub fn busy(&self) -> BusyGuard {
        self.inner.busy.fetch_add(1, Ordering::SeqCst);
        self.inner.touch();
        BusyGuard(self.inner.clone())
    }

    /// True when `model` is loaded and serving.
    pub fn is_ready(&self, model: &str) -> bool {
        matches!(&*lock(&self.inner.phase), Phase::Ready { model: m, .. } if m == model)
    }

    /// Current status, with a fresh RSS reading when running.
    pub fn status(&self) -> RuntimeStatus {
        let pid = match &*lock(&self.inner.phase) {
            Phase::Ready { proc, .. } => Some(proc.pid),
            _ => None,
        };
        let mut status = lock(&self.inner.status).clone();
        if let Some(pid) = pid
            && status.state == RuntimeState::Ready
            && let Some(rss) = memory_bytes(pid)
        {
            status.memory_bytes = Some(rss);
            lock(&self.inner.status).memory_bytes = Some(rss);
        }
        status
    }

    /// Makes sure `model` is loaded and returns its port. Concurrent calls for the same model
    /// share one load; a different model stops the current one first.
    pub async fn ensure(&self, model: &str, config: RuntimeConfig) -> Result<u16, String> {
        let inner = &self.inner;
        *lock(&inner.idle) = config.idle;
        let load = {
            let mut phase = lock(&inner.phase);
            match &*phase {
                Phase::Ready { model: m, proc, .. } if m == model => {
                    inner.touch();
                    return Ok(proc.port);
                }
                Phase::Loading {
                    model: m, result, ..
                } if m == model => result.clone(),
                _ => {
                    let previous =
                        Inner::take_previous(std::mem::replace(&mut *phase, Phase::Stopped));
                    let generation = inner.generation.fetch_add(1, Ordering::SeqCst) + 1;
                    let cancel = CancellationToken::new();
                    let task = tokio::spawn(inner.clone().load(
                        generation,
                        model.to_owned(),
                        config,
                        cancel.clone(),
                        previous,
                    ));
                    let result: LoadFuture = async move {
                        task.await
                            .unwrap_or_else(|e| Err(format!("Model load failed: {e}")))
                    }
                    .boxed()
                    .shared();
                    *phase = Phase::Loading {
                        model: model.to_owned(),
                        generation,
                        cancel,
                        result: result.clone(),
                    };
                    inner.set_status(RuntimeStatus {
                        state: RuntimeState::Loading,
                        model: Some(model.to_owned()),
                        model_bytes: model_bytes(model),
                        ..Default::default()
                    });
                    result
                }
            }
        };
        let port = load.await?;
        inner.touch();
        Ok(port)
    }

    /// Stops the running or loading model; status becomes `stopped`.
    pub async fn stop(&self) {
        self.inner.stop(None).await;
    }

    /// Synchronous kill for app exit: signals every live child group and waits briefly.
    pub fn shutdown_now(&self) {
        let previous = {
            let mut phase = lock(&self.inner.phase);
            Inner::take_previous(std::mem::replace(&mut *phase, Phase::Stopped))
        };
        if let Previous::Proc(proc) = &previous {
            proc.kill.cancel();
        }
        let pids: Vec<u32> = lock(&self.inner.live).iter().copied().collect();
        for &pid in &pids {
            signal_group(pid, libc::SIGTERM);
        }
        let deadline = Instant::now() + Duration::from_secs(2);
        while !lock(&self.inner.live).is_empty() && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(20));
        }
        for pid in lock(&self.inner.live).iter() {
            signal_group(*pid, libc::SIGKILL);
        }
    }

    #[cfg(test)]
    pub(crate) fn pid(&self) -> Option<u32> {
        match &*lock(&self.inner.phase) {
            Phase::Ready { proc, .. } => Some(proc.pid),
            _ => None,
        }
    }
}

#[cfg(test)]
pub(crate) mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn touch_file(path: &Path, content: &str) {
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }

    #[test]
    fn discovery_skips_projectors_and_later_shards_and_follows_snapshots() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let models = root.join("models");
        touch_file(&models.join("Qwen3-8B-Q4_K_M.gguf"), "aaaa");
        touch_file(&models.join("mmproj-Qwen3-8B-f16.gguf"), "x");
        touch_file(&models.join("big/x-00001-of-00002.gguf"), "first");
        touch_file(&models.join("big/x-00002-of-00002.gguf"), "second");
        touch_file(&models.join("notes.txt"), "no");
        touch_file(&models.join(".hidden/secret.gguf"), "no");
        // HF cache layout: snapshots/<rev>/file.gguf -> ../../blobs/<sha>
        let repo = root.join("hub/models--org--Gemma");
        touch_file(&repo.join("blobs/abc123"), "blobdata");
        std::fs::create_dir_all(repo.join("snapshots/rev1")).unwrap();
        std::os::unix::fs::symlink(
            "../../blobs/abc123",
            repo.join("snapshots/rev1/gemma-Q8_0.gguf"),
        )
        .unwrap();
        // A symlinked snapshot dir and a loop must not duplicate or hang.
        std::os::unix::fs::symlink(repo.join("snapshots/rev1"), repo.join("snapshots/main"))
            .unwrap();
        std::os::unix::fs::symlink(&root, models.join("loop")).unwrap();

        let found = local_models(&[models.clone(), root.join("hub"), root.join("missing")]);
        let names: Vec<&str> = found.iter().map(|m| m.name.as_str()).collect();
        assert_eq!(names, ["gemma-Q8_0", "Qwen3-8B-Q4_K_M", "x"], "{found:#?}");
        let gemma = &found[0];
        assert_eq!(gemma.size_bytes, 8);
        assert!(gemma.path.ends_with("gemma-Q8_0.gguf"));
        assert!(gemma.path.contains("snapshots"));
        let x = &found[2];
        assert!(x.path.ends_with("x-00001-of-00002.gguf"));
        assert_eq!(x.dir, models.join("big").to_string_lossy());
        assert_eq!(found[1].size_bytes, 4);
        let json = serde_json::to_value(&found[1]).unwrap();
        assert_eq!(json["sizeBytes"], 4);
        assert!(json["dir"].is_string() && json["path"].is_string());

        assert!(found[1].vision, "Qwen3-8B has mmproj-Qwen3-8B-f16");
        assert!(!found[0].vision && !found[2].vision);
        assert_eq!(json["vision"], true);
        assert_eq!(shard("a-00003-of-00010"), Some(("a", 3)));
        assert_eq!(shard("a-0003-of-00010"), None);
        assert_eq!(model_name("/m/x-00001-of-00002.gguf"), "x");
    }

    #[test]
    fn projector_matching_and_model_bytes() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        touch_file(
            &d.join("a/Qwen3.5-9B-Uncensored-HauhauCS-Aggressive-Q4_K_M.gguf"),
            "model",
        );
        touch_file(
            &d.join("a/mmproj-Qwen3.5-9B-Uncensored-HauhauCS-Aggressive-BF16.gguf"),
            "pr",
        );
        touch_file(&d.join("a/mmproj-Other-F16.gguf"), "x");
        touch_file(&d.join("a/Unrelated-Q8_0.gguf"), "u");
        let qwen = d.join("a/Qwen3.5-9B-Uncensored-HauhauCS-Aggressive-Q4_K_M.gguf");
        assert_eq!(
            find_mmproj(&qwen).unwrap().file_name().unwrap(),
            "mmproj-Qwen3.5-9B-Uncensored-HauhauCS-Aggressive-BF16.gguf"
        );
        // Two projectors, none matching: no guess.
        assert_eq!(find_mmproj(&d.join("a/Unrelated-Q8_0.gguf")), None);
        // A single projector in a folder is used regardless of its name.
        touch_file(&d.join("b/gemma-3-4b-it-Q4_K_M.gguf"), "g");
        touch_file(&d.join("b/mmproj-model-f16.gguf"), "p");
        assert!(find_mmproj(&d.join("b/gemma-3-4b-it-Q4_K_M.gguf")).is_some());
        touch_file(&d.join("c/solo.gguf"), "s");
        assert_eq!(find_mmproj(&d.join("c/solo.gguf")), None);
        assert_eq!(projector_base("mmproj-Qwen3-8B-Q8_0"), "qwen3-8b");
        assert_eq!(projector_base("mmproj_gemma-3-4b"), "gemma-3-4b");
        assert_eq!(model_bytes(&qwen.to_string_lossy()), Some(7));
        touch_file(&d.join("s/x-00001-of-00002.gguf"), "aaa");
        touch_file(&d.join("s/x-00002-of-00002.gguf"), "bb");
        assert_eq!(
            model_bytes(&d.join("s/x-00001-of-00002.gguf").to_string_lossy()),
            Some(5)
        );
        let me = std::process::id();
        assert!(memory_bytes(me).unwrap() > 1_000_000);
    }

    #[test]
    fn idle_logic_and_args() {
        let t = Instant::now();
        let later = t + Duration::from_secs(600);
        assert!(idle_expired(t, later, Some(Duration::from_secs(600))));
        assert!(!idle_expired(t, later, Some(Duration::from_secs(601))));
        assert!(!idle_expired(t, later, None));
        let mut s = Settings {
            idle_minutes: 0,
            ..Settings::default()
        };
        assert_eq!(RuntimeConfig::from_settings(&s).idle, None);
        s.idle_minutes = 10;
        s.context_length = 4096;
        let c = RuntimeConfig::from_settings(&s);
        assert_eq!(c.idle, Some(Duration::from_secs(600)));
        let args = c.args("/m.gguf", 4321, None).join(" ");
        assert!(args.starts_with("-m /m.gguf -c 4096 -ngl 99 --jinja -ctk q8_0 -ctv q8_0"));
        assert!(args.contains("--host 127.0.0.1 --port 4321") && args.ends_with("-fa on"));
        let f16 = RuntimeConfig {
            kv_cache_type: "f16".into(),
            ..c.clone()
        };
        assert!(!f16.args("/m", 1, None).contains(&"-fa".to_owned()));
        assert!(
            f16.args("/m", 1, Some(Path::new("/p/mmproj.gguf")))
                .join(" ")
                .ends_with("--mmproj /p/mmproj.gguf")
        );
        let bogus = RuntimeConfig {
            kv_cache_type: "nonsense".into(),
            ..c
        };
        assert!(bogus.args("/m", 1, None).join(" ").contains("-ctk q8_0"));
        let err = resolve_server("/nonexistent/llama-server").unwrap_err();
        assert!(err.starts_with(NOT_FOUND), "{err}");
    }

    pub(crate) fn python() -> &'static str {
        [
            "/opt/homebrew/bin/python3",
            "/usr/local/bin/python3",
            "/usr/bin/python3",
        ]
        .into_iter()
        .find(|p| Path::new(p).is_file())
        .expect("python3 is needed for the fake llama-server")
    }

    /// A fake `llama-server`: appends its argv to `<model>.args`, answers `/health` (503 for the
    /// first ~0.3 s) and streams canned SSE on `/v1/chat/completions`. A model file containing
    /// `crash` makes it print to stderr and exit 1.
    pub(crate) fn fake_server(dir: &Path) -> PathBuf {
        let script = format!(
            r#"#!{python}
import sys, time, json
from http.server import ThreadingHTTPServer, BaseHTTPRequestHandler
from socketserver import TCPServer
argv = sys.argv[1:]
model = argv[argv.index("-m") + 1]
port = int(argv[argv.index("--port") + 1])
with open(model + ".args", "a") as f:
    f.write(" ".join(argv) + "\n")
if "crash" in open(model).read():
    print("loading model", file=sys.stderr)
    print("error: failed to load model '" + model + "'", file=sys.stderr, flush=True)
    sys.exit(1)
started = time.time()
class H(BaseHTTPRequestHandler):
    def log_message(self, *a):
        pass
    def do_GET(self):
        ok = self.path == "/health" and time.time() - started > 0.3
        self.send_response(200 if ok else 503)
        self.send_header("content-type", "application/json")
        self.end_headers()
        self.wfile.write(b'{{"status":"ok"}}' if ok else b'{{"error":"loading"}}')
    def do_POST(self):
        n = int(self.headers.get("content-length", 0))
        self.rfile.read(n)
        self.send_response(200)
        self.send_header("content-type", "text/event-stream")
        self.end_headers()
        for piece in ["Hello ", "from fake llama"]:
            chunk = {{"choices": [{{"delta": {{"content": piece}}}}]}}
            self.wfile.write(("data: " + json.dumps(chunk) + "\n\n").encode())
            self.wfile.flush()
        self.wfile.write(b'data: {{"choices":[],"usage":{{"prompt_tokens":3,"completion_tokens":4}}}}\n\n')
        self.wfile.write(b"data: [DONE]\n\n")
class Server(ThreadingHTTPServer):
    # HTTPServer looks up the host name between bind and listen. A slow lookup would keep this
    # server from answering before the load timeout.
    def server_bind(self):
        TCPServer.server_bind(self)
Server(("127.0.0.1", port), H).serve_forever()
"#,
            python = python()
        );
        let path = dir.join("fake-llama-server");
        std::fs::write(&path, script).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
        path
    }

    pub(crate) fn alive(pid: u32) -> bool {
        // SAFETY: signal 0 only checks for existence.
        unsafe { libc::kill(pid as i32, 0) == 0 }
    }

    fn config(server: &Path) -> RuntimeConfig {
        RuntimeConfig {
            server_path: server.to_string_lossy().into_owned(),
            context_length: 4096,
            kv_cache_type: "q8_0".into(),
            idle: None,
            load_timeout: Duration::from_secs(20),
        }
    }

    fn collecting() -> (LlamaRuntime, Arc<Mutex<Vec<RuntimeStatus>>>) {
        let seen = Arc::new(Mutex::new(Vec::new()));
        let sink = seen.clone();
        let runtime = LlamaRuntime::new(Arc::new(move |s: &RuntimeStatus| {
            lock(&sink).push(s.clone());
        }));
        (runtime, seen)
    }

    #[tokio::test]
    async fn fake_server_lifecycle_switching_and_shared_loads() {
        let dir = tempfile::tempdir().unwrap();
        let server = fake_server(dir.path());
        let a = dir.path().join("a.gguf");
        let b = dir.path().join("b.gguf");
        std::fs::write(&a, "model a").unwrap();
        std::fs::write(&b, "model b").unwrap();
        let (a, b) = (
            a.to_string_lossy().into_owned(),
            b.to_string_lossy().into_owned(),
        );
        let (runtime, seen) = collecting();

        // Two concurrent ensures for the same model share one spawn.
        let (p1, p2) = tokio::join!(
            runtime.ensure(&a, config(&server)),
            runtime.ensure(&a, config(&server))
        );
        let port = p1.unwrap();
        assert_eq!(p2.unwrap(), port);
        let args = std::fs::read_to_string(format!("{a}.args")).unwrap();
        assert_eq!(args.lines().count(), 1, "{args}");
        assert!(args.contains("--jinja") && args.contains("-ctk q8_0 -ctv q8_0"));
        assert!(args.contains(&format!("--port {port}")) && args.contains("-fa on"));
        let status = runtime.status();
        assert_eq!(status.state, RuntimeState::Ready);
        assert_eq!(status.model.as_deref(), Some(a.as_str()));
        assert_eq!(status.port, Some(port));
        assert!(status.memory_bytes.unwrap() > 0);
        assert!(runtime.is_ready(&a));
        let pid_a = runtime.pid().unwrap();
        // Already loaded: no new spawn.
        assert_eq!(runtime.ensure(&a, config(&server)).await.unwrap(), port);

        // Loading B stops A first.
        let port_b = runtime.ensure(&b, config(&server)).await.unwrap();
        assert!(!alive(pid_a), "model A should have been killed");
        let pid_b = runtime.pid().unwrap();
        assert_ne!(pid_a, pid_b);
        assert_eq!(runtime.status().model.as_deref(), Some(b.as_str()));
        assert!(!runtime.is_ready(&a));
        let _ = port_b;

        runtime.stop().await;
        assert!(!alive(pid_b));
        assert_eq!(runtime.status(), RuntimeStatus::default());
        let states: Vec<RuntimeState> = lock(&seen).iter().map(|s| s.state).collect();
        use RuntimeState::*;
        assert_eq!(states, [Loading, Ready, Loading, Ready, Stopped]);
        let json = serde_json::to_value(&lock(&seen)[1]).unwrap();
        assert_eq!(json["state"], "ready");
        assert!(json["memoryBytes"].as_u64().unwrap() > 0);
        assert!(json.get("error").is_none());
    }

    #[tokio::test]
    async fn crash_reports_stderr_and_missing_binary() {
        let dir = tempfile::tempdir().unwrap();
        let server = fake_server(dir.path());
        let bad = dir.path().join("bad.gguf");
        std::fs::write(&bad, "crash").unwrap();
        let bad = bad.to_string_lossy().into_owned();
        let (runtime, _seen) = collecting();
        let err = runtime.ensure(&bad, config(&server)).await.unwrap_err();
        assert!(err.contains("exited with code 1"), "{err}");
        assert!(err.contains("failed to load model"), "{err}");
        let status = runtime.status();
        assert_eq!(status.state, RuntimeState::Error);
        assert_eq!(status.error.as_deref(), Some(err.as_str()));

        let err = runtime
            .ensure(&bad, config(Path::new("/nonexistent/llama-server")))
            .await
            .unwrap_err();
        assert!(err.starts_with(NOT_FOUND));
        let err = runtime
            .ensure("/nonexistent/model.gguf", config(&server))
            .await
            .unwrap_err();
        assert!(err.contains("Model file not found"));
    }

    #[tokio::test]
    async fn idle_watcher_unloads_unless_busy_and_death_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let server = fake_server(dir.path());
        let m = dir.path().join("m.gguf");
        std::fs::write(&m, "model").unwrap();
        let m = m.to_string_lossy().into_owned();
        let (runtime, _seen) = collecting();
        let cfg = RuntimeConfig {
            idle: Some(Duration::from_millis(400)),
            ..config(&server)
        };
        runtime.ensure(&m, cfg.clone()).await.unwrap();
        let pid = runtime.pid().unwrap();
        {
            let _busy = runtime.busy();
            tokio::time::sleep(Duration::from_millis(1000)).await;
            assert!(runtime.is_ready(&m), "busy runtime must not idle out");
        }
        tokio::time::sleep(Duration::from_millis(1200)).await;
        assert_eq!(runtime.status().state, RuntimeState::Stopped);
        assert!(!alive(pid));

        // External death while ready -> error status.
        runtime.ensure(&m, config(&server)).await.unwrap();
        let pid = runtime.pid().unwrap();
        unsafe { libc::kill(pid as i32, libc::SIGKILL) };
        let deadline = Instant::now() + Duration::from_secs(5);
        while runtime.status().state != RuntimeState::Error && Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        let status = runtime.status();
        assert_eq!(status.state, RuntimeState::Error);
        assert!(status.error.unwrap().contains("terminated"));

        // Synchronous shutdown kills a running child.
        runtime.ensure(&m, config(&server)).await.unwrap();
        let pid = runtime.pid().unwrap();
        let rt = runtime.clone();
        tokio::task::spawn_blocking(move || rt.shutdown_now())
            .await
            .unwrap();
        assert!(!alive(pid));
    }

    /// Real llama-server smoke test (no downloads): run with
    /// `cargo test --manifest-path src-tauri/Cargo.toml real_llama_server -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore]
    async fn real_llama_server_smoke() {
        let model = expand_tilde(
            "~/Library/Application Support/app.cotypist.Cotypist/Models/gemma-4-E2B-i1-Q4_K_M.gguf",
        );
        let model = model.to_string_lossy().into_owned();
        let (runtime, seen) = collecting();
        let cfg = RuntimeConfig {
            server_path: "/opt/homebrew/bin/llama-server".into(),
            context_length: 4096,
            kv_cache_type: "q8_0".into(),
            idle: None,
            load_timeout: Duration::from_secs(180),
        };
        let started = Instant::now();
        let port = runtime.ensure(&model, cfg).await.unwrap();
        let load = started.elapsed();
        let health = reqwest::get(format!("http://127.0.0.1:{port}/health"))
            .await
            .unwrap();
        assert!(health.status().is_success());
        let status = runtime.status();
        assert_eq!(status.state, RuntimeState::Ready);
        let rss = status.memory_bytes.expect("memoryBytes");
        assert!(rss > 0);
        let pid = runtime.pid().unwrap();
        println!(
            "real llama-server: ready in {:.2} s on port {port}, RSS {:.0} MiB",
            load.as_secs_f64(),
            rss as f64 / 1048576.0
        );
        runtime.stop().await;
        assert!(!alive(pid));
        assert_eq!(runtime.status().state, RuntimeState::Stopped);
        let states: Vec<RuntimeState> = lock(&seen).iter().map(|s| s.state).collect();
        println!("status sequence: {states:?}");
    }
}
