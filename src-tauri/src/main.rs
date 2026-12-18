mod agy_cli;
mod chat;
mod claude_cli;
mod cli;
mod codex_cli;
mod fs_safe;
mod git_diff;
mod mcp;
mod providers;
mod runtime;
mod settings;
mod tools;
mod workspace;

use chat::{ChatConfig, ChatEvent, ChatManager, Conversation, ConversationSummary, EventSink};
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
        atomic::{AtomicBool, AtomicU32, Ordering},
    },
};
use tauri::{Emitter, Manager, State};
use tauri_plugin_dialog::DialogExt;

type Reply<T> = Result<T, String>;
struct TerminalSession {
    master: Box<dyn MasterPty + Send>,
    writer: Box<dyn Write + Send>,
    child: Box<dyn portable_pty::Child + Send + Sync>,
}
struct Terminal {
    window: String,
    session: TerminalSession,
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
}
impl Workspace {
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
    let mut terminals = state.terminals.lock().unwrap_or_else(|e| e.into_inner());
    let ids: Vec<u32> = terminals
        .iter()
        .filter(|(_, t)| t.window == label)
        .map(|(id, _)| *id)
        .collect();
    for id in ids {
        if let Some(mut t) = terminals.remove(&id) {
            let _ = t.session.child.kill();
            let _ = t.session.child.wait();
        }
    }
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
fn git_in(dir: &Path, args: &[&str]) -> Reply<String> {
    let out = Command::new("git")
        .arg("--literal-pathspecs")
        .current_dir(dir)
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
fn git(state: &Workspace, label: &str, args: &[&str]) -> Reply<String> {
    git_in(&root(state, label)?, args)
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
            "{text}\n\nCommit signing failed. Enter your SSH key passphrase in the dialog, or load the key once with `ssh-add --apple-use-keychain ~/.ssh/id_ed25519`."
        )
    } else {
        text
    }
}
/// Script that asks for SSH passphrases with a native macOS dialog (commit signing, ssh remotes).
fn askpass_script() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    let path =
        std::env::temp_dir().join(format!("levity-askpass-{}.sh", unsafe { libc::getuid() }));
    let script = "#!/bin/sh\nexec /usr/bin/osascript -e 'on run argv' -e 'display dialog (item 1 of argv) default answer \"\" with hidden answer with title \"Levity\" with icon note' -e 'text returned of result' -e 'end run' \"$1\"\n";
    std::fs::write(&path, script).ok()?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).ok()?;
    Some(path)
}
/// Ensures Homebrew/local bin directories are on PATH for macOS GUI launches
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
    let mut command = tokio::process::Command::new("git");
    command
        .arg("--literal-pathspecs")
        .current_dir(dir)
        .args(args)
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    if let Some(askpass) = askpass_script() {
        command
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", ":0");
    }
    // SAFETY: setsid is async-signal-safe; it detaches git from any controlling terminal.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(300), command.output())
        .await
        .map_err(|_| format!("git {} timed out after 5 minutes", args[0]))?
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}
async fn git_slow(state: &Workspace, label: &str, args: &[&str]) -> Reply<String> {
    git_slow_in(root(state, label)?, args).await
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
    let picked = canonical_dir(&path)?;
    set_window_root(
        &app,
        window.label(),
        &picked,
        keep_terminals.unwrap_or(false),
    );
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
    let label = next_label(
        app.webview_windows()
            .keys()
            .map(String::as_str)
            .chain(["main"]),
    );
    let mut config = app
        .config()
        .app
        .windows
        .first()
        .cloned()
        .ok_or("No window configuration")?;
    config.label = label.clone();
    config.create = true;
    config.title = window_title(picked.as_deref());
    if let Some(picked) = &picked {
        // Register the folder first so the new window's `workspace` call sees it on load.
        state.register_root(&label, picked, false);
    }
    let built =
        tauri::WebviewWindowBuilder::from_config(app, &config).and_then(|builder| builder.build());
    if let Err(e) = built {
        state
            .roots
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&label);
        return Err(e.to_string());
    }
    if let Some(picked) = &picked {
        watch_folder(app, &label, Some(picked));
    }
    Ok(label)
}
#[tauri::command]
async fn window_open(app: tauri::AppHandle, path: Option<String>) -> Reply<String> {
    // ⌘⇧N can reach both the menu accelerator and the page's shortcut; open one window.
    if path.is_none() {
        static LAST: Mutex<Option<std::time::Instant>> = Mutex::new(None);
        let mut last = LAST.lock().unwrap_or_else(|e| e.into_inner());
        if last.is_some_and(|t| t.elapsed() < std::time::Duration::from_millis(600)) {
            return Ok(String::new());
        }
        *last = Some(std::time::Instant::now());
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
fn create_project(parent: String, name: String, git_init: bool, readme: bool) -> Reply<String> {
    let name = name.trim();
    if name.is_empty() || name == "." || name == ".." || name.contains('/') || name.contains('\\') {
        return Err("Enter a valid folder name (no slashes)".into());
    }
    let parent_path = if parent.trim().is_empty() {
        let home = std::env::var_os("HOME").ok_or("Home directory unavailable")?;
        PathBuf::from(home).join("projects")
    } else {
        settings::expand_tilde(&parent)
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
        let out = Command::new("git")
            .arg("init")
            .current_dir(&target)
            .output()
            .map_err(|e| format!("Failed to run git init: {e}"))?;
        if !out.status.success() {
            return Err(git_error(&out));
        }
    }
    let canonical = canonical_dir(&target.to_string_lossy())?;
    Ok(canonical.to_string_lossy().into_owned())
}
#[tauri::command]
fn workspace_state_get(data: State<'_, AppData>, path: String) -> Option<serde_json::Value> {
    workspace::state_get(&data.0, &path)
}
#[tauri::command]
fn workspace_state_set(
    data: State<'_, AppData>,
    path: String,
    state: serde_json::Value,
) -> Reply<()> {
    workspace::state_set(&data.0, &path, &state)
}
#[tauri::command]
fn recent_folders(data: State<'_, AppData>) -> Vec<workspace::RecentFolder> {
    workspace::recents(&data.0)
}
#[tauri::command]
fn open_url(url: String) -> Reply<()> {
    workspace::open_url(&url)
}
#[tauri::command]
fn notify(title: String, body: String) -> Reply<()> {
    workspace::notify(&title, &body)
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
    let dir = safe_in(&base, &path)?;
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
                .strip_prefix(&base)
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
    safe_in(&base, &path)?;
    if Path::new(&path)
        .components()
        .any(|c| !matches!(c, std::path::Component::Normal(_)))
    {
        return Err("Invalid project path".into());
    }
    let object = format!("HEAD:./{path}");
    let size = git_in(&base, &["cat-file", "-s", &object])?;
    if size.trim().parse::<usize>().unwrap_or(usize::MAX) > 2_000_000 {
        return Err("Git base exceeds the editor limit".into());
    }
    git_in(&base, &["cat-file", "blob", &object])
}

#[tauri::command]
async fn preview_image(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<String> {
    use base64::Engine;
    let base = state.resolve_root(window.label(), project_path.as_deref())?;
    let path = safe_in(&base, &path)?;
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
        _ => return Err("Unsupported image".into()),
    };
    let meta = path.metadata().map_err(|e| e.to_string())?;
    if !meta.is_file() || meta.len() > 8_000_000 {
        return Err("Preview requires an image under 8 MB".into());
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
    let path = safe_in(&base, &path)?;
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
    fs_safe::write_workspace_file(
        &base,
        Path::new(&path),
        content.as_bytes(),
        expected_sha256.as_deref(),
    )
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

    let status = child.wait().ok()?;
    if status.success() || status.code() == Some(1) {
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
    let label = (window.label().to_owned(), definition_lookup.unwrap_or(false));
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
    let path = safe_in(&base, &path)?;
    Command::new("/usr/bin/open")
        .arg("-t")
        .arg(path)
        .spawn()
        .map_err(|e| e.to_string())?;
    Ok(())
}
#[tauri::command]
async fn git_status(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
        let out = Command::new("git")
            .env("GIT_OPTIONAL_LOCKS", "0")
            .arg("--literal-pathspecs")
            .current_dir(dir)
            .args(["status", "--porcelain=v1", "--branch", "-z", "-uall"])
            .output()
            .map_err(|e| e.to_string())?;
        if !out.status.success() {
            return Err(git_error(&out));
        }
        Ok(String::from_utf8_lossy(&out.stdout).into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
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
    tauri::async_runtime::spawn_blocking(move || git_diff::file_diff(&root, &path, staged))
        .await
        .map_err(|e| e.to_string())?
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
    tauri::async_runtime::spawn_blocking(move || {
        git_diff::apply_hunk(&root, &path, hunk_index, staged)
    })
    .await
    .map_err(|e| e.to_string())?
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
}
#[tauri::command]
async fn git_checkout(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    branch: String,
    create: Option<bool>,
    project_path: Option<String>,
) -> Reply<String> {
    let branch = branch.trim();
    if branch.is_empty() || branch.starts_with('-') {
        return Err("Invalid branch name".into());
    }
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    if create.unwrap_or(false) {
        git_in(&dir, &["switch", "-c", branch])
    } else {
        git_in(&dir, &["switch", branch])
    }
}
#[tauri::command]
async fn git_diff(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    staged: bool,
    project_path: Option<String>,
) -> Reply<String> {
    // Git also supports deleted files, so reject lexical escapes without requiring existence.
    if Path::new(&path).is_absolute()
        || Path::new(&path)
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Invalid relative path".into());
    }
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    let mut args = vec!["diff", "--no-color", "--no-ext-diff", "--no-textconv"];
    if staged {
        args.push("--cached");
    }
    if !path.is_empty() {
        args.extend(["--", &path]);
    }
    git_in(&dir, &args)
}
fn discard_path(dir: &Path, path: &str) -> Reply<String> {
    let rel = Path::new(path);
    if rel.is_absolute()
        || rel
            .components()
            .any(|c| matches!(c, std::path::Component::ParentDir))
    {
        return Err("Invalid relative path".into());
    }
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
        let file_name = rel.file_name().ok_or("Invalid file path")?;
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
        "stage-all" => git_in(&dir, &["add", "-A"]),
        "unstage-all" => {
            if git_in(&dir, &["rev-parse", "--verify", "HEAD"]).is_ok() {
                git_in(&dir, &["reset", "HEAD"])
            } else {
                git_in(&dir, &["rm", "--cached", "-r", "--", "."])
            }
        }
        "stage" | "unstage" => {
            let path = path.ok_or("Missing path")?;
            if Path::new(&path).is_absolute()
                || Path::new(&path)
                    .components()
                    .any(|c| matches!(c, std::path::Component::ParentDir))
            {
                return Err("Invalid relative path".into());
            }
            if action == "stage" {
                git_in(&dir, &["add", "--", &path])
            } else if git_in(&dir, &["rev-parse", "--verify", "HEAD"]).is_ok() {
                git_in(&dir, &["restore", "--staged", "--", &path])
            } else {
                git_in(&dir, &["rm", "--cached", "--", &path])
            }
        }
        "commit" | "amend" => {
            let message = message.ok_or("Missing commit message")?;
            if message.trim().is_empty() {
                return Err("Enter a commit message".into());
            }
            let is_amend = action == "amend";
            if !is_amend {
                // Like VS Code's smart commit: with nothing staged, commit every change.
                let nothing_staged = Command::new("git")
                    .args(["diff", "--cached", "--quiet"])
                    .current_dir(&dir)
                    .status()
                    .map(|s| s.success())
                    .unwrap_or(false);
                if nothing_staged {
                    git_in(&dir, &["add", "-A"])?;
                }
                git_slow_in(dir, &["commit", "-m", &message]).await
            } else {
                git_slow_in(dir, &["commit", "--amend", "-m", &message]).await
            }
        }
        "discard" => {
            let path = path.ok_or("Missing path")?;
            discard_path(&dir, &path)
        }
        "init" => git_in(&dir, &["init"]),
        "push" => {
            if git_in(
                &dir,
                &["rev-parse", "--abbrev-ref", "--symbolic-full-name", "@{u}"],
            )
            .is_ok()
            {
                git_slow_in(dir, &["push"]).await
            } else {
                let remotes =
                    parse_git_remotes(&git_in(&dir, &["remote", "-v"]).unwrap_or_default());
                if remotes.iter().any(|r| r.name == "origin") {
                    git_slow_in(dir, &["push", "-u", "origin", "HEAD"]).await
                } else if remotes.len() == 1 {
                    let remote = remotes[0].name.clone();
                    git_slow_in(dir, &["push", "-u", &remote, "HEAD"]).await
                } else if remotes.is_empty() {
                    Err(
                        "No remote repository configured. Use Publish repository to create one on GitHub or link a remote URL."
                            .into(),
                    )
                } else {
                    git_slow_in(dir, &["push"]).await
                }
            }
        }
        "pull" => git_slow_in(dir, &["pull", "--ff-only"]).await,
        _ => Err("Unsupported git action".into()),
    }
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
async fn git_remote_info(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<GitRemoteInfo> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    tauri::async_runtime::spawn_blocking(move || {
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
    .map_err(|e| e.to_string())?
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
    cmd.args(["auth", "status"])
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .kill_on_drop(true);
    let Ok(Ok(out)) = tokio::time::timeout(std::time::Duration::from_secs(10), cmd.output()).await
    else {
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
    let label = window.label();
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
    let dir = root(&state, label)?;
    if git(&state, label, &["rev-parse", "--git-dir"]).is_err() {
        git(&state, label, &["init"])?;
    }
    if git(&state, label, &["remote", "get-url", "origin"]).is_ok() {
        return Err(
            "Remote 'origin' already exists. Push directly or update it in Link remote URL.".into(),
        );
    }
    let has_commits = git(&state, label, &["rev-parse", "--verify", "HEAD"]).is_ok();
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
        .current_dir(&dir)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .env("PATH", augmented_path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .kill_on_drop(true);
    if let Some(askpass) = askpass_script() {
        command
            .env("SSH_ASKPASS", &askpass)
            .env("SSH_ASKPASS_REQUIRE", "force")
            .env("DISPLAY", ":0");
    }
    // SAFETY: setsid is async-signal-safe; it detaches gh/git from any controlling terminal.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let out = tokio::time::timeout(std::time::Duration::from_secs(120), command.output())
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
        .map(str::to_owned)
        .unwrap_or_else(|| {
            git(&state, label, &["remote", "get-url", "origin"])
                .unwrap_or_default()
                .trim()
                .to_owned()
        });
    Ok(url)
}
#[tauri::command]
async fn git_add_remote(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    url: String,
    name: Option<String>,
    push: Option<bool>,
) -> Reply<String> {
    let label = window.label();
    let remote_name = validate_remote_name(name.as_deref().unwrap_or("origin"))?;
    let remote_url = validate_remote_url(&url)?;
    if git(&state, label, &["rev-parse", "--git-dir"]).is_err() {
        git(&state, label, &["init"])?;
    }
    if git(&state, label, &["remote", "get-url", &remote_name]).is_ok() {
        git(
            &state,
            label,
            &["remote", "set-url", &remote_name, &remote_url],
        )?;
    } else {
        git(&state, label, &["remote", "add", &remote_name, &remote_url])?;
    }
    if push.unwrap_or(false) && git(&state, label, &["rev-parse", "--verify", "HEAD"]).is_ok() {
        git_slow(&state, label, &["push", "-u", &remote_name, "HEAD"]).await?;
    }
    Ok(remote_url)
}
fn scrub_agent_environment(command: &mut CommandBuilder) {
    // API keys, and the marker of a parent Claude Code session.
    for key in cli::scrubbed_variables() {
        command.env_remove(key);
    }
}

fn session_command(kind: Option<&str>, settings: &Settings) -> Reply<CommandBuilder> {
    match kind {
        None | Some("shell") => {
            let mut command =
                CommandBuilder::new(std::env::var("SHELL").unwrap_or("/bin/zsh".into()));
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
#[tauri::command]
fn terminal_open(
    window: tauri::WebviewWindow,
    app: tauri::AppHandle,
    state: State<'_, Workspace>,
    kind: Option<String>,
    cwd: Option<String>,
) -> Reply<u32> {
    let pair = portable_pty::native_pty_system()
        .openpty(PtySize {
            rows: 24,
            cols: 80,
            pixel_width: 0,
            pixel_height: 0,
        })
        .map_err(|e| e.to_string())?;
    let mut cmd = session_command(kind.as_deref(), &app.state::<ChatManager>().settings())?;
    let dir = match cwd.filter(|c| !c.trim().is_empty()) {
        Some(path) => canonical_dir(&path)?,
        None => root(&state, window.label())?,
    };
    cmd.cwd(dir);
    cmd.env("TERM", "xterm-256color");
    if let Some(bridge) = app.try_state::<Arc<mcp::McpBridge>>() {
        cmd.env("LEVITY_MCP_URL", bridge.url());
        cmd.env("LEVITY_MCP_TOKEN", bridge.token());
    }
    let child = pair.slave.spawn_command(cmd).map_err(|e| e.to_string())?;
    drop(pair.slave);
    let mut reader = pair.master.try_clone_reader().map_err(|e| e.to_string())?;
    let writer = pair.master.take_writer().map_err(|e| e.to_string())?;
    let id = state.next.fetch_add(1, Ordering::Relaxed);
    state.terminals.lock().map_err(|e| e.to_string())?.insert(
        id,
        Terminal {
            window: window.label().to_owned(),
            session: TerminalSession {
                master: pair.master,
                writer,
                child,
            },
        },
    );
    let target = window.label().to_owned();
    std::thread::spawn(move || {
        let mut buf = [0; 8192];
        loop {
            match reader.read(&mut buf) {
                Ok(0) | Err(_) => {
                    let status = {
                        let state = app.state::<Workspace>();
                        let mut terminals =
                            state.terminals.lock().unwrap_or_else(|e| e.into_inner());
                        terminals
                            .remove(&id)
                            .and_then(|mut terminal| terminal.session.child.wait().ok())
                            .map(|status| status.exit_code())
                    };
                    let _ = app.emit_to(
                        target.as_str(),
                        "pty-exit",
                        serde_json::json!({"id":id,"code":status}),
                    );
                    break;
                }
                Ok(n) => {
                    let _ = app.emit_to(
                        target.as_str(),
                        "pty-data",
                        serde_json::json!({"id":id,"data":buf[..n].to_vec()}),
                    );
                }
            }
        }
    });
    Ok(id)
}
#[tauri::command]
fn terminal_write(state: State<'_, Workspace>, id: u32, data: String) -> Reply<()> {
    let mut terminals = state.terminals.lock().map_err(|e| e.to_string())?;
    let term = &mut terminals.get_mut(&id).ok_or("Terminal closed")?.session;
    term.writer
        .write_all(data.as_bytes())
        .and_then(|_| term.writer.flush())
        .map_err(|e| e.to_string())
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
fn terminal_close(state: State<'_, Workspace>, id: u32) -> Reply<()> {
    if let Some(Terminal {
        session: mut term, ..
    }) = state
        .terminals
        .lock()
        .map_err(|e| e.to_string())?
        .remove(&id)
    {
        if term.child.try_wait().map_err(|e| e.to_string())?.is_none() {
            term.child.kill().map_err(|e| e.to_string())?;
        }
        let _ = term.child.wait();
    }
    Ok(())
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
    chat.settings()
}
#[tauri::command]
fn settings_set(chat: State<'_, ChatManager>, settings: Settings) -> Reply<()> {
    chat.set_settings(settings)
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
fn local_models(chat: State<'_, ChatManager>) -> Vec<runtime::LocalModel> {
    chat.local_models()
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
fn mcp_bridge_info(app: tauri::AppHandle) -> mcp::McpBridgeInfo {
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
    if let Some(bridge) = app.try_state::<Arc<mcp::McpBridge>>() {
        bridge.shutdown();
    }
    if let Some(chat) = app.try_state::<ChatManager>() {
        chat.close_all();
        chat.runtime().shutdown_now();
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
) -> Reply<()> {
    let folder = match cwd.filter(|c| !c.trim().is_empty()) {
        Some(path) => Some(canonical_dir(&path)?),
        None => workspace.root_of(window.label()),
    };
    chat.send(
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
fn chat_approve(
    chat: State<'_, ChatManager>,
    id: String,
    call_id: String,
    allow: bool,
) -> Reply<()> {
    chat.approve(&id, &call_id, allow)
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
    let folder = match cwd.filter(|c| !c.trim().is_empty()) {
        Some(path) => Some(canonical_dir(&path)?),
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
fn chat_history(chat: State<'_, ChatManager>) -> Vec<ConversationSummary> {
    chat.history()
}
#[tauri::command]
fn chat_load(chat: State<'_, ChatManager>, id: String) -> Reply<Conversation> {
    chat.load(&id)
}
#[tauri::command]
fn chat_delete(chat: State<'_, ChatManager>, id: String) -> Reply<()> {
    chat.delete(&id)
}
/// Adds File → New Window (Cmd+Shift+N) to the default menu.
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
        if let MenuItemKind::Submenu(sub) = entry
            && sub.text()? == "File"
        {
            sub.insert(&item, 0)?;
        }
    }
    app.set_menu(menu)?;
    Ok(())
}
fn main() {
    let initial = std::env::args()
        .nth(1)
        .and_then(|p| std::fs::canonicalize(p).ok())
        .filter(|p| p.is_dir());
    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .manage(Workspace {
            roots: Mutex::new(
                initial
                    .into_iter()
                    .map(|p| ("main".to_owned(), p))
                    .collect(),
            ),
            ..Default::default()
        })
        .setup(|app| {
            let data_dir = app.path().app_data_dir()?;
            let chat = ChatManager::new(&data_dir);
            app.manage(AppData(data_dir));
            if let Some(root) = app.state::<Workspace>().root_of("main") {
                set_window_root(app.handle(), "main", &root, false);
            }
            install_menu(app)?;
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
            Ok(())
        })
        .invoke_handler(tauri::generate_handler![
            settings_get,
            settings_set,
            models_list,
            cli_models,
            cli_usage,
            local_models,
            runtime_status,
            runtime_load,
            runtime_stop,
            mcp_bridge_info,
            chat_start,
            chat_send,
            chat_stop,
            chat_approve,
            chat_update,
            chat_close,
            chat_compact,
            chat_rewind,
            chat_history,
            chat_load,
            chat_delete,
            workspace,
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
            git_checkout,
            git_action,
            git_remote_info,
            gh_status,
            git_publish_github,
            git_add_remote,
            workspace_state_get,
            workspace_state_set,
            recent_folders,
            open_url,
            notify,
            terminal_open,
            terminal_write,
            terminal_resize,
            terminal_close
        ])
        .on_menu_event(|app, event| {
            if event.id().as_ref() == "new-window"
                && let Err(e) = open_window(app, None)
            {
                eprintln!("levity: {e}");
            }
        })
        .on_window_event(|window, event| {
            if matches!(event, tauri::WindowEvent::Destroyed) {
                let app = window.app_handle();
                let label = window.label();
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
                // Chat sessions are app-wide; the UI closes its own on window close.
                if !app.webview_windows().keys().any(|l| l != label) {
                    shutdown(app);
                }
            }
        })
        .build(tauri::generate_context!())
        .expect("cannot build Levity")
        .run(|app, event| {
            if let tauri::RunEvent::Exit = event {
                shutdown(app);
            }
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
        let git = |state: &Workspace, args: &[&str]| git(state, "main", args);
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
        let result = receive.recv_timeout(std::time::Duration::from_secs(5));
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
        assert_eq!(std::fs::read_to_string(d.join("new.txt")).unwrap(), "staged-new\n");

        // Commit base, then stage one edit and make a second unstaged edit (MM).
        git_in(d, &["commit", "-m", "init"]).unwrap();
        std::fs::write(d.join("new.txt"), "staged-v2\n").unwrap();
        git_in(d, &["add", "new.txt"]).unwrap();
        std::fs::write(d.join("new.txt"), "unstaged-v3\n").unwrap();
        let before = git_in(d, &["status", "--porcelain=v1"]).unwrap();
        assert!(before.contains("MM new.txt"), "{before:?}");

        discard_path(d, "new.txt").unwrap();
        assert_eq!(std::fs::read_to_string(d.join("new.txt")).unwrap(), "staged-v2\n");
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
            state.resolve_root("main", Some(ca.to_str().unwrap())).unwrap(),
            ca
        );
        assert_eq!(
            state.resolve_root("main", Some(cb.to_str().unwrap())).unwrap(),
            cb
        );
        assert!(state.resolve_root("main", Some(cc.to_str().unwrap())).is_err());

        state.close_root("main", &ca);
        assert!(state.resolve_root("main", Some(ca.to_str().unwrap())).is_err());
    }
}
