//! Tools the local agent can call. Paths are relative to the working directory; absolute and
//! `~` paths are accepted too (security is intentionally relaxed for this personal tool).

use serde_json::{Value, json};
use std::path::{Path, PathBuf};
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub const MAX_OUTPUT: usize = 30_000;
const MAX_FETCH: usize = 50_000;
const MAX_ENTRIES: usize = 1000;

pub struct ToolContext {
    pub cwd: PathBuf,
    pub client: reqwest::Client,
}

pub struct ToolOutput {
    pub output: String,
    pub ok: bool,
}

impl ToolOutput {
    fn ok(output: impl Into<String>) -> Self {
        ToolOutput {
            output: output.into(),
            ok: true,
        }
    }
    fn err(output: impl Into<String>) -> Self {
        ToolOutput {
            output: output.into(),
            ok: false,
        }
    }
}

/// Tools that change files or run commands (gated by the `ask-writes` approval mode).
pub fn is_write(name: &str) -> bool {
    matches!(name, "write_file" | "edit_file" | "bash")
}

fn tool(name: &str, description: &str, properties: Value, required: &[&str]) -> Value {
    json!({
        "type": "function",
        "function": {
            "name": name,
            "description": description,
            "parameters": {"type": "object", "properties": properties, "required": required},
        }
    })
}

pub fn specs() -> Vec<Value> {
    vec![
        tool(
            "read_file",
            "Read a text file. Returns numbered lines (`line<TAB>text`). Reads the first 2000 lines by default; use offset/limit to page through long files. Always read a file before editing it.",
            json!({
                "path": {"type": "string", "description": "File path, relative to the working directory (absolute or ~ also allowed)"},
                "offset": {"type": "integer", "description": "1-based line number to start from (default 1)"},
                "limit": {"type": "integer", "description": "Maximum number of lines to return (default 2000)"}
            }),
            &["path"],
        ),
        tool(
            "write_file",
            "Create a new file or completely overwrite an existing one with the given content. Parent directories are created as needed. Prefer edit_file for changing part of an existing file.",
            json!({
                "path": {"type": "string", "description": "File path, relative to the working directory"},
                "content": {"type": "string", "description": "The full file content to write"}
            }),
            &["path", "content"],
        ),
        tool(
            "edit_file",
            "Replace an exact string in a file. old_string must match the file exactly (including whitespace and indentation) and must be unique unless replace_all is true; include surrounding lines to make it unique. Fails if old_string is not found.",
            json!({
                "path": {"type": "string", "description": "File path, relative to the working directory"},
                "old_string": {"type": "string", "description": "Exact text to find"},
                "new_string": {"type": "string", "description": "Replacement text"},
                "replace_all": {"type": "boolean", "description": "Replace every occurrence (default false)"}
            }),
            &["path", "old_string", "new_string"],
        ),
        tool(
            "list_dir",
            "List the entries of a directory (directories end with /). Respects .gitignore.",
            json!({
                "path": {"type": "string", "description": "Directory path (default: the working directory)"}
            }),
            &[],
        ),
        tool(
            "glob",
            "Find files by glob pattern relative to the working directory, e.g. `src/**/*.rs` or `**/package.json`. Respects .gitignore.",
            json!({
                "pattern": {"type": "string", "description": "Glob pattern"}
            }),
            &["pattern"],
        ),
        tool(
            "grep",
            "Search file contents with a regular expression (ripgrep syntax). Returns matching lines as path:line:text. Respects .gitignore.",
            json!({
                "pattern": {"type": "string", "description": "Regular expression to search for"},
                "path": {"type": "string", "description": "File or directory to search (default: the working directory)"},
                "glob": {"type": "string", "description": "Only search files matching this glob, e.g. `*.ts`"}
            }),
            &["pattern"],
        ),
        tool(
            "bash",
            "Run a shell command in the working directory and return stdout, stderr and the exit code. Use it to build, run tests, inspect git, etc. Commands are non-interactive (no stdin). Default timeout 120 s, max 600 s. Long output is truncated.",
            json!({
                "command": {"type": "string", "description": "The shell command to run"},
                "timeout": {"type": "integer", "description": "Timeout in seconds (default 120, max 600)"}
            }),
            &["command"],
        ),
        tool(
            "fetch_url",
            "HTTP GET a URL and return its body as text (HTML is reduced to text). Truncated to 50 KB.",
            json!({
                "url": {"type": "string", "description": "The http(s) URL to fetch"}
            }),
            &["url"],
        ),
    ]
}

/// Keep the head and tail of long output.
pub fn truncate(text: &str, max: usize) -> String {
    if text.len() <= max {
        return text.to_owned();
    }
    let mut head = max / 2;
    while !text.is_char_boundary(head) {
        head -= 1;
    }
    let mut tail = text.len() - max / 2;
    while !text.is_char_boundary(tail) {
        tail += 1;
    }
    format!(
        "{}\n\n… [{} bytes truncated] …\n\n{}",
        &text[..head],
        tail - head,
        &text[tail..]
    )
}

pub fn resolve(cwd: &Path, path: &str) -> PathBuf {
    let path = path.trim();
    if (path == "~" || path.starts_with("~/"))
        && let Some(home) = std::env::var_os("HOME")
    {
        return PathBuf::from(home).join(path.strip_prefix("~/").unwrap_or(""));
    }
    if path.is_empty() {
        return cwd.to_owned();
    }
    cwd.join(path)
}

fn display(cwd: &Path, path: &str) -> String {
    let p = Path::new(path);
    p.strip_prefix(cwd)
        .map(|r| r.to_string_lossy().into_owned())
        .unwrap_or_else(|_| path.to_owned())
}

fn str_arg<'a>(args: &'a Value, key: &str) -> Option<&'a str> {
    args.get(key).and_then(Value::as_str)
}

fn int_arg(args: &Value, key: &str) -> Option<u64> {
    let v = args.get(key)?;
    v.as_u64()
        .or_else(|| v.as_f64().filter(|f| *f >= 0.0).map(|f| f as u64))
        .or_else(|| v.as_str().and_then(|s| s.trim().parse().ok()))
}

fn bool_arg(args: &Value, key: &str) -> bool {
    match args.get(key) {
        Some(Value::Bool(b)) => *b,
        Some(Value::String(s)) => s.eq_ignore_ascii_case("true"),
        _ => false,
    }
}

fn first_line(text: &str, max: usize) -> String {
    let line = text.lines().next().unwrap_or("").trim();
    let mut out: String = line.chars().take(max).collect();
    if out.len() < line.len() || text.trim().lines().count() > 1 {
        out.push('…');
    }
    out
}

/// One-line, human-readable label for a tool call.
pub fn summary(name: &str, args: &Value, cwd: &Path) -> String {
    let path = |key| display(cwd, str_arg(args, key).unwrap_or(""));
    match name {
        "read_file" => format!("Read {}", path("path")),
        "write_file" => format!("Write {}", path("path")),
        "edit_file" => format!("Edit {}", path("path")),
        "list_dir" => {
            let p = path("path");
            format!("List {}", if p.is_empty() { "." } else { &p })
        }
        "glob" => format!("Glob {}", str_arg(args, "pattern").unwrap_or("")),
        "grep" => {
            let mut s = format!("Grep {}", str_arg(args, "pattern").unwrap_or(""));
            if let Some(p) = str_arg(args, "path").filter(|p| !p.is_empty()) {
                s.push_str(&format!(" in {}", display(cwd, p)));
            }
            s
        }
        "bash" => format!(
            "$ {}",
            first_line(str_arg(args, "command").unwrap_or(""), 80)
        ),
        "fetch_url" => format!("Fetch {}", str_arg(args, "url").unwrap_or("")),
        other => other.to_owned(),
    }
}

pub async fn execute(name: &str, args: &Value, ctx: &ToolContext) -> ToolOutput {
    if let Value::String(raw) = args {
        return ToolOutput::err(format!(
            "Invalid tool arguments (expected a JSON object): {}",
            truncate(raw, 2000)
        ));
    }
    let result = match name {
        "read_file" => read_file(args, ctx).map(ToolOutput::ok),
        "write_file" => write_file(args, ctx).map(ToolOutput::ok),
        "edit_file" => edit_file(args, ctx).map(ToolOutput::ok),
        "list_dir" => list_dir(args, ctx).map(ToolOutput::ok),
        "glob" => glob(args, ctx).map(ToolOutput::ok),
        "grep" => grep(args, ctx).await,
        "bash" => bash(args, ctx).await,
        "fetch_url" => fetch_url(args, ctx).await,
        other => Err(format!(
            "Unknown tool `{other}`. Available tools: read_file, write_file, edit_file, list_dir, glob, grep, bash, fetch_url"
        )),
    };
    match result {
        Ok(mut out) => {
            out.output = truncate(&out.output, MAX_OUTPUT);
            out
        }
        Err(e) => ToolOutput::err(truncate(&e, MAX_OUTPUT)),
    }
}

fn required<'a>(args: &'a Value, key: &str) -> Result<&'a str, String> {
    str_arg(args, key).ok_or_else(|| format!("Missing required argument `{key}`"))
}

fn read_file(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let given = required(args, "path")?;
    let path = resolve(&ctx.cwd, given);
    if path.is_dir() {
        return Err(format!("{given} is a directory; use list_dir"));
    }
    let bytes = std::fs::read(&path).map_err(|e| format!("Cannot read {given}: {e}"))?;
    if bytes.iter().take(8000).any(|&b| b == 0) {
        return Err(format!("{given} looks like a binary file"));
    }
    let text = String::from_utf8_lossy(&bytes);
    let offset = int_arg(args, "offset").unwrap_or(1).max(1) as usize;
    let limit = int_arg(args, "limit").unwrap_or(2000).max(1) as usize;
    let total = text.lines().count();
    if total == 0 {
        return Ok(format!("({given} is empty)"));
    }
    if offset > total {
        return Err(format!("offset {offset} is past the end ({total} lines)"));
    }
    let mut out = String::new();
    let mut last = offset;
    for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
        last = i + 1;
        let line: String = if line.chars().count() > 2000 {
            line.chars().take(2000).collect::<String>() + "…"
        } else {
            line.to_owned()
        };
        out.push_str(&format!("{:>6}\t{line}\n", i + 1));
    }
    if last < total {
        out.push_str(&format!(
            "\n(Showing lines {offset}-{last} of {total}. Use offset={} to read more.)",
            last + 1
        ));
    }
    Ok(out)
}

fn write_file(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let given = required(args, "path")?;
    let content = required(args, "content")?;
    let path = resolve(&ctx.cwd, given);
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|e| format!("Cannot create directory: {e}"))?;
    }
    let existed = path.exists();
    std::fs::write(&path, content).map_err(|e| format!("Cannot write {given}: {e}"))?;
    Ok(format!(
        "{} {given} ({} lines, {} bytes)",
        if existed { "Overwrote" } else { "Created" },
        content.lines().count(),
        content.len()
    ))
}

/// Exact-string replacement; returns the new content and the number of replacements.
pub fn apply_edit(
    content: &str,
    old: &str,
    new: &str,
    replace_all: bool,
) -> Result<(String, usize), String> {
    if old.is_empty() {
        return Err("old_string must not be empty (use write_file to create a file)".into());
    }
    if old == new {
        return Err("old_string and new_string are identical".into());
    }
    let count = content.matches(old).count();
    match count {
        0 => Err("old_string was not found in the file. Read the file and copy the text exactly, including whitespace.".into()),
        1 => Ok((content.replacen(old, new, 1), 1)),
        n if replace_all => Ok((content.replace(old, new), n)),
        n => Err(format!(
            "old_string appears {n} times in the file. Include more surrounding context to make it unique, or set replace_all to true."
        )),
    }
}

fn edit_file(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let given = required(args, "path")?;
    let old = required(args, "old_string")?;
    let new = required(args, "new_string")?;
    let path = resolve(&ctx.cwd, given);
    let content =
        std::fs::read_to_string(&path).map_err(|e| format!("Cannot read {given}: {e}"))?;
    let (updated, n) = apply_edit(&content, old, new, bool_arg(args, "replace_all"))?;
    std::fs::write(&path, updated).map_err(|e| format!("Cannot write {given}: {e}"))?;
    Ok(format!(
        "Edited {given} ({n} replacement{})",
        if n == 1 { "" } else { "s" }
    ))
}

fn walker(dir: &Path, depth: Option<usize>) -> ignore::Walk {
    ignore::WalkBuilder::new(dir)
        .max_depth(depth)
        .hidden(false)
        .require_git(false)
        .filter_entry(|e| e.file_name() != ".git")
        .build()
}

fn list_dir(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let given = str_arg(args, "path").unwrap_or("");
    let dir = resolve(&ctx.cwd, given);
    if !dir.is_dir() {
        return Err(format!("{} is not a directory", dir.display()));
    }
    let mut entries: Vec<String> = walker(&dir, Some(1))
        .skip(1)
        .flatten()
        .map(|e| {
            let mut name = e.file_name().to_string_lossy().into_owned();
            if e.file_type().is_some_and(|t| t.is_dir()) {
                name.push('/');
            }
            name
        })
        .collect();
    entries.sort_by_key(|n| (!n.ends_with('/'), n.to_lowercase()));
    if entries.is_empty() {
        return Ok("(empty directory)".into());
    }
    let total = entries.len();
    entries.truncate(MAX_ENTRIES);
    let mut out = entries.join("\n");
    if total > MAX_ENTRIES {
        out.push_str(&format!("\n… ({} more entries)", total - MAX_ENTRIES));
    }
    Ok(out)
}

fn glob(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let pattern = required(args, "pattern")?.trim();
    let (base, pattern) = if Path::new(pattern).is_absolute() || pattern.starts_with('~') {
        // Split an absolute pattern into its literal directory prefix and the glob part.
        let full = resolve(&ctx.cwd, pattern);
        let mut base = PathBuf::new();
        let mut rest = Vec::new();
        for c in full.components() {
            let s = c.as_os_str().to_string_lossy();
            if rest.is_empty() && !s.contains(['*', '?', '[', '{']) {
                base.push(c);
            } else {
                rest.push(s.into_owned());
            }
        }
        (base, rest.join("/"))
    } else {
        (ctx.cwd.clone(), pattern.trim_start_matches("./").to_owned())
    };
    let matcher = globset::GlobBuilder::new(&pattern)
        .literal_separator(true)
        .build()
        .map_err(|e| format!("Invalid glob: {e}"))?
        .compile_matcher();
    let mut hits = Vec::new();
    for entry in walker(&base, None).flatten() {
        if !entry.file_type().is_some_and(|t| t.is_file()) {
            continue;
        }
        if let Ok(rel) = entry.path().strip_prefix(&base)
            && matcher.is_match(rel)
        {
            hits.push(if base == ctx.cwd {
                rel.to_string_lossy().into_owned()
            } else {
                entry.path().to_string_lossy().into_owned()
            });
        }
    }
    hits.sort();
    if hits.is_empty() {
        return Ok("No files matched".into());
    }
    let total = hits.len();
    hits.truncate(MAX_ENTRIES);
    let mut out = hits.join("\n");
    if total > MAX_ENTRIES {
        out.push_str(&format!("\n… ({} more files)", total - MAX_ENTRIES));
    }
    Ok(out)
}

pub fn find_rg() -> Option<PathBuf> {
    let mut candidates = vec![
        PathBuf::from("/opt/homebrew/bin/rg"),
        PathBuf::from("/usr/local/bin/rg"),
    ];
    if let Some(path) = std::env::var_os("PATH") {
        candidates.extend(std::env::split_paths(&path).map(|p| p.join("rg")));
    }
    candidates.into_iter().find(|p| p.is_file())
}

async fn grep(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let pattern = required(args, "pattern")?;
    let target = str_arg(args, "path").filter(|p| !p.trim().is_empty());
    let target = target.map_or_else(|| PathBuf::from("."), |p| resolve(&ctx.cwd, p));
    let filter = str_arg(args, "glob").filter(|g| !g.trim().is_empty());
    let mut command = if let Some(rg) = find_rg() {
        let mut c = tokio::process::Command::new(rg);
        c.args([
            "-n",
            "--no-heading",
            "--color=never",
            "--max-columns=500",
            "--max-columns-preview",
        ]);
        if let Some(g) = filter {
            c.arg("--glob").arg(g);
        }
        c.arg("-e").arg(pattern).arg("--").arg(&target);
        c
    } else {
        let mut c = tokio::process::Command::new("grep");
        c.args(["-rnEI", "--exclude-dir=.git", "--exclude-dir=node_modules"]);
        if let Some(g) = filter {
            c.arg(format!("--include={g}"));
        }
        c.arg("-e").arg(pattern).arg("--").arg(&target);
        c
    };
    let output = command
        .current_dir(&ctx.cwd)
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true)
        .output()
        .await
        .map_err(|e| format!("Cannot run search: {e}"))?;
    let stdout = String::from_utf8_lossy(&output.stdout);
    match output.status.code() {
        Some(0) => Ok(ToolOutput::ok(
            stdout
                .lines()
                .map(|l| l.strip_prefix("./").unwrap_or(l))
                .collect::<Vec<_>>()
                .join("\n"),
        )),
        Some(1) => Ok(ToolOutput::ok("No matches")),
        _ => Err(format!(
            "Search failed: {}",
            String::from_utf8_lossy(&output.stderr).trim()
        )),
    }
}

/// Kills the whole process group of a spawned shell when dropped (cancel, timeout or done).
struct GroupKill(Option<u32>);

impl Drop for GroupKill {
    fn drop(&mut self) {
        if let Some(pid) = self.0
            && pid > 0
        {
            // SAFETY: plain syscall; a negative pid targets the process group we created.
            unsafe {
                libc::kill(-(pid as i32), libc::SIGKILL);
            }
        }
    }
}

fn spawn_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    pipe: Option<R>,
) -> tokio::task::JoinHandle<Vec<u8>> {
    tokio::spawn(async move {
        let mut buf = Vec::new();
        if let Some(mut pipe) = pipe {
            let _ = pipe.read_to_end(&mut buf).await;
        }
        buf
    })
}

async fn bash(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let script = required(args, "command")?;
    let secs = int_arg(args, "timeout").unwrap_or(120).clamp(1, 600);
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| "/bin/zsh".into());
    let mut command = tokio::process::Command::new(shell);
    command
        .arg("-lc")
        .arg(script)
        .current_dir(&ctx.cwd)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .env("TERM", "dumb")
        .env("NO_COLOR", "1")
        .env("GIT_PAGER", "cat")
        .env("PAGER", "cat")
        .kill_on_drop(true)
        .process_group(0);
    levity::agents::env::scrub(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start shell: {e}"))?;
    let mut group = GroupKill(child.id());
    let stdout = spawn_reader(child.stdout.take());
    let stderr = spawn_reader(child.stderr.take());
    let status = tokio::time::timeout(Duration::from_secs(secs), child.wait()).await;
    let timed_out = status.is_err();
    if !timed_out {
        group.0 = None; // shell exited; leave any intentionally backgrounded jobs alone
    }
    drop(group);
    let collect = |h: tokio::task::JoinHandle<Vec<u8>>| async move {
        tokio::time::timeout(Duration::from_secs(2), h)
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default()
    };
    let out = collect(stdout).await;
    let err = collect(stderr).await;
    let mut text = String::from_utf8_lossy(&out).into_owned();
    let err = String::from_utf8_lossy(&err);
    if !err.trim().is_empty() {
        if !text.is_empty() && !text.ends_with('\n') {
            text.push('\n');
        }
        text.push_str("[stderr]\n");
        text.push_str(&err);
    }
    let text = truncate(text.trim_end(), MAX_OUTPUT);
    let (footer, ok) = match status {
        Err(_) => (format!("[timed out after {secs} s; process killed]"), false),
        Ok(Ok(s)) => match s.code() {
            Some(0) => ("[exit code 0]".to_owned(), true),
            Some(code) => (format!("[exit code {code}]"), false),
            None => ("[terminated by signal]".to_owned(), false),
        },
        Ok(Err(e)) => (format!("[wait failed: {e}]"), false),
    };
    let output = if text.is_empty() {
        footer
    } else {
        format!("{text}\n{footer}")
    };
    Ok(ToolOutput { output, ok })
}

fn html_to_text(html: &str) -> String {
    let mut out = String::with_capacity(html.len() / 2);
    let lower = html.to_ascii_lowercase();
    let mut i = 0;
    while i < html.len() {
        if lower[i..].starts_with("<script") || lower[i..].starts_with("<style") {
            let close = if lower[i..].starts_with("<script") {
                "</script>"
            } else {
                "</style>"
            };
            i = lower[i..]
                .find(close)
                .map_or(html.len(), |p| i + p + close.len());
            continue;
        }
        if html[i..].starts_with('<') {
            let end = html[i..].find('>').map_or(html.len(), |p| i + p + 1);
            let tag = &lower[i..end];
            if [
                "<br", "<p", "</p", "<div", "</div", "<li", "<h", "</h", "<tr",
            ]
            .iter()
            .any(|t| tag.starts_with(t))
            {
                out.push('\n');
            }
            i = end;
            continue;
        }
        let next = html[i..].find('<').map_or(html.len(), |p| i + p);
        out.push_str(&html[i..next]);
        i = next;
    }
    let out = out
        .replace("&nbsp;", " ")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&amp;", "&");
    let mut lines: Vec<&str> = Vec::new();
    for line in out.lines().map(str::trim) {
        if !(line.is_empty() && lines.last().is_some_and(|l| l.is_empty())) {
            lines.push(line);
        }
    }
    lines.join("\n").trim().to_owned()
}

async fn fetch_url(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let url = required(args, "url")?.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Only http(s) URLs are supported".into());
    }
    let response = ctx
        .client
        .get(url)
        .header("User-Agent", "Levity/0.1")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("Fetch failed: {e}"))?;
    let status = response.status();
    let html = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("html"));
    let body = response
        .text()
        .await
        .map_err(|e| format!("Cannot read body: {e}"))?;
    let body = if html { html_to_text(&body) } else { body };
    let body = truncate(&body, MAX_FETCH);
    if status.is_success() {
        Ok(ToolOutput::ok(body))
    } else {
        Ok(ToolOutput::err(format!("HTTP {}\n{body}", status.as_u16())))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_owned(),
            client: reqwest::Client::new(),
        }
    }

    #[test]
    fn edit_missing_ambiguous_and_replace_all() {
        let text = "a = 1;\nb = 1;\nc = 2;\n";
        assert!(
            apply_edit(text, "z = 9;", "x", false)
                .unwrap_err()
                .contains("not found")
        );
        assert!(
            apply_edit(text, "= 1;", "= 3;", false)
                .unwrap_err()
                .contains("2 times")
        );
        assert_eq!(
            apply_edit(text, "= 1;", "= 3;", true).unwrap(),
            ("a = 3;\nb = 3;\nc = 2;\n".into(), 2)
        );
        assert_eq!(
            apply_edit(text, "c = 2;", "c = 4;", false).unwrap().0,
            "a = 1;\nb = 1;\nc = 4;\n"
        );
        assert!(apply_edit(text, "", "x", false).is_err());
        assert!(apply_edit(text, "a", "a", false).is_err());
    }

    #[tokio::test]
    async fn edit_file_tool_round_trip() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        std::fs::write(dir.path().join("f.txt"), "x x\n").unwrap();
        let r = execute(
            "edit_file",
            &json!({"path":"f.txt","old_string":"x","new_string":"y"}),
            &c,
        )
        .await;
        assert!(!r.ok && r.output.contains("2 times"));
        let r = execute(
            "edit_file",
            &json!({"path":"f.txt","old_string":"x","new_string":"y","replace_all":true}),
            &c,
        )
        .await;
        assert!(r.ok, "{}", r.output);
        assert_eq!(
            std::fs::read_to_string(dir.path().join("f.txt")).unwrap(),
            "y y\n"
        );
        let r = execute(
            "edit_file",
            &json!({"path":"missing.txt","old_string":"x","new_string":"y"}),
            &c,
        )
        .await;
        assert!(!r.ok);
    }

    #[test]
    fn truncation_keeps_head_and_tail() {
        assert_eq!(truncate("short", 100), "short");
        let long = format!(
            "{}{}{}",
            "H".repeat(100),
            "m".repeat(10_000),
            "T".repeat(100)
        );
        let t = truncate(&long, 1000);
        assert!(t.starts_with(&"H".repeat(100)));
        assert!(t.ends_with(&"T".repeat(100)));
        assert!(t.contains("bytes truncated"));
        assert!(t.len() < 1100);
        // Multi-byte characters never split.
        let wide = "é".repeat(5000);
        let t = truncate(&wide, 1001);
        assert!(t.starts_with('é') && t.ends_with('é'));
    }

    #[tokio::test]
    async fn file_tools_and_bash() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let r = execute(
            "write_file",
            &json!({"path":"src/a.rs","content":"fn main() {}\n// needle\n"}),
            &c,
        )
        .await;
        assert!(r.ok, "{}", r.output);
        std::fs::write(dir.path().join(".gitignore"), "ignored/\n").unwrap();
        std::fs::create_dir(dir.path().join("ignored")).unwrap();
        std::fs::write(dir.path().join("ignored/b.rs"), "needle").unwrap();
        let r = execute("read_file", &json!({"path":"src/a.rs","offset":2}), &c).await;
        assert_eq!(r.output, "     2\t// needle\n");
        let r = execute("glob", &json!({"pattern":"**/*.rs"}), &c).await;
        assert_eq!(r.output, "src/a.rs");
        let r = execute("list_dir", &json!({}), &c).await;
        assert!(r.output.starts_with("src/"), "{}", r.output);
        assert!(!r.output.contains("ignored"));
        let r = execute("grep", &json!({"pattern":"need+le"}), &c).await;
        assert!(r.ok && r.output.contains("src/a.rs:2:"), "{}", r.output);
        let r = execute("grep", &json!({"pattern":"zzz_nomatch"}), &c).await;
        assert_eq!(r.output, "No matches");
        let r = execute("bash", &json!({"command":"pwd; echo oops >&2; exit 3"}), &c).await;
        assert!(!r.ok);
        assert!(r.output.contains("[stderr]\noops"), "{}", r.output);
        assert!(r.output.ends_with("[exit code 3]"));
        let r = execute("bash", &json!({"command":"sleep 5","timeout":1}), &c).await;
        assert!(!r.ok && r.output.contains("timed out"), "{}", r.output);
        assert_eq!(
            summary("bash", &json!({"command":"cargo test\nmore"}), dir.path()),
            "$ cargo test…"
        );
        let abs = dir.path().join("src/main.rs");
        assert_eq!(
            summary(
                "read_file",
                &json!({"path": abs.to_string_lossy()}),
                dir.path()
            ),
            "Read src/main.rs"
        );
    }

    #[test]
    fn html_reduced_to_text() {
        let t = html_to_text(
            "<html><head><style>x{}</style><script>var a;</script></head><body><h1>Title</h1><p>a &amp; b</p></body></html>",
        );
        assert_eq!(t, "Title\n\na & b");
    }
}
