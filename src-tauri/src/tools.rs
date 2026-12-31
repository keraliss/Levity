//! Tools the local agent can call. Paths are relative to the working directory; absolute and
//! `~` paths are accepted too (security is intentionally relaxed for this personal tool).

use crate::platform::HostEnv;
use crate::pull_request;
use serde_json::{Value, json};
use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;
use tokio::io::AsyncReadExt;

pub const MAX_OUTPUT: usize = 30_000;
const MAX_FETCH: usize = 50_000;
const MAX_ENTRIES: usize = 1000;

pub struct ToolContext {
    pub cwd: PathBuf,
    pub client: reqwest::Client,
    pub delegate: Option<Arc<dyn crate::mcp::AgentDelegate>>,
    /// The bridge and this message's team credential, when a team rules delegation.
    pub team: Option<(Arc<crate::mcp::McpBridge>, String)>,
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

/// Checks whether a tool call can mutate state (including `ask_agent` with `allow_edits: true`).
pub fn is_write_call(name: &str, args: &Value) -> bool {
    is_write(name)
        || matches!(name, pull_request::OPEN_PR | pull_request::MERGE_PR)
        || (name == "ask_agent" && bool_arg(args, "allow_edits"))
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

pub fn specs_with_bridge(include_agent_bridge: bool) -> Vec<Value> {
    let mut list = vec![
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
    ];
    if include_agent_bridge {
        list.push(tool(
            "list_agents",
            "List other coding agents available in Levity (claude, agy/Antigravity, codex) and whether each is installed.",
            json!({}),
            &[],
        ));
        list.push(tool(
            "ask_agent",
            "Delegate a question, code review, research task, or edit to another coding agent (claude, agy/Antigravity, or codex). Runs in read-only plan mode by default unless allow_edits is true. In Team Mode a helper with allow_edits works in the background on the `files` you give it; collect its result with wait_agents.",
            json!({
                "agent": {"type": "string", "enum": ["claude", "agy", "antigravity", "codex"], "description": "Target agent to invoke"},
                "prompt": {"type": "string", "description": "Clear, self-contained task or question for the target agent"},
                "allow_edits": {"type": "boolean", "description": "Allow target agent to edit files or run commands (default false: read-only plan mode)"},
                "title": {"type": "string", "description": "Team Mode: this part in 2 to 6 plain words, shown to the user"},
                "files": {"type": "array", "items": {"type": "string"}, "description": "Team Mode, required with allow_edits: every file or folder this helper may change, relative to the project"},
                "background": {"type": "boolean", "description": "Team Mode only: return at once and collect the answer with wait_agents. Always on with allow_edits"},
                "model_tier": {"type": "string", "enum": ["fast", "standard", "deep"], "description": "Team Mode only. How capable the helper should be (default fast)"},
                "hosted_family": {"type": "string", "enum": ["auto", "gemini", "claude", "gpt"], "description": "Team Mode only, for agy: model family to use"},
                "timeout_seconds": {"type": "integer", "description": "Max seconds to wait (default 180, range 15-600)"}
            }),
            &["agent", "prompt"],
        ));
        list.push(tool(
            crate::mcp::WAIT_AGENTS,
            crate::mcp::WAIT_DESCRIPTION,
            crate::mcp::wait_properties(),
            &[],
        ));
        list.push(tool(
            pull_request::OPEN_PR,
            pull_request::open_pr_description(),
            pull_request::open_pr_properties(),
            &["title", "body", "files"],
        ));
        list.push(tool(
            pull_request::MERGE_PR,
            pull_request::merge_pr_description(),
            pull_request::merge_pr_properties(),
            &[],
        ));
    }
    list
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
        "list_agents" => "List agents".to_owned(),
        "wait_agents" => "Wait for helpers".to_owned(),
        "ask_agent" => format!(
            "Ask {}: {}",
            str_arg(args, "agent").unwrap_or("agent"),
            first_line(str_arg(args, "prompt").unwrap_or(""), 60)
        ),
        pull_request::OPEN_PR => format!(
            "Open pull request: {}",
            first_line(str_arg(args, "title").unwrap_or(""), 60)
        ),
        pull_request::MERGE_PR => match int_arg(args, "number") {
            Some(n) => format!("Merge pull request #{n}"),
            None => "Merge pull request".to_owned(),
        },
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
        "list_agents" => list_agents_tool(ctx).map(ToolOutput::ok),
        "ask_agent" => ask_agent_tool(args, ctx).await.map(ToolOutput::ok),
        "wait_agents" => wait_agents_tool(args, ctx).await.map(ToolOutput::ok),
        pull_request::OPEN_PR | pull_request::MERGE_PR => pull_request::call(name, args, &ctx.cwd)
            .await
            .map(ToolOutput::ok),
        other => Err(format!(
            "Unknown tool `{other}`. Available tools: read_file, write_file, edit_file, list_dir, glob, grep, bash, fetch_url, list_agents, ask_agent, wait_agents, open_pr, merge_pr"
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
    if path.exists() && !path.is_file() {
        return Err(format!("{given} is not a regular file"));
    }
    let offset = int_arg(args, "offset").unwrap_or(1).max(1) as usize;
    let limit = int_arg(args, "limit").unwrap_or(2000).max(1) as usize;
    let mut file = std::fs::File::open(&path).map_err(|e| format!("Cannot read {given}: {e}"))?;
    let mut lines = LineWindow::new(offset, limit);
    let mut buf = vec![0; 64 * 1024];
    let mut read = 0;
    let mut whole = true;
    loop {
        let n = match file.read(&mut buf) {
            Ok(0) => break,
            Ok(n) => n,
            Err(e) if e.kind() == std::io::ErrorKind::Interrupted => continue,
            Err(e) => return Err(format!("Cannot read {given}: {e}")),
        };
        if buf[..n]
            .iter()
            .take(8000usize.saturating_sub(read))
            .any(|&b| b == 0)
        {
            return Err(format!("{given} looks like a binary file"));
        }
        read += n;
        lines.push(&buf[..n]);
        // The rest is only read to count its lines; do not go through gigabytes for that.
        if lines.full && read >= READ_COUNT_LIMIT {
            whole = false;
            break;
        }
    }
    if whole {
        lines.finish();
    }
    let total = lines.total;
    if total == 0 {
        return Ok(format!("({given} is empty)"));
    }
    if offset > total {
        return Err(format!("offset {offset} is past the end ({total} lines)"));
    }
    let (mut out, last) = (lines.out, lines.last);
    if last < total {
        out.push_str(&format!(
            "\n(Showing lines {offset}-{last} of {}{total}. Use offset={} to read more.)",
            if whole { "" } else { "more than " },
            last + 1
        ));
    }
    Ok(out)
}

/// Longest line `read_file` shows, in characters.
const READ_LINE_CHARS: usize = 2000;
/// Formatted text kept from one `read_file` call (cut further to `MAX_OUTPUT` in the end).
const READ_CAPTURE_LIMIT: usize = 256 * 1024;
/// Once the wanted lines are found, line counting stops after this many bytes.
const READ_COUNT_LIMIT: usize = 256 * 1024 * 1024;

/// Picks numbered lines out of a file that is fed in chunks, holding only what will be shown.
struct LineWindow {
    offset: usize,
    limit: usize,
    /// The start of the current line; bytes past what can be shown are only noted in `cut`.
    line: Vec<u8>,
    cut: bool,
    started: bool,
    out: String,
    /// Number of the last line in `out`.
    last: usize,
    /// Complete lines seen so far.
    total: usize,
    full: bool,
}

impl LineWindow {
    fn new(offset: usize, limit: usize) -> Self {
        LineWindow {
            offset,
            limit,
            line: Vec::new(),
            cut: false,
            started: false,
            out: String::new(),
            last: offset,
            total: 0,
            full: false,
        }
    }

    fn push(&mut self, chunk: &[u8]) {
        for part in chunk.split_inclusive(|&b| b == b'\n') {
            let (text, ended) = match part.strip_suffix(b"\n") {
                Some(text) => (text, true),
                None => (part, false),
            };
            self.started = true;
            if !self.full && self.total + 1 >= self.offset {
                // Room for the longest line in four-byte characters, and its line ending.
                let room = (4 * READ_LINE_CHARS + 2).saturating_sub(self.line.len());
                self.cut |= text.len() > room;
                self.line.extend_from_slice(&text[..text.len().min(room)]);
            }
            if ended {
                self.end_line(true);
            }
        }
    }

    /// The last line may lack a newline.
    fn finish(&mut self) {
        if self.started {
            self.end_line(false);
        }
    }

    fn end_line(&mut self, newline: bool) {
        self.started = false;
        self.total += 1;
        if self.full || self.total < self.offset {
            return;
        }
        let mut bytes = self.line.as_slice();
        if newline && !self.cut {
            bytes = bytes.strip_suffix(b"\r").unwrap_or(bytes);
        }
        let text = String::from_utf8_lossy(bytes);
        let shown = text
            .char_indices()
            .nth(READ_LINE_CHARS)
            .map_or(text.len(), |(end, _)| end);
        let more = if shown < text.len() || self.cut {
            "…"
        } else {
            ""
        };
        self.out
            .push_str(&format!("{:>6}\t{}{more}\n", self.total, &text[..shown]));
        self.last = self.total;
        self.line.clear();
        self.cut = false;
        self.full =
            self.total + 1 - self.offset >= self.limit || self.out.len() >= READ_CAPTURE_LIMIT;
    }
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

/// Applies an edit while preserving unrelated line endings in mixed-ending files.
/// Tries exact matching first; if that finds 0 matches and CRLF is involved, matches
/// newline-tolerantly and splices only the matched spans back into the original text.
pub fn apply_edit_preserving_endings(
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
    let exact_count = content.matches(old).count();
    if exact_count > 0 {
        return apply_edit(content, old, new, replace_all);
    }
    if !content.contains("\r\n") && !old.contains("\r\n") {
        return apply_edit(content, old, new, replace_all);
    }

    // Build LF-normalized content alongside a byte-offset map back into `content`.
    let bytes = content.as_bytes();
    let mut norm = String::with_capacity(content.len());
    let mut map: Vec<usize> = Vec::with_capacity(content.len() + 1);
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'\r' && i + 1 < bytes.len() && bytes[i + 1] == b'\n' {
            map.push(i);
            norm.push('\n');
            i += 2;
        } else {
            let ch = content[i..].chars().next().unwrap();
            let ch_len = ch.len_utf8();
            for offset in 0..ch_len {
                map.push(i + offset);
            }
            norm.push(ch);
            i += ch_len;
        }
    }
    map.push(content.len());

    let norm_old = old.replace("\r\n", "\n");
    let norm_new = new.replace("\r\n", "\n");
    if norm_old == norm_new {
        return Err("old_string and new_string are identical".into());
    }

    let matches: Vec<(usize, usize)> = norm
        .match_indices(&norm_old)
        .map(|(start, m)| (map[start], map[start + m.len()]))
        .collect();
    match matches.len() {
        0 => Err("old_string was not found in the file. Read the file and copy the text exactly, including whitespace.".into()),
        n if n > 1 && !replace_all => Err(format!(
            "old_string appears {n} times in the file. Include more surrounding context to make it unique, or set replace_all to true."
        )),
        n => {
            let mut out = String::with_capacity(content.len());
            let mut cursor = 0;
            for (orig_start, orig_end) in matches {
                out.push_str(&content[cursor..orig_start]);
                let span = &content[orig_start..orig_end];
                let has_crlf = span.contains("\r\n");
                let has_lf = span.replace("\r\n", "").contains('\n');
                if has_crlf && !has_lf {
                    out.push_str(&norm_new.replace('\n', "\r\n"));
                } else if !has_crlf && has_lf {
                    out.push_str(&norm_new);
                } else {
                    out.push_str(new);
                }
                cursor = orig_end;
            }
            out.push_str(&content[cursor..]);
            Ok((out, n))
        }
    }
}

fn edit_file(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let given = required(args, "path")?;
    let old = required(args, "old_string")?;
    let new = required(args, "new_string")?;
    let path = resolve(&ctx.cwd, given);
    let content =
        std::fs::read_to_string(&path).map_err(|e| format!("Cannot read {given}: {e}"))?;
    let (updated, n) =
        apply_edit_preserving_endings(&content, old, new, bool_arg(args, "replace_all"))?;
    crate::fs_safe::replace_existing_file(&path, updated.as_bytes())
        .map_err(|e| format!("Cannot write {given}: {e}"))?;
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
        c.host_env().args([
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
        c.host_env()
            .args(["-rnEI", "--exclude-dir=.git", "--exclude-dir=node_modules"]);
        if let Some(g) = filter {
            c.arg(format!("--include={g}"));
        }
        c.arg("-e").arg(pattern).arg("--").arg(&target);
        c
    };
    command.current_dir(&ctx.cwd);
    run_search(command, GREP_TIMEOUT).await
}

const GREP_TIMEOUT: Duration = Duration::from_secs(60);
/// Search output kept in memory; the search is stopped once it has printed this much.
const GREP_CAPTURE_LIMIT: usize = 256 * 1024;

/// Runs a grep-like command, keeping the matches found before an error, the output limit or
/// the timeout stopped it.
async fn run_search(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<ToolOutput, String> {
    let mut child = command
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::piped())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| format!("Cannot run search: {e}"))?;
    let mut stdout = child.stdout.take().ok_or("Cannot read the search output")?;
    let (stderr, stderr_task) = spawn_reader(child.stderr.take());
    let mut found = Vec::new();
    let mut chunk = vec![0; 16 * 1024];
    let status = tokio::time::timeout(timeout, async {
        while found.len() < GREP_CAPTURE_LIMIT {
            match stdout.read(&mut chunk).await {
                Ok(0) | Err(_) => return child.wait().await.ok(),
                Ok(n) => found.extend_from_slice(&chunk[..n]),
            }
        }
        None
    })
    .await;
    let note = match &status {
        Err(_) => Some(format!(
            "search stopped after {} s; narrow the pattern or path",
            timeout.as_secs()
        )),
        Ok(None) => Some("more matches not shown; narrow the pattern or path".into()),
        Ok(Some(_)) => None,
    };
    if note.is_some() {
        let _ = child.start_kill();
        let _ = child.wait().await;
        // The last line may be half a match.
        found.truncate(found.iter().rposition(|&b| b == b'\n').map_or(0, |i| i + 1));
    }
    drain_reader(
        stderr_task,
        tokio::time::Instant::now() + BASH_DRAIN_TIMEOUT,
    )
    .await;
    let text = String::from_utf8_lossy(&found);
    let mut lines: Vec<&str> = text
        .lines()
        .map(|l| l.strip_prefix("./").unwrap_or(l))
        .collect();
    let note = note.map(|n| format!("… ({n})"));
    if !lines.is_empty() {
        lines.extend(note.as_deref());
        return Ok(ToolOutput::ok(lines.join("\n")));
    }
    match status {
        Ok(Some(s)) if matches!(s.code(), Some(0 | 1)) => Ok(ToolOutput::ok("No matches")),
        Ok(Some(_)) => Err(format!(
            "Search failed: {}",
            stderr
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .render()
                .trim()
        )),
        _ => Err(note.unwrap_or_default()),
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

const BASH_CAPTURE_LIMIT: usize = 256 * 1024;
const BASH_CAPTURE_HEAD: usize = BASH_CAPTURE_LIMIT / 2;
const BASH_CAPTURE_TAIL: usize = BASH_CAPTURE_LIMIT - BASH_CAPTURE_HEAD;
const BASH_DRAIN_TIMEOUT: Duration = Duration::from_secs(2);

struct BoundedCapture {
    head: Vec<u8>,
    tail: std::collections::VecDeque<u8>,
    dropped: usize,
    head_limit: usize,
    tail_limit: usize,
}

impl BoundedCapture {
    fn new(head_limit: usize, tail_limit: usize) -> Self {
        Self {
            head: Vec::new(),
            tail: std::collections::VecDeque::new(),
            dropped: 0,
            head_limit,
            tail_limit,
        }
    }

    fn push(&mut self, mut slice: &[u8]) {
        if self.head.len() < self.head_limit {
            let take = (self.head_limit - self.head.len()).min(slice.len());
            self.head.extend_from_slice(&slice[..take]);
            slice = &slice[take..];
        }
        if slice.is_empty() {
            return;
        }
        if self.tail_limit == 0 {
            self.dropped += slice.len();
            return;
        }
        if slice.len() >= self.tail_limit {
            self.dropped += self.tail.len() + (slice.len() - self.tail_limit);
            self.tail.clear();
            self.tail.extend(&slice[slice.len() - self.tail_limit..]);
        } else {
            let overflow = (self.tail.len() + slice.len()).saturating_sub(self.tail_limit);
            if overflow > 0 {
                self.tail.drain(..overflow);
                self.dropped += overflow;
            }
            self.tail.extend(slice);
        }
    }

    fn render(&self) -> String {
        if self.dropped == 0 {
            let mut combined = Vec::with_capacity(self.head.len() + self.tail.len());
            combined.extend_from_slice(&self.head);
            combined.extend(self.tail.iter().copied());
            String::from_utf8_lossy(&combined).into_owned()
        } else {
            let head_str = String::from_utf8_lossy(&self.head);
            let tail_bytes: Vec<u8> = self.tail.iter().copied().collect();
            let tail_str = String::from_utf8_lossy(&tail_bytes);
            format!(
                "{head_str}\n… ({} bytes omitted) …\n{tail_str}",
                self.dropped
            )
        }
    }
}

fn spawn_reader<R: tokio::io::AsyncRead + Unpin + Send + 'static>(
    pipe: Option<R>,
) -> (
    std::sync::Arc<std::sync::Mutex<BoundedCapture>>,
    tokio::task::JoinHandle<()>,
) {
    let shared = std::sync::Arc::new(std::sync::Mutex::new(BoundedCapture::new(
        BASH_CAPTURE_HEAD,
        BASH_CAPTURE_TAIL,
    )));
    let buf_ref = shared.clone();
    let handle = tokio::spawn(async move {
        if let Some(mut pipe) = pipe {
            let mut chunk = [0u8; 4096];
            loop {
                match pipe.read(&mut chunk).await {
                    Ok(0) | Err(_) => break,
                    Ok(n) => {
                        let mut guard = buf_ref.lock().unwrap_or_else(|e| e.into_inner());
                        guard.push(&chunk[..n]);
                    }
                }
            }
        }
    });
    (shared, handle)
}

async fn drain_reader(mut handle: tokio::task::JoinHandle<()>, deadline: tokio::time::Instant) {
    if tokio::time::timeout_at(deadline, &mut handle)
        .await
        .is_err()
    {
        handle.abort();
    }
}

async fn bash(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let script = required(args, "command")?;
    let secs = int_arg(args, "timeout").unwrap_or(120).clamp(1, 600);
    let shell = std::env::var("SHELL")
        .ok()
        .filter(|s| !s.is_empty())
        .unwrap_or_else(|| crate::platform::DEFAULT_SHELL.into());
    let mut command = tokio::process::Command::new(shell);
    command
        .host_env()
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
        .env("GIT_EDITOR", "true")
        .env("EDITOR", "true")
        .env_remove("CLAUDECODE")
        .kill_on_drop(true)
        .process_group(0);
    levity::agents::env::scrub(&mut command);
    let mut child = command
        .spawn()
        .map_err(|e| format!("Cannot start shell: {e}"))?;
    let mut group = GroupKill(child.id());
    let (stdout_buf, stdout_task) = spawn_reader(child.stdout.take());
    let (stderr_buf, stderr_task) = spawn_reader(child.stderr.take());
    let status = tokio::time::timeout(Duration::from_secs(secs), child.wait()).await;
    let timed_out = status.is_err();
    if !timed_out {
        group.0 = None; // shell exited; leave any intentionally backgrounded jobs alone
    }
    drop(group);
    let drain_deadline = tokio::time::Instant::now() + BASH_DRAIN_TIMEOUT;
    tokio::join!(
        drain_reader(stdout_task, drain_deadline),
        drain_reader(stderr_task, drain_deadline),
    );
    let mut text = stdout_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .render();
    let err = stderr_buf
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .render();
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

/// Body bytes read by `fetch_url` before giving up on the rest: far more than is shown, as
/// markup and scripts are dropped from HTML.
const FETCH_CAPTURE_LIMIT: usize = 4_000_000;

/// Text of a body in the charset its content type names (reqwest does the decoding).
async fn decode_body(
    bytes: Vec<u8>,
    content_type: Option<reqwest::header::HeaderValue>,
) -> Result<String, String> {
    let mut response = tauri::http::Response::new(bytes);
    if let Some(value) = content_type {
        response
            .headers_mut()
            .insert(reqwest::header::CONTENT_TYPE, value);
    }
    reqwest::Response::from(response)
        .text()
        .await
        .map_err(|e| format!("Cannot read body: {e}"))
}

async fn fetch_url(args: &Value, ctx: &ToolContext) -> Result<ToolOutput, String> {
    let url = required(args, "url")?.trim();
    if !(url.starts_with("http://") || url.starts_with("https://")) {
        return Err("Only http(s) URLs are supported".into());
    }
    let mut response = ctx
        .client
        .get(url)
        .header("User-Agent", "Levity/0.1")
        .timeout(Duration::from_secs(30))
        .send()
        .await
        .map_err(|e| format!("Fetch failed: {e}"))?;
    let status = response.status();
    let content_type = response
        .headers()
        .get(reqwest::header::CONTENT_TYPE)
        .cloned();
    let html = content_type
        .as_ref()
        .and_then(|v| v.to_str().ok())
        .is_some_and(|t| t.contains("html"));
    let mut bytes = Vec::new();
    let mut cut = false;
    while !cut
        && let Some(chunk) = response
            .chunk()
            .await
            .map_err(|e| format!("Cannot read body: {e}"))?
    {
        let room = FETCH_CAPTURE_LIMIT - bytes.len();
        cut = chunk.len() > room;
        bytes.extend_from_slice(&chunk[..chunk.len().min(room)]);
    }
    drop(response);
    let body = decode_body(bytes, content_type).await?;
    let body = if html { html_to_text(&body) } else { body };
    let mut body = truncate(&body, MAX_FETCH);
    if cut {
        body.push_str(&format!(
            "\n\n… (only the first {} MB were read)",
            FETCH_CAPTURE_LIMIT / 1_000_000
        ));
    }
    if status.is_success() {
        Ok(ToolOutput::ok(body))
    } else {
        Ok(ToolOutput::err(format!("HTTP {}\n{body}", status.as_u16())))
    }
}

fn list_agents_tool(ctx: &ToolContext) -> Result<String, String> {
    let Some(delegate) = &ctx.delegate else {
        return Err("Agent bridge is not initialized".into());
    };
    serde_json::to_string_pretty(&delegate.list_agents()).map_err(|e| e.to_string())
}

async fn wait_agents_tool(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let Some((bridge, authorization)) = &ctx.team else {
        return Err("No helper is working for you. Go on alone.".into());
    };
    bridge
        .call_as_team(crate::mcp::WAIT_AGENTS, authorization, &ctx.cwd, args)
        .await
}

async fn ask_agent_tool(args: &Value, ctx: &ToolContext) -> Result<String, String> {
    let Some(delegate) = &ctx.delegate else {
        return Err("Agent bridge is not initialized".into());
    };
    let target = required(args, "agent")?.to_owned();
    let prompt = required(args, "prompt")?.to_owned();
    if let Some((bridge, authorization)) = &ctx.team {
        return bridge
            .call_as_team(crate::mcp::ASK_AGENT, authorization, &ctx.cwd, args)
            .await;
    }
    let allow_edits = bool_arg(args, "allow_edits");
    let timeout_secs = int_arg(args, "timeout_seconds")
        .unwrap_or(180)
        .clamp(15, 600);
    delegate
        .ask_agent(crate::mcp::DelegateRequest {
            target,
            prompt,
            cwd: ctx.cwd.clone(),
            allow_edits,
            timeout: Duration::from_secs(timeout_secs),
            caller: Some("local".into()),
            depth: 0,
            work: None,
        })
        .await
}

#[cfg(test)]
mod tests {
    use super::*;

    fn ctx(dir: &Path) -> ToolContext {
        ToolContext {
            cwd: dir.to_owned(),
            client: reqwest::Client::new(),
            delegate: None,
            team: None,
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

    #[test]
    fn mixed_line_endings_are_preserved_outside_edited_spans() {
        let mixed = "line1\r\nline2\nline3\n";
        // Exact LF edit inside a file that has an earlier CRLF must not rewrite the CRLF or convert LF to CRLF.
        let (updated, n) =
            apply_edit_preserving_endings(mixed, "line2\nline3", "LINE2\nLINE3", false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(updated, "line1\r\nLINE2\nLINE3\n");

        // Newline-tolerant edit on the CRLF span adapts only that span and keeps trailing LF intact.
        let (updated, n) =
            apply_edit_preserving_endings(mixed, "line1\nline2", "ONE\nTWO", false).unwrap();
        assert_eq!(n, 1);
        assert_eq!(updated, "ONE\r\nTWO\nline3\n");
    }

    #[tokio::test]
    async fn edit_file_follows_symlink_and_preserves_permissions() {
        use std::os::unix::fs::PermissionsExt;
        let dir = tempfile::tempdir().unwrap();
        let target = dir.path().join("deploy.sh");
        std::fs::write(&target, "#!/bin/sh\necho v1\n").unwrap();
        std::fs::set_permissions(&target, std::fs::Permissions::from_mode(0o755)).unwrap();
        let link = dir.path().join("link.sh");
        std::os::unix::fs::symlink(&target, &link).unwrap();

        let c = ctx(dir.path());
        let r = execute(
            "edit_file",
            &json!({"path": "link.sh", "old_string": "echo v1", "new_string": "echo v2"}),
            &c,
        )
        .await;
        assert!(r.ok, "{}", r.output);
        assert!(link.symlink_metadata().unwrap().file_type().is_symlink());
        assert_eq!(
            std::fs::read_to_string(&target).unwrap(),
            "#!/bin/sh\necho v2\n"
        );
        assert_eq!(
            target.metadata().unwrap().permissions().mode() & 0o777,
            0o755
        );
    }

    #[tokio::test]
    async fn bounded_capture_keeps_head_and_tail_and_drain_aborts_stuck_reader() {
        let mut cap = BoundedCapture::new(16, 16);
        cap.push(b"HEAD_0123456789_");
        cap.push(&[b'x'; 200]);
        cap.push(b"FINAL_ERROR_LINE");
        let rendered = cap.render();
        assert!(rendered.starts_with("HEAD_0123456789_"), "{rendered}");
        assert!(rendered.ends_with("FINAL_ERROR_LINE"), "{rendered}");
        assert!(rendered.contains("200 bytes omitted"), "{rendered}");

        // Verify a hung reader task is aborted once the shared drain deadline expires.
        let (tx, rx) = tokio::sync::oneshot::channel::<()>();
        let stuck = tokio::spawn(async move {
            let _guard = tx;
            std::future::pending::<()>().await;
        });
        let deadline = tokio::time::Instant::now() + Duration::from_millis(30);
        drain_reader(stuck, deadline).await;
        // Once aborted, the task drops `_guard`, closing `rx`.
        assert!(rx.await.is_err(), "stuck reader task was not aborted");
    }

    #[tokio::test]
    async fn local_agent_bridge_tools_respect_write_gate_and_delegate() {
        assert_eq!(specs_with_bridge(false).len(), 8);
        assert_eq!(specs_with_bridge(true).len(), 13);
        // With "ask before writes", publishing asks too.
        assert!(is_write_call("open_pr", &json!({})) && is_write_call("merge_pr", &json!({})));
        assert!(!is_write_call(
            "ask_agent",
            &json!({"agent": "claude", "prompt": "hi"})
        ));
        assert!(!is_write_call(
            "ask_agent",
            &json!({"agent": "claude", "prompt": "hi", "allow_edits": false})
        ));
        assert!(is_write_call(
            "ask_agent",
            &json!({"agent": "claude", "prompt": "hi", "allow_edits": true})
        ));

        struct MockDelegate;
        impl crate::mcp::AgentDelegate for MockDelegate {
            fn list_agents(&self) -> Vec<crate::mcp::AgentAvailability> {
                vec![crate::mcp::AgentAvailability {
                    id: "claude".into(),
                    name: "Claude Code".into(),
                    available: true,
                    detail: "/bin/claude".into(),
                }]
            }
            fn ask_agent(&self, req: crate::mcp::DelegateRequest) -> crate::mcp::DelegateFuture {
                Box::pin(async move {
                    Ok(format!(
                        "from {}: {} (edits={})",
                        req.target, req.prompt, req.allow_edits
                    ))
                })
            }
        }

        let dir = tempfile::tempdir().unwrap();
        let c = ToolContext {
            cwd: dir.path().to_owned(),
            client: reqwest::Client::new(),
            delegate: Some(Arc::new(MockDelegate)),
            team: None,
        };
        let list = execute("list_agents", &json!({}), &c).await;
        assert!(
            list.ok && list.output.contains("Claude Code"),
            "{}",
            list.output
        );
        let reply = execute(
            "ask_agent",
            &json!({"agent": "claude", "prompt": "check diff"}),
            &c,
        )
        .await;
        assert!(reply.ok);
        assert_eq!(reply.output, "from claude: check diff (edits=false)");
    }

    /// What `read_file` returned when it still loaded the whole file.
    fn read_all_at_once(text: &str, offset: usize, limit: usize) -> String {
        let total = text.lines().count();
        let mut out = String::new();
        let mut last = offset;
        for (i, line) in text.lines().enumerate().skip(offset - 1).take(limit) {
            last = i + 1;
            let mut line = line.to_owned();
            if line.chars().count() > 2000 {
                line = line.chars().take(2000).collect::<String>() + "…";
            }
            out.push_str(&format!("{:>6}\t{line}\n", i + 1));
        }
        if last < total {
            out.push_str(&format!(
                "\n(Showing lines {offset}-{last} of {total}. Use offset={} to read more.)",
                last + 1
            ));
        }
        out
    }

    #[test]
    fn read_file_streams_with_the_same_result() {
        let dir = tempfile::tempdir().unwrap();
        let c = ctx(dir.path());
        let read = |args: Value| read_file(&args, &c);
        let long = "é😀".repeat(1500);
        // Lines and a character that cross the 64 KB chunk boundary.
        let chunky = format!("{}\n{}é{}\n", "a".repeat(40_000), "b".repeat(25_534), "c");
        let exact = format!("{}\nend", "😀".repeat(2000));
        for text in [
            "one\n",
            "one\r\ntwo\r\n\r\nfour",
            "\n\n\n",
            "no newline\r",
            &format!("{long}\n{long}"),
            &chunky,
            &exact,
        ] {
            std::fs::write(dir.path().join("f"), text).unwrap();
            for (offset, limit) in [(1, 2000), (1, 1), (2, 1), (3, 5)] {
                let got = read(json!({"path":"f","offset":offset,"limit":limit}));
                if offset <= text.lines().count() {
                    assert_eq!(
                        got.unwrap(),
                        read_all_at_once(text, offset, limit),
                        "{text:.40}"
                    );
                } else {
                    assert!(got.unwrap_err().contains("past the end"));
                }
            }
        }
        std::fs::write(dir.path().join("f"), "").unwrap();
        assert_eq!(read(json!({"path":"f"})).unwrap(), "(f is empty)");
        std::fs::write(dir.path().join("f"), "a\0b").unwrap();
        assert!(read(json!({"path":"f"})).unwrap_err().contains("binary"));
        assert!(read(json!({"path":"."})).unwrap_err().contains("directory"));
        assert!(
            read(json!({"path":"none"}))
                .unwrap_err()
                .contains("Cannot read")
        );
        if Path::new("/dev/zero").exists() {
            assert!(
                read(json!({"path":"/dev/zero"}))
                    .unwrap_err()
                    .contains("regular")
            );
        }
    }

    #[test]
    fn read_file_holds_only_what_it_shows() {
        // One endless line, and more lines than fit.
        let mut lines = LineWindow::new(1, usize::MAX);
        for _ in 0..1000 {
            lines.push(&[b'x'; 4096]);
        }
        assert!(lines.line.len() <= 4 * READ_LINE_CHARS + 2);
        lines.push(b"\n");
        for _ in 0..100_000 {
            lines.push(b"0123456789\n");
        }
        assert!(lines.full);
        assert!(lines.out.len() < READ_CAPTURE_LIMIT + 10_000);
        assert_eq!(lines.total, 100_001);
        assert!(lines.last < 20_000);
    }

    fn sh(script: &str) -> tokio::process::Command {
        let mut command = tokio::process::Command::new("/bin/sh");
        command.args(["-c", script]);
        command
    }

    #[tokio::test]
    async fn searches_are_bounded_and_keep_partial_results() {
        let long = Duration::from_secs(20);
        let start = std::time::Instant::now();
        let r = run_search(sh("exec yes ./src/a.rs:1:hit"), long)
            .await
            .unwrap();
        assert!(start.elapsed() < long);
        assert!(r.output.starts_with("src/a.rs:1:hit\n"));
        assert!(r.output.len() < 2 * GREP_CAPTURE_LIMIT);
        assert!(
            r.output
                .ends_with("hit\n… (more matches not shown; narrow the pattern or path)")
        );

        let short = Duration::from_millis(300);
        let r = run_search(sh("echo a:1:x; printf half; exec sleep 20"), short)
            .await
            .unwrap();
        assert!(
            r.output.starts_with("a:1:x\n… (search stopped"),
            "{}",
            r.output
        );
        let e = run_search(sh("exec sleep 20"), short).await.err().unwrap();
        assert!(e.contains("search stopped"), "{e}");
        assert!(start.elapsed() < long);

        // Exit code 2 with matches: some file could not be read.
        let r = run_search(sh("echo a:1:x; echo denied >&2; exit 2"), long)
            .await
            .unwrap();
        assert_eq!(r.output, "a:1:x");
        let e = run_search(sh("echo bad regex >&2; exit 2"), long)
            .await
            .err()
            .unwrap();
        assert_eq!(e, "Search failed: bad regex");
        let r = run_search(sh("exit 1"), long).await.unwrap();
        assert_eq!(r.output, "No matches");
    }

    /// Serves one response: `head`, then `chunk` over and over (or once).
    fn serve(head: &'static str, chunk: Vec<u8>, endless: bool) -> String {
        use std::io::Write;
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}/", listener.local_addr().unwrap());
        std::thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            let _ = stream.read(&mut [0; 4096]);
            let _ = stream.write_all(format!("HTTP/1.1 200 OK\r\n{head}\r\n\r\n").as_bytes());
            while stream.write_all(&chunk).is_ok() && endless {}
        });
        url
    }

    #[tokio::test]
    async fn fetch_stops_reading_endless_bodies_and_keeps_charsets() {
        let c = ctx(Path::new("/"));
        let url = serve("Content-Type: text/plain", vec![b'x'; 65536], true);
        let start = std::time::Instant::now();
        let r = execute("fetch_url", &json!({"url": url}), &c).await;
        assert!(start.elapsed() < Duration::from_secs(15));
        assert!(
            r.ok && r.output.ends_with("(only the first 4 MB were read)"),
            "{:.200}",
            r.output
        );

        let head = "Content-Type: text/html; charset=iso-8859-1\r\nConnection: close";
        let url = serve(head, b"<p>caf\xe9</p>".to_vec(), false);
        let r = execute("fetch_url", &json!({"url": url}), &c).await;
        assert!(r.ok);
        assert_eq!(r.output, "café");
    }
}
