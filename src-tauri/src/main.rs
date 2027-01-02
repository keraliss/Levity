mod agy_cli;
mod chat;
mod claude_cli;
mod cli;
mod codex_cli;
mod context;
mod credentials;
mod crew;
mod fs_safe;
mod git_diff;
mod git_merge;
mod mcp;
#[cfg(all(target_os = "macos", feature = "memory-probe"))]
mod memory;
mod naming;
mod platform;
mod providers;
mod pull_request;
mod runtime;
mod session;
mod settings;
mod team;
mod usage;
mod usage_desktop;
mod tools;
mod update;
mod voice;
mod workspace;

use chat::{ChatConfig, ChatEvent, ChatManager, Conversation, ConversationSummary, EventSink};
use platform::HostEnv;
use portable_pty::{CommandBuilder, MasterPty, PtySize};
use serde::Serialize;
use settings::Settings;
use std::{
    collections::{HashMap, HashSet},
    io::{Read, Write},
    path::{Path, PathBuf},
    process::Command,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

type Reply<T> = Result<T, String>;
struct TerminalSession {
    master: Box<dyn MasterPty + Send>,
    /// Input for the terminal's writer thread, which stops when this is dropped.
    input: mpsc::Sender<Vec<u8>>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}
struct Terminal {
    window: String,
    session: TerminalSession,
}
/// Runs blocking work (files, git, processes) away from the main thread and the async workers.
async fn blocking<T: Send + 'static>(work: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    tauri::async_runtime::spawn_blocking(work)
        .await
        .map_err(|e| e.to_string())?
}
/// Keeps saves of the same thing in the order they were asked for, although each runs on its
/// own thread: one that is overtaken by a newer save is dropped.
#[derive(Default)]
struct Saves {
    next: AtomicU64,
    /// The newest ticket saved per key. Held while saving.
    done: Mutex<HashMap<String, u64>>,
}
impl Saves {
    fn ticket(&self) -> u64 {
        self.next.fetch_add(1, Ordering::Relaxed)
    }
    fn run(&self, key: &str, ticket: u64, save: impl FnOnce() -> Reply<()>) -> Reply<()> {
        let mut done = self.done.lock().unwrap_or_else(|e| e.into_inner());
        if done.get(key).is_some_and(|newest| *newest > ticket) {
            return Ok(());
        }
        save()?;
        done.insert(key.to_owned(), ticket);
        Ok(())
    }
    /// Waits until a save that is being written is complete.
    fn settle(&self) {
        drop(self.done.lock());
    }
}
/// Per-window state: every window (keyed by its label) has its own folder and watcher.
#[derive(Default)]
struct Workspace {
    roots: Mutex<HashMap<String, PathBuf>>,
    /// All project roots currently open as tabs in each window (for project-scoped IPC).
    open_roots: Mutex<HashMap<String, HashSet<PathBuf>>>,
    terminals: Mutex<HashMap<u32, Terminal>>,
    next: AtomicU32,
    /// Watches each window's root; replaced on folder switch, dropped on window close.
    watchers: Mutex<HashMap<String, workspace::FolderWatcher>>,
    /// Active search cancellation token per window, replaced when a newer search starts.
    searches: Mutex<HashMap<(String, bool), Arc<AtomicBool>>>,
    saves: Saves,
    /// The open windows, as the next start brings them back.
    session: Mutex<session::Session>,
    /// A save of moved or resized windows is on its way.
    bounds_changed: AtomicBool,
}
impl Workspace {
    fn session(&self) -> std::sync::MutexGuard<'_, session::Session> {
        self.session.lock().unwrap_or_else(|e| e.into_inner())
    }
    fn root_of(&self, label: &str) -> Option<PathBuf> {
        self.roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(label)
            .cloned()
    }
    fn resolve_root(&self, label: &str, project_path: Option<&str>) -> Reply<PathBuf> {
        if let Some(p) = project_path.map(str::trim).filter(|p| !p.is_empty()) {
            let canonical = canonical_dir(p)?;
            let is_active = self.root_of(label).as_deref() == Some(canonical.as_path());
            let is_open = self
                .open_roots
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .get(label)
                .is_some_and(|set| set.contains(&canonical));
            if is_active || is_open {
                return Ok(canonical);
            }
            return Err("Project is not open in this window".into());
        }
        self.root_of(label).ok_or("Open a folder first".into())
    }
    fn register_root(&self, label: &str, root: &Path, keep_existing: bool) {
        self.roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert(label.to_owned(), root.to_owned());
        let mut open = self.open_roots.lock().unwrap_or_else(|e| e.into_inner());
        if keep_existing {
            open.entry(label.to_owned())
                .or_default()
                .insert(root.to_owned());
        } else {
            open.insert(label.to_owned(), HashSet::from([root.to_owned()]));
        }
    }
    fn close_root(&self, label: &str, root: &Path) {
        let mut open = self.open_roots.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(set) = open.get_mut(label) {
            set.remove(root);
        }
    }
}
/// First `w<N>` label not in `used` (the first window keeps the config label `main`).
fn next_label<'a>(used: impl IntoIterator<Item = &'a str>) -> String {
    let used: Vec<&str> = used.into_iter().collect();
    (2u32..)
        .map(|n| format!("w{n}"))
        .find(|l| !used.contains(&l.as_str()))
        .unwrap()
}
/// Label of the window whose root is `path`, if any (labels sorted for determinism).
fn window_with_root(roots: &HashMap<String, PathBuf>, path: &Path) -> Option<String> {
    let mut labels: Vec<&String> = roots
        .iter()
        .filter(|(_, p)| p.as_path() == path)
        .map(|(l, _)| l)
        .collect();
    labels.sort();
    labels.first().map(|l| (*l).clone())
}
fn folder_name(path: &Path) -> String {
    path.file_name()
        .unwrap_or_default()
        .to_string_lossy()
        .into_owned()
}
fn window_title(root: Option<&Path>) -> String {
    match root {
        Some(p) => format!("Levity — {}", folder_name(p)),
        None => "Levity".into(),
    }
}
fn expand_home(path: &str) -> Reply<PathBuf> {
    if path == "~" || path.starts_with("~/") {
        Ok(
            PathBuf::from(std::env::var_os("HOME").ok_or("Home directory unavailable")?)
                .join(path.strip_prefix("~/").unwrap_or("")),
        )
    } else {
        Ok(PathBuf::from(path))
    }
}
fn canonical_dir(path: &str) -> Reply<PathBuf> {
    let picked = expand_home(path)?
        .canonicalize()
        .map_err(|e| format!("Cannot open folder: {e}"))?;
    if !picked.is_dir() {
        return Err("Choose a directory, not a file".into());
    }
    Ok(picked)
}
fn kill_terminals(state: &Workspace, label: &str) {
    let sessions: Vec<TerminalSession> = {
        let mut terminals = state.terminals.lock().unwrap_or_else(|e| e.into_inner());
        terminals
            .extract_if(|_, t| t.window == label)
            .map(|(_, t)| t.session)
            .collect()
    };
    // Each may take a moment to go; end them side by side.
    std::thread::scope(|scope| {
        for session in sessions {
            scope.spawn(move || end_session(session));
        }
    });
}
/// Stops a terminal's process and waits for it; never call this with the terminals locked.
/// macOS keeps a killed process around until its last output is read, so the reader has to be
/// running (or gone).
fn end_session(mut session: TerminalSession) -> Reply<()> {
    if session
        .child
        .try_wait()
        .map_err(|e| e.to_string())?
        .is_none()
    {
        session.child.kill().map_err(|e| e.to_string())?;
        let _ = session.child.wait();
    }
    Ok(())
}
/// Sets `label`'s folder: updates its root, watcher and title; kills terminals unless `keep_terminals` is true.
fn set_window_root(app: &tauri::AppHandle, label: &str, root: &Path, keep_terminals: bool) {
    let state = app.state::<Workspace>();
    if !keep_terminals {
        kill_terminals(&state, label);
    }
    state.register_root(label, root, keep_terminals);
    watch_folder(app, label, Some(root));
    if let Some(window) = app.get_webview_window(label) {
        let _ = window.set_title(&window_title(Some(root)));
    }
}
/// The Tauri app data dir (settings, conversations, workspace state, recents).
struct AppData(PathBuf);
/// Points a window's watcher at `root` (or stops it) and records the folder as recent.
fn watch_folder(app: &tauri::AppHandle, label: &str, root: Option<&Path>) {
    let state = app.state::<Workspace>();
    let mut slot = state.watchers.lock().unwrap_or_else(|e| e.into_inner());
    slot.remove(label);
    let Some(root) = root else {
        return;
    };
    let handle = app.clone();
    let target = label.to_owned();
    match workspace::FolderWatcher::start(root, move |change| {
        let _ = handle.emit_to(target.as_str(), "fs-changed", change);
    }) {
        Ok(watcher) => {
            slot.insert(label.to_owned(), watcher);
        }
        Err(e) => eprintln!("levity: {e}"),
    }
    if let Some(data) = app.try_state::<AppData>() {
        let _ = workspace::remember(&data.0, root);
    }
}
#[derive(Serialize)]
#[serde(rename_all = "camelCase")]
struct Entry {
    name: String,
    path: String,
    directory: bool,
}
#[derive(Serialize)]
struct Folder {
    name: String,
    path: String,
}
fn root(state: &Workspace, label: &str) -> Reply<PathBuf> {
    state.root_of(label).ok_or("Open a folder first".into())
}
fn safe_in(base: &Path, path: &str) -> Reply<PathBuf> {
    levity::paths::resolve(base, Path::new(path)).map_err(|e| e.to_string())
}
/// Git in `dir`, taking paths literally. It must never wait for a prompt nobody can see.
fn git_command(dir: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .host_env()
        .arg("--literal-pathspecs")
        .current_dir(dir)
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0");
    command
}
fn git_in(dir: &Path, args: &[&str]) -> Reply<String> {
    let out = git_command(dir)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
/// Where `dir` sits in its repository: `""` at the top, else like `apps/web/`.
fn repo_prefix(dir: &Path) -> Reply<String> {
    let prefix = git_in(dir, &["rev-parse", "--show-prefix"])?;
    Ok(prefix.strip_suffix('\n').unwrap_or(&prefix).to_owned())
}
/// Git's failure text: stderr, or stdout for commands like `commit` that report there.
fn git_error(out: &std::process::Output) -> String {
    let text = [&out.stderr, &out.stdout]
        .iter()
        .map(|b| String::from_utf8_lossy(b).trim().to_owned())
        .find(|t| !t.is_empty())
        .unwrap_or_else(|| format!("git failed ({})", out.status));
    if text.contains("incorrect passphrase")
        || text.contains("Couldn't sign")
        || text.contains("failed to write commit object")
    {
        format!(
            "{text}\n\nCommit signing failed. Enter your SSH key passphrase in the dialog, or load the key once with `{}`.",
            platform::SSH_ADD
        )
    } else {
        text
    }
}
/// Ensures Homebrew/local bin directories are on PATH for GUI launches
/// (e.g. git credential helpers like `gh auth git-credential`).
fn augmented_path() -> std::ffi::OsString {
    let mut dirs: Vec<PathBuf> = std::env::var_os("PATH")
        .map(|p| std::env::split_paths(&p).collect())
        .unwrap_or_default();
    for extra in ["/opt/homebrew/bin", "/usr/local/bin"] {
        let p = PathBuf::from(extra);
        if !dirs.contains(&p) {
            dirs.push(p);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| std::ffi::OsString::from("/usr/bin:/bin"))
}
/// Runs git for commands that may sign, prompt or touch the network: off the main thread,
/// without a terminal (so nothing can block on a hidden prompt), passphrases via a native
/// dialog, and with a timeout.
async fn git_slow_in(dir: PathBuf, args: &[&str]) -> Reply<String> {
    let mut all = vec!["--literal-pathspecs"];
    all.extend(args);
    slow_in(Path::new("git"), dir, &all).await
}
/// The same for any program that works with git (`gh`).
async fn slow_in(program: &Path, dir: PathBuf, args: &[&str]) -> Reply<String> {
    let mut command = tokio::process::Command::new(program);
    command
        .host_env()
        .current_dir(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        // Nobody could see or close an editor here: take the prepared message as it is.
        .env("GIT_EDITOR", "true")
        .kill_on_drop(true);
    platform::ask_with_dialog(&mut command);
    // SAFETY: setsid is async-signal-safe; it detaches git from any controlling terminal.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let out = tokio::time::timeout(Duration::from_secs(300), command.output())
        .await
        .map_err(|_| {
            format!(
                "{} {} timed out after 5 minutes",
                program.display(),
                args.join(" ")
            )
        })?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
#[tauri::command]
fn workspace(window: tauri::WebviewWindow, state: State<'_, Workspace>) -> Reply<Option<Folder>> {
    Ok(state.root_of(window.label()).map(|p| Folder {
        name: folder_name(&p),
        path: p.to_string_lossy().into_owned(),
    }))
}
#[tauri::command]
async fn pick_folder(window: tauri::WebviewWindow) -> Reply<Option<String>> {
    let initial = window.state::<Workspace>().root_of(window.label());
    tauri::async_runtime::spawn_blocking(move || {
        let mut picker = window
            .dialog()
            .file()
            .set_parent(&window)
            .set_title("Open project folder");
        if let Some(path) = initial {
            picker = picker.set_directory(path);
        }
        picker
            .blocking_pick_folder()
            .map(|path| {
                path.into_path()
                    .map(|path| path.to_string_lossy().into_owned())
                    .map_err(|e| e.to_string())
            })
            .transpose()
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn open_path(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, Workspace>,
    path: String,
    keep_terminals: Option<bool>,
) -> Reply<Option<Folder>> {
    let label = window.label().to_owned();
    blocking(move || {
        let picked = canonical_dir(&path)?;
        set_window_root(&app, &label, &picked, keep_terminals.unwrap_or(false));
        Ok(())
    })
    .await?;
    workspace(window, state)
}
#[derive(Serialize)]
struct WindowInfo {
    label: String,
    name: String,
    path: Option<String>,
    focused: bool,
}
/// Opens `path` in a new window, or focuses the window that already has it (returns its label).
/// Without a path, opens an empty window showing the welcome screen.
fn open_window(app: &tauri::AppHandle, path: Option<&str>) -> Reply<String> {
    let state = app.state::<Workspace>();
    let picked = path.map(canonical_dir).transpose()?;
    if let Some(picked) = &picked {
        let found = window_with_root(&*state.roots.lock().map_err(|e| e.to_string())?, picked);
        if let Some(label) = found
            && let Some(window) = app.get_webview_window(&label)
        {
            let _ = window.unminimize();
            let _ = window.set_focus();
            return Ok(label);
        }
    }
    let window = {
        let labels: Vec<String> = app.webview_windows().into_keys().collect();
        let path = picked.map(|p| p.to_string_lossy().into_owned());
        state.session().add(&labels, path)
    };
    build_window(app, &window)?;
    save_session(app)?;
    Ok(window.label)
}
/// Creates a window of the session with its projects, where it was.
fn build_window(app: &tauri::AppHandle, saved: &session::SavedWindow) -> Reply<()> {
    let state = app.state::<Workspace>();
    let label = &saved.label;
    let mut config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or("No window configuration")?;
    let active = saved.active.as_deref().map(Path::new);
    config.label = label.clone();
    config.create = true;
    config.title = window_title(active);
    if let Some(bounds) = &saved.bounds {
        config.width = bounds.width.max(config.min_width.unwrap_or_default());
        config.height = bounds.height.max(config.min_height.unwrap_or_default());
        config.maximized = bounds.maximized;
        config.fullscreen = bounds.fullscreen;
        // The monitor it was on may be gone.
        let monitors = app.available_monitors().unwrap_or_default();
        if monitors.iter().any(|m| {
            let (area, scale) = (m.work_area(), m.scale_factor());
            let position = area.position.to_logical::<f64>(scale);
            let size = area.size.to_logical::<f64>(scale);
            bounds.reachable((position.x, position.y, size.width, size.height))
        }) {
            (config.x, config.y) = (Some(bounds.x), Some(bounds.y));
        }
    }
    // Register the folders first so the new window's `workspace` call sees them on load.
    for project in &saved.projects {
        state.register_root(label, Path::new(project), true);
    }
    if let Some(active) = active {
        state.register_root(label, active, true);
    }
    let built =
        tauri::WebviewWindowBuilder::from_config(app, &config).and_then(|builder| builder.build());
    if let Err(e) = built {
        state
            .roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(label);
        state
            .open_roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(label);
        state.session().destroy(label);
        return Err(e.to_string());
    }
    if active.is_some() {
        watch_folder(app, label, active);
    }
    Ok(())
}
/// Brings back the windows of the last run, and `folder` if the app was started with one.
fn restore_windows(app: &tauri::AppHandle, folder: Option<PathBuf>) -> Reply<()> {
    let text = |path: PathBuf| path.to_string_lossy().into_owned();
    let mut session = session::Session::load(&app.state::<AppData>().0);
    session.plan(|path| canonical_dir(path).ok().map(text), folder.map(text));
    let windows = session.build_order();
    *app.state::<Workspace>().session() = session;
    let mut failed = None;
    for window in &windows {
        if let Err(e) = build_window(app, window) {
            eprintln!("levity: {e}");
            failed = Some(e);
        }
    }
    match failed {
        Some(e) if app.webview_windows().is_empty() => Err(e),
        _ => Ok(()),
    }
}
/// Writes down which windows are open.
fn save_session(app: &tauri::AppHandle) -> Reply<()> {
    let state = app.state::<Workspace>();
    let (ticket, session) = {
        let session = state.session();
        (state.saves.ticket(), session.clone())
    };
    state.saves.run("session", ticket, || {
        session.save(&app.state::<AppData>().0)
    })
}
/// From here on closing windows belongs to quitting, so the session keeps them.
fn keep_session(app: &tauri::AppHandle) {
    app.state::<Workspace>().session().quit();
    if let Err(e) = save_session(app) {
        eprintln!("levity: could not save the open windows: {e}");
    }
}
/// Notes where a window is now. Moving one sends many events, so saving waits a moment.
fn note_bounds(window: &tauri::Window) {
    let read = || -> tauri::Result<session::Bounds> {
        let scale = window.scale_factor()?;
        let position = window.outer_position()?.to_logical::<f64>(scale);
        let size = window.inner_size()?.to_logical::<f64>(scale);
        Ok(session::Bounds {
            x: position.x,
            y: position.y,
            width: size.width,
            height: size.height,
            maximized: window.is_maximized()?,
            fullscreen: window.is_fullscreen()?,
        })
    };
    if window.is_minimized().unwrap_or(false) {
        return;
    }
    let Ok(bounds) = read() else { return };
    let app = window.app_handle();
    let state = app.state::<Workspace>();
    if !state.session().moved(window.label(), bounds)
        || state.bounds_changed.swap(true, Ordering::SeqCst)
    {
        return;
    }
    let app = app.clone();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_millis(500)).await;
        let _ = blocking(move || {
            app.state::<Workspace>()
                .bounds_changed
                .store(false, Ordering::SeqCst);
            save_session(&app)
        })
        .await;
    });
}
#[derive(Serialize)]
struct WindowSession {
    projects: Vec<Folder>,
    active: Option<String>,
    missing: Vec<String>,
    ui: serde_json::Value,
}
/// What this window has open; after a start, what was restored.
#[tauri::command]
fn window_session(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
) -> Option<WindowSession> {
    let mut session = state.session();
    let saved = session.live(window.label())?;
    Some(WindowSession {
        projects: saved
            .projects
            .iter()
            .map(|path| Folder {
                name: folder_name(Path::new(path)),
                path: path.clone(),
            })
            .collect(),
        active: saved.active.clone(),
        // Said once.
        missing: std::mem::take(&mut saved.missing),
        ui: saved.ui.clone(),
    })
}
#[tauri::command]
async fn window_session_set(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    projects: Vec<String>,
    ui: serde_json::Value,
) -> Reply<()> {
    {
        let state = app.state::<Workspace>();
        let active = state
            .root_of(window.label())
            .map(|p| p.to_string_lossy().into_owned())
            .filter(|p| projects.contains(p));
        let mut session = state.session();
        let Some(saved) = session.live(window.label()) else {
            return Ok(());
        };
        (saved.projects, saved.active, saved.ui) = (projects, active, ui);
    }
    blocking(move || save_session(&app)).await
}
/// The user kept a window open, which ends a quit.
#[tauri::command]
async fn window_close_cancelled(app: tauri::AppHandle) -> Reply<()> {
    app.state::<Workspace>().session().cancel();
    blocking(move || save_session(&app)).await
}
#[tauri::command]
async fn window_open(app: tauri::AppHandle, path: Option<String>) -> Reply<String> {
    // ⌘⇧N can reach both the menu accelerator and the page's shortcut; open one window.
    if path.is_none() {
        static LAST: Mutex<Option<Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < Duration::from_millis(600)) {
            return Ok(String::new());
        }
        *last = Some(Instant::now());
    }
    open_window(&app, path.as_deref())
}
#[tauri::command]
fn windows_list(app: tauri::AppHandle, state: State<'_, Workspace>) -> Vec<WindowInfo> {
    let mut list: Vec<WindowInfo> = app
        .webview_windows()
        .into_iter()
        .map(|(label, window)| {
            let path = state.root_of(&label);
            WindowInfo {
                name: path.as_deref().map(folder_name).unwrap_or_default(),
                path: path.map(|p| p.to_string_lossy().into_owned()),
                focused: window.is_focused().unwrap_or(false),
                label,
            }
        })
        .collect();
    list.sort_by(|a, b| {
        a.label
            .len()
            .cmp(&b.label.len())
            .then(a.label.cmp(&b.label))
    });
    list
}
#[tauri::command]
fn window_focus(app: tauri::AppHandle, label: String) -> Reply<()> {
    let window = app.get_webview_window(&label).ok_or("No such window")?;
    let _ = window.unminimize();
    window.set_focus().map_err(|e| e.to_string())
}
/// `~/Levity Scratch`: a plain folder for tasks that are not tied to a project.
#[tauri::command]
fn scratch_folder() -> Reply<String> {
    let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
    let dir = PathBuf::from(home).join("Levity Scratch");
    std::fs::create_dir_all(&dir).map_err(|e| e.to_string())?;
    Ok(dir.to_string_lossy().into_owned())
}
/// Creates `<parent>/<name>`, optionally runs `git init` and writes `README.md`, and returns its path.
#[tauri::command]
async fn create_project(
    parent: String,
    name: String,
    git_init: bool,
    readme: bool,
) -> Reply<String> {
    blocking(move || create_project_in(&parent, &name, git_init, readme)).await
}
fn create_project_in(parent: &str, name: &str, git_init: bool, readme: bool) -> Reply<String> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("Enter a valid folder name (no slashes)".into());
    }
    let parent_path = if parent.trim().is_empty() {
        let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
        PathBuf::from(home).join("projects")
    } else {
        settings::expand_tilde(parent)
    };
    std::fs::create_dir_all(&parent_path).map_err(|e| e.to_string())?;
    let target = parent_path.join(name);
    if target.exists() {
        return Err(format!("Folder already exists: {}", target.display()));
    }
    std::fs::create_dir_all(&target).map_err(|e| e.to_string())?;
    if readme {
        let _ = std::fs::write(target.join("README.md"), format!("# {name}\n"));
    }
    if git_init {
        git_in(&target, &["init"])?;
    }
    let canonical = canonical_dir(&target.to_string_lossy())?;
    Ok(canonical.to_string_lossy().into_owned())
}
#[tauri::command]
async fn workspace_state_get(
    app: tauri::AppHandle,
    path: String,
) -> Reply<Option<serde_json::Value>> {
    blocking(move || {
        app.state::<Workspace>().saves.settle();
        Ok(workspace::state_get(&app.state::<AppData>().0, &path))
    })
    .await
}
#[tauri::command]
async fn workspace_state_set(
    app: tauri::AppHandle,
    path: String,
    state: serde_json::Value,
) -> Reply<()> {
    let ticket = app.state::<Workspace>().saves.ticket();
    blocking(move || {
        let data = &app.state::<AppData>().0;
        app.state::<Workspace>()
            .saves
            .run(&path, ticket, || workspace::state_set(data, &path, &state))
    })
    .await
}
#[tauri::command]
async fn recent_folders(app: tauri::AppHandle) -> Reply<Vec<workspace::RecentFolder>> {
    blocking(move || Ok(workspace::recents(&app.state::<AppData>().0))).await
}
#[tauri::command]
fn open_url(url: String) -> Reply<()> {
    workspace::open_url(&url)
}
#[tauri::command]
fn notify(title: String, body: String) -> Reply<()> {
    platform::notify(&title, &body)
}
#[tauri::command]
fn close_project_path(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
) -> Reply<()> {
    if let Ok(canonical) = canonical_dir(&path) {
        state.close_root(window.label(), &canonical);
    }
    Ok(())
}
#[tauri::command]
async fn list_files(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<Vec<Entry>> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || list_files_in(&base, &path)).await
}
fn list_files_in(base: &Path, path: &str) -> Reply<Vec<Entry>> {
    let dir = safe_in(base, path)?;
    let mut entries = Vec::new();
    for entry in ignore::WalkBuilder::new(dir)
        .max_depth(Some(1))
        .hidden(false)
        .require_git(false)
        .build()
        .skip(1)
    {
        let entry = entry.map_err(|e| e.to_string())?;
        if [".git", "node_modules", "target"]
            .contains(&entry.file_name().to_string_lossy().as_ref())
            || entry.file_name().to_string_lossy().starts_with(".venv")
        {
            continue;
        }
        // Symlinks are shown as files, but read_file still enforces confinement.
        entries.push(Entry {
            name: entry.file_name().to_string_lossy().into_owned(),
            path: entry
                .path()
                .strip_prefix(base)
                .map_err(|e| e.to_string())?
                .to_string_lossy()
                .into_owned(),
            directory: entry.file_type().is_some_and(|f| f.is_dir()),
        });
    }
    entries.sort_by(|a, b| {
        b.directory
            .cmp(&a.directory)
            .then(a.name.to_lowercase().cmp(&b.name.to_lowercase()))
    });
    Ok(entries)
}
#[tauri::command]
async fn editor_head(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<String> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || editor_head_in(&base, &path)).await
}
fn editor_head_in(base: &Path, path: &str) -> Reply<String> {
    safe_in(base, path)?;
    if Path::new(path)
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("Invalid project path".into());
    }
    // `./` makes git take the path from the open folder, not from the top of the repository.
    let object = format!("HEAD:./{path}");
    let size = git_in(base, &["cat-file", "-s", &object])?;
    if size.trim().parse::<usize>().unwrap_or(usize::MAX) > 2_000_000 {
        return Err("Git base exceeds the editor limit".into());
    }
    git_in(base, &["cat-file", "blob", &object])
}

#[tauri::command]
async fn preview_image(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<String> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || preview_image_in(&base, &path)).await
}
fn preview_image_in(base: &Path, path: &str) -> Reply<String> {
    use base64::Engine;
    let path = safe_in(base, path)?;
    let mime = match path
        .extension()
        .and_then(|e| e.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
        .as_str()
    {
        "jpg" | "jpeg" => "jpeg",
        "png" => "png",
        "gif" => "gif",
        "webp" => "webp",
        "svg" => "svg+xml",
        "avif" => "avif",
        "bmp" => "bmp",
        "ico" => "x-icon",
        "tif" | "tiff" => "tiff",
        "heic" => "heic",
        "heif" => "heif",
        _ => return Err("Unsupported image".into()),
    };
    let meta = path.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 25_000_000 {
        return Err("Only pictures under 25 MB can be shown here".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    let data = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(format!("data:image/{mime};base64,{data}"))
}

#[tauri::command]
async fn read_file(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<String> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || read_file_in(&base, &path)).await
}
fn read_file_in(base: &Path, path: &str) -> Reply<String> {
    let path = safe_in(base, path)?;
    let meta = path.metadata().map_err(|e| e.to_string())?;
    if meta.is_dir() {
        return Err("That is a folder, not a file — open it in the file tree instead".into());
    }
    if meta.len() > 2_000_000 {
        return Err("File is larger than the 2 MB viewer limit".into());
    }
    let bytes = std::fs::read(path).map_err(|e| e.to_string())?;
    if bytes.contains(&0) {
        return Err("Binary files cannot be previewed".into());
    }
    String::from_utf8(bytes).map_err(|_| "This file is not UTF-8 text".into())
}
#[tauri::command]
async fn write_file(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    content: String,
    project_path: Option<String>,
    expected_sha256: Option<String>,
) -> Reply<()> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        fs_safe::write_workspace_file(
            &base,
            Path::new(&path),
            content.as_bytes(),
            expected_sha256.as_deref(),
        )
    })
    .await
}
#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct SearchMatch {
    path: String,
    line: u32,
    text: String,
    // UTF-16 offsets for JavaScript strings and CodeMirror.
    highlights: Vec<(usize, usize)>,
    column: usize,
}

#[derive(Debug, Default, PartialEq, Eq, Serialize)]
struct SearchResults {
    matches: Vec<SearchMatch>,
    truncated: bool,
}

fn search_pattern(query: &str, exact: bool) -> Reply<regex::Regex> {
    let literal = regex::escape(query);
    let pattern = if exact {
        format!(r"\b{{start-half}}{literal}\b{{end-half}}")
    } else if query.chars().any(char::is_uppercase) {
        literal
    } else {
        format!("(?i){literal}")
    };
    regex::Regex::new(&pattern).map_err(|e| e.to_string())
}

fn matching_line(
    path: &str,
    line: u32,
    source: &str,
    pattern: &regex::Regex,
) -> Option<SearchMatch> {
    let mut hits = pattern.find_iter(source);
    let first = hits.next()?;
    let prefix = &source[..first.start()];
    let start = prefix
        .char_indices()
        .rev()
        .nth(35)
        .map_or(0, |(i, _)| i)
        .max(prefix.len() - prefix.trim_start().len());
    let end = source[start..]
        .char_indices()
        .nth(240)
        .map_or(source.len(), |(i, _)| start + i);
    let text = source[start..end].trim_end().to_owned();
    let mut highlights = Vec::new();
    for hit in std::iter::once(first)
        .chain(hits)
        .take_while(|m| m.start() < end)
    {
        let from = source[start..hit.start()].encode_utf16().count();
        highlights.push((
            from,
            from + source[hit.start()..hit.end().min(end)]
                .encode_utf16()
                .count(),
        ));
    }
    Some(SearchMatch {
        path: path.to_owned(),
        line,
        text,
        highlights,
        column: prefix.encode_utf16().count(),
    })
}

const SEARCH_MAX_FILE_BYTES: u64 = 1_000_000;
const SEARCH_RG_STDOUT_BUDGET: usize = 4 * 1024 * 1024;
const SEARCH_WALK_BYTES_BUDGET: usize = 32 * 1024 * 1024;

fn parse_rg_json_match(raw_line: &str, pattern: &regex::Regex) -> Option<SearchMatch> {
    let v: serde_json::Value = serde_json::from_str(raw_line).ok()?;
    if v.get("type")?.as_str()? != "match" {
        return None;
    }
    let data = v.get("data")?;
    let path = data.get("path")?.get("text")?.as_str()?;
    let line = data.get("line_number")?.as_u64()? as u32;
    let text = data.get("lines")?.get("text")?.as_str()?;
    matching_line(path.trim_start_matches("./"), line, text, pattern)
}

fn search_with_rg(
    rg: &Path,
    base: &Path,
    pattern: &regex::Regex,
    limit: usize,
    cancel: &AtomicBool,
) -> Option<SearchResults> {
    use std::io::{BufRead, BufReader};
    use std::process::Stdio;

    let mut child = Command::new(rg)
        .host_env()
        .args([
            "--json",
            "--no-config",
            "--no-require-git",
            "--max-filesize",
            &SEARCH_MAX_FILE_BYTES.to_string(),
            "--max-columns",
            "1000",
            "--max-columns-preview",
            "--glob",
            "!.git",
            "--glob",
            "!node_modules",
            "--glob",
            "!target",
            "--glob",
            "!.venv*",
            "--",
            pattern.as_str(),
            ".",
        ])
        .current_dir(base)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .ok()?;

    let stdout = child.stdout.take()?;
    let mut reader = BufReader::new(stdout);
    let mut matches = Vec::new();
    let mut buf = Vec::new();
    let mut bytes_read = 0usize;
    let mut stopped_early = false;

    loop {
        if cancel.load(Ordering::Relaxed) || bytes_read >= SEARCH_RG_STDOUT_BUDGET {
            stopped_early = true;
            break;
        }
        buf.clear();
        match reader.read_until(b'\n', &mut buf) {
            Ok(0) => break,
            Ok(n) => {
                bytes_read = bytes_read.saturating_add(n);
                if let Ok(line) = std::str::from_utf8(&buf)
                    && let Some(m) = parse_rg_json_match(line, pattern)
                {
                    if matches.len() == limit {
                        stopped_early = true;
                        break;
                    }
                    matches.push(m);
                }
            }
            Err(_) => {
                stopped_early = true;
                break;
            }
        }
    }

    if stopped_early {
        let _ = child.kill();
        let _ = child.wait();
        if cancel.load(Ordering::Relaxed) {
            return Some(SearchResults::default());
        }
        return Some(SearchResults {
            matches,
            truncated: true,
        });
    }

    // 2 means some file could not be read; what was found elsewhere still counts.
    let status = child.wait().ok()?;
    if matches!(status.code(), Some(0 | 1)) || (status.code() == Some(2) && !matches.is_empty()) {
        Some(SearchResults {
            matches,
            truncated: false,
        })
    } else {
        None
    }
}

fn search_with_walk(
    base: &Path,
    pattern: &regex::Regex,
    limit: usize,
    cancel: &AtomicBool,
) -> SearchResults {
    let mut truncated = false;
    let mut matches = Vec::new();
    let mut scanned_bytes = 0usize;

    'files: for entry in ignore::WalkBuilder::new(base)
        .hidden(true)
        .git_ignore(true)
        .ignore(true)
        .require_git(false)
        .filter_entry(|e| {
            let n = e.file_name().to_string_lossy();
            n != ".git" && n != "node_modules" && n != "target" && !n.starts_with(".venv")
        })
        .build()
        .flatten()
    {
        if cancel.load(Ordering::Relaxed) || scanned_bytes >= SEARCH_WALK_BYTES_BUDGET {
            truncated = true;
            break;
        }
        if !entry.file_type().is_some_and(|f| f.is_file()) {
            continue;
        }
        let Ok(meta) = entry.metadata() else { continue };
        if meta.len() > SEARCH_MAX_FILE_BYTES {
            continue;
        }
        let Ok(bytes) = std::fs::read(entry.path()) else {
            continue;
        };
        scanned_bytes = scanned_bytes.saturating_add(bytes.len());
        if bytes.iter().take(4096).any(|&b| b == 0) {
            continue;
        }
        let Ok(rel) = entry.path().strip_prefix(base) else {
            continue;
        };
        let rel_str = rel.to_string_lossy().into_owned();
        for (idx, line) in String::from_utf8_lossy(&bytes).lines().enumerate() {
            if cancel.load(Ordering::Relaxed) {
                return SearchResults::default();
            }
            if let Some(hit) = matching_line(&rel_str, (idx + 1) as u32, line, pattern) {
                if matches.len() == limit {
                    truncated = true;
                    break 'files;
                }
                matches.push(hit);
            }
        }
    }
    SearchResults { matches, truncated }
}

#[tauri::command]
fn cancel_search(window: tauri::WebviewWindow, state: State<'_, Workspace>) {
    if let Some(prev) = state
        .searches
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&(window.label().to_owned(), false))
    {
        prev.store(true, Ordering::Relaxed);
    }
}

#[tauri::command]
async fn search_files(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    query: String,
    exact: Option<bool>,
    max_results: Option<usize>,
    definition_lookup: Option<bool>,
    project_path: Option<String>,
) -> Reply<SearchResults> {
    let query = query.trim().to_owned();
    // Definition lookups and the Search panel cancel only their own prior request.
    let label = (
        window.label().to_owned(),
        definition_lookup.unwrap_or(false),
    );
    let cancel = Arc::new(AtomicBool::new(false));
    {
        let mut guard = state.searches.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(prev) = guard.insert(label, cancel.clone()) {
            prev.store(true, Ordering::Relaxed);
        }
    }
    if query.is_empty() {
        return Ok(SearchResults::default());
    }
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    let limit = max_results.unwrap_or(150).clamp(1, 5000);
    tauri::async_runtime::spawn_blocking(move || {
        let pattern = search_pattern(&query, exact.unwrap_or(false))?;
        if let Some(rg) = tools::find_rg()
            && let Some(matches) = search_with_rg(&rg, &base, &pattern, limit, &cancel)
        {
            return Ok(matches);
        }
        Ok(search_with_walk(&base, &pattern, limit, &cancel))
    })
    .await
    .map_err(|e| e.to_string())?
}
#[tauri::command]
async fn open_in_editor(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<()> {
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        platform::open_text_file(&safe_in(&base, &path)?)
    })
    .await
}
#[tauri::command]
async fn git_status(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || git_status_in(&dir)).await
}
/// Changes inside `dir`, with paths relative to it, so that every path in the list can be opened
/// and handed back to the other git commands (which run in `dir`) as it is. Git itself always
/// reports paths from the top of the repository here.
fn git_status_in(dir: &Path) -> Reply<String> {
    let prefix = repo_prefix(dir)?;
    let mut command = git_command(dir);
    command.env("GIT_OPTIONAL_LOCKS", "0").args([
        "status",
        "--porcelain=v1",
        "--branch",
        "-z",
        "-uall",
    ]);
    if !prefix.is_empty() {
        command.args(["--", "."]);
    }
    let out = command.output().map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(relative_status(
        &String::from_utf8_lossy(&out.stdout),
        &prefix,
    ))
}
/// Takes `prefix` off the paths in `git status --porcelain=v1 --branch -z` output.
fn relative_status(raw: &str, prefix: &str) -> String {
    if prefix.is_empty() {
        return raw.to_owned();
    }
    let mut out = String::with_capacity(raw.len());
    let mut parts = raw.split_terminator('\0');
    while let Some(part) = parts.next() {
        if part.starts_with("## ") {
            out.push_str(part);
            out.push('\0');
            continue;
        }
        let Some((code, path)) = part.split_at_checked(3) else {
            continue;
        };
        // `R  new\0old\0`
        let old = code.contains(['R', 'C']).then(|| parts.next()).flatten();
        // Never show a path that would mean another file when used from here.
        let Some(path) = path.strip_prefix(prefix) else {
            continue;
        };
        out.push_str(code);
        out.push_str(path);
        out.push('\0');
        if let Some(old) = old {
            out.push_str(old.strip_prefix(prefix).unwrap_or(old));
            out.push('\0');
        }
    }
    out
}
#[tauri::command]
async fn git_file_diff(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    staged: bool,
    project_path: Option<String>,
) -> Reply<git_diff::FileDiff> {
    let root = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || git_diff::file_diff(&root, &path, staged)).await
}
#[tauri::command]
async fn git_stage_hunk(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    hunk_index: usize,
    staged: bool,
    project_path: Option<String>,
) -> Reply<()> {
    let root = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || git_diff::apply_hunk(&root, &path, hunk_index, staged)).await
}
#[derive(Serialize)]
struct BranchList {
    current: String,
    branches: Vec<String>,
}
#[tauri::command]
async fn git_branches(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<BranchList> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        let current = git_in(&dir, &["rev-parse", "--abbrev-ref", "HEAD"])
            .unwrap_or_default()
            .trim()
            .to_owned();
        let raw = git_in(
            &dir,
            &["for-each-ref", "--format=%(refname:short)", "refs/heads/"],
        )?;
        let branches: Vec<String> = raw
            .lines()
            .map(str::trim)
            .filter(|b| !b.is_empty())
            .map(String::from)
            .collect();
        Ok(BranchList { current, branches })
    })
    .await
}
#[derive(Serialize)]
struct Commit {
    id: String,
    subject: String,
    author: String,
    time: i64,
}
#[tauri::command]
async fn git_log(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<Vec<Commit>> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || git_log_in(&dir)).await
}
fn git_log_in(dir: &Path) -> Reply<Vec<Commit>> {
    let raw = git_in(
        dir,
        &[
            "log",
            "-n",
            "20",
            "--no-merges",
            "--no-show-signature",
            "--format=%h%x1f%ct%x1f%an%x1f%s",
        ],
    )?;
    Ok(raw
        .lines()
        .filter_map(|line| {
            let mut parts = line.splitn(4, '\u{1f}');
            Some(Commit {
                id: parts.next()?.to_owned(),
                time: parts.next()?.parse().ok()?,
                author: parts.next()?.to_owned(),
                subject: parts.next()?.to_owned(),
            })
        })
        .collect())
}
#[tauri::command]
async fn git_checkout(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    branch: String,
    create: Option<bool>,
    project_path: Option<String>,
) -> Reply<String> {
    let branch = branch.trim().to_owned();
    if branch.is_empty() || branch.starts_with('-') {
        return Err("Invalid branch name".into());
    }
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        if create.unwrap_or(false) {
            git_in(&dir, &["switch", "-c", &branch])
        } else {
            git_in(&dir, &["switch", &branch])
        }
    })
    .await
}
#[tauri::command]
async fn git_diff(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    staged: bool,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || git_diff_in(&dir, &path, staged)).await
}
/// The raw diff of `path`, or of everything in `dir` (which may be a subfolder of the
/// repository) for an empty path. Paths in it are relative to `dir`, like in the status list.
fn git_diff_in(dir: &Path, path: &str, staged: bool) -> Reply<String> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--relative",
    ];
    if staged {
        args.push("--cached");
    }
    if !path.is_empty() {
        // Git also supports deleted files, so reject lexical escapes without requiring existence.
        git_diff::validate_relative(path)?;
        args.extend(["--", path]);
    }
    git_in(dir, &args)
}
fn discard_path(dir: &Path, path: &str) -> Reply<String> {
    git_diff::validate_relative(path)?;
    let rel = Path::new(path);
    // `.` would discard every change at once.
    let file_name = rel.file_name().ok_or("Invalid file path")?;
    let untracked = git_in(
        dir,
        &["ls-files", "--others", "--exclude-standard", "--", path],
    )?;
    if !untracked.trim().is_empty() {
        // Confine only the parent directory so symlinks are unlinked themselves,
        // never following through to delete their target!
        let parent_rel = rel.parent().unwrap_or(Path::new(""));
        let parent_abs = if parent_rel.as_os_str().is_empty() {
            dir.to_path_buf()
        } else {
            levity::paths::resolve(dir, parent_rel).map_err(|e| e.to_string())?
        };
        let target = parent_abs.join(file_name);
        if let Ok(meta) = std::fs::symlink_metadata(&target)
            && (meta.is_file() || meta.file_type().is_symlink())
        {
            std::fs::remove_file(&target).map_err(|e| e.to_string())?;
        }
        Ok(String::new())
    } else {
        // Revert only unstaged worktree edits from the index so staged changes are preserved.
        git_in(dir, &["restore", "--worktree", "--", path])
    }
}
#[tauri::command]
async fn git_action(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    action: String,
    path: Option<String>,
    message: Option<String>,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    match action.as_str() {
        "commit" | "amend" => {
            let message = message.ok_or("Missing commit message")?;
            if message.trim().is_empty() {
                return Err("Enter a commit message".into());
            }
            let amend = action == "amend";
            let repo = dir.clone();
            blocking(move || prepare_commit(&repo, amend)).await?;
            let mut args = vec!["commit"];
            if amend {
                args.push("--amend");
            }
            args.extend(["-m", &message]);
            git_slow_in(dir, &args).await
        }
        "push" => {
            let repo = dir.clone();
            let args = blocking(move || push_args(&repo)).await?;
            git_slow_in(dir, &args.iter().map(String::as_str).collect::<Vec<_>>()).await
        }
        "pull" => git_slow_in(dir, &["pull", "--ff-only"]).await,
        _ => blocking(move || git_index_action(&dir, &action, path)).await,
    }
}
/// The quick, local actions. `dir` may be a subfolder of the repository: nothing outside it is
/// touched, just as the status list shows nothing outside it.
fn git_index_action(dir: &Path, action: &str, path: Option<String>) -> Reply<String> {
    if action != "init" {
        git_merge::check_index_action(dir, action, path.as_deref())?;
    }
    let has_commits = || git_in(dir, &["rev-parse", "--verify", "HEAD"]).is_ok();
    let path = || {
        let path = path.ok_or("Missing path")?;
        git_diff::validate_relative(&path)?;
        Ok::<_, String>(path)
    };
    match action {
        "stage-all" => git_in(dir, &["add", "-A", "--", "."]),
        "unstage-all" if has_commits() => git_in(dir, &["reset", "HEAD", "--", "."]),
        "unstage-all" => git_in(dir, &["rm", "--cached", "-r", "--", "."]),
        "stage" => git_in(dir, &["add", "--", &path()?]),
        "unstage" if has_commits() => git_in(dir, &["restore", "--staged", "--", &path()?]),
        "unstage" => git_in(dir, &["rm", "--cached", "--", &path()?]),
        "discard" => discard_path(dir, &path()?),
        "init" => git_in(dir, &["init"]),
        _ => Err("Unsupported git action".into()),
    }
}
/// Makes the index hold what the status list of `dir` promises to commit.
fn prepare_commit(dir: &Path, amend: bool) -> Reply<()> {
    git_merge::refuse_unmerged(dir)?;
    let prefix = repo_prefix(dir)?;
    // A commit takes the whole index. While merging that is what the user wants; otherwise do
    // not slip in files that the list for this subfolder leaves out.
    let merging = || {
        ["MERGE_HEAD", "CHERRY_PICK_HEAD", "REVERT_HEAD"]
            .iter()
            .any(|head| git_in(dir, &["rev-parse", "--verify", "--quiet", head]).is_ok())
    };
    if !prefix.is_empty() && !merging() {
        let staged = git_in(
            dir,
            &[
                "-c",
                "diff.relative=false",
                "diff",
                "--cached",
                "--name-only",
                "--no-renames",
                "-z",
            ],
        )?;
        let outside: Vec<&str> = staged
            .split_terminator('\0')
            .filter(|path| !path.starts_with(&prefix))
            .collect();
        if let Some(first) = outside.first() {
            let more = match outside.len() {
                1 => String::new(),
                n => format!(" and {} more", n - 1),
            };
            return Err(format!(
                "Files outside this folder are staged too: {first}{more}. Open the repository's top folder to commit them, or unstage them first."
            ));
        }
    }
    if !amend && !merging() {
        // Like VS Code's smart commit: with nothing staged, commit every change. A merge that was
        // resolved to our side has nothing staged either, and must not take unrelated files along.
        let nothing_staged = git_command(dir)
            .args(["diff", "--cached", "--quiet"])
            .status()
            .map(|s| s.success())
            .unwrap_or(false);
        if nothing_staged {
            git_in(dir, &["add", "-A", "--", "."])?;
        }
    }
    Ok(())
}
/// `git push`, setting the upstream when the branch has none and the remote is clear.
fn push_args(dir: &Path) -> Reply<Vec<String>> {
    let upstream = ["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"];
    let mut args = vec!["push".to_owned()];
    if git_in(dir, &upstream).is_err() {
        let remotes = parse_git_remotes(&git_in(dir, &["remote", "-v"]).unwrap_or_default());
        let remote = match remotes.as_slice() {
            [] => {
                return Err(
                    "No remote repository configured. Use Publish repository to create one on GitHub or link a remote URL."
                        .into(),
                );
            }
            [only] => Some(only),
            several => several.iter().find(|r| r.name == "origin"),
        };
        if let Some(remote) = remote {
            args.extend(["-u".into(), remote.name.clone(), "HEAD".into()]);
        }
    }
    Ok(args)
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct RemoteEntry {
    name: String,
    url: String,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GitRemoteInfo {
    remotes: Vec<RemoteEntry>,
    has_upstream: bool,
    has_commits: bool,
}
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
struct GhStatus {
    installed: bool,
    authenticated: bool,
    user: Option<String>,
}
/// Parses `git remote -v` output into unique `(name, url)` entries, preferring `(push)`.
fn parse_git_remotes(raw: &str) -> Vec<RemoteEntry> {
    let mut entries: Vec<RemoteEntry> = Vec::new();
    for line in raw.lines() {
        let Some((name, rest)) = line.split_once('\t') else {
            continue;
        };
        let name = name.trim();
        let rest = rest.trim();
        let is_push = rest.ends_with("(push)");
        let url = rest
            .strip_suffix("(push)")
            .or_else(|| rest.strip_suffix("(fetch)"))
            .unwrap_or(rest)
            .trim();
        if name.is_empty() || url.is_empty() {
            continue;
        }
        if let Some(existing) = entries.iter_mut().find(|e| e.name == name) {
            if is_push {
                existing.url = url.to_owned();
            }
        } else {
            entries.push(RemoteEntry {
                name: name.to_owned(),
                url: url.to_owned(),
            });
        }
    }
    entries
}
/// Extracts the GitHub account login from `gh auth status` output.
fn parse_gh_user(text: &str) -> Option<String> {
    for line in text.lines() {
        for marker in ["account ", " as "] {
            if let Some(idx) = line.find(marker) {
                let after = &line[idx + marker.len()..];
                let user = after
                    .split(|c: char| c.is_whitespace() || c == '(' || c == ')')
                    .next()
                    .unwrap_or("")
                    .trim();
                if !user.is_empty() {
                    return Some(user.to_owned());
                }
            }
        }
    }
    None
}
fn validate_repo_name(name: &str) -> Reply<String> {
    let trimmed = name.trim();
    if trimmed.is_empty() || trimmed.starts_with('-') {
        return Err("Enter a valid repository name".into());
    }
    let parts: Vec<&str> = trimmed.split('/').collect();
    if parts.len() > 2
        || parts.iter().any(|p| {
            p.is_empty()
                || p.starts_with('-')
                || *p == "."
                || *p == ".."
                || !p
                    .chars()
                    .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
        })
    {
        return Err(
            "Repository name may only contain letters, numbers, '.', '-', '_' (or owner/repo)"
                .into(),
        );
    }
    Ok(trimmed.to_owned())
}
fn validate_remote_name(name: &str) -> Reply<String> {
    let trimmed = name.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.contains("..")
        || !trimmed
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '-' | '_'))
    {
        return Err("Invalid remote name".into());
    }
    Ok(trimmed.to_owned())
}
fn validate_remote_url(url: &str) -> Reply<String> {
    let trimmed = url.trim();
    if trimmed.is_empty()
        || trimmed.starts_with('-')
        || trimmed.chars().any(|c| c.is_whitespace() || c.is_control())
    {
        return Err("Enter a valid remote URL".into());
    }
    Ok(trimmed.to_owned())
}
#[tauri::command]
async fn auto_pr_get(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<bool> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || Ok(pull_request::enabled(&dir))).await
}
#[tauri::command]
async fn auto_pr_set(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
    on: bool,
) -> Reply<bool> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        pull_request::set_enabled(&dir, on)?;
        Ok(pull_request::enabled(&dir))
    })
    .await
}
#[tauri::command]
async fn pr_list(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<pull_request::Overview> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    pull_request::overview(&dir).await
}
#[tauri::command]
async fn pr_merge(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
    number: u64,
    ignore_checks: bool,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    pull_request::merge_by_user(&dir, number, ignore_checks).await
}
#[tauri::command]
async fn git_remote_info(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<GitRemoteInfo> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || {
        let raw = git_in(&dir, &["remote", "-v"])?;
        let remotes = parse_git_remotes(&raw);
        let has_commits = git_in(&dir, &["rev-parse", "--verify", "HEAD"]).is_ok();
        let has_upstream = git_in(
            &dir,
            &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
        )
        .is_ok();
        Ok(GitRemoteInfo {
            remotes,
            has_upstream,
            has_commits,
        })
    })
    .await
}
#[tauri::command]
async fn gh_status() -> GhStatus {
    let Ok(bin) = cli::discover("gh") else {
        return GhStatus {
            installed: false,
            authenticated: false,
            user: None,
        };
    };
    let mut cmd = tokio::process::Command::new(bin);
    cmd.host_env()
        .args(["auth", "status"])
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(Duration::from_secs(10), cmd.output()).await else {
        return GhStatus {
            installed: true,
            authenticated: false,
            user: None,
        };
    };
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let authenticated = out.status.success();
    let user = if authenticated {
        parse_gh_user(&combined)
    } else {
        None
    };
    GhStatus {
        installed: true,
        authenticated,
        user,
    }
}
#[tauri::command]
async fn git_publish_github(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    name: String,
    visibility: String,
    description: Option<String>,
    push: Option<bool>,
) -> Reply<String> {
    let repo_name = validate_repo_name(&name)?;
    let vis_flag = match visibility.as_str() {
        "private" => "--private",
        "public" => "--public",
        _ => return Err("Visibility must be private or public".into()),
    };
    let gh = cli::discover("gh").map_err(|_| {
        "GitHub CLI (gh) was not found. Install it (`brew install gh`) and run `gh auth login`, or link a remote URL instead."
            .to_owned()
    })?;
    let dir = root(&state, window.label())?;
    let repo = dir.clone();
    let has_commits = blocking(move || {
        if git_in(&repo, &["rev-parse", "--git-dir"]).is_err() {
            git_in(&repo, &["init"])?;
        }
        if git_in(&repo, &["remote", "get-url", "origin"]).is_ok() {
            return Err(
                "Remote 'origin' already exists. Push directly or update it in Link remote URL."
                    .into(),
            );
        }
        Ok(git_in(&repo, &["rev-parse", "--verify", "HEAD"]).is_ok())
    })
    .await?;
    let should_push = push.unwrap_or(true) && has_commits;
    let mut args: Vec<String> = vec![
        "repo".into(),
        "create".into(),
        repo_name,
        vis_flag.into(),
        "--source=.".into(),
        "--remote=origin".into(),
    ];
    if let Some(desc) = description
        .map(|d| d.trim().to_owned())
        .filter(|d| !d.is_empty())
    {
        args.push("--description".into());
        args.push(desc);
    }
    if should_push {
        args.push("--push".into());
    }
    let mut command = tokio::process::Command::new(gh);
    command
        .host_env()
        .current_dir(&dir)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    platform::ask_with_dialog(&mut command);
    // SAFETY: setsid is async-signal-safe; it detaches gh/git from any controlling terminal.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let out = tokio::time::timeout(Duration::from_secs(120), command.output())
        .await
        .map_err(|_| "gh repo create timed out after 2 minutes".to_owned())?
        .map_err(|e| format!("Failed to run gh: {e}"))?;
    if !out.status.success() {
        let err = [&out.stderr, &out.stdout]
            .iter()
            .map(|b| String::from_utf8_lossy(b).trim().to_owned())
            .find(|t| !t.is_empty())
            .unwrap_or_else(|| format!("gh repo create failed ({})", out.status));
        return Err(err);
    }
    let combined = format!(
        "{}\n{}",
        String::from_utf8_lossy(&out.stdout),
        String::from_utf8_lossy(&out.stderr)
    );
    let url = combined
        .lines()
        .map(str::trim)
        .find(|l| l.starts_with("https://") || l.starts_with("http://"))
        .map(str::to_owned);
    match url {
        Some(url) => Ok(url),
        None => {
            blocking(move || {
                let url = git_in(&dir, &["remote", "get-url", "origin"]).unwrap_or_default();
                Ok(url.trim().to_owned())
            })
            .await
        }
    }
}
#[tauri::command]
async fn git_add_remote(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    url: String,
    name: Option<String>,
    push: Option<bool>,
) -> Reply<String> {
    let remote_name = validate_remote_name(name.as_deref().unwrap_or("origin"))?;
    let remote_url = validate_remote_url(&url)?;
    let dir = root(&state, window.label())?;
    let (repo, name, url) = (dir.clone(), remote_name.clone(), remote_url.clone());
    let has_commits = blocking(move || {
        if git_in(&repo, &["rev-parse", "--git-dir"]).is_err() {
            git_in(&repo, &["init"])?;
        }
        let action = match git_in(&repo, &["remote", "get-url", &name]) {
            Ok(_) => "set-url",
            Err(_) => "add",
        };
        git_in(&repo, &["remote", action, &name, &url])?;
        Ok(git_in(&repo, &["rev-parse", "--verify", "HEAD"]).is_ok())
    })
    .await?;
    if push.unwrap_or(false) && has_commits {
        git_slow_in(dir, &["push", "-u", &remote_name, "HEAD"]).await?;
    }
    Ok(remote_url)
}
fn scrub_agent_environment(command: &mut CommandBuilder) {
    // API keys, and the marker of a parent Claude Code session.
    for key in cli::scrubbed_variables() {
        command.env_remove(key);
    }
}

/// Connects an agent CLI in a terminal to the bridge, with the same guidelines as in a chat.
/// Antigravity reads the bridge and its instructions from its own MCP config.
fn terminal_agent_args(
    name: &str,
    bridge: &mcp::McpBridge,
    settings: &Settings,
    dir: &Path,
) -> Vec<String> {
    let rules = pull_request::guidelines(dir);
    match name {
        "claude" => {
            let mut args = vec!["--mcp-config".into(), bridge.claude_mcp_config(dir)];
            args.extend(rules.into_iter().flat_map(claude_cli::guideline_args));
            args
        }
        "codex" => {
            let headers = bridge.codex_mcp_headers(dir);
            let mut args = codex_cli::bridge_args(bridge.url(), &headers, &settings.codex_sandbox);
            args.extend(rules.into_iter().flat_map(codex_cli::guideline_args));
            args
        }
        _ => Vec::new(),
    }
}

fn session_command(kind: Option<&str>, settings: &Settings) -> Reply<CommandBuilder> {
    match kind {
        None | Some("shell") => {
            let mut command =
                CommandBuilder::new(std::env::var("SHELL").unwrap_or(platform::DEFAULT_SHELL.into()));
            command.host_env();
            command.arg("-l");
            Ok(command)
        }
        Some(name @ ("claude" | "codex" | "agy")) => {
            let bin = if name == "agy" && !settings.agy_path.trim().is_empty() {
                settings::expand_tilde(&settings.agy_path)
            } else {
                cli::discover(name)?
            };
            let mut command = CommandBuilder::new(bin);
            command.host_env();
            if name == "claude" {
                command.arg("--permission-mode");
                command.arg(&settings.claude_permission_mode);
            } else if name == "codex" {
                command.arg("--sandbox");
                command.arg(&settings.codex_sandbox);
                command.arg("--ask-for-approval");
                command.arg(&settings.codex_approval);
                command.arg("--no-daemon");
            }
            scrub_agent_environment(&mut command);
            Ok(command)
        }
        Some(_) => Err("Unsupported session kind".into()),
    }
}
/// Feeds a terminal's input from its own thread: a program that is not reading blocks the write,
/// and that must stall neither the app nor the other terminals.
fn spawn_writer(mut writer: Box<dyn Write + Send>) -> mpsc::Sender<Vec<u8>> {
    let (input, queue) = mpsc::channel::<Vec<u8>>();
    std::thread::spawn(move || {
        for data in queue {
            if writer
                .write_all(&data)
                .and_then(|_| writer.flush())
                .is_err()
            {
                break;
            }
        }
    });
    input
}
/// Shortest time between two `pty-data` events of a terminal, and the most bytes in one.
const PTY_PACE: Duration = Duration::from_millis(12);
const PTY_BATCH: usize = 64 * 1024;
/// Reads waiting to be sent. A full queue makes the program wait, as a slow terminal would.
const PTY_QUEUE: usize = 16;
/// Joins bursts of output. The first chunk after a quiet moment goes out at once, so typing
/// feels immediate; during a burst a batch is sent every `PTY_PACE` at most.
fn send_paced(chunks: mpsc::Receiver<Vec<u8>>, mut send: impl FnMut(Vec<u8>)) {
    let mut last: Option<Instant> = None;
    while let Ok(mut batch) = chunks.recv() {
        if let Some(due) = last.map(|at| at + PTY_PACE) {
            loop {
                let left = due.saturating_duration_since(Instant::now());
                if left.is_zero() {
                    break;
                }
                if batch.len() >= PTY_BATCH {
                    std::thread::sleep(left);
                    break;
                }
                match chunks.recv_timeout(left) {
                    Ok(more) => batch.extend(more),
                    Err(_) => break,
                }
            }
        }
        while batch.len() < PTY_BATCH
            && let Ok(more) = chunks.try_recv()
        {
            batch.extend(more);
        }
        send(batch);
        last = Some(Instant::now());
    }
}
/// Passes a terminal's output to `send` until it ends.
fn stream_output(mut reader: Box<dyn Read + Send>, send: impl FnMut(Vec<u8>)) {
    let (queue, chunks) = mpsc::sync_channel(PTY_QUEUE);
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) => break,
                Ok(n) => {
                    if queue.send(buf[..n].to_vec()).is_err() {
                        break;
                    }
                }
                Err(e) if e.kind() == std::io::ErrorKind::Interrupted => {}
                Err(_) => break,
            }
        }
    });
    send_paced(chunks, send);
}
/// Payload of the `pty-data` event.
#[derive(Clone, Serialize)]
struct PtyData {
    id: u32,
    data: Vec<u8>,
}
/// Waits for the process of a terminal whose output ended, without holding the lock, and
/// removes the terminal. `None` if it was closed meanwhile.
fn await_exit(state: &Workspace, id: u32) -> Option<u32> {
    loop {
        {
            let mut terminals = state.terminals.lock().unwrap_or_else(|e| e.into_inner());
            match terminals.get_mut(&id)?.session.child.try_wait() {
                Ok(None) => {}
                done => {
                    terminals.remove(&id);
                    return done.ok().flatten().map(|status| status.exit_code());
                }
            }
        }
        std::thread::sleep(Duration::from_millis(20));
    }
}
#[tauri::command]
async fn terminal_open(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    kind: Option<String>,
    cwd: Option<String>,
) -> Reply<u32> {
    let label = window.label().to_owned();
    blocking(move || open_terminal(app, label, kind.as_deref(), cwd.as_deref())).await
}
fn open_terminal(
    app: tauri::AppHandle,
    label: String,
    kind: Option<&str>,
    cwd: Option<&str>,
) -> Reply<u32> {
    let state = app.state::<Workspace>();
    let folder = state.root_of(&label);
    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;
    let settings = app.state::<ChatManager>().settings();
    let mut cmd = session_command(kind, &settings)?;
    let dir = match cwd.filter(|c| !c.trim().is_empty()) {
        Some(path) => canonical_dir(path)?,
        None => folder.clone().ok_or("Open a folder first")?,
    };
    cmd.cwd(&dir);
    cmd.env("TERM", "xterm-256color");
    if let Some(bridge) = app.try_state::<Arc<mcp::McpBridge>>() {
        cmd.args(terminal_agent_args(
            kind.unwrap_or("shell"),
            &bridge,
            &settings,
            &dir,
        ));
        cmd.env("LEVITY_MCP_URL", bridge.url());
        cmd.env("LEVITY_MCP_TOKEN", bridge.token());
    }
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut session = TerminalSession {
        input: mpsc::channel().0,
        master: pair.master,
        child,
    };
    let pipes = session
        .master
        .try_clone_reader()
        .and_then(|reader| Ok((reader, session.master.take_writer()?)));
    let reader = match pipes {
        Ok((reader, writer)) => {
            session.input = spawn_writer(writer);
            reader
        }
        Err(e) => {
            let _ = session.child.kill();
            return Err(e.to_string());
        }
    };
    let id = state.next.fetch_add(1, Ordering::Relaxed);
    state
        .terminals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .insert(
            id,
            Terminal {
                window: label.clone(),
                session,
            },
        );
    let handle = app.clone();
    let target = label.clone();
    std::thread::spawn(move || {
        stream_output(reader, |data| {
            let _ = handle.emit_to(target.as_str(), "pty-data", PtyData { id, data });
        });
        let code = await_exit(&handle.state::<Workspace>(), id);
        let _ = handle.emit_to(
            target.as_str(),
            "pty-exit",
            serde_json::json!({"id": id, "code": code}),
        );
    });
    // The window may have closed while the program was starting: its folder is forgotten first,
    // then its terminals are ended, so one of the two sides always sees this one.
    if folder.is_some() && state.root_of(&label).is_none() {
        close_terminal(&state, id)?;
        return Err("The window was closed".into());
    }
    Ok(id)
}
/// Stays a plain command: those run in the order they were sent, so keystrokes keep theirs.
/// It only queues the data.
#[tauri::command]
fn terminal_write(state: State<'_, Workspace>, id: u32, data: String) -> Reply<()> {
    let terminals = state.terminals.lock().map_err(|e| e.to_string())?;
    let session = &terminals.get(&id).ok_or("Terminal closed")?.session;
    session
        .input
        .send(data.into_bytes())
        .map_err(|_| "Terminal closed".into())
}
#[tauri::command]
fn terminal_resize(state: State<'_, Workspace>, id: u32, cols: u16, rows: u16) -> Reply<()> {
    let terminals = state.terminals.lock().map_err(|e| e.to_string())?;
    terminals
        .get(&id)
        .ok_or("Terminal closed")?
        .session
        .master
        .resize(PtySize {
            rows: rows.max(1),
            cols: cols.max(1),
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())
}
#[tauri::command]
async fn terminal_close(app: tauri::AppHandle, id: u32) -> Reply<()> {
    blocking(move || close_terminal(&app.state::<Workspace>(), id)).await
}
fn close_terminal(state: &Workspace, id: u32) -> Reply<()> {
    let terminal = state
        .terminals
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .remove(&id);
    terminal.map_or(Ok(()), |t| end_session(t.session))
}
struct TauriSink(tauri::AppHandle);
impl EventSink for TauriSink {
    fn emit(&self, session: &str, event: ChatEvent) {
        let _ = self.0.emit(
            "chat-event",
            serde_json::json!({"session": session, "event": event}),
        );
    }
}
#[tauri::command]
fn settings_get(chat: State<'_, ChatManager>) -> Settings {
    let mut settings = chat.settings();
    for p in &mut settings.providers {
        if p.api_key().is_some() {
            p.key_ref = Some("migration-pending".into());
        }
        p.api_key = None;
    }
    settings
}
#[tauri::command]
async fn settings_set(app: tauri::AppHandle, settings: Settings) -> Reply<()> {
    let ticket = app.state::<Workspace>().saves.ticket();
    blocking(move || {
        app.state::<Workspace>()
            .saves
            .run("settings.json", ticket, || {
                app.state::<ChatManager>().set_settings(settings)
            })
    })
    .await
}
#[tauri::command]
async fn models_list(chat: State<'_, ChatManager>, provider_id: String) -> Reply<Vec<String>> {
    chat.models(&provider_id).await
}
/// Exact model list of the `claude` / `codex` CLI (cached; `refresh` asks again).
#[tauri::command]
async fn cli_models(
    chat: State<'_, ChatManager>,
    agent: String,
    refresh: Option<bool>,
) -> Reply<Vec<cli::CliModel>> {
    chat.cli_models(&agent, refresh.unwrap_or(false)).await
}
#[tauri::command]
async fn usage_privacy(
    app: tauri::AppHandle,
    next: Option<usage::Policy>,
    clear: bool,
) -> Reply<serde_json::Value> {
    let dir = app.state::<AppData>().0.join("conversations");
    let location = dir.join("usage.jsonl");
    let policy =
        blocking(move || usage::privacy(&dir, next, clear).map_err(|e| e.to_string())).await?;
    if next.is_some() || clear {
        let _ = app.emit("usage-changed", clear);
    }
    Ok(serde_json::json!({"enabled":policy.enabled,"days":policy.days,"location":location}))
}

#[tauri::command]
async fn usage_history(app: tauri::AppHandle) -> Reply<Vec<usage::Record>> {
    blocking(move || app.state::<ChatManager>().usage_history()).await
}

#[tauri::command]
async fn usage_prices(
    app: tauri::AppHandle,
    refresh: Option<bool>,
) -> Reply<Option<usage::prices::PriceCache>> {
    let dir = app.state::<AppData>().0.clone();
    Ok(usage::prices::load_or_refresh(dir, refresh.unwrap_or(false)).await)
}

/// Subscription / account quota usage for `claude` / `codex` / `agy`.
#[tauri::command]
async fn cli_usage(
    chat: State<'_, ChatManager>,
    agent: String,
    refresh: Option<bool>,
) -> Reply<cli::AgentUsage> {
    chat.cli_usage(&agent, refresh.unwrap_or(false)).await
}
#[tauri::command]
async fn local_models(app: tauri::AppHandle) -> Reply<Vec<runtime::LocalModel>> {
    blocking(move || Ok(app.state::<ChatManager>().local_models())).await
}
#[tauri::command]
fn runtime_status(chat: State<'_, ChatManager>) -> runtime::RuntimeStatus {
    chat.runtime().status()
}
#[tauri::command]
fn runtime_load(chat: State<'_, ChatManager>, model: String) -> Reply<()> {
    if model.trim().is_empty() {
        return Err("Choose a model file".into());
    }
    let runtime = chat.runtime().clone();
    let config = runtime::RuntimeConfig::from_settings(&chat.settings());
    // Errors surface through the `runtime-status` event.
    tauri::async_runtime::spawn(async move {
        let _ = runtime.ensure(&model, config).await;
    });
    Ok(())
}
#[tauri::command]
async fn runtime_stop(chat: State<'_, ChatManager>) -> Reply<()> {
    chat.runtime().stop().await;
    Ok(())
}
#[tauri::command]
async fn mcp_bridge_info(app: tauri::AppHandle) -> Reply<mcp::McpBridgeInfo> {
    blocking(move || Ok(bridge_info(&app))).await
}
fn bridge_info(app: &tauri::AppHandle) -> mcp::McpBridgeInfo {
    match app.try_state::<Arc<mcp::McpBridge>>() {
        Some(bridge) => bridge.info(),
        None => mcp::McpBridgeInfo {
            running: false,
            url: String::new(),
            agy_synced: false,
            agents: Vec::new(),
        },
    }
}
fn shutdown(app: &tauri::AppHandle) {
    app.state::<Workspace>().saves.settle();
    if let Some(bridge) = app.try_state::<Arc<mcp::McpBridge>>() {
        bridge.shutdown();
    }
    if let Some(chat) = app.try_state::<ChatManager>() {
        chat.close_all();
        chat.runtime().shutdown_now();
    }
    if let Some(voice) = app.try_state::<voice::Voice>() {
        voice.shutdown();
    }
}
#[tauri::command]
fn chat_start(
    chat: State<'_, ChatManager>,
    config: ChatConfig,
    resume: Option<String>,
) -> Reply<String> {
    chat.start(config, resume)
}
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn chat_send(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    chat: State<'_, ChatManager>,
    workspace: State<'_, Workspace>,
    id: String,
    text: String,
    images: Option<Vec<providers::Image>>,
    cwd: Option<String>,
    team: Option<team::TeamChoice>,
) -> Reply<()> {
    let folder = match cwd.as_deref().map(str::trim) {
        Some("") => None,
        Some(path) => Some(canonical_dir(path)?),
        None => workspace.root_of(window.label()),
    };
    chat.send_with_team(
        team,
        &id,
        text,
        images.unwrap_or_default(),
        folder,
        Arc::new(TauriSink(app)),
    )
}
#[tauri::command]
fn chat_stop(chat: State<'_, ChatManager>, id: String) -> Reply<()> {
    chat.stop(&id)
}
#[tauri::command]
#[allow(clippy::too_many_arguments)]
fn chat_approve(
    chat: State<'_, ChatManager>,
    id: String,
    call_id: String,
    allow: bool,
    always: Option<bool>,
    answers: Option<std::collections::BTreeMap<String, String>>,
    message: Option<String>,
    mode: Option<String>,
) -> Reply<()> {
    let decision = chat::Decision {
        allow,
        always: always.unwrap_or(false),
        answers,
        message,
        mode,
    };
    chat.approve(&id, &call_id, decision)
}
#[tauri::command]
fn chat_stop_task(chat: State<'_, ChatManager>, id: String, task_id: String) -> Reply<()> {
    chat.stop_task(&id, &task_id)
}
#[tauri::command]
fn chat_update(chat: State<'_, ChatManager>, id: String, config: ChatConfig) -> Reply<()> {
    chat.update(&id, config)
}
#[tauri::command]
async fn chat_compact(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    chat: State<'_, ChatManager>,
    workspace: State<'_, Workspace>,
    id: String,
    cwd: Option<String>,
) -> Reply<()> {
    let folder = match cwd.as_deref().map(str::trim) {
        Some("") => None,
        Some(path) => Some(canonical_dir(path)?),
        None => workspace.root_of(window.label()),
    };
    chat.compact(&id, folder, Arc::new(TauriSink(app))).await
}
#[tauri::command]
fn chat_rewind(chat: State<'_, ChatManager>, id: String, index: usize) -> Reply<()> {
    chat.rewind(&id, index)
}
#[tauri::command]
fn chat_close(chat: State<'_, ChatManager>, id: String) -> Reply<()> {
    chat.close(&id)
}
#[tauri::command]
async fn chat_history(app: tauri::AppHandle) -> Reply<Vec<ConversationSummary>> {
    blocking(move || Ok(app.state::<ChatManager>().history())).await
}
#[tauri::command]
async fn chat_load(app: tauri::AppHandle, id: String) -> Reply<Conversation> {
    blocking(move || app.state::<ChatManager>().load(&id)).await
}
#[tauri::command]
async fn chat_resume(app: tauri::AppHandle, id: String) -> Reply<Conversation> {
    blocking(move || app.state::<ChatManager>().resume(&id)).await
}
/// Every window hears the new name, also when the chat is open in another one.
#[tauri::command]
async fn chat_rename(app: tauri::AppHandle, id: String, title: String) -> Reply<()> {
    blocking(move || {
        let title = app.state::<ChatManager>().rename(&id, &title)?;
        chat::EventSink::emit(&TauriSink(app), &id, chat::ChatEvent::Title { title });
        Ok(())
    })
    .await
}
#[tauri::command]
async fn chat_delete(app: tauri::AppHandle, id: String) -> Reply<()> {
    blocking(move || app.state::<ChatManager>().delete(&id)).await
}
/// Adds File → New Window (Cmd+Shift+N) to the default menu, and swaps its Quit item for one
/// that goes through `quit`.
fn install_menu(app: &tauri::App) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, MenuItemKind};
    let menu = Menu::default(app.handle())?;
    let item = MenuItem::with_id(
        app,
        "new-window",
        "New Window",
        true,
        Some("CmdOrCtrl+Shift+N"),
    )?;
    for entry in menu.items()? {
        let MenuItemKind::Submenu(sub) = entry else {
            continue;
        };
        if sub.text()? == "File" {
            sub.insert(&item, 0)?;
        }
        for (position, entry) in sub.items()?.into_iter().enumerate() {
            if let MenuItemKind::Predefined(old) = entry
                && old.text()?.trim_start_matches('&').starts_with("Quit")
            {
                let quit = MenuItem::with_id(app, "quit", old.text()?, true, Some("CmdOrCtrl+Q"))?;
                sub.remove(&old)?;
                sub.insert(&quit, position)?;
            }
        }
    }
    app.set_menu(menu)?;
    Ok(())
}
/// Closes every window like its close button would, so each can ask about unsaved edits and
/// working agents; the app exits with the last one. The system's own Quit item just ends the
/// process.
fn quit(app: &tauri::AppHandle) {
    keep_session(app);
    let windows = app.webview_windows();
    if windows.is_empty() {
        app.exit(0);
    }
    for window in windows.values() {
        // A question in a minimized window would never be seen.
        if window.is_minimized().unwrap_or(false) {
            let _ = window.unminimize();
        }
        let _ = window.close();
    }
}
fn main() {
    platform::prepare();
    let initial = std::env::args()
        .nth(1)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .filter(|p| p.is_dir());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(update::Updates::default())
        .manage(Workspace::default())
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let chat = ChatManager::new(&data_dir);
            app.manage(voice::Voice::new(&data_dir));
            app.manage(AppData(data_dir));
            // Elsewhere the menu would be a bar inside the window whose Ctrl+C, Ctrl+V and other
            // keys are taken from the terminals. The window has all of its actions itself.
            if cfg!(target_os = "macos") {
                install_menu(app)?;
            }
            let handle = app.handle().clone();
            chat.runtime()
                .set_sink(Arc::new(move |status: &runtime::RuntimeStatus| {
                    let _ = handle.emit("runtime-status", status);
                }));
            let app_for_settings = app.handle().clone();
            let delegate: Arc<dyn mcp::AgentDelegate> = Arc::new(mcp::CliAgentDelegate::new(
                Arc::new(move || {
                    app_for_settings
                        .try_state::<ChatManager>()
                        .map(|c| c.settings())
                        .unwrap_or_default()
                }),
                None,
            ));
            match tauri::async_runtime::block_on(mcp::McpBridge::start(delegate)) {
                Ok(bridge) => {
                    if let Err(e) = bridge.sync_agy_config() {
                        eprintln!("levity: could not sync Antigravity MCP config: {e}");
                    }
                    chat.set_mcp_bridge(bridge.clone());
                    app.manage(bridge);
                }
                Err(e) => eprintln!("levity: {e}"),
            }
            app.manage(chat);
            restore_windows(app.handle(), initial)?;
            #[cfg(all(target_os = "macos", feature = "memory-probe"))]
            memory::start(app.handle().clone());
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            settings_get,
            settings_set,
            models_list,
            cli_models,
            cli_usage,
            usage_history,
            usage_prices,
            usage_privacy,
            usage_desktop::export_usage,
            #[cfg(target_os = "macos")]
            usage_desktop::usage_menu,
            local_models,
            runtime_status,
            runtime_load,
            runtime_stop,
            mcp_bridge_info,
            chat_start,
            chat_send,
            chat_stop,
            chat_approve,
            chat_stop_task,
            chat_update,
            chat_close,
            chat_compact,
            chat_rewind,
            chat_history,
            chat_load,
            chat_resume,
            chat_delete,
            chat_rename,
            workspace,
            window_session,
            window_session_set,
            window_close_cancelled,
            open_path,
            close_project_path,
            window_open,
            windows_list,
            window_focus,
            scratch_folder,
            create_project,
            pick_folder,
            list_files,
            read_file,
            editor_head,
            preview_image,
            write_file,
            search_files,
            cancel_search,
            open_in_editor,
            git_status,
            git_diff,
            git_file_diff,
            git_stage_hunk,
            git_branches,
            git_log,
            git_checkout,
            git_action,
            git_merge::git_merge_state,
            git_merge::git_conflict_file,
            git_merge::git_conflict_resolve,
            git_merge::git_merge_start,
            git_merge::git_merge_finish,
            git_merge::git_merge_abort,
            git_remote_info,
            auto_pr_get,
            auto_pr_set,
            pr_list,
            pr_merge,
            gh_status,
            git_publish_github,
            git_add_remote,
            workspace_state_get,
            workspace_state_set,
            recent_folders,
            open_url,
            update::update_check,
            update::update_install,
            voice::voice_status,
            voice::voice_download,
            voice::voice_download_cancel,
            voice::voice_start,
            voice::voice_level,
            voice::voice_transcribe,
            voice::voice_cancel,
            notify,
            terminal_open,
            terminal_write,
            terminal_resize,
            terminal_close
        ])
        .on_menu_event(|app, event| match event.id().as_ref() {
            "new-window" => {
                if let Err(e) = open_window(app, None) {
                    eprintln!("levity: {e}");
                }
            }
            "show-usage" => usage_desktop::show_usage(app),
            "quit" => quit(app),
            _ => {}
        })
        .on_window_event(|window, event| {
            match event {
                tauri::WindowEvent::Moved(_) | tauri::WindowEvent::Resized(_) => {
                    note_bounds(window);
                }
                tauri::WindowEvent::Focused(true) => {
                    window.state::<Workspace>().session().focus(window.label());
                }
                _ => {}
            }
            #[cfg(all(target_os = "macos", feature = "memory-probe"))]
            if matches!(event, tauri::WindowEvent::Focused(_)) {
                memory::focus_changed();
            }
            if matches!(event, tauri::WindowEvent::Destroyed) {
                let app = window.app_handle();
                let label = window.label();
                window.state::<Workspace>().session().destroy(label);
                if let Err(e) = save_session(app) {
                    eprintln!("levity: could not save the open windows: {e}");
                }
                watch_folder(app, label, None);
                let state = window.state::<Workspace>();
                state
                    .roots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(label);
                state
                    .open_roots
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .remove(label);
                let mut searches = state.searches.lock().unwrap_or_else(|e| e.into_inner());
                for lookup in [true, false] {
                    if let Some(cancel) = searches.remove(&(label.to_owned(), lookup)) {
                        cancel.store(true, Ordering::Relaxed);
                    }
                }
                drop(searches);
                kill_terminals(&state, label);
                app.state::<voice::Voice>().window_closed(label);
                // Chat sessions are app-wide; the UI closes its own on window close.
                if !app.webview_windows().keys().any(|l| l != label) {
                    shutdown(app);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("cannot build Levity")
        .run(|app, event| match event {
            // An update restarts the app without closing its windows.
            tauri::RunEvent::ExitRequested { .. } => keep_session(app),
            tauri::RunEvent::Exit => {
                keep_session(app);
                shutdown(app);
            }
            _ => {}
        });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn git_status_handles_spaces_and_reports_errors() {
        let dir = tempfile::tempdir().unwrap();
        let state = Workspace {
            roots: Mutex::new(HashMap::from([("main".to_owned(), dir.path().to_owned())])),
            ..Default::default()
        };
        let git = |state: &Workspace, args: &[&str]| git_in(&root(state, "main")?, args);
        assert!(git(&state, &["status"]).is_err());
        git(&state, &["init"]).unwrap();
        std::fs::write(dir.path().join("with spaces.txt"), "hello\n").unwrap();
        std::fs::create_dir_all(dir.path().join("new dir")).unwrap();
        std::fs::write(dir.path().join("new dir/inner.txt"), "x\n").unwrap();
        let status = git(&state, &["status", "--porcelain=v1", "-z", "-uall"]).unwrap();
        assert!(status.contains("?? with spaces.txt\0"));
        // -uall lists files inside untracked folders, never the folder itself.
        assert!(status.contains("?? new dir/inner.txt\0"), "{status:?}");
        assert!(!status.contains("?? new dir/\0"));
        git(&state, &["add", "--", "with spaces.txt"]).unwrap();
        let diff = git(&state, &["diff", "--cached", "--no-ext-diff"]).unwrap();
        assert!(diff.contains("+hello"));
    }

    #[test]
    fn git_log_lists_the_newest_commit_first() {
        let dir = tempfile::tempdir().unwrap();
        let git = |args: &[&str]| git_in(dir.path(), args).unwrap();
        git(&["init"]);
        assert!(git_log_in(dir.path()).is_err(), "no commits yet");
        git(&["config", "user.name", "Ada Example"]);
        git(&["config", "user.email", "ada@example.com"]);
        git(&["config", "commit.gpgsign", "false"]);
        for subject in ["First", "Second: with | and spaces"] {
            git(&["commit", "--allow-empty", "-m", subject, "-m", "More text"]);
        }
        let commits = git_log_in(dir.path()).unwrap();
        let subjects: Vec<_> = commits.iter().map(|c| c.subject.as_str()).collect();
        assert_eq!(subjects, ["Second: with | and spaces", "First"]);
        assert_eq!(commits[0].author, "Ada Example");
        assert!(commits[0].time > 1_600_000_000 && !commits[0].id.is_empty());
    }

    #[test]
    fn window_labels_and_lookup() {
        assert_eq!(next_label(["main"]), "w2");
        assert_eq!(next_label(["main", "w2", "w4"]), "w3");
        let roots = HashMap::from([
            ("main".to_owned(), PathBuf::from("/a")),
            ("w2".to_owned(), PathBuf::from("/b")),
        ]);
        assert_eq!(
            window_with_root(&roots, Path::new("/b")).as_deref(),
            Some("w2")
        );
        assert_eq!(window_with_root(&roots, Path::new("/c")), None);
        assert_eq!(
            window_title(Some(Path::new("/x/portal"))),
            "Levity — portal"
        );
        assert_eq!(window_title(None), "Levity");
    }

    #[test]
    fn roots_are_per_window() {
        let state = Workspace::default();
        state
            .roots
            .lock()
            .unwrap()
            .insert("w2".into(), PathBuf::from("/b"));
        assert!(root(&state, "main").is_err());
        assert_eq!(root(&state, "w2").unwrap(), PathBuf::from("/b"));
    }

    #[test]
    fn interactive_agent_environment_scrubs_credentials() {
        let mut command = CommandBuilder::new("/usr/bin/env");
        for key in levity::agents::env::SCRUBBED_VARIABLES {
            command.env(key, "synthetic-secret");
        }
        command.env("CLAUDECODE", "1");
        scrub_agent_environment(&mut command);
        for key in levity::agents::env::SCRUBBED_VARIABLES {
            assert!(command.get_env(key).is_none());
        }
        assert!(command.get_env("CLAUDECODE").is_none());
        assert!(session_command(Some("unknown"), &Settings::default()).is_err());
    }

    #[tokio::test]
    async fn terminal_agents_get_the_bridge_and_guidelines() {
        let delegate = mcp::CliAgentDelegate::new(Arc::new(Settings::default), None);
        let bridge = mcp::McpBridge::start(Arc::new(delegate)).await.unwrap();
        let dir = tempfile::tempdir().unwrap();
        let settings = Settings::default();
        let args = |name: &str| terminal_agent_args(name, &bridge, &settings, dir.path()).join(" ");
        // Not a repository: the tools, but no rules.
        assert!(args("claude").contains("--mcp-config"));
        assert!(!args("claude").contains("Levity guidelines"));
        git_in(dir.path(), &["init", "-q"]).unwrap();
        for name in ["claude", "codex"] {
            assert!(args(name).contains("automatic pull requests are OFF"));
        }
        pull_request::set_enabled(dir.path(), true).unwrap();
        for name in ["claude", "codex"] {
            assert!(args(name).contains("finished work becomes a pull request"));
        }
        assert_eq!(args("shell"), "");
        bridge.shutdown();
    }

    #[test]
    fn real_pty_streams_shell_output() {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize {
                rows: 24,
                cols: 80,
                pixel_width: 0,
                pixel_height: 0,
            })
            .unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.arg("-c");
        command.arg("IFS= read -r value; printf 'received:%s' \"$value\"");
        let mut reader = pair.master.try_clone_reader().unwrap();
        let mut writer = pair.master.take_writer().unwrap();
        let mut child = pair.slave.spawn_command(command).unwrap();
        drop(pair.slave);
        writer.write_all(b"levity-pty-ok\n").unwrap();
        writer.flush().unwrap();
        let (send, receive) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let mut out = String::new();
            let _ = reader.read_to_string(&mut out);
            let _ = send.send(out);
        });
        let result = receive.recv_timeout(Duration::from_secs(5));
        let _ = child.kill();
        let _ = child.wait();
        assert!(result.unwrap().contains("received:levity-pty-ok"));
    }

    #[test]
    fn remote_parsing_and_validation() {
        let parsed = parse_git_remotes(
            "origin\thttps://github.com/u/repo.git (fetch)\n\
             origin\tgit@github.com:u/repo.git (push)\n\
             upstream\thttps://github.com/org/repo.git (fetch)\n",
        );
        assert_eq!(
            parsed,
            vec![
                RemoteEntry {
                    name: "origin".into(),
                    url: "git@github.com:u/repo.git".into(),
                },
                RemoteEntry {
                    name: "upstream".into(),
                    url: "https://github.com/org/repo.git".into(),
                },
            ]
        );
        assert_eq!(
            parse_gh_user("github.com\n  ✓ Logged in to github.com account keraliss (keyring)\n"),
            Some("keraliss".into())
        );
        assert_eq!(
            parse_gh_user("  ✓ Logged in to github.com as octocat (/Users/x/.config/gh)\n"),
            Some("octocat".into())
        );
        assert_eq!(validate_repo_name("levity").unwrap(), "levity");
        assert_eq!(
            validate_repo_name("org/my_app.rs").unwrap(),
            "org/my_app.rs"
        );
        assert!(validate_repo_name("").is_err());
        assert!(validate_repo_name("--evil").is_err());
        assert!(validate_repo_name("a/b/c").is_err());
        assert!(validate_repo_name("bad name").is_err());
        assert_eq!(validate_remote_name("origin").unwrap(), "origin");
        assert!(validate_remote_name("-bad").is_err());
        assert_eq!(
            validate_remote_url("git@github.com:u/repo.git").unwrap(),
            "git@github.com:u/repo.git"
        );
        assert!(validate_remote_url("--upload-pack=x").is_err());
        assert!(validate_remote_url("https://example.com/a b").is_err());
    }

    #[test]
    fn git_discard_preserves_staged_edits_and_handles_unborn_and_untracked() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        git_in(d, &["init"]).unwrap();
        git_in(d, &["config", "user.email", "test@example.com"]).unwrap();
        git_in(d, &["config", "user.name", "Test"]).unwrap();
        git_in(d, &["config", "commit.gpgsign", "false"]).unwrap();

        // Unborn HEAD: staged addition + unstaged edit (AM) -> discard keeps staged content.
        std::fs::write(d.join("new.txt"), "staged-new\n").unwrap();
        git_in(d, &["add", "new.txt"]).unwrap();
        std::fs::write(d.join("new.txt"), "unstaged-new\n").unwrap();
        discard_path(d, "new.txt").unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("new.txt")).unwrap(),
            "staged-new\n"
        );

        // Commit base, then stage one edit and make a second unstaged edit (MM).
        git_in(d, &["commit", "-m", "init"]).unwrap();
        std::fs::write(d.join("new.txt"), "staged-v2\n").unwrap();
        git_in(d, &["add", "new.txt"]).unwrap();
        std::fs::write(d.join("new.txt"), "unstaged-v3\n").unwrap();
        let before = git_in(d, &["status", "--porcelain=v1"]).unwrap();
        assert!(before.contains("MM new.txt"), "{before:?}");

        discard_path(d, "new.txt").unwrap();
        assert_eq!(
            std::fs::read_to_string(d.join("new.txt")).unwrap(),
            "staged-v2\n"
        );
        let after = git_in(d, &["status", "--porcelain=v1"]).unwrap();
        assert!(after.contains("M  new.txt"), "staged edit lost: {after:?}");
        assert!(!after.contains("MM new.txt"), "{after:?}");

        // Untracked symlink is unlinked itself without touching external target.
        let outside = tempfile::tempdir().unwrap();
        let secret = outside.path().join("keep.txt");
        std::fs::write(&secret, "safe").unwrap();
        std::os::unix::fs::symlink(&secret, d.join("sym.txt")).unwrap();
        discard_path(d, "sym.txt").unwrap();
        assert!(d.join("sym.txt").symlink_metadata().is_err());
        assert_eq!(std::fs::read_to_string(&secret).unwrap(), "safe");
    }

    #[test]
    fn exact_search_matches_whole_literals_and_keeps_repeated_hits() {
        let dir = tempfile::tempdir().unwrap();
        let cancel = AtomicBool::new(false);
        let pattern = search_pattern("id", true).unwrap();
        let source = format!(
            "ID grid id2 id_name _id প্রid\n{}😀id + id\n{}",
            " ".repeat(350),
            "id\n".repeat(25)
        );
        std::fs::write(dir.path().join("vars.ts"), source).unwrap();
        let rows = search_with_walk(dir.path(), &pattern, 50, &cancel);
        assert_eq!(rows.matches.len(), 26);
        assert!(!search_with_walk(dir.path(), &pattern, 26, &cancel).truncated);
        assert_eq!(rows.matches[0].line, 2);
        assert_eq!(rows.matches[0].column, 352);
        assert_eq!(rows.matches[0].highlights, [(2, 4), (7, 9)]);
        assert!(search_with_walk(dir.path(), &pattern, 5, &cancel).truncated);
        if let Some(rg) = tools::find_rg() {
            assert_eq!(
                search_with_rg(&rg, dir.path(), &pattern, 50, &cancel).unwrap(),
                rows
            );
        }
        let literal = search_pattern("a.b", true).unwrap();
        assert!(literal.is_match("(a.b)"));
        assert!(!literal.is_match("aXb"));
    }

    #[test]
    fn search_handles_colons_smart_case_hidden_files_and_cancellation() {
        let dir = tempfile::tempdir().unwrap();
        let d = dir.path();
        std::fs::write(d.join("a:b:c.txt"), "hello Needle\nhello needle\n").unwrap();
        std::fs::write(d.join(".env"), "SECRET=Needle\n").unwrap();
        std::fs::write(d.join(".gitignore"), "ignored.txt\n").unwrap();
        std::fs::write(d.join("ignored.txt"), "Needle\n").unwrap();

        let lower = search_pattern("needle", false).unwrap();
        let upper = search_pattern("Needle", false).unwrap();
        let cancel = AtomicBool::new(false);

        // Structured rg JSON parser preserves colon-containing filenames.
        let parsed = parse_rg_json_match(
            r#"{"type":"match","data":{"path":{"text":"dir/foo:bar:baz.rs"},"lines":{"text":"let x = 1;\n"},"line_number":42}}"#,
            &search_pattern("let", false).unwrap(),
        )
        .unwrap();
        assert_eq!(parsed.path, "dir/foo:bar:baz.rs");
        assert_eq!(parsed.line, 42);

        // Fallback walk: lowercase is case-insensitive, skips hidden .env & .gitignore, handles colons.
        let walk_lower = search_with_walk(d, &lower, 50, &cancel);
        assert_eq!(walk_lower.matches.len(), 2, "{walk_lower:?}");
        assert!(walk_lower.matches.iter().all(|m| m.path == "a:b:c.txt"));

        // Fallback walk: uppercase triggers case-sensitive smart-case.
        let walk_upper = search_with_walk(d, &upper, 50, &cancel);
        assert_eq!(walk_upper.matches.len(), 1, "{walk_upper:?}");
        assert_eq!(walk_upper.matches[0].line, 1);

        // If ripgrep is available, both backends agree identically.
        if let Some(rg) = tools::find_rg() {
            let rg_lower = search_with_rg(&rg, d, &lower, 50, &cancel).unwrap();
            let rg_upper = search_with_rg(&rg, d, &upper, 50, &cancel).unwrap();
            assert_eq!(rg_lower, walk_lower);
            assert_eq!(rg_upper, walk_upper);
        }

        // Cancelled token returns empty immediately.
        let cancelled = AtomicBool::new(true);
        assert!(
            search_with_walk(d, &lower, 50, &cancelled)
                .matches
                .is_empty()
        );
    }

    #[test]
    fn open_roots_scope_project_resolution() {
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let c = tempfile::tempdir().unwrap();
        let ca = a.path().canonicalize().unwrap();
        let cb = b.path().canonicalize().unwrap();
        let cc = c.path().canonicalize().unwrap();

        let state = Workspace::default();
        state.register_root("main", &ca, false);
        state.register_root("main", &cb, true);

        assert_eq!(
            state
                .resolve_root("main", Some(ca.to_str().unwrap()))
                .unwrap(),
            ca
        );
        assert_eq!(
            state
                .resolve_root("main", Some(cb.to_str().unwrap()))
                .unwrap(),
            cb
        );
        assert!(
            state
                .resolve_root("main", Some(cc.to_str().unwrap()))
                .is_err()
        );

        state.close_root("main", &ca);
        assert!(
            state
                .resolve_root("main", Some(ca.to_str().unwrap()))
                .is_err()
        );
    }

    /// A repository with the same file at the top and in `my app/`, and files to rename.
    fn nested_repo() -> (tempfile::TempDir, PathBuf) {
        let dir = tempfile::tempdir().unwrap();
        let top = dir.path();
        let sub = top.join("my app");
        std::fs::create_dir_all(sub.join("src")).unwrap();
        for args in [
            &["init", "-q", "-b", "main"][..],
            &["config", "user.email", "test@example.com"],
            &["config", "user.name", "Test"],
            &["config", "commit.gpgsign", "false"],
        ] {
            git_in(top, args).unwrap();
        }
        for (file, text) in [
            ("README.md", "top\n"),
            ("top only.txt", "moves in\nwith\nsome\nlines\n"),
            ("my app/README.md", "sub\n"),
            ("my app/old name.txt", "stays\ninside\nthe\nfolder\n"),
            ("my app/leaving.txt", "moves out\nof\nthe\nfolder\n"),
        ] {
            std::fs::write(top.join(file), text).unwrap();
        }
        git_in(top, &["add", "-A"]).unwrap();
        git_in(top, &["commit", "-q", "-m", "init"]).unwrap();
        (dir, sub)
    }
    /// The status list without the branch line.
    fn listed(dir: &Path) -> Vec<String> {
        let raw = git_status_in(dir).unwrap();
        assert!(raw.starts_with("## main\0"), "{raw:?}");
        let mut list: Vec<String> = raw
            .split_terminator('\0')
            .skip(1)
            .map(String::from)
            .collect();
        list.sort();
        list
    }
    fn act(dir: &Path, action: &str, path: &str) -> Reply<String> {
        git_index_action(dir, action, Some(path.to_owned()))
    }

    #[test]
    fn subfolder_git_commands_never_reach_the_same_name_at_the_top() {
        let (dir, sub) = nested_repo();
        let top = dir.path();
        let edit = || {
            for (file, text) in [
                ("README.md", "top edited\n"),
                ("notes.txt", "top new\n"),
                ("my app/README.md", "sub edited\n"),
                ("my app/notes.txt", "sub new\n"),
                ("my app/src/a b.txt", "x\n"),
            ] {
                std::fs::write(top.join(file), text).unwrap();
            }
        };
        let read = |file: &str| std::fs::read_to_string(top.join(file)).unwrap();
        edit();
        assert_eq!(
            listed(&sub),
            [" M README.md", "?? notes.txt", "?? src/a b.txt"]
        );
        // The top folder still lists everything.
        assert_eq!(listed(top).len(), 5);
        assert!(listed(top).contains(&"?? my app/src/a b.txt".to_owned()));

        // Every listed path means the same file to the other commands.
        let diff = git_diff_in(&sub, "README.md", false).unwrap();
        assert!(
            diff.contains("+sub edited") && !diff.contains("top"),
            "{diff}"
        );
        let all = git_diff_in(&sub, "", false).unwrap();
        assert_eq!(all, diff);
        assert!(all.contains("+++ b/README.md\n"), "{all}");
        assert_eq!(editor_head_in(&sub, "README.md").unwrap(), "sub\n");
        assert_eq!(editor_head_in(top, "README.md").unwrap(), "top\n");

        act(&sub, "stage", "README.md").unwrap();
        assert_eq!(listed(&sub)[0], "?? notes.txt");
        assert!(listed(top).contains(&" M README.md".to_owned()));
        assert!(listed(top).contains(&"M  my app/README.md".to_owned()));
        act(&sub, "unstage", "README.md").unwrap();
        assert_eq!(listed(&sub)[0], " M README.md");

        // Discarding (an edit, then an untracked file) leaves the top folder's twin alone.
        act(&sub, "discard", "README.md").unwrap();
        act(&sub, "discard", "notes.txt").unwrap();
        assert_eq!(read("my app/README.md"), "sub\n");
        assert_eq!(read("README.md"), "top edited\n");
        assert!(!sub.join("notes.txt").exists());
        assert_eq!(read("notes.txt"), "top new\n");
        for bad in [".", "../README.md", "", "/etc/hosts"] {
            assert!(act(&sub, "discard", bad).is_err(), "{bad}");
        }
        assert_eq!(listed(&sub), ["?? src/a b.txt"]);

        // Stage all / unstage all cover exactly the list.
        edit();
        git_in(top, &["add", "README.md"]).unwrap();
        git_index_action(&sub, "stage-all", None).unwrap();
        assert_eq!(
            listed(&sub),
            ["A  notes.txt", "A  src/a b.txt", "M  README.md"]
        );
        assert!(listed(top).contains(&"?? notes.txt".to_owned()));
        git_index_action(&sub, "unstage-all", None).unwrap();
        assert_eq!(
            listed(&sub),
            [" M README.md", "?? notes.txt", "?? src/a b.txt"]
        );
        assert!(listed(top).contains(&"M  README.md".to_owned()));
    }

    #[test]
    fn subfolder_status_handles_renames_in_and_across_the_folder() {
        let (dir, sub) = nested_repo();
        let top = dir.path();
        git_in(&sub, &["mv", "old name.txt", "src/new name.txt"]).unwrap();
        git_in(top, &["mv", "top only.txt", "my app/came in.txt"]).unwrap();
        git_in(top, &["mv", "my app/leaving.txt", "left.txt"]).unwrap();
        let raw = git_status_in(&sub).unwrap();
        assert!(
            raw.contains("R  src/new name.txt\0old name.txt\0"),
            "{raw:?}"
        );
        assert!(raw.contains("A  came in.txt\0"), "{raw:?}");
        assert!(raw.contains("D  leaving.txt\0"), "{raw:?}");
        assert_eq!(listed(&sub).len(), 4, "{raw:?}");
        assert!(
            git_status_in(top)
                .unwrap()
                .contains("R  my app/src/new name.txt\0my app/old name.txt\0")
        );

        assert_eq!(
            relative_status(
                "## main...origin/main [ahead 1]\0R  a/x\0a/y\0 M b/a/x\0?? a/ z\0",
                "a/"
            ),
            "## main...origin/main [ahead 1]\0R  x\0y\0??  z\0"
        );
    }

    #[test]
    fn commits_from_a_subfolder_hold_what_it_lists() {
        let (dir, sub) = nested_repo();
        let top = dir.path();
        let staged = || git_in(top, &["diff", "--cached", "--name-only", "--no-renames"]).unwrap();
        std::fs::write(top.join("README.md"), "top edited\n").unwrap();
        std::fs::write(sub.join("README.md"), "sub edited\n").unwrap();
        // Nothing staged: everything listed goes in, and nothing else.
        prepare_commit(&sub, false).unwrap();
        assert_eq!(staged(), "my app/README.md\n");
        // Something is staged: only that is committed.
        std::fs::write(sub.join("later.txt"), "x\n").unwrap();
        prepare_commit(&sub, false).unwrap();
        assert_eq!(staged(), "my app/README.md\n");
        // A staged file the list does not show stops the commit, also an amend.
        git_in(top, &["add", "README.md"]).unwrap();
        for amend in [false, true] {
            let e = prepare_commit(&sub, amend).unwrap_err();
            assert!(e.contains("README.md. Open"), "{e}");
        }
        prepare_commit(top, false).unwrap();
        git_in(top, &["commit", "-q", "-m", "both"]).unwrap();

        // A merge brings its files along; it must stay possible to commit it.
        git_in(top, &["switch", "-q", "-c", "side", "HEAD~1"]).unwrap();
        std::fs::write(top.join("side.txt"), "x\n").unwrap();
        git_in(top, &["add", "side.txt"]).unwrap();
        git_in(top, &["commit", "-q", "-m", "side"]).unwrap();
        git_in(top, &["merge", "-q", "--no-commit", "--no-ff", "main"]).unwrap();
        assert!(staged().contains("README.md"));
        prepare_commit(&sub, false).unwrap();

        // `.` also works where git has nothing to match yet.
        let empty = tempfile::tempdir().unwrap();
        git_in(empty.path(), &["init", "-q"]).unwrap();
        git_index_action(empty.path(), "stage-all", None).unwrap();
        std::fs::write(empty.path().join("a.txt"), "a\n").unwrap();
        git_index_action(empty.path(), "stage-all", None).unwrap();
        git_index_action(empty.path(), "unstage-all", None).unwrap();
        assert!(git_status_in(empty.path()).unwrap().ends_with("?? a.txt\0"));
    }

    #[test]
    fn push_sets_the_upstream_only_when_the_remote_is_clear() {
        let (dir, _) = nested_repo();
        let d = dir.path();
        assert!(push_args(d).unwrap_err().contains("No remote"));
        git_in(d, &["remote", "add", "fork", "https://example.com/f.git"]).unwrap();
        assert_eq!(push_args(d).unwrap(), ["push", "-u", "fork", "HEAD"]);
        git_in(d, &["remote", "add", "other", "https://example.com/o.git"]).unwrap();
        assert_eq!(push_args(d).unwrap(), ["push"]);
        git_in(d, &["remote", "add", "origin", "https://example.com/r.git"]).unwrap();
        assert_eq!(push_args(d).unwrap(), ["push", "-u", "origin", "HEAD"]);
    }

    #[test]
    fn an_overtaken_save_is_dropped() {
        let saves = Saves::default();
        let saved = Mutex::new(Vec::new());
        let save = |key: &str, ticket: u64| {
            let push = || {
                saved.lock().unwrap().push(ticket);
                Ok(())
            };
            saves.run(key, ticket, push).unwrap();
        };
        let (first, second, third) = (saves.ticket(), saves.ticket(), saves.ticket());
        save("a", second);
        save("a", first);
        save("b", first);
        save("a", third);
        assert_eq!(*saved.lock().unwrap(), [second, first, third]);
        // A failed save does not hide an older one.
        let ticket = saves.ticket();
        assert!(
            saves
                .run("c", saves.ticket(), || Err("full".into()))
                .is_err()
        );
        save("c", ticket);
        assert_eq!(saved.lock().unwrap().len(), 4);
    }

    #[test]
    fn output_is_immediate_when_quiet_and_joined_in_bursts() {
        let (queue, chunks) = mpsc::sync_channel::<Vec<u8>>(PTY_QUEUE);
        let (sent, batches) = mpsc::channel();
        let sender = std::thread::spawn(move || {
            send_paced(chunks, |batch| {
                let _ = sent.send((Instant::now(), batch));
            });
        });
        let wait = Duration::from_secs(5);
        // Quiet: no pause before the echo of a key press (the best of a few, on a busy machine).
        let mut fastest = wait;
        for _ in 0..5 {
            std::thread::sleep(PTY_PACE * 3);
            let typed = Instant::now();
            queue.send(b"k".to_vec()).unwrap();
            let (at, batch) = batches.recv_timeout(wait).unwrap();
            assert_eq!(batch, b"k");
            fastest = fastest.min(at - typed);
        }
        assert!(fastest < PTY_PACE / 2, "{fastest:?}");
        // Burst: few, bounded events that keep every byte in order.
        let total = 2_000_000;
        let bytes: Vec<u8> = (0..total).map(|i| (i % 251) as u8).collect();
        let start = Instant::now();
        for chunk in bytes.chunks(1000) {
            queue.send(chunk.to_vec()).unwrap();
        }
        drop(queue);
        sender.join().unwrap();
        let took = start.elapsed();
        let batches: Vec<Vec<u8>> = batches.try_iter().map(|(_, batch)| batch).collect();
        assert!(batches.iter().all(|b| b.len() < PTY_BATCH + 1000));
        let most = took.as_millis() / PTY_PACE.as_millis() + 2;
        assert!(
            batches.len() as u128 <= most,
            "{} in {took:?}",
            batches.len()
        );
        assert!(batches.concat() == bytes);

        let event = serde_json::to_value(PtyData {
            id: 7,
            data: vec![1, 255],
        })
        .unwrap();
        assert_eq!(event, serde_json::json!({"id": 7, "data": [1, 255]}));
    }

    fn open_test_terminal(
        state: &Workspace,
        id: u32,
        label: &str,
        script: &str,
    ) -> Box<dyn Read + Send> {
        let pair = portable_pty::native_pty_system()
            .openpty(PtySize::default())
            .unwrap();
        let mut command = CommandBuilder::new("/bin/sh");
        command.args(["-c", script]);
        let child = pair.slave.spawn_command(command).unwrap();
        let reader = pair.master.try_clone_reader().unwrap();
        let session = TerminalSession {
            input: spawn_writer(pair.master.take_writer().unwrap()),
            master: pair.master,
            child,
        };
        let window = label.to_owned();
        state
            .terminals
            .lock()
            .unwrap()
            .insert(id, Terminal { window, session });
        reader
    }

    #[test]
    fn terminal_input_is_queued_in_order_and_never_blocks() {
        let state = Workspace::default();
        // Reads nothing at first: a direct write of this paste would hang here.
        let script = "stty raw -echo; echo ready; sleep 1; head -c 600000 | cksum";
        let mut reader = open_test_terminal(&state, 1, "main", script);
        let mut ready = Vec::new();
        while !ready.ends_with(b"ready\n") {
            let mut byte = [0];
            assert_eq!(reader.read(&mut byte).unwrap(), 1);
            ready.push(byte[0]);
        }
        let paste: Vec<u8> = (0..600_000).map(|i| b'a' + (i / 7 % 26) as u8).collect();
        let start = Instant::now();
        for chunk in paste.chunks(100_000) {
            let terminals = state.terminals.lock().unwrap();
            terminals[&1].session.input.send(chunk.to_vec()).unwrap();
        }
        assert!(start.elapsed() < Duration::from_millis(500));
        let mut out = Vec::new();
        stream_output(reader, |data| out.extend(data));
        assert_eq!(await_exit(&state, 1), Some(0));
        assert!(state.terminals.lock().unwrap().is_empty());

        use std::io::Write;
        let mut sum = Command::new("cksum")
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .spawn()
            .unwrap();
        sum.stdin.take().unwrap().write_all(&paste).unwrap();
        let expected = sum.wait_with_output().unwrap().stdout;
        assert_eq!(
            String::from_utf8_lossy(&out).trim(),
            String::from_utf8_lossy(&expected).trim()
        );
    }

    #[test]
    fn closing_a_window_ends_only_its_terminals() {
        let state = Workspace::default();
        let outputs = [
            open_test_terminal(&state, 1, "main", "exec sleep 30"),
            open_test_terminal(&state, 2, "main", "trap '' HUP; exec yes"),
            open_test_terminal(&state, 3, "w2", "exec sleep 30"),
        ]
        .map(|reader| std::thread::spawn(|| stream_output(reader, |_| {})));
        let start = Instant::now();
        kill_terminals(&state, "main");
        let left: Vec<u32> = state.terminals.lock().unwrap().keys().copied().collect();
        assert_eq!(left, [3]);
        assert_eq!(await_exit(&state, 1), None);
        close_terminal(&state, 3).unwrap();
        close_terminal(&state, 3).unwrap();
        // The output of an ended terminal ends too, even in the middle of a flood.
        for output in outputs {
            output.join().unwrap();
        }
        assert!(start.elapsed() < Duration::from_secs(10));
    }

    #[test]
    fn rg_matches_survive_an_unreadable_file() {
        use std::os::unix::fs::PermissionsExt;
        let Some(rg) = tools::find_rg() else { return };
        let dir = tempfile::tempdir().unwrap();
        std::fs::write(dir.path().join("a.txt"), "needle\n").unwrap();
        let locked = dir.path().join("locked.txt");
        std::fs::write(&locked, "needle\n").unwrap();
        std::fs::set_permissions(&locked, std::fs::Permissions::from_mode(0o000)).unwrap();
        let pattern = search_pattern("needle", false).unwrap();
        let found = search_with_rg(&rg, dir.path(), &pattern, 50, &AtomicBool::new(false)).unwrap();
        assert_eq!(found.matches.len(), 1);
        assert!(!found.truncated);
    }

    #[test]
    fn pictures_are_read_by_type_and_only_inside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let base = dir.path().canonicalize().unwrap();
        for (name, mime) in [
            ("a.PNG", "png"),
            ("b.jpg", "jpeg"),
            ("c.svg", "svg+xml"),
            ("d.ico", "x-icon"),
        ] {
            std::fs::write(base.join(name), "abc").unwrap();
            assert_eq!(
                preview_image_in(&base, name).unwrap(),
                format!("data:image/{mime};base64,YWJj")
            );
        }
        std::fs::write(base.join("notes.txt"), "abc").unwrap();
        assert!(preview_image_in(&base, "notes.txt").is_err());
        assert!(preview_image_in(&base, "missing.png").is_err());
        assert!(preview_image_in(&base, "../a.png").is_err());
        let large = std::fs::File::create(base.join("large.png")).unwrap();
        large.set_len(25_000_001).unwrap();
        assert!(
            preview_image_in(&base, "large.png")
                .unwrap_err()
                .contains("25 MB")
        );
    }

    #[test]
    fn new_projects_are_git_repositories_with_a_readme() {
        let dir = tempfile::tempdir().unwrap();
        let parent = dir.path().to_string_lossy();
        let path = create_project_in(&parent, " My App ", true, true).unwrap();
        assert!(
            git_status_in(Path::new(&path))
                .unwrap()
                .contains("?? README.md\0")
        );
        assert!(create_project_in(&parent, "My App", false, false).is_err());
        assert!(create_project_in(&parent, "a/b", false, false).is_err());
    }
}
