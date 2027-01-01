//! Optional diagnostics for local macOS builds. Never log names, paths or user content.
use crate::{ChatManager, Workspace, runtime::physical_footprint, voice::Voice};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    os::unix::fs::OpenOptionsExt,
    path::Path,
    sync::Mutex,
    time::{Duration, Instant, SystemTime},
};
use tauri::{AppHandle, Manager};

static FOCUS_CHANGE: Mutex<Option<Instant>> = Mutex::new(None);

pub fn focus_changed() {
    *FOCUS_CHANGE.lock().unwrap() = Some(Instant::now());
}

// WebKit services are started by launchd. A parent PID walk would miss them.
// Resolve the private system symbol only in diagnostic builds and fail closed.
fn webkit(owner: i32, bytes: &mut BTreeMap<&str, u64>) -> Option<()> {
    let symbol = unsafe {
        libc::dlsym(
            libc::RTLD_DEFAULT,
            c"responsibility_get_pid_responsible_for_pid".as_ptr(),
        )
    };
    if symbol.is_null() {
        return None;
    }
    // The function accepts and returns a Darwin pid_t.
    let responsible: extern "C" fn(i32) -> i32 = unsafe { std::mem::transmute(symbol) };
    let mut pids = vec![0i32; 8192];
    // Both proc APIs take the output buffer's capacity in bytes.
    let n =
        unsafe { libc::proc_listallpids(pids.as_mut_ptr().cast(), size_of_val(&pids[..]) as i32) };
    if n <= 0 || n as usize >= pids.len() {
        return None;
    }
    for &pid in &pids[..n as usize] {
        if pid <= 0 || pid == owner || responsible(pid) != owner {
            continue;
        }
        let mut name = [0u8; 128];
        let len = unsafe { libc::proc_name(pid, name.as_mut_ptr().cast(), name.len() as u32) };
        if len <= 0 {
            continue;
        }
        let Some(service) = name.get(..len as usize)?.strip_prefix(b"com.apple.WebKit.") else {
            continue;
        };
        let key = match service {
            b"WebContent" => "webcontent",
            b"GPU" => "gpu",
            b"Networking" => "networking",
            _ => "other_webkit",
        };
        *bytes.entry(key).or_default() += physical_footprint(pid as u32)?;
    }
    bytes.contains_key("webcontent").then_some(())
}

fn append(dir: &Path, sample: &serde_json::Value) -> io::Result<()> {
    fs::create_dir_all(dir)?;
    let path = dir.join("memory.jsonl");
    if fs::metadata(&path).is_ok_and(|m| m.len() >= 4 * 1024 * 1024) {
        fs::rename(&path, dir.join("memory.previous.jsonl"))?;
    }
    let mut file = fs::OpenOptions::new()
        .create(true)
        .append(true)
        .mode(0o600)
        .open(path)?;
    writeln!(file, "{sample}")
}

pub fn start(app: AppHandle) {
    let Ok(dir) = app.path().app_log_dir() else {
        return;
    };
    let start = Instant::now();
    let pid = std::process::id() as i32;
    let session = uuid::Uuid::new_v4();
    tauri::async_runtime::spawn(async move {
        tokio::time::sleep(Duration::from_secs(10)).await;
        loop {
            let (handle, path) = (app.clone(), dir.clone());
            let result = tauri::async_runtime::spawn_blocking(move || {
                let row = sample(&handle, start, pid, session);
                append(&path, &row)
            })
            .await;
            if !matches!(result, Ok(Ok(()))) {
                eprintln!("Memory sampling stopped: {result:?}");
                return;
            }
            tokio::time::sleep(Duration::from_secs(60)).await;
        }
    });
}

fn sample(app: &AppHandle, start: Instant, pid: i32, session: uuid::Uuid) -> serde_json::Value {
    let mut bytes = BTreeMap::new();
    let native = physical_footprint(pid as u32);
    if let Some(size) = native {
        bytes.insert("native", size);
    }
    let complete = webkit(pid, &mut bytes).is_some() && native.is_some();
    let windows = app.webview_windows();
    let background =
        !windows.is_empty() && windows.values().all(|w| !w.is_focused().unwrap_or(true));
    let quiet = FOCUS_CHANGE
        .lock()
        .unwrap()
        .unwrap_or(start)
        .elapsed()
        .as_secs()
        >= 120;
    let counts = app.state::<ChatManager>().memory_counts();
    let voice = app.state::<Voice>().in_use();
    let workspace = app.state::<Workspace>();
    let terminals = workspace.terminals.try_lock().ok().map(|t| t.len());
    let now = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)
        .unwrap_or_default();
    json!({
        "time": now.as_secs(),
        "version": app.package_info().version.to_string(), "session": session.to_string(),
        "seconds": start.elapsed().as_secs(), "bytes": bytes,
        "total": complete.then(|| bytes.values().sum::<u64>()),
        "windows": windows.len(), "terminals": terminals,
        "chats": counts.map(|c| c.0), "busy": counts.map(|c| c.1), "voice": voice,
        "background": background,
        "idle": background && quiet && !voice && matches!(counts, Some((_, 0))),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_native_footprint() {
        assert!(physical_footprint(std::process::id()).unwrap() > 0);
    }

    #[test]
    fn rotates_log_and_keeps_previous_samples() {
        let dir = tempfile::tempdir().unwrap();
        let file = dir.path().join("memory.jsonl");
        fs::File::create(&file)
            .unwrap()
            .set_len(4 * 1024 * 1024)
            .unwrap();
        append(dir.path(), &json!(1)).unwrap();
        append(dir.path(), &json!(2)).unwrap();
        assert_eq!(fs::read_to_string(file).unwrap(), "1\n2\n");
        assert!(dir.path().join("memory.previous.jsonl").is_file());
    }
}
