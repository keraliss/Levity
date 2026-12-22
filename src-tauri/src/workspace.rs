//! Per-folder UI state, recent folders, the folder watcher, and small OS helpers
//! (`open_url`, `notify`).

use crate::chat::{now_ms, write_atomic};
use ignore::gitignore::Gitignore;
use notify_debouncer_mini::{
    DebounceEventResult, Debouncer, new_debouncer,
    notify::{RecommendedWatcher, RecursiveMode},
};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use sha2::{Digest, Sha256};
use std::{
    collections::{BTreeSet, HashMap},
    path::{Component, Path, PathBuf},
    time::Duration,
};

pub const MAX_RECENTS: usize = 12;
pub const DEBOUNCE: Duration = Duration::from_millis(200);

// ---------------------------------------------------------------------------------------------
// Workspace state

/// The same folder always maps to the same file, however it was spelled.
fn canonical(path: &str) -> PathBuf {
    let path = crate::settings::expand_tilde(path);
    path.canonicalize().unwrap_or(path)
}

/// `<app_data>/workspaces/<first 16 hex chars of sha256(path)>.json`
pub fn state_path(app_data: &Path, folder: &str) -> PathBuf {
    let digest = Sha256::digest(canonical(folder).to_string_lossy().as_bytes());
    let hex: String = digest.iter().take(8).map(|b| format!("{b:02x}")).collect();
    app_data.join("workspaces").join(format!("{hex}.json"))
}

pub fn state_get(app_data: &Path, folder: &str) -> Option<Value> {
    let bytes = std::fs::read(state_path(app_data, folder)).ok()?;
    serde_json::from_slice(&bytes).ok()
}

pub fn state_set(app_data: &Path, folder: &str, state: &Value) -> Result<(), String> {
    let json = serde_json::to_vec_pretty(state).map_err(|e| e.to_string())?;
    write_atomic(&state_path(app_data, folder), &json)
}

// ---------------------------------------------------------------------------------------------
// Recent folders

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct RecentFolder {
    pub name: String,
    pub path: String,
    pub opened_at: u64,
}

fn recents_path(app_data: &Path) -> PathBuf {
    app_data.join("recent_folders.json")
}

pub fn recents(app_data: &Path) -> Vec<RecentFolder> {
    std::fs::read(recents_path(app_data))
        .ok()
        .and_then(|bytes| serde_json::from_slice::<Vec<RecentFolder>>(&bytes).ok())
        .unwrap_or_default()
}

/// Moves `folder` to the front of the list (newest first, at most 12).
pub fn add_recent(list: &mut Vec<RecentFolder>, folder: &Path, at: u64) {
    let path = folder.to_string_lossy().into_owned();
    list.retain(|r| r.path != path);
    list.insert(
        0,
        RecentFolder {
            name: folder
                .file_name()
                .map(|n| n.to_string_lossy().into_owned())
                .unwrap_or_else(|| path.clone()),
            path,
            opened_at: at,
        },
    );
    list.truncate(MAX_RECENTS);
}

pub fn remember(app_data: &Path, folder: &Path) -> Result<(), String> {
    let mut list = recents(app_data);
    add_recent(&mut list, folder, now_ms());
    let json = serde_json::to_vec_pretty(&list).map_err(|e| e.to_string())?;
    write_atomic(&recents_path(app_data), &json)
}

// ---------------------------------------------------------------------------------------------
// Folder watcher

/// Payload of the `fs-changed` event.
#[derive(Clone, Debug, Default, PartialEq, Serialize)]
pub struct FsChange {
    /// Changed paths relative to the folder (outside `.git/`), sorted.
    pub paths: Vec<String>,
    /// Something under `.git/` other than `objects` changed (index, HEAD, refs…).
    pub git: bool,
}

/// What a changed path (relative to the folder) means for the UI.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum PathKind {
    Ignored,
    Git,
    File,
}

pub fn classify(relative: &Path) -> PathKind {
    let parts: Vec<String> = relative
        .components()
        .filter_map(|c| match c {
            Component::Normal(p) => Some(p.to_string_lossy().into_owned()),
            _ => None,
        })
        .collect();
    if parts.is_empty() {
        return PathKind::Ignored;
    }
    if parts[0] == ".git" {
        return match parts.get(1).map(String::as_str) {
            Some("objects") | None => PathKind::Ignored,
            Some(_) => PathKind::Git,
        };
    }
    let ignored = parts
        .iter()
        .any(|p| p == "node_modules" || p == "target" || p.starts_with(".venv"));
    if ignored {
        PathKind::Ignored
    } else {
        PathKind::File
    }
}

/// Folders that build tools and test runners fill with output, in noisy bursts.
const BUILD_OUTPUT: [&str; 17] = [
    "dist",
    "build",
    "out",
    "coverage",
    "__pycache__",
    "DerivedData",
    ".next",
    ".nuxt",
    ".turbo",
    ".cache",
    ".parcel-cache",
    ".svelte-kit",
    ".gradle",
    ".dart_tool",
    ".pytest_cache",
    ".mypy_cache",
    ".ruff_cache",
];

/// Tells build output from real folders that happen to be called `build` or `dist`: only the
/// ones a `.gitignore` excludes count. Those files are only read when such a name shows up.
struct BuildOutput {
    /// The folder whose `.gitignore` files apply: the repository around the open folder.
    top: PathBuf,
}

/// `.gitignore` files read for one batch of events, by folder.
type Ignores = HashMap<PathBuf, Gitignore>;

impl BuildOutput {
    fn new(root: &Path) -> Self {
        let repo = root.ancestors().find(|dir| dir.join(".git").exists());
        BuildOutput {
            top: repo.unwrap_or(root).to_owned(),
        }
    }

    fn contains(&self, root: &Path, path: &Path, ignores: &mut Ignores) -> bool {
        let Ok(relative) = path.strip_prefix(root) else {
            return false;
        };
        let Some(depth) = relative.components().position(|c| {
            BUILD_OUTPUT
                .iter()
                .any(|name| c.as_os_str() == std::ffi::OsStr::new(name))
        }) else {
            return false;
        };
        let folder = root.join(relative.components().take(depth + 1).collect::<PathBuf>());
        // A file called `build` is not a folder of build output.
        if folder == path && folder.is_file() {
            return false;
        }
        // Git looks no further inside an ignored folder, so any ignored ancestor decides.
        let mut parents: Vec<&Path> = folder
            .ancestors()
            .take_while(|dir| *dir != self.top)
            .collect();
        parents.reverse();
        parents.iter().any(|dir| self.ignored(dir, ignores))
    }

    /// Whether the `.gitignore` files between the repository and `dir` exclude it; the nearest
    /// one with an opinion wins.
    fn ignored(&self, dir: &Path, ignores: &mut Ignores) -> bool {
        for parent in dir.ancestors().skip(1) {
            let rules = ignores
                .entry(parent.to_owned())
                .or_insert_with(|| Gitignore::new(parent.join(".gitignore")).0);
            let found = rules.matched(dir, true);
            if !found.is_none() {
                return found.is_ignore();
            }
            if parent == self.top {
                break;
            }
        }
        false
    }
}

/// Folds a batch of absolute paths into one event; `None` when nothing relevant changed.
pub fn summarize_changes<'a>(
    root: &Path,
    paths: impl IntoIterator<Item = &'a Path>,
) -> Option<FsChange> {
    let mut files = BTreeSet::new();
    let mut git = false;
    for path in paths {
        let Ok(relative) = path.strip_prefix(root) else {
            continue;
        };
        match classify(relative) {
            PathKind::Ignored => {}
            PathKind::Git => git = true,
            PathKind::File => {
                files.insert(relative.to_string_lossy().into_owned());
            }
        }
    }
    (git || !files.is_empty()).then(|| FsChange {
        paths: files.into_iter().collect(),
        git,
    })
}

/// A recursive watcher on the open folder; stops when dropped.
pub struct FolderWatcher {
    _debouncer: Debouncer<RecommendedWatcher>,
}

impl FolderWatcher {
    pub fn start(
        root: &Path,
        on_change: impl Fn(FsChange) + Send + 'static,
    ) -> Result<Self, String> {
        let root = root.canonicalize().map_err(|e| e.to_string())?;
        let base = root.clone();
        let output = BuildOutput::new(&root);
        let mut debouncer = new_debouncer(DEBOUNCE, move |result: DebounceEventResult| {
            let Ok(events) = result else { return };
            let mut ignores = Ignores::new();
            let paths = events
                .iter()
                .map(|e| e.path.as_path())
                .filter(|path| !output.contains(&base, path, &mut ignores));
            if let Some(change) = summarize_changes(&base, paths) {
                on_change(change);
            }
        })
        .map_err(|e| format!("Could not watch the folder: {e}"))?;
        debouncer
            .watcher()
            .watch(&root, RecursiveMode::Recursive)
            .map_err(|e| format!("Could not watch the folder: {e}"))?;
        Ok(FolderWatcher {
            _debouncer: debouncer,
        })
    }
}

// ---------------------------------------------------------------------------------------------
// Small OS helpers

/// `open_url` only hands web and mail links to the OS.
pub fn url_allowed(url: &str) -> bool {
    let lower = url.trim().to_ascii_lowercase();
    let scheme_ok = ["http://", "https://", "mailto:"]
        .iter()
        .any(|s| lower.starts_with(s) && lower.len() > s.len());
    scheme_ok && url.trim() == url && !url.chars().any(char::is_control)
}

pub fn open_url(url: &str) -> Result<(), String> {
    if !url_allowed(url) {
        return Err("Only http, https and mailto links can be opened".into());
    }
    let mut child = std::process::Command::new("/usr/bin/open")
        .arg(url)
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// An AppleScript string literal: backslashes and quotes escaped, line breaks flattened.
pub fn applescript_string(text: &str) -> String {
    let mut out = String::with_capacity(text.len() + 2);
    out.push('"');
    for c in text.chars() {
        match c {
            '\\' => out.push_str("\\\\"),
            '"' => out.push_str("\\\""),
            '\r' | '\n' | '\t' => out.push(' '),
            c if c.is_control() => {}
            c => out.push(c),
        }
    }
    out.push('"');
    out
}

pub fn notification_script(title: &str, body: &str) -> String {
    format!(
        "display notification {} with title {}",
        applescript_string(body),
        applescript_string(title)
    )
}

/// Fire-and-forget macOS notification.
pub fn notify(title: &str, body: &str) -> Result<(), String> {
    let mut child = std::process::Command::new("/usr/bin/osascript")
        .arg("-e")
        .arg(notification_script(title, body))
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn workspace_state_round_trips_per_folder() {
        let data = tempfile::tempdir().unwrap();
        let a = tempfile::tempdir().unwrap();
        let b = tempfile::tempdir().unwrap();
        let a_path = a.path().to_string_lossy().into_owned();
        assert_eq!(state_get(data.path(), &a_path), None);
        let state = json!({"tabs": [{"conversation": "c1"}], "active": 0});
        state_set(data.path(), &a_path, &state).unwrap();
        assert_eq!(state_get(data.path(), &a_path), Some(state));
        assert_eq!(state_get(data.path(), &b.path().to_string_lossy()), None);
        let file = state_path(data.path(), &a_path);
        let name = file.file_name().unwrap().to_string_lossy().into_owned();
        assert_eq!(name.len(), 16 + ".json".len());
        assert!(name[..16].chars().all(|c| c.is_ascii_hexdigit()));
        assert!(file.starts_with(data.path().join("workspaces")));
        // A different spelling of the same folder (symlinked /var on macOS) hits the same file.
        let canonical = a.path().canonicalize().unwrap();
        assert_eq!(state_path(data.path(), &canonical.to_string_lossy()), file);
    }

    #[test]
    fn recents_are_newest_first_unique_and_capped() {
        let mut list = Vec::new();
        for i in 0..15u64 {
            add_recent(&mut list, Path::new(&format!("/p/f{i}")), i);
        }
        assert_eq!(list.len(), MAX_RECENTS);
        assert_eq!(list[0].path, "/p/f14");
        assert_eq!(list[0].name, "f14");
        add_recent(&mut list, Path::new("/p/f10"), 99);
        assert_eq!(list[0].path, "/p/f10");
        assert_eq!(list[0].opened_at, 99);
        assert_eq!(list.iter().filter(|r| r.path == "/p/f10").count(), 1);
        let data = tempfile::tempdir().unwrap();
        remember(data.path(), Path::new("/x/one")).unwrap();
        remember(data.path(), Path::new("/x/two")).unwrap();
        let saved = recents(data.path());
        assert_eq!(saved[0].path, "/x/two");
        assert_eq!(
            serde_json::to_value(&saved[0]).unwrap()["openedAt"],
            saved[0].opened_at
        );
    }

    #[test]
    fn watcher_filter_and_git_flag() {
        assert_eq!(classify(Path::new("src/main.rs")), PathKind::File);
        assert_eq!(classify(Path::new(".gitignore")), PathKind::File);
        assert_eq!(classify(Path::new(".github/ci.yml")), PathKind::File);
        assert_eq!(
            classify(Path::new("node_modules/x/y.js")),
            PathKind::Ignored
        );
        assert_eq!(classify(Path::new("web/node_modules/a")), PathKind::Ignored);
        assert_eq!(classify(Path::new("target/debug/app")), PathKind::Ignored);
        assert_eq!(classify(Path::new(".venv/lib/x.py")), PathKind::Ignored);
        assert_eq!(classify(Path::new(".venv-3.12/bin/py")), PathKind::Ignored);
        assert_eq!(
            classify(Path::new(".git/objects/ab/cdef")),
            PathKind::Ignored
        );
        assert_eq!(classify(Path::new(".git")), PathKind::Ignored);
        assert_eq!(classify(Path::new(".git/index")), PathKind::Git);
        assert_eq!(classify(Path::new(".git/HEAD")), PathKind::Git);
        assert_eq!(classify(Path::new(".git/refs/heads/main")), PathKind::Git);
        assert_eq!(classify(Path::new("")), PathKind::Ignored);

        let root = Path::new("/r");
        let paths = [
            "/r/src/a.rs",
            "/r/src/a.rs",
            "/r/b.txt",
            "/r/.git/index",
            "/r/.git/objects/1/2",
            "/r/target/x",
            "/elsewhere/c",
        ]
        .map(Path::new);
        assert_eq!(
            summarize_changes(root, paths),
            Some(FsChange {
                paths: vec!["b.txt".into(), "src/a.rs".into()],
                git: true
            })
        );
        assert_eq!(
            summarize_changes(root, [Path::new("/r/.git/objects/x")]),
            None
        );
        assert_eq!(
            summarize_changes(root, [Path::new("/r/.git/HEAD")]),
            Some(FsChange {
                paths: vec![],
                git: true
            })
        );
        let json = serde_json::to_value(FsChange::default()).unwrap();
        assert_eq!(json, json!({"paths": [], "git": false}));
    }

    #[test]
    fn real_watcher_reports_relative_paths() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(dir.path().join("node_modules")).unwrap();
        std::fs::create_dir_all(dir.path().join(".git")).unwrap();
        std::fs::create_dir_all(dir.path().join("dist")).unwrap();
        std::fs::write(dir.path().join(".gitignore"), "/dist\n").unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let watcher = FolderWatcher::start(dir.path(), move |c| {
            let _ = tx.send(c);
        })
        .unwrap();
        // FSEvents may deliver events from just before the watch began; let it settle.
        std::thread::sleep(Duration::from_millis(300));
        while rx.try_recv().is_ok() {}
        std::fs::write(dir.path().join("node_modules/skip.js"), "x").unwrap();
        std::fs::write(dir.path().join("dist/skip.js"), "x").unwrap();
        std::fs::write(dir.path().join("hello.txt"), "hi").unwrap();
        std::fs::write(dir.path().join(".git/HEAD"), "ref").unwrap();
        let mut paths = BTreeSet::new();
        let mut git = false;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while !(git && paths.contains("hello.txt")) && std::time::Instant::now() < deadline {
            if let Ok(change) = rx.recv_timeout(Duration::from_millis(200)) {
                git |= change.git;
                paths.extend(change.paths);
            }
        }
        assert!(paths.contains("hello.txt"), "{paths:?}");
        assert!(git);
        assert!(!paths.iter().any(|p| p.contains("skip.js")), "{paths:?}");
        drop(watcher);
        // Stopped: later writes produce nothing.
        std::thread::sleep(Duration::from_millis(300));
        while rx.try_recv().is_ok() {}
        std::fs::write(dir.path().join("after.txt"), "x").unwrap();
        assert!(rx.recv_timeout(Duration::from_millis(800)).is_err());
    }

    #[test]
    fn url_allow_list() {
        for ok in [
            "https://example.com/a?b=c",
            "http://localhost:3000",
            "mailto:someone@example.com",
            "HTTPS://EXAMPLE.COM",
        ] {
            assert!(url_allowed(ok), "{ok}");
        }
        for bad in [
            "file:///etc/passwd",
            "javascript:alert(1)",
            "ftp://x",
            "/Applications/Calculator.app",
            "-a Calculator",
            "https://",
            " https://example.com",
            "https://example.com\n-a",
            "vscode://open",
        ] {
            assert!(!url_allowed(bad), "{bad}");
        }
        assert!(open_url("file:///etc/passwd").is_err());
    }

    #[test]
    fn notification_escaping() {
        assert_eq!(applescript_string("plain"), "\"plain\"");
        assert_eq!(
            applescript_string(r#"say "hi" \ bye"#),
            r#""say \"hi\" \\ bye""#
        );
        assert_eq!(applescript_string("a\nb\r\nc\u{7}"), "\"a b  c\"");
        assert_eq!(
            notification_script("Levity \"done\"", "It's 100% \\ ok"),
            r#"display notification "It's 100% \\ ok" with title "Levity \"done\"""#
        );
        // osascript itself reads the literal back unchanged.
        if Path::new("/usr/bin/osascript").exists() {
            let tricky = r#"a "quoted" \ back\slash ' & (do shell script "x")"#;
            let out = std::process::Command::new("/usr/bin/osascript")
                .arg("-e")
                .arg(format!("return {}", applescript_string(tricky)))
                .output()
                .unwrap();
            assert!(out.status.success(), "{out:?}");
            assert_eq!(String::from_utf8_lossy(&out.stdout).trim_end(), tricky);
        }
        // An attempt to break out of the string stays inside it.
        let script = notification_script("t", "\" & (do shell script \"touch /tmp/x\") & \"");
        assert_eq!(
            script,
            r#"display notification "\" & (do shell script \"touch /tmp/x\") & \"" with title "t""#
        );
    }

    #[test]
    fn only_ignored_build_folders_are_skipped() {
        let repo = tempfile::tempdir().unwrap();
        let root = repo.path().join("web");
        for dir in [
            ".git",
            "web/build",
            "web/pkg/dist",
            "web/src/build",
            "web/tmp",
        ] {
            std::fs::create_dir_all(repo.path().join(dir)).unwrap();
        }
        std::fs::write(repo.path().join(".gitignore"), "build/\ntmp/\n").unwrap();
        std::fs::write(root.join(".gitignore"), "dist\n!/src/build/\n").unwrap();
        std::fs::write(root.join("pkg/out"), "a file").unwrap();
        let output = BuildOutput::new(&root);
        assert_eq!(output.top, repo.path());
        let skipped = |p: &str| output.contains(&root, &root.join(p), &mut Ignores::new());
        assert!(skipped("build/app.js"));
        assert!(skipped("build"));
        assert!(skipped("pkg/dist/deep/a/b.js"));
        assert!(skipped("tmp/coverage/x"));
        // Kept by a nearer rule, not ignored at all, or not a build folder's name.
        assert!(!skipped("src/build/mod.rs"));
        assert!(!skipped("coverage/x"));
        assert!(!skipped("pkg/out"));
        assert!(!skipped("tmp/notes.txt"));
        assert!(!skipped("src/main.rs"));

        // Without a repository only the folder's own rules count.
        std::fs::remove_dir(repo.path().join(".git")).unwrap();
        let output = BuildOutput::new(&root);
        if output.top == root {
            assert!(!output.contains(&root, &root.join("build/app.js"), &mut Ignores::new()));
            assert!(output.contains(&root, &root.join("dist/app.js"), &mut Ignores::new()));
        }
    }
}
