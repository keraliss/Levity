//! Updates, only when the user wants them. Looking for a new version reads one small file from
//! the release page; nothing is downloaded or installed before the user says so.

use crate::{Reply, blocking};
use serde::Serialize;
use std::{
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tauri::{Emitter, State};
use tauri_plugin_updater::{Error, Update, UpdaterExt};

#[derive(Default)]
pub struct Updates {
    /// The version the user was shown, which is the only one that gets installed.
    found: Mutex<Option<Update>>,
    installing: AtomicBool,
}

#[derive(Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Found {
    version: String,
    current: String,
    notes: String,
    /// Why this copy of Levity cannot replace itself.
    blocked: Option<String>,
}

#[derive(Clone, Serialize)]
struct Progress {
    received: usize,
    total: Option<u64>,
}

/// Why the app at `exe` cannot be replaced. The updater swaps the whole folder it takes for the
/// app, which for a developer build would be the build folder.
fn blocked(exe: &Path, packaged: bool) -> Option<String> {
    let path = exe.to_string_lossy();
    if cfg!(target_os = "macos") {
        if !path.contains(".app/Contents/MacOS/") {
            return Some("This is a developer build, so it cannot update itself.".into());
        }
        // macOS runs a downloaded app from a read-only copy until it is moved.
        if path.contains("/AppTranslocation/") || path.starts_with("/Volumes/") {
            return Some(
                "Move Levity to the Applications folder and open it from there to update it."
                    .into(),
            );
        }
    } else if !packaged {
        return Some("This is a developer build, so it cannot update itself.".into());
    }
    None
}
fn blocked_here() -> Option<String> {
    match std::env::current_exe() {
        Ok(exe) => blocked(&exe, tauri::utils::platform::bundle_type().is_some()),
        Err(e) => Some(e.to_string()),
    }
}

fn explain(error: Error) -> String {
    match error {
        Error::ReleaseNotFound => {
            "The release page has no information about updates right now. Try again later.".into()
        }
        Error::Reqwest(e) if e.is_connect() || e.is_timeout() => {
            "The release page cannot be reached. Check your internet connection.".into()
        }
        Error::Minisign(_) | Error::SignedVersionMismatch { .. } | Error::MissingSignedVersion => {
            format!(
                "The download is not signed as this version of Levity, so nothing was installed. ({error})"
            )
        }
        error => error.to_string(),
    }
}

#[tauri::command]
pub async fn update_check(
    app: tauri::AppHandle,
    state: State<'_, Updates>,
) -> Reply<Option<Found>> {
    let updater = app
        .updater_builder()
        .timeout(Duration::from_secs(20))
        .build()
        .map_err(explain)?;
    let update = match updater.check().await {
        Ok(update) => update,
        // A new version that has no download for this computer.
        Err(Error::TargetsNotFound(_)) => None,
        Err(e) => return Err(explain(e)),
    };
    let found = update.as_ref().map(|update| Found {
        version: update.version.clone(),
        current: update.current_version.clone(),
        notes: update.body.clone().unwrap_or_default(),
        blocked: blocked_here(),
    });
    *state.found.lock().unwrap_or_else(|e| e.into_inner()) = update;
    Ok(found)
}

/// Downloads, checks and installs `version`, then starts the app again.
#[tauri::command]
pub async fn update_install(
    app: tauri::AppHandle,
    state: State<'_, Updates>,
    version: String,
) -> Reply<()> {
    if let Some(reason) = blocked_here() {
        return Err(reason);
    }
    let update = state
        .found
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .clone()
        .filter(|update| update.version == version)
        .ok_or("There is a newer version by now. Check for updates again.")?;
    if state.installing.swap(true, Ordering::SeqCst) {
        return Err("Levity is already updating.".into());
    }
    let result = install(&app, update).await;
    if result.is_ok() {
        // Ends the agents, terminals and models like quitting does.
        app.request_restart();
    } else {
        state.installing.store(false, Ordering::SeqCst);
    }
    result
}

async fn install(app: &tauri::AppHandle, update: Update) -> Reply<()> {
    let (mut received, mut told) = (0, 0);
    let bytes = update
        .download(
            |size, total| {
                received += size;
                // A message for every few kilobytes would only keep the window busy.
                if received - told > 250_000 || total == Some(received as u64) {
                    told = received;
                    let _ = app.emit("update-progress", Progress { received, total });
                }
            },
            || {},
        )
        .await
        .map_err(explain)?;
    // May wait for the user to enter the administrator password.
    blocking(move || update.install(bytes).map_err(explain)).await
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[cfg(target_os = "macos")]
    fn only_an_installed_app_is_replaced() {
        let blocked = |path: &str| blocked(Path::new(path), true);
        let inside = "Levity.app/Contents/MacOS/levity-desktop";
        assert_eq!(blocked(&format!("/Applications/{inside}")), None);
        assert_eq!(blocked(&format!("/Users/me/My Apps/{inside}")), None);
        assert!(blocked("/src/levity/target/debug/levity-desktop").is_some());
        for place in ["/Volumes/Levity", "/private/var/folders/x/AppTranslocation/1/d"] {
            assert!(
                blocked(&format!("{place}/{inside}"))
                    .unwrap()
                    .contains("Applications folder")
            );
        }
    }

    #[test]
    #[cfg(target_os = "linux")]
    fn only_a_packaged_app_is_replaced() {
        let exe = Path::new("/usr/bin/levity-desktop");
        assert_eq!(blocked(exe, true), None);
        assert!(blocked(exe, false).is_some());
    }

    #[test]
    fn the_config_checks_signature_and_version() {
        let config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).unwrap();
        let updater = &config["plugins"]["updater"];
        assert_eq!(updater["requireSignedVersion"], true);
        assert!(updater["pubkey"].as_str().unwrap().len() > 100);
        let endpoint = updater["endpoints"][0].as_str().unwrap();
        assert!(endpoint.starts_with("https://github.com/keraliss/Levity/releases/latest/"));
    }
}
