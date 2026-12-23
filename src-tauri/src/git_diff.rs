//! Per-file git diff for the changes view: runs `git diff` and parses it into hunks.

use crate::platform::HostEnv;
use std::ffi::OsStr;
use std::ops::Range;
use std::os::unix::ffi::OsStrExt;
use std::path::{Component, Path};
use std::process::Command;

use serde::Serialize;

/// Bytes inspected for a NUL when sniffing untracked files for binary content.
const BINARY_SNIFF_LEN: usize = 8000;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum FileStatus {
    Modified,
    Added,
    Deleted,
    Renamed,
    Untracked,
    Binary,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum LineKind {
    Context,
    Add,
    Del,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct DiffLine {
    pub kind: LineKind,
    pub text: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_no: Option<u32>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub new_no: Option<u32>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Hunk {
    pub header: String,
    pub old_start: u32,
    pub old_lines: u32,
    pub new_start: u32,
    pub new_lines: u32,
    pub lines: Vec<DiffLine>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct FileDiff {
    pub path: String,
    pub status: FileStatus,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub old_path: Option<String>,
    pub hunks: Vec<Hunk>,
}

/// Result of parsing the `git diff` output of a single file.
#[derive(Debug, Default)]
struct Parsed {
    status: Option<FileStatus>,
    old_path: Option<String>,
    hunks: Vec<Hunk>,
    /// Where each of `hunks` sits in the raw output, for building patches from git's own bytes.
    spans: Vec<HunkSpan>,
    binary: bool,
}

/// Byte ranges in raw `git diff` output.
#[derive(Debug, Clone)]
struct HunkSpan {
    /// The file header (`diff --git` up to the first `@@`) the hunk belongs to.
    file: Range<usize>,
    /// The hunk's lines after its `@@` line, including any `\ No newline` marker.
    body: Range<usize>,
}

/// Parses `@@ -a[,b] +c[,d] @@ section` into `(a, b, c, d)`; omitted counts mean 1.
fn parse_hunk_header(line: &str) -> Option<(u32, u32, u32, u32)> {
    let rest = line.strip_prefix("@@ ")?;
    let (ranges, _) = rest.split_once(" @@")?;
    let (old, new) = ranges.split_once(' ')?;
    let range = |s: &str, sign: char| -> Option<(u32, u32)> {
        let s = s.strip_prefix(sign)?;
        match s.split_once(',') {
            Some((start, count)) => Some((start.parse().ok()?, count.parse().ok()?)),
            None => Some((s.parse().ok()?, 1)),
        }
    };
    let (old_start, old_lines) = range(old, '-')?;
    let (new_start, new_lines) = range(new, '+')?;
    Some((old_start, old_lines, new_start, new_lines))
}

/// Parses `git diff` output for one file. Hunk bodies are consumed by the counts in
/// their headers, so content lines that look like `---`/`+++` are never mistaken for
/// file headers.
fn parse_unified(raw: &[u8]) -> Parsed {
    let mut p = Parsed::default();
    let mut file = 0..0;
    let mut pos = 0;
    let (mut old_rem, mut new_rem) = (0u32, 0u32);
    let (mut old_no, mut new_no) = (0u32, 0u32);

    for bytes in raw.split_inclusive(|&b| b == b'\n') {
        let start = pos;
        pos += bytes.len();
        // Line endings and invalid UTF-8 are only dropped for display.
        let bytes = bytes.strip_suffix(b"\n").unwrap_or(bytes);
        let line = String::from_utf8_lossy(bytes.strip_suffix(b"\r").unwrap_or(bytes));
        let line = line.as_ref();

        if old_rem > 0 || new_rem > 0 {
            let (kind, body) = match line.as_bytes().first() {
                Some(b' ') => (LineKind::Context, &line[1..]),
                Some(b'+') => (LineKind::Add, &line[1..]),
                Some(b'-') => (LineKind::Del, &line[1..]),
                Some(b'\\') => continue, // "\ No newline at end of file"
                None => (LineKind::Context, ""),
                Some(_) => {
                    // Malformed body: abandon the hunk and treat as a header line.
                    old_rem = 0;
                    new_rem = 0;
                    continue;
                }
            };
            let mut dl = DiffLine {
                kind,
                text: body.to_string(),
                old_no: None,
                new_no: None,
            };
            if kind != LineKind::Add {
                dl.old_no = Some(old_no);
                old_no += 1;
                old_rem = old_rem.saturating_sub(1);
            }
            if kind != LineKind::Del {
                dl.new_no = Some(new_no);
                new_no += 1;
                new_rem = new_rem.saturating_sub(1);
            }
            if let (Some(h), Some(span)) = (p.hunks.last_mut(), p.spans.last_mut()) {
                h.lines.push(dl);
                span.body.end = pos;
            }
            continue;
        }

        if let Some((os, ol, ns, nl)) = parse_hunk_header(line) {
            p.hunks.push(Hunk {
                header: line.to_string(),
                old_start: os,
                old_lines: ol,
                new_start: ns,
                new_lines: nl,
                lines: Vec::new(),
            });
            p.spans.push(HunkSpan {
                file: file.clone(),
                body: pos..pos,
            });
            (old_rem, new_rem, old_no, new_no) = (ol, nl, os, ns);
        } else if line.starts_with('\\') {
            // The marker after a hunk's last line belongs to that hunk.
            if let Some(span) = p.spans.last_mut() {
                span.body.end = pos;
            }
        } else if line.starts_with("diff --git ") {
            file = start..pos;
        } else if p.spans.last().is_none_or(|s| s.file != file) {
            file.end = pos;
        }

        if p.hunks.is_empty() {
            if line.starts_with("new file mode") {
                p.status = Some(FileStatus::Added);
            } else if line.starts_with("deleted file mode") {
                p.status = Some(FileStatus::Deleted);
            } else if line.starts_with("rename to ") || line.starts_with("similarity index") {
                p.status = Some(FileStatus::Renamed);
            } else if let Some(old) = line.strip_prefix("rename from ") {
                p.old_path = Some(old.to_string());
            } else if (line.starts_with("Binary files ") && line.ends_with(" differ"))
                || line.starts_with("GIT binary patch")
            {
                p.binary = true;
            }
        }
    }
    p
}

/// Git in `root`, taking paths literally and never waiting for a hidden prompt.
fn command(root: &Path) -> Command {
    let mut command = Command::new("git");
    command
        .host_env()
        .args(["--literal-pathspecs", "-c", "diff.relative=false"])
        .env("GIT_TERMINAL_PROMPT", "0")
        .env("GIT_OPTIONAL_LOCKS", "0")
        .current_dir(root);
    command
}

/// Runs git in `root` and returns stdout, or stderr as the error on failure.
fn git(root: &Path, args: &[&str]) -> Result<Vec<u8>, String> {
    let out = command(root)
        .args(args)
        .output()
        .map_err(|e| format!("Failed to run git: {e}"))?;
    if out.status.success() {
        Ok(out.stdout)
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

/// Accepts paths below the folder git runs in, existing or not.
pub fn validate_relative(path: &str) -> Result<(), String> {
    let ok = !path.is_empty()
        && Path::new(path)
            .components()
            .all(|c| matches!(c, Component::Normal(_) | Component::CurDir));
    if ok {
        Ok(())
    } else {
        Err("Invalid relative path".to_string())
    }
}

/// Builds the diff of an untracked file: the whole file as one block of added lines.
fn untracked_diff(root: &Path, path: &str) -> Result<FileDiff, String> {
    let bytes =
        std::fs::read(root.join(path)).map_err(|e| format!("Failed to read {path}: {e}"))?;
    let mut diff = FileDiff {
        path: path.to_string(),
        status: FileStatus::Untracked,
        old_path: None,
        hunks: Vec::new(),
    };
    if bytes.iter().take(BINARY_SNIFF_LEN).any(|&b| b == 0) {
        diff.status = FileStatus::Binary;
        return Ok(diff);
    }
    let content = String::from_utf8_lossy(&bytes);
    let lines: Vec<DiffLine> = content
        .lines()
        .zip(1u32..)
        .map(|(text, n)| DiffLine {
            kind: LineKind::Add,
            text: text.to_string(),
            old_no: None,
            new_no: Some(n),
        })
        .collect();
    if let Ok(count) = u32::try_from(lines.len())
        && count > 0
    {
        diff.hunks.push(Hunk {
            header: format!("@@ -0,0 +1,{count} @@"),
            old_start: 0,
            old_lines: 0,
            new_start: 1,
            new_lines: count,
            lines,
        });
    }
    Ok(diff)
}

/// Finds the old path if `path` is the target of a rename in the (staged) changes.
/// Both are relative to `root`, which may be a subfolder of the repository; a file moved in
/// from outside `root` counts as added, exactly like in the status list.
fn find_rename_source(root: &Path, path: &str, staged: bool) -> Result<Option<String>, String> {
    let mut args = vec!["diff", "-M", "--relative", "--name-status", "-z"];
    if staged {
        args.push("--cached");
    }
    let out = git(root, &args)?;
    let text = String::from_utf8_lossy(&out);
    let mut tokens = text.split('\0');
    while let Some(status) = tokens.next() {
        if status.is_empty() {
            continue;
        }
        let first = tokens.next().unwrap_or_default();
        if status.starts_with('R') || status.starts_with('C') {
            let second = tokens.next().unwrap_or_default();
            if status.starts_with('R') && second == path {
                return Ok(Some(first.to_string()));
            }
        }
    }
    Ok(None)
}

/// Git's own diff of one tracked file. The paths inside it are relative to the repository.
fn raw_diff(
    root: &Path,
    path: &str,
    old_path: Option<&str>,
    staged: bool,
) -> Result<Vec<u8>, String> {
    let mut args = vec![
        "diff",
        "--no-color",
        "--no-ext-diff",
        "--no-textconv",
        "--src-prefix=a/",
        "--dst-prefix=b/",
        "-M",
    ];
    if staged {
        args.push("--cached");
    }
    args.push("--");
    args.extend(old_path);
    args.push(path);
    git(root, &args)
}

/// Returns the diff of one file, relative to `root`, either unstaged or staged.
pub fn file_diff(root: &Path, path: &str, staged: bool) -> Result<FileDiff, String> {
    validate_relative(path)?;

    if !staged {
        let listed = git(
            root,
            &[
                "ls-files",
                "--others",
                "--exclude-standard",
                "-z",
                "--",
                path,
            ],
        )?;
        if !listed.is_empty() {
            return untracked_diff(root, path);
        }
    }

    let old_path = find_rename_source(root, path, staged)?;
    let parsed = parse_unified(&raw_diff(root, path, old_path.as_deref(), staged)?);

    let status = if parsed.binary {
        FileStatus::Binary
    } else if old_path.is_some() {
        FileStatus::Renamed
    } else {
        parsed.status.unwrap_or(FileStatus::Modified)
    };
    let hunks = if parsed.binary {
        Vec::new()
    } else {
        parsed.hunks
    };
    Ok(FileDiff {
        path: path.to_string(),
        status,
        old_path: old_path.or(parsed.old_path.filter(|_| status == FileStatus::Renamed)),
        hunks,
    })
}

/// The `@@` line for applying one hunk on its own. The side being patched (`old`, or `new` when
/// the patch is applied in reverse) keeps its position; the other side is moved next to it, as
/// the hunks before this one are not part of the patch. Git starts looking for the hunk there.
fn lone_hunk_header(h: &Hunk, reverse: bool) -> String {
    let (old, new) = (h.old_lines, h.new_lines);
    // An empty side names the line before the change, a filled one its first line.
    let beside = |start: u32, lines: u32, other: u32| match (lines, other) {
        (0, 1..) => start + 1,
        (1.., 0) => start.saturating_sub(1),
        _ => start,
    };
    let (old_start, new_start) = if reverse {
        (beside(h.new_start, new, old), h.new_start)
    } else {
        (h.old_start, beside(h.old_start, old, new))
    };
    format!("@@ -{old_start},{old} +{new_start},{new} @@\n")
}

/// The file header for a patch holding only content changes: git's own `+++` line (which is
/// already quoted where needed) on both sides, so renames and mode changes are left alone.
/// Created and deleted files keep git's full header.
fn patch_header(header: &[u8]) -> Option<Vec<u8>> {
    let mut lines = header.split_inclusive(|&b| b == b'\n');
    if lines
        .clone()
        .any(|l| l.starts_with(b"new file mode") || l.starts_with(b"deleted file mode"))
    {
        return Some(header.to_vec());
    }
    let new = lines.find_map(|l| l.strip_prefix(b"+++ "))?;
    let (quote, name) = match new.strip_prefix(b"\"b/") {
        Some(name) => ("\"", name),
        None => ("", new.strip_prefix(b"b/")?),
    };
    let mut out = Vec::new();
    for side in ["--- ", "+++ "] {
        out.extend_from_slice(side.as_bytes());
        out.extend_from_slice(quote.as_bytes());
        out.extend_from_slice(if side == "--- " { b"a/" } else { b"b/" });
        out.extend_from_slice(name);
    }
    Some(out)
}

/// Stages (when `staged == false`) or unstages (when `staged == true`) a single hunk of `path`.
pub fn apply_hunk(root: &Path, path: &str, hunk_index: usize, staged: bool) -> Result<(), String> {
    use std::io::Write;
    use std::process::Stdio;
    if file_diff(root, path, staged)?.status == FileStatus::Untracked {
        // Untracked files can't be hunk-applied; stage the whole file.
        git(root, &["add", "--", path])?;
        return Ok(());
    }
    // The patch is cut out of git's own bytes: CR line endings, other encodings and missing
    // final newlines would not survive the parsed form.
    let old_path = find_rename_source(root, path, staged)?;
    let raw = raw_diff(root, path, old_path.as_deref(), staged)?;
    let parsed = parse_unified(&raw);
    let (Some(hunk), Some(span)) = (parsed.hunks.get(hunk_index), parsed.spans.get(hunk_index))
    else {
        return Err(format!("Hunk #{hunk_index} not found"));
    };
    let mut patch =
        patch_header(&raw[span.file.clone()]).ok_or("Could not read the diff's file header")?;
    patch.extend_from_slice(lone_hunk_header(hunk, staged).as_bytes());
    patch.extend_from_slice(&raw[span.body.clone()]);

    // Paths in the diff start at the top of the repository, so the patch is applied there.
    let top = git(root, &["rev-parse", "--show-toplevel"])?;
    let top = Path::new(OsStr::from_bytes(top.strip_suffix(b"\n").unwrap_or(&top)));
    let mut args = vec!["apply", "--cached", "--unidiff-zero", "--whitespace=nowarn"];
    if staged {
        args.push("--reverse");
    }
    let mut child = command(top)
        .args(&args)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(|e| format!("Failed to run git apply: {e}"))?;
    if let Some(mut stdin) = child.stdin.take() {
        stdin
            .write_all(&patch)
            .map_err(|e| format!("Failed to write patch: {e}"))?;
    }
    let out = child
        .wait_with_output()
        .map_err(|e| format!("Failed to wait for git apply: {e}"))?;
    if out.status.success() {
        Ok(())
    } else {
        Err(String::from_utf8_lossy(&out.stderr).trim().to_string())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::fs;
    use tempfile::TempDir;

    fn run(dir: &Path, args: &[&str]) {
        let out = Command::new("git")
            .current_dir(dir)
            .args(args)
            .output()
            .expect("git runs");
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
    }

    fn repo() -> TempDir {
        let dir = TempDir::new().expect("tempdir");
        run(dir.path(), &["init", "-q"]);
        run(dir.path(), &["config", "user.email", "t@example.com"]);
        run(dir.path(), &["config", "user.name", "Test"]);
        run(dir.path(), &["config", "commit.gpgsign", "false"]);
        dir
    }

    fn write(dir: &Path, name: &str, content: impl AsRef<[u8]>) {
        let p = dir.join(name);
        if let Some(parent) = p.parent() {
            fs::create_dir_all(parent).expect("mkdir");
        }
        fs::write(p, content).expect("write");
    }

    fn commit_all(dir: &Path) {
        run(dir, &["add", "-A"]);
        run(dir, &["commit", "-q", "-m", "c"]);
    }

    fn nos(h: &Hunk) -> Vec<(LineKind, Option<u32>, Option<u32>)> {
        h.lines
            .iter()
            .map(|l| (l.kind, l.old_no, l.new_no))
            .collect()
    }

    #[test]
    fn modified_line_numbers() {
        let d = repo();
        write(d.path(), "a.txt", "1\n2\n3\n4\n5\n");
        commit_all(d.path());
        write(d.path(), "a.txt", "1\n2\nthree\n4\n5\n");
        let diff = file_diff(d.path(), "a.txt", false).expect("diff");
        assert_eq!(diff.status, FileStatus::Modified);
        assert_eq!(diff.old_path, None);
        let h = &diff.hunks[0];
        assert_eq!(h.header, "@@ -1,5 +1,5 @@");
        assert_eq!(
            (h.old_start, h.old_lines, h.new_start, h.new_lines),
            (1, 5, 1, 5)
        );
        use LineKind::*;
        assert_eq!(
            nos(h),
            vec![
                (Context, Some(1), Some(1)),
                (Context, Some(2), Some(2)),
                (Del, Some(3), None),
                (Add, None, Some(3)),
                (Context, Some(4), Some(4)),
                (Context, Some(5), Some(5)),
            ]
        );
        assert_eq!(h.lines[2].text, "3");
        assert_eq!(h.lines[3].text, "three");
        // Not visible when staged.
        let staged = file_diff(d.path(), "a.txt", true).expect("diff");
        assert!(staged.hunks.is_empty());
    }

    #[test]
    fn added_staged() {
        let d = repo();
        write(d.path(), "seed.txt", "x\n");
        commit_all(d.path());
        write(d.path(), "n.txt", "a\nb\n");
        run(d.path(), &["add", "n.txt"]);
        let diff = file_diff(d.path(), "n.txt", true).expect("diff");
        assert_eq!(diff.status, FileStatus::Added);
        assert_eq!(diff.hunks[0].lines.len(), 2);
        assert_eq!(diff.hunks[0].lines[1].new_no, Some(2));
    }

    #[test]
    fn added_staged_unborn_head() {
        let d = repo();
        write(d.path(), "n.txt", "a\n");
        run(d.path(), &["add", "n.txt"]);
        let diff = file_diff(d.path(), "n.txt", true).expect("diff");
        assert_eq!(diff.status, FileStatus::Added);
        assert_eq!(diff.hunks.len(), 1);
    }

    #[test]
    fn untracked_files() {
        let d = repo();
        write(d.path(), "seed.txt", "x\n");
        commit_all(d.path());
        write(d.path(), "dir/new file.txt", "one\ntwo\nthree");
        let diff = file_diff(d.path(), "dir/new file.txt", false).expect("diff");
        assert_eq!(diff.status, FileStatus::Untracked);
        let h = &diff.hunks[0];
        assert_eq!(h.header, "@@ -0,0 +1,3 @@");
        assert_eq!(
            (h.old_start, h.old_lines, h.new_start, h.new_lines),
            (0, 0, 1, 3)
        );
        assert_eq!(h.lines.len(), 3);
        assert_eq!(h.lines[2].text, "three");
        assert_eq!(h.lines[2].new_no, Some(3));

        write(d.path(), "empty.txt", "");
        let e = file_diff(d.path(), "empty.txt", false).expect("diff");
        assert_eq!(e.status, FileStatus::Untracked);
        assert!(e.hunks.is_empty());

        write(d.path(), "bin.dat", [1u8, 0, 2]);
        let b = file_diff(d.path(), "bin.dat", false).expect("diff");
        assert_eq!(b.status, FileStatus::Binary);
        assert!(b.hunks.is_empty());
    }

    #[test]
    fn deleted_unstaged() {
        let d = repo();
        write(d.path(), "gone.txt", "a\nb\n");
        commit_all(d.path());
        fs::remove_file(d.path().join("gone.txt")).expect("rm");
        let diff = file_diff(d.path(), "gone.txt", false).expect("diff");
        assert_eq!(diff.status, FileStatus::Deleted);
        let h = &diff.hunks[0];
        assert_eq!((h.new_start, h.new_lines), (0, 0));
        assert!(
            h.lines
                .iter()
                .all(|l| l.kind == LineKind::Del && l.new_no.is_none())
        );
        assert_eq!(h.lines[1].old_no, Some(2));
    }

    #[test]
    fn renamed_with_change() {
        let d = repo();
        write(d.path(), "old name.txt", "a\nb\nc\nd\ne\nf\ng\nh\n");
        commit_all(d.path());
        run(d.path(), &["mv", "old name.txt", "new name.txt"]);
        write(d.path(), "new name.txt", "a\nb\nc\nd\ne\nf\ng\nH\n");
        run(d.path(), &["add", "-A"]);
        let diff = file_diff(d.path(), "new name.txt", true).expect("diff");
        assert_eq!(diff.status, FileStatus::Renamed);
        assert_eq!(diff.old_path.as_deref(), Some("old name.txt"));
        assert_eq!(diff.hunks.len(), 1);
        assert!(
            diff.hunks[0]
                .lines
                .iter()
                .any(|l| l.kind == LineKind::Add && l.text == "H")
        );
    }

    #[test]
    fn binary_tracked() {
        let d = repo();
        write(d.path(), "b.bin", [0u8, 1, 2, 3]);
        commit_all(d.path());
        write(d.path(), "b.bin", [0u8, 9, 9, 9, 9]);
        let diff = file_diff(d.path(), "b.bin", false).expect("diff");
        assert_eq!(diff.status, FileStatus::Binary);
        assert!(diff.hunks.is_empty());
    }

    #[test]
    fn no_newline_marker() {
        let d = repo();
        write(d.path(), "n.txt", "a\nb\nlast");
        commit_all(d.path());
        write(d.path(), "n.txt", "a\nb\nlast\nmore\n");
        let diff = file_diff(d.path(), "n.txt", false).expect("diff");
        let h = &diff.hunks[0];
        use LineKind::*;
        assert_eq!(
            nos(h),
            vec![
                (Context, Some(1), Some(1)),
                (Context, Some(2), Some(2)),
                (Del, Some(3), None),
                (Add, None, Some(3)),
                (Add, None, Some(4)),
            ]
        );
        assert!(h.lines.iter().all(|l| !l.text.starts_with('\\')));

        // Marker on the new side as well.
        commit_all(d.path());
        write(d.path(), "n.txt", "a\nb\nlast\nmore");
        let diff = file_diff(d.path(), "n.txt", false).expect("diff");
        let h = &diff.hunks[0];
        assert!(h.lines.iter().all(|l| !l.text.starts_with('\\')));
        assert_eq!(h.lines.last().and_then(|l| l.new_no), Some(4));
    }

    #[test]
    fn path_with_spaces() {
        let d = repo();
        write(d.path(), "with space.txt", "a\nb\n");
        commit_all(d.path());
        write(d.path(), "with space.txt", "a\nB\n");
        let diff = file_diff(d.path(), "with space.txt", false).expect("diff");
        assert_eq!(diff.status, FileStatus::Modified);
        assert_eq!(diff.path, "with space.txt");
        assert_eq!(diff.hunks.len(), 1);
    }

    #[test]
    fn invalid_paths() {
        let d = repo();
        for p in ["../x", "/abs", "a/../../x", ""] {
            assert_eq!(
                file_diff(d.path(), p, false).unwrap_err(),
                "Invalid relative path"
            );
        }
    }

    #[test]
    fn json_shape() {
        let d = repo();
        write(d.path(), "u.txt", "x\n");
        let diff = file_diff(d.path(), "u.txt", false).expect("diff");
        let v = serde_json::to_value(&diff).expect("json");
        assert_eq!(v["status"], "untracked");
        assert!(v.get("oldPath").is_none());
        assert_eq!(v["hunks"][0]["newStart"], 1);
        assert_eq!(v["hunks"][0]["lines"][0]["kind"], "add");
        assert!(v["hunks"][0]["lines"][0].get("oldNo").is_none());
        assert_eq!(v["hunks"][0]["lines"][0]["newNo"], 1);
    }

    #[test]
    fn parse_handwritten() {
        let text = "\
diff --git a/f b/f
index 1..2 100644
--- a/f
+++ b/f
@@ -1 +1 @@
-old
+new
\\ No newline at end of file
@@ -10,3 +10,4 @@ fn section()
 ctx
--- looks like a header
+++ also content
 tail
+extra
";
        let p = parse_unified(text.as_bytes());
        assert_eq!(p.status, None);
        assert!(!p.binary);
        assert_eq!(p.hunks.len(), 2);
        let h0 = &p.hunks[0];
        assert_eq!(
            (h0.old_start, h0.old_lines, h0.new_start, h0.new_lines),
            (1, 1, 1, 1)
        );
        assert_eq!(h0.lines.len(), 2);
        let h1 = &p.hunks[1];
        assert_eq!(h1.header, "@@ -10,3 +10,4 @@ fn section()");
        use LineKind::*;
        assert_eq!(
            nos(h1),
            vec![
                (Context, Some(10), Some(10)),
                (Del, Some(11), None),
                (Add, None, Some(11)),
                (Context, Some(12), Some(12)),
                (Add, None, Some(13)),
            ]
        );
        assert_eq!(h1.lines[1].text, "-- looks like a header");
    }

    #[test]
    fn parse_headers() {
        let p = parse_unified(
            b"diff --git a/x b/y\nsimilarity index 90%\nrename from x\nrename to y\n",
        );
        assert_eq!(p.status, Some(FileStatus::Renamed));
        assert_eq!(p.old_path.as_deref(), Some("x"));
        let p = parse_unified(
            b"diff --git a/x b/x\nnew file mode 100644\nBinary files /dev/null and b/x differ\n",
        );
        assert_eq!(p.status, Some(FileStatus::Added));
        assert!(p.binary);
        let p = parse_unified(
            b"diff --git a/x b/x\ndeleted file mode 100644\nGIT binary patch\nliteral 0\n",
        );
        assert_eq!(p.status, Some(FileStatus::Deleted));
        assert!(p.binary);
    }

    #[test]
    fn stage_and_unstage_single_hunk() {
        let dir = repo();
        let mut lines: Vec<String> = (1..=20).map(|i| format!("line {i}")).collect();
        fs::write(dir.path().join("f.txt"), lines.join("\n") + "\n").unwrap();
        run(dir.path(), &["add", "f.txt"]);
        run(dir.path(), &["commit", "-q", "-m", "init"]);

        lines[1] = "line 2 edited".into();
        lines[18] = "line 19 edited".into();
        fs::write(dir.path().join("f.txt"), lines.join("\n") + "\n").unwrap();

        let before = file_diff(dir.path(), "f.txt", false).unwrap();
        assert_eq!(before.hunks.len(), 2);

        apply_hunk(dir.path(), "f.txt", 0, false).unwrap();
        let staged = file_diff(dir.path(), "f.txt", true).unwrap();
        let unstaged = file_diff(dir.path(), "f.txt", false).unwrap();
        assert_eq!(staged.hunks.len(), 1);
        assert_eq!(unstaged.hunks.len(), 1);

        apply_hunk(dir.path(), "f.txt", 0, true).unwrap();
        let staged_after = file_diff(dir.path(), "f.txt", true).unwrap();
        assert_eq!(staged_after.hunks.len(), 0);
    }

    fn git_out(dir: &Path, args: &[&str]) -> Vec<u8> {
        git(dir, args).expect("git runs")
    }

    /// Stages every hunk one at a time (always the first one left), then unstages them again.
    fn round_trip(dir: &Path, name: &str, base: &[u8], edited: &[u8], hunks: usize) {
        write(dir, name, base);
        commit_all(dir);
        write(dir, name, edited);
        let object = format!(":./{name}");
        for left in (1..=hunks).rev() {
            assert_eq!(file_diff(dir, name, false).unwrap().hunks.len(), left);
            apply_hunk(dir, name, 0, false).unwrap();
        }
        assert_eq!(git_out(dir, &["cat-file", "blob", &object]), edited);
        assert!(file_diff(dir, name, false).unwrap().hunks.is_empty());
        for left in (1..=hunks).rev() {
            assert_eq!(file_diff(dir, name, true).unwrap().hunks.len(), left);
            apply_hunk(dir, name, left - 1, true).unwrap();
        }
        assert_eq!(git_out(dir, &["cat-file", "blob", &object]), base);
    }

    #[test]
    fn hunks_keep_crlf_missing_newlines_and_other_encodings() {
        let d = repo();
        run(d.path(), &["config", "core.autocrlf", "false"]);
        // Mnemonic or missing a/ b/ prefixes in the user's config must not matter.
        run(d.path(), &["config", "diff.noprefix", "true"]);
        let lines = |edit: &[(usize, &str)], eol: &str| -> String {
            (1..=30)
                .map(|n| {
                    let text = edit.iter().find(|(at, _)| *at == n);
                    text.map_or(format!("line {n}"), |(_, t)| t.to_string()) + eol
                })
                .collect()
        };
        let crlf = lines(&[], "\r\n");
        let crlf_edit = lines(&[(2, "two"), (29, "x\r\ny")], "\r\n");
        round_trip(
            d.path(),
            "crlf.txt",
            crlf.as_bytes(),
            crlf_edit.as_bytes(),
            2,
        );
        // Only the line endings differ.
        round_trip(d.path(), "eol.txt", b"a\nb\n", b"a\r\nb\n", 1);
        let (old, new) = (lines(&[], "\n"), lines(&[(1, "one"), (30, "last")], "\n"));
        for (name, a, b) in [
            ("both.txt", old.trim_end(), new.trim_end()),
            ("added newline.txt", old.trim_end(), new.as_str()),
            ("lost.txt", old.as_str(), new.trim_end()),
        ] {
            round_trip(d.path(), name, a.as_bytes(), b.as_bytes(), 2);
        }
        round_trip(
            d.path(),
            "latin1 \u{e9}\t\"q\".txt",
            b"caf\xe9\nb\n",
            b"th\xe9\nb\n",
            1,
        );
    }

    #[test]
    fn a_lone_hunk_lands_on_its_own_copy_of_repeated_text() {
        let d = repo();
        let block = "{\n  a\n  b\n  c\n}\n";
        let base = block.repeat(12);
        write(d.path(), "f.txt", &base);
        commit_all(d.path());
        // Ten new lines at the top shift the new side by two blocks; the second edit is
        // surrounded by text that looks the same everywhere.
        let edited = format!("{}{}", "new\n".repeat(10), base);
        let at = edited.len() - 3 * block.len();
        let edited = format!(
            "{}{}",
            &edited[..at],
            edited[at..].replacen("  b\n", "  B\n", 1)
        );
        write(d.path(), "f.txt", &edited);
        assert_eq!(file_diff(d.path(), "f.txt", false).unwrap().hunks.len(), 2);
        apply_hunk(d.path(), "f.txt", 1, false).unwrap();
        let at = base.len() - 3 * block.len();
        let expected = format!(
            "{}{}",
            &base[..at],
            base[at..].replacen("  b\n", "  B\n", 1)
        );
        assert_eq!(
            String::from_utf8(git_out(d.path(), &["cat-file", "blob", ":f.txt"])).unwrap(),
            expected
        );
        // Reverse: with both staged, unstaging the second one leaves only the first.
        run(d.path(), &["add", "-A"]);
        apply_hunk(d.path(), "f.txt", 1, true).unwrap();
        assert_eq!(
            String::from_utf8(git_out(d.path(), &["cat-file", "blob", ":f.txt"])).unwrap(),
            format!("{}{}", "new\n".repeat(10), base)
        );
    }

    #[test]
    fn hunks_of_created_deleted_and_renamed_files() {
        let d = repo();
        let text: String = (1..=30).map(|n| format!("line {n}\n")).collect();
        write(d.path(), "gone.txt", "a\nb\n");
        write(d.path(), "old.txt", &text);
        commit_all(d.path());
        let status = || {
            String::from_utf8(git_out(d.path(), &["status", "--porcelain=v1", "-uall"])).unwrap()
        };
        fs::remove_file(d.path().join("gone.txt")).unwrap();
        apply_hunk(d.path(), "gone.txt", 0, false).unwrap();
        assert_eq!(status(), "D  gone.txt\n");
        apply_hunk(d.path(), "gone.txt", 0, true).unwrap();
        assert_eq!(status(), " D gone.txt\n");
        run(d.path(), &["checkout", "--", "gone.txt"]);

        write(d.path(), "new.txt", "x\ny\n");
        apply_hunk(d.path(), "new.txt", 0, false).unwrap();
        assert_eq!(status(), "A  new.txt\n");
        apply_hunk(d.path(), "new.txt", 0, true).unwrap();
        assert_eq!(status(), "?? new.txt\n");
        fs::remove_file(d.path().join("new.txt")).unwrap();

        // One hunk of a staged rename goes back; the rename and the other hunk stay.
        run(d.path(), &["mv", "old.txt", "moved file.txt"]);
        let edited = text
            .replace("line 2\n", "two\n")
            .replace("line 29\n", "x\n");
        write(d.path(), "moved file.txt", &edited);
        run(d.path(), &["add", "-A"]);
        apply_hunk(d.path(), "moved file.txt", 0, true).unwrap();
        assert_eq!(status(), "RM old.txt -> \"moved file.txt\"\n");
        assert_eq!(
            git_out(d.path(), &["cat-file", "blob", ":moved file.txt"]),
            text.replace("line 29\n", "x\n").as_bytes()
        );
    }

    #[test]
    fn subfolder_paths_never_reach_the_same_name_at_the_top() {
        let d = repo();
        let sub = d.path().join("my app");
        write(d.path(), "README.md", "top\n");
        write(&sub, "README.md", "sub\n");
        write(&sub, "old name.txt", "a\nb\nc\nd\ne\nf\ng\nh\n");
        commit_all(d.path());
        write(d.path(), "README.md", "top edited\n");
        write(&sub, "README.md", "sub edited\n");
        let diff = file_diff(&sub, "README.md", false).unwrap();
        assert_eq!(diff.path, "README.md");
        assert_eq!(diff.hunks[0].lines[1].text, "sub edited");
        apply_hunk(&sub, "README.md", 0, false).unwrap();
        let staged = || git_out(d.path(), &["diff", "--cached", "--name-only", "-z"]);
        assert_eq!(staged(), b"my app/README.md\0");
        apply_hunk(&sub, "README.md", 0, true).unwrap();
        assert_eq!(staged(), b"");

        run(&sub, &["mv", "old name.txt", "new name.txt"]);
        write(&sub, "new name.txt", "a\nb\nc\nd\ne\nf\ng\nH\n");
        run(&sub, &["add", "new name.txt"]);
        let diff = file_diff(&sub, "new name.txt", true).unwrap();
        assert_eq!(diff.status, FileStatus::Renamed);
        assert_eq!(diff.old_path.as_deref(), Some("old name.txt"));
        apply_hunk(&sub, "new name.txt", 0, true).unwrap();
        assert!(
            file_diff(&sub, "new name.txt", true)
                .unwrap()
                .hunks
                .is_empty()
        );
    }
}
