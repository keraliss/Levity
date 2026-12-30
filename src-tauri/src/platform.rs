//! Where the desktops differ: opening links and files, notifications, the passphrase dialog, and
//! the environment that programs started by Levity get.

use std::{
    ffi::{OsStr, OsString},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::OnceLock,
    time::Duration,
};

/// The shell to use when `SHELL` is not set.
pub const DEFAULT_SHELL: &str = if cfg!(target_os = "macos") {
    "/bin/zsh"
} else {
    "/bin/bash"
};

/// How to load a signing key once, for the hint after a failed signature.
pub const SSH_ADD: &str = if cfg!(target_os = "macos") {
    "ssh-add --apple-use-keychain ~/.ssh/id_ed25519"
} else {
    "ssh-add ~/.ssh/id_ed25519"
};

// ---------------------------------------------------------------------------------------------
// Environment of child processes

/// Set by the AppImage launcher and its GTK hook for Levity itself, or by `prepare`.
const APPIMAGE_ONLY: &[&str] = &[
    "APPDIR",
    "APPIMAGE",
    "ARGV0",
    "OWD",
    "GTK_THEME",
    "PYTHONDONTWRITEBYTECODE",
    "WEBKIT_DISABLE_DMABUF_RENDERER",
];

/// What must change in the environment so that a program runs as if it was not started from the
/// AppImage: `None` removes a variable. An AppImage points library, Python and GTK paths into
/// itself, which breaks git, Python and every other program of the system.
fn without_appimage(
    vars: impl IntoIterator<Item = (OsString, OsString)>,
    appdir: &Path,
) -> Vec<(OsString, Option<OsString>)> {
    let mut changes = Vec::new();
    for (name, value) in vars {
        if APPIMAGE_ONLY.iter().any(|n| name == OsStr::new(n)) {
            changes.push((name, None));
            continue;
        }
        let entries: Vec<PathBuf> = std::env::split_paths(&value).collect();
        if !entries.iter().any(|p| p.starts_with(appdir)) {
            continue;
        }
        let kept: Vec<PathBuf> = entries
            .into_iter()
            .filter(|p| !p.starts_with(appdir) && !p.as_os_str().is_empty())
            .collect();
        // The launcher adds /usr/share; alone it only hides the default, /usr/local/share too.
        let value = std::env::join_paths(&kept)
            .ok()
            .filter(|v| !v.is_empty() && (name != "XDG_DATA_DIRS" || v != "/usr/share"));
        changes.push((name, value));
    }
    changes
}

fn host_changes() -> &'static [(OsString, Option<OsString>)] {
    static CHANGES: OnceLock<Vec<(OsString, Option<OsString>)>> = OnceLock::new();
    CHANGES.get_or_init(|| match std::env::var_os("APPDIR") {
        Some(dir) if cfg!(target_os = "linux") && !dir.is_empty() => {
            let mut changes = without_appimage(std::env::vars_os(), Path::new(&dir));
            // `prepare` corrects PATH for Levity itself, and programs inherit that.
            changes.retain(|(name, _)| name != "PATH");
            changes
        }
        _ => Vec::new(),
    })
}

/// Gives a program the environment of the system instead of the AppImage's. Every program Levity
/// starts needs it; call it before setting variables of its own.
pub trait HostEnv {
    fn host_env(&mut self) -> &mut Self;
}
macro_rules! host_env {
    ($($command:ty),*) => {$(
        impl HostEnv for $command {
            fn host_env(&mut self) -> &mut Self {
                for (name, value) in host_changes() {
                    match value {
                        Some(value) => self.env(name, value),
                        None => self.env_remove(name),
                    };
                }
                self
            }
        }
    )*};
}
host_env!(Command, tokio::process::Command);
impl HostEnv for portable_pty::CommandBuilder {
    fn host_env(&mut self) -> &mut Self {
        for (name, value) in host_changes() {
            match value {
                Some(value) => self.env(name, value),
                None => self.env_remove(name),
            }
        }
        self
    }
}

const PATH_MARK: &str = "__LEVITY_PATH__";

/// `PATH` as the login shell sets it up. A desktop session often lacks what `.bashrc` adds (nvm,
/// npm, cargo), and without it the agent CLIs or their `node` are not found.
fn login_path(shell: &OsStr, path: &OsStr) -> Option<OsString> {
    use std::io::Read;
    use std::os::unix::process::CommandExt;
    let mut command = Command::new(shell);
    command
        .host_env()
        .env("PATH", path)
        .args(["-ilc", &format!("printf '\\n{PATH_MARK}%s\\n' \"$PATH\"")])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null());
    // SAFETY: setsid is async-signal-safe. Without a terminal an interactive shell cannot stop
    // itself waiting for one.
    unsafe {
        command.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let mut child = command.spawn().ok()?;
    let mut stdout = child.stdout.take()?;
    let (send, output) = std::sync::mpsc::channel();
    // A program left running by the shell's startup files can hold the pipe open, so stop at the
    // marked line instead of the end.
    std::thread::spawn(move || {
        let mut seen = Vec::new();
        let mut buf = [0; 4096];
        while let Ok(n @ 1..) = stdout.read(&mut buf) {
            seen.extend_from_slice(&buf[..n]);
            if let Some(path) = marked_path(&String::from_utf8_lossy(&seen)) {
                let _ = send.send(path);
                return;
            }
        }
    });
    let path = output.recv_timeout(Duration::from_secs(3)).ok();
    if path.is_none() {
        // Whatever a startup file is waiting for has to go too.
        crate::cli::signal_group(child.id(), libc::SIGKILL);
    }
    let _ = child.kill();
    let _ = child.wait();
    path.map(OsString::from)
}

fn marked_path(output: &str) -> Option<String> {
    let (_, rest) = output.rsplit_once(&format!("\n{PATH_MARK}"))?;
    let (path, _) = rest.split_once('\n')?;
    (!path.is_empty()).then(|| path.to_owned())
}

/// `first`, then what only `second` has.
fn merge_paths(first: &OsStr, second: &OsStr) -> OsString {
    let mut dirs: Vec<PathBuf> = Vec::new();
    for dir in std::env::split_paths(first).chain(std::env::split_paths(second)) {
        if !dir.as_os_str().is_empty() && !dirs.contains(&dir) {
            dirs.push(dir);
        }
    }
    std::env::join_paths(dirs).unwrap_or_else(|_| first.to_owned())
}

/// Prepares the process for the desktop. Call it first in `main`, before any thread exists.
pub fn prepare() {
    let mut path = std::env::var_os("PATH").unwrap_or_default();
    let appdir =
        std::env::var_os("APPDIR").filter(|dir| cfg!(target_os = "linux") && !dir.is_empty());
    if let Some(appdir) = appdir {
        let own = [(OsString::from("PATH"), path.clone())];
        for (_, value) in without_appimage(own, Path::new(&appdir)) {
            path = value.unwrap_or_else(|| "/usr/local/bin:/usr/bin:/bin".into());
        }
    }
    // Started from a terminal, the PATH is already the user's own. From the Dock or a launcher it
    // lacks Homebrew and the like, and agents would not find `gh` or `node`.
    if std::env::var_os("TERM").is_none() {
        let shell = std::env::var_os("SHELL").unwrap_or_else(|| DEFAULT_SHELL.into());
        if let Some(login) = login_path(&shell, &path) {
            path = merge_paths(&login, &path);
        }
    }
    // WebKitGTK's DMA-BUF renderer shows an empty window with NVIDIA's own driver.
    let nvidia = Path::new("/proc/driver/nvidia/version").exists()
        && std::env::var_os("WEBKIT_DISABLE_DMABUF_RENDERER").is_none();
    // SAFETY: no thread runs yet that could read the environment (the one of `login_path` only
    // reads from a pipe).
    unsafe {
        if !path.is_empty() {
            std::env::set_var("PATH", path);
        }
        if nvidia {
            std::env::set_var("WEBKIT_DISABLE_DMABUF_RENDERER", "1");
        }
    }
}

// ---------------------------------------------------------------------------------------------
// Desktop helpers

/// Starts a helper program without waiting for it.
fn launch(mut command: Command) -> Result<(), String> {
    let name = command.get_program().to_string_lossy().into_owned();
    let mut child = command
        .host_env()
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("Could not start {name}: {e}"))?;
    std::thread::spawn(move || {
        let _ = child.wait();
    });
    Ok(())
}

/// Opens a link in the default browser or mail program. The caller checks the link.
pub fn open_url(url: &str) -> Result<(), String> {
    let mut command = Command::new(if cfg!(target_os = "macos") {
        "/usr/bin/open"
    } else {
        "xdg-open"
    });
    command.arg(url);
    launch(command)
}

/// Opens a file in the default text editor, whatever its type.
pub fn open_text_file(path: &Path) -> Result<(), String> {
    if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/open");
        command.arg("-t").arg(path);
        return launch(command);
    }
    let editor = Command::new("xdg-mime")
        .host_env()
        .args(["query", "default", "text/plain"])
        .output()
        .ok()
        .map(|out| String::from_utf8_lossy(&out.stdout).trim().to_owned())
        .filter(|id| !id.is_empty());
    if let Some(editor) = editor {
        let mut command = Command::new("gtk-launch");
        command.arg(editor).arg(path);
        if launch(command).is_ok() {
            return Ok(());
        }
    }
    let mut command = Command::new("xdg-open");
    command.arg(path);
    launch(command)
}

/// An AppleScript string literal: backslashes and quotes escaped, line breaks flattened.
fn applescript_string(text: &str) -> String {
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

fn notification_script(title: &str, body: &str) -> String {
    format!(
        "display notification {} with title {}",
        applescript_string(body),
        applescript_string(title)
    )
}

/// Linux notification servers read the body as simple markup.
fn escape_markup(text: &str) -> String {
    text.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
}

/// Fire-and-forget system notification.
pub fn notify(title: &str, body: &str) -> Result<(), String> {
    let command = if cfg!(target_os = "macos") {
        let mut command = Command::new("/usr/bin/osascript");
        command.arg("-e").arg(notification_script(title, body));
        command
    } else {
        let mut command = Command::new("notify-send");
        command
            .args(["--app-name=Levity", "--"])
            .arg(title)
            .arg(escape_markup(body));
        command
    };
    launch(command)
}

const ASKPASS_MACOS: &str = "#!/bin/sh\nexec /usr/bin/osascript -e 'on run argv' -e 'display dialog (item 1 of argv) default answer \"\" with hidden answer with title \"Levity\" with icon note' -e 'text returned of result' -e 'end run' \"$1\"\n";
/// The first dialog program the desktop has: GNOME's, KDE's, or OpenSSH's own.
const ASKPASS_LINUX: &str = r#"#!/bin/sh
if command -v zenity >/dev/null 2>&1; then
  exec zenity --entry --hide-text --title=Levity --text="$1"
elif command -v kdialog >/dev/null 2>&1; then
  exec kdialog --title Levity --password "$1"
fi
for program in ssh-askpass /usr/lib/ssh/ssh-askpass /usr/libexec/openssh/ssh-askpass; do
  command -v "$program" >/dev/null 2>&1 && exec "$program" "$1"
done
echo "Levity needs zenity, kdialog or ssh-askpass to ask for a passphrase" >&2
exit 1
"#;

/// Script that asks for SSH passphrases with a native dialog (commit signing, ssh remotes).
pub fn askpass_script() -> Option<PathBuf> {
    use std::os::unix::fs::PermissionsExt;
    // The temp folder is private on macOS but shared between users on Linux, where somebody else
    // could own the file and read the passphrases.
    let (dir, script) = if cfg!(target_os = "macos") {
        (std::env::temp_dir(), ASKPASS_MACOS)
    } else {
        let cache = std::env::var_os("XDG_CACHE_HOME")
            .map(PathBuf::from)
            .filter(|p| p.is_absolute())
            .or_else(|| std::env::var_os("HOME").map(|home| Path::new(&home).join(".cache")))?;
        (cache.join("levity"), ASKPASS_LINUX)
    };
    std::fs::create_dir_all(&dir).ok()?;
    let path = dir.join(format!("levity-askpass-{}.sh", unsafe { libc::getuid() }));
    // Rewriting a script that another git is just starting would make that start fail.
    if std::fs::read_to_string(&path).is_ok_and(|current| current == script) {
        return Some(path);
    }
    std::fs::write(&path, script).ok()?;
    std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o700)).ok()?;
    Some(path)
}

/// Lets a git command that has no terminal ask for a passphrase with a dialog.
pub fn ask_with_dialog(command: &mut tokio::process::Command) {
    if let Some(askpass) = askpass_script() {
        command
            .env("SSH_ASKPASS", askpass)
            .env("SSH_ASKPASS_REQUIRE", "force");
        // OpenSSH wants a display set; on Linux the dialog needs the real one.
        if cfg!(target_os = "macos") {
            command.env("DISPLAY", ":0");
        }
    }
}

/// The system's name and version, for the agent's prompt.
pub fn os_description() -> &'static str {
    static OS: OnceLock<String> = OnceLock::new();
    OS.get_or_init(|| {
        let name = if cfg!(target_os = "macos") {
            Command::new("sw_vers")
                .arg("-productVersion")
                .output()
                .ok()
                .filter(|o| o.status.success())
                .map(|o| format!("macOS {}", String::from_utf8_lossy(&o.stdout).trim()))
        } else {
            std::fs::read_to_string("/etc/os-release")
                .ok()
                .and_then(|text| pretty_name(&text))
        };
        format!(
            "{} ({})",
            name.as_deref().unwrap_or(std::env::consts::OS),
            std::env::consts::ARCH
        )
    })
}

/// `PRETTY_NAME` of an os-release file, marked as Linux when the name does not say so.
fn pretty_name(os_release: &str) -> Option<String> {
    let name = os_release
        .lines()
        .find_map(|line| line.strip_prefix("PRETTY_NAME="))?
        .trim_matches(['"', '\'']);
    if name.is_empty() {
        None
    } else if name.contains("Linux") {
        Some(name.to_owned())
    } else {
        Some(format!("Linux, {name}"))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn changes(vars: &[(&str, &str)]) -> Vec<(String, Option<String>)> {
        let text = |s: OsString| s.into_string().unwrap();
        without_appimage(
            vars.iter().map(|(k, v)| (k.into(), v.into())),
            Path::new("/tmp/.mount_Levity"),
        )
        .into_iter()
        .map(|(k, v)| (text(k), v.map(text)))
        .collect()
    }

    #[test]
    fn programs_do_not_inherit_the_appimage() {
        assert_eq!(
            changes(&[
                ("HOME", "/home/me"),
                ("APPDIR", "/tmp/.mount_Levity"),
                ("PATH", "/tmp/.mount_Levity/usr/bin:/usr/bin:/bin"),
                ("LD_LIBRARY_PATH", "/tmp/.mount_Levity/usr/lib/:"),
                ("PYTHONHOME", "/tmp/.mount_Levity/usr/"),
                ("GDK_BACKEND", "wayland"),
                ("GTK_THEME", "Adwaita:light"),
                ("XDG_DATA_DIRS", "/tmp/.mount_Levity/usr/share:/usr/share:"),
                ("OTHER", "/usr/share:/tmp/.mount_LevityOther/x"),
            ]),
            [
                ("APPDIR".into(), None),
                ("PATH".into(), Some("/usr/bin:/bin".into())),
                ("LD_LIBRARY_PATH".into(), None),
                ("PYTHONHOME".into(), None),
                ("GTK_THEME".into(), None),
                ("XDG_DATA_DIRS".into(), None),
            ]
        );
    }

    #[test]
    fn the_login_shell_adds_its_path() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let shell = dir.path().join("shell");
        std::fs::write(
            &shell,
            "#!/bin/sh\nPATH=\"/opt/own/bin:$PATH\"\neval \"$2\"\n",
        )
        .unwrap();
        std::fs::set_permissions(&shell, std::fs::Permissions::from_mode(0o755)).unwrap();
        let short = OsStr::new("/usr/bin:/bin");
        let login = login_path(shell.as_os_str(), short).unwrap();
        assert_eq!(merge_paths(&login, short), "/opt/own/bin:/usr/bin:/bin");
    }

    #[test]
    fn the_login_path_is_read_past_other_output() {
        assert_eq!(
            marked_path("Welcome!\n\n__LEVITY_PATH__/a:/b\n"),
            Some("/a:/b".into())
        );
        assert_eq!(marked_path("\n__LEVITY_PATH__/a:/b"), None);
        assert_eq!(marked_path("\n__LEVITY_PATH__\n"), None);
        assert_eq!(
            merge_paths("/a:/b".as_ref(), "/b::/c".as_ref()),
            OsString::from("/a:/b:/c")
        );
        // A real shell, whose startup may print anything.
        let path = login_path("/bin/sh".as_ref(), "/usr/bin:/bin".as_ref()).unwrap();
        assert!(std::env::split_paths(&path).any(|p| p.ends_with("bin")));
    }

    #[test]
    fn os_names() {
        assert_eq!(
            pretty_name("NAME=x\nPRETTY_NAME=\"Ubuntu 24.04 LTS\"\n").as_deref(),
            Some("Linux, Ubuntu 24.04 LTS")
        );
        assert_eq!(
            pretty_name("PRETTY_NAME='Arch Linux'").as_deref(),
            Some("Arch Linux")
        );
        assert_eq!(pretty_name("NAME=x"), None);
        assert!(os_description().contains(std::env::consts::ARCH));
    }

    #[test]
    fn askpass_script_is_private_and_runnable() {
        use std::os::unix::fs::PermissionsExt;
        let path = askpass_script().unwrap();
        let mode = std::fs::metadata(&path).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o700);
        let checked = Command::new("/bin/sh").arg("-n").arg(&path).status();
        assert!(checked.unwrap().success());
    }

    #[test]
    fn notification_escaping() {
        assert_eq!(escape_markup("Vec<T> & more"), "Vec&lt;T&gt; &amp; more");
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
}
