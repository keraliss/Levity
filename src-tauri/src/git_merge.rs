//! Merge conflicts: what is in progress, resolving single files, starting, finishing and
//! aborting. Paths going in and out are relative to the open folder, which may be a subfolder
//! of the repository.

use crate::{Reply, Workspace, blocking, fs_safe, git_command, git_diff, git_error, git_slow_in};
use serde::Serialize;
use std::{
    collections::HashSet,
    path::{Component, Path, PathBuf},
};
use tauri::State;

/// The same limit as opening a file in the editor.
const MAX_TEXT: u64 = 2_000_000;
/// Without it git may stage files by itself that it solved like an earlier conflict, and the
/// merge would stop with nothing to look at.
const NO_AUTO_STAGE: [&str; 2] = ["-c", "rerere.autoUpdate=false"];

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Kind {
    Merge,
    Rebase,
    CherryPick,
    Revert,
    Other,
}
impl Kind {
    /// The git command, which is also how messages call it.
    fn name(self) -> &'static str {
        match self {
            Kind::Merge | Kind::Other => "merge",
            Kind::Rebase => "rebase",
            Kind::CherryPick => "cherry-pick",
            Kind::Revert => "revert",
        }
    }
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeState {
    kind: Kind,
    other: Option<String>,
    conflicts: Vec<Conflict>,
    outside: usize,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Conflict {
    path: String,
    code: String,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct ConflictFile {
    path: String,
    code: String,
    text: Option<String>,
    has_ours: bool,
    has_theirs: bool,
}

#[derive(Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct MergeOutcome {
    conflicts: bool,
    message: String,
}

/// Mode and object of one version of a conflicted file.
#[derive(Clone, Debug)]
struct Version {
    mode: String,
    object: String,
}
impl Version {
    fn is_submodule(&self) -> bool {
        self.mode == "160000"
    }
    fn is_file(&self) -> bool {
        self.mode.starts_with("100")
    }
}

#[derive(Debug)]
struct Unmerged {
    /// From the top of the repository.
    path: String,
    /// The common ancestor, ours and theirs.
    versions: [Option<Version>; 3],
}
impl Unmerged {
    fn code(&self) -> &'static str {
        match self.versions.each_ref().map(Option::is_some) {
            [true, true, true] => "UU",
            [false, true, true] => "AA",
            [true, false, true] => "DU",
            [true, true, false] => "UD",
            [false, true, false] => "AU",
            [false, false, true] => "UA",
            [_, false, false] => "DD",
        }
    }
    fn has_submodule(&self) -> bool {
        self.versions.iter().flatten().any(Version::is_submodule)
    }
    fn only_files(&self) -> bool {
        self.versions.iter().flatten().all(Version::is_file)
    }
}

struct Repo {
    top: PathBuf,
    git_dir: PathBuf,
    /// Where the open folder sits in the repository: `""` at the top, else like `apps/web/`.
    prefix: String,
    /// `Other` is `git am`, which this app cannot continue.
    operation: Option<Kind>,
    unmerged: Vec<Unmerged>,
}

/// Quick git commands that only look.
fn read_git(dir: &Path, args: &[&str]) -> Reply<String> {
    let out = git_command(dir)
        .env("GIT_OPTIONAL_LOCKS", "0")
        .args(args)
        .output()
        .map_err(|e| e.to_string())?;
    if !out.status.success() {
        return Err(git_error(&out));
    }
    Ok(String::from_utf8_lossy(&out.stdout).into_owned())
}

/// The output of a `-z` command.
fn read_paths(dir: &Path, args: &[&str]) -> Reply<Vec<String>> {
    let raw = read_git(dir, args)?;
    Ok(raw.split_terminator('\0').map(String::from).collect())
}

/// Reads `git ls-files -u -z`: `mode object stage\tpath`, one entry per version.
fn parse_unmerged(raw: &str) -> Vec<Unmerged> {
    let mut list: Vec<Unmerged> = Vec::new();
    for entry in raw.split_terminator('\0') {
        let Some((info, path)) = entry.split_once('\t') else {
            continue;
        };
        let info: Vec<&str> = info.split(' ').collect();
        let [mode, object, stage @ ("1" | "2" | "3")] = info[..] else {
            continue;
        };
        if list.last().is_none_or(|last| last.path != path) {
            list.push(Unmerged {
                path: path.to_owned(),
                versions: [None, None, None],
            });
        }
        let at = usize::from(stage.as_bytes()[0] - b'1');
        if let Some(file) = list.last_mut() {
            file.versions[at] = Some(Version {
                mode: mode.to_owned(),
                object: object.to_owned(),
            });
        }
    }
    list
}

fn first_line(path: PathBuf) -> Option<String> {
    let bytes = std::fs::read(path).ok()?;
    let text = String::from_utf8_lossy(&bytes);
    let line = text.lines().next()?.trim();
    (!line.is_empty()).then(|| line.to_owned())
}

fn operation_in(git_dir: &Path) -> Option<Kind> {
    let has = |name: &str| git_dir.join(name).exists();
    // A rebase can have the other marks too while it stands at a step.
    if has("rebase-apply/applying") {
        Some(Kind::Other)
    } else if has("rebase-merge") || has("rebase-apply") {
        Some(Kind::Rebase)
    } else if has("MERGE_HEAD") {
        Some(Kind::Merge)
    } else if has("CHERRY_PICK_HEAD") {
        Some(Kind::CherryPick)
    } else if has("REVERT_HEAD") {
        Some(Kind::Revert)
    } else {
        // Between two commits of a longer cherry-pick or revert.
        let todo = first_line(git_dir.join("sequencer/todo"))?;
        match todo.split(' ').next() {
            Some("pick") => Some(Kind::CherryPick),
            Some("revert") => Some(Kind::Revert),
            _ => None,
        }
    }
}

impl Repo {
    fn read(dir: &Path) -> Reply<Repo> {
        let raw = read_git(
            dir,
            &["rev-parse", "--show-toplevel", "--git-dir", "--show-prefix"],
        )?;
        let mut lines = raw.lines();
        let mut line = || lines.next().unwrap_or_default().to_owned();
        let top = PathBuf::from(line());
        let git_dir = dir.join(line());
        let prefix = line();
        let unmerged = parse_unmerged(&read_git(&top, &["ls-files", "-u", "-z"])?);
        Ok(Repo {
            operation: operation_in(&git_dir),
            top,
            git_dir,
            prefix,
            unmerged,
        })
    }

    /// "a.txt and 2 more", with the files of the open folder first.
    fn name_files<'a>(&self, paths: impl IntoIterator<Item = &'a str>) -> String {
        let (inside, outside): (Vec<_>, Vec<_>) = paths
            .into_iter()
            .partition(|path| path.starts_with(&self.prefix));
        let count = inside.len() + outside.len();
        let first = match inside.first() {
            Some(path) => &path[self.prefix.len()..],
            None => outside.first().copied().unwrap_or_default(),
        };
        match count {
            0 | 1 => first.to_owned(),
            n => format!("{first} and {} more", n - 1),
        }
    }

    fn name_unmerged(&self) -> String {
        self.name_files(self.unmerged.iter().map(|file| file.path.as_str()))
    }

    fn refuse_unmerged(&self) -> Reply<()> {
        if self.unmerged.is_empty() {
            return Ok(());
        }
        let mut text = format!("Resolve the conflicts first: {}", self.name_unmerged());
        if !self
            .unmerged
            .iter()
            .any(|f| f.path.starts_with(&self.prefix))
        {
            text.push_str(". Open the repository's top folder to do that.");
        }
        Err(text)
    }

    fn unmerged_file(&self, path: &str) -> Reply<&Unmerged> {
        git_diff::validate_relative(path)?;
        let full = format!("{}{path}", self.prefix);
        self.unmerged
            .iter()
            .find(|file| file.path == full)
            .ok_or_else(|| format!("{path} has no conflict any more"))
    }

    /// The operation to finish or abort.
    fn known_operation(&self) -> Reply<Kind> {
        match self.operation {
            Some(Kind::Other) => Err(
                "Patches are being applied with git am. Finish or abort that in a terminal.".into(),
            ),
            Some(kind) => Ok(kind),
            None if self.unmerged.is_empty() => Err("No merge is in progress".into()),
            None => Err(
                "These conflicts do not come from a merge, so there is nothing to finish or abort. Resolve the files instead."
                    .into(),
            ),
        }
    }

    /// The commit that a cherry-pick, revert or rebase stopped at.
    fn picked(&self) -> Option<&'static str> {
        ["CHERRY_PICK_HEAD", "REVERT_HEAD"]
            .into_iter()
            .find(|name| self.git_dir.join(name).exists())
    }

    /// Changes whenever the operation moves on to its next commit.
    fn step(&self) -> Option<String> {
        ["rebase-merge/msgnum", "rebase-apply/next"]
            .into_iter()
            .chain(self.picked())
            .find_map(|name| first_line(self.git_dir.join(name)))
    }

    /// Whether the current step has nothing left to commit.
    fn is_empty_step(&self) -> bool {
        (self.picked().is_some() || self.git_dir.join("rebase-apply").exists())
            && read_git(&self.top, &["diff", "--cached", "--quiet", "HEAD"]).is_ok()
    }

    /// Skipping drops the step, so its result must not be waiting unstaged in the folder.
    fn refuse_unstaged_step(&self) -> Reply<()> {
        let mut unstaged = read_paths(
            &self.top,
            &[
                "diff",
                "--name-only",
                "--no-renames",
                "--ignore-submodules",
                "-z",
            ],
        )?;
        if let Some(picked) = self.picked() {
            let args = [
                "diff-tree",
                "-r",
                "--root",
                "--no-commit-id",
                "--name-only",
                "-z",
                picked,
            ];
            let step: HashSet<String> = read_paths(&self.top, &args)?.into_iter().collect();
            unstaged.retain(|path| step.contains(path));
        }
        if unstaged.is_empty() {
            return Ok(());
        }
        Err(format!(
            "Stage or discard your changes first: {}",
            self.name_files(unstaged.iter().map(String::as_str))
        ))
    }

    /// Aborting resets every file that is staged (a rebase: every changed one), also those that
    /// have nothing to do with the merge. Git does that without asking.
    fn refuse_losing_other_work(&self, kind: Kind) -> Reply<()> {
        let mut args = vec!["diff", "--name-only", "--no-renames", "--ignore-submodules"];
        if kind != Kind::Rebase {
            args.push("--cached");
        }
        args.extend(["-z", "HEAD"]);
        let changed = read_paths(&self.top, &args)?;
        // Git's own result of the merge, before anyone resolved something.
        let args = ["diff-tree", "-r", "--name-only", "-z", "HEAD", "AUTO_MERGE"];
        let mut merged: HashSet<String> = match read_paths(&self.top, &args) {
            Ok(paths) => paths.into_iter().collect(),
            // An older git does not tell, and the merge must stay possible to abort.
            Err(_) if kind == Kind::Merge || self.picked().is_some() => return Ok(()),
            Err(_) => HashSet::new(),
        };
        let resolved = read_git(&self.top, &["ls-files", "--resolve-undo", "-z"])?;
        merged.extend(parse_unmerged(&resolved).into_iter().map(|f| f.path));
        merged.extend(self.unmerged.iter().map(|f| f.path.clone()));
        let other: Vec<&str> = changed
            .iter()
            .map(String::as_str)
            .filter(|path| !merged.contains(*path))
            .collect();
        if other.is_empty() {
            return Ok(());
        }
        let files = self.name_files(other);
        let name = kind.name();
        Err(if kind == Kind::Rebase {
            format!(
                "Aborting the rebase would delete changes that are not part of it: {files}. Stash or discard them first."
            )
        } else {
            format!(
                "Aborting the {name} would delete changes that are not part of it: {files}. Unstage them first."
            )
        })
    }
}

/// The name in git's own `Merge branch 'x' into y`.
fn quoted_name(message: &str) -> Option<&str> {
    let rest = message.strip_prefix("Merge ")?.split_once('\'')?.1;
    let end = rest
        .find("' ")
        .or_else(|| rest.ends_with('\'').then(|| rest.len() - 1))?;
    Some(&rest[..end]).filter(|name| !name.is_empty())
}

/// A branch that is exactly at `commit`.
fn branch_at(dir: &Path, commit: &str) -> Option<String> {
    // `origin/HEAD` only points at another branch.
    let format = "--format=%(if)%(symref)%(then)%(else)%(refname:short)%(end)";
    let at = format!("--points-at={commit}");
    let raw = read_git(
        dir,
        &["for-each-ref", &at, format, "refs/remotes", "refs/heads"],
    )
    .ok()?;
    raw.lines().find(|l| !l.is_empty()).map(String::from)
}

/// What is being merged in, for people.
fn other_name(repo: &Repo, kind: Kind) -> Option<String> {
    match kind {
        Kind::Merge => {
            let commit = first_line(repo.git_dir.join("MERGE_HEAD"))?;
            let message = first_line(repo.git_dir.join("MERGE_MSG")).unwrap_or_default();
            let name = quoted_name(&message);
            // A pull says `'main' of <address>`, which reads like the local branch.
            let clear = !message.contains("' of ") && !message.starts_with("Merge commit");
            name.filter(|_| clear)
                .map(String::from)
                .or_else(|| branch_at(&repo.top, &commit))
                .or_else(|| name.map(String::from))
                .or_else(|| commit.get(..7).map(String::from))
        }
        Kind::Rebase => ["rebase-merge/head-name", "rebase-apply/head-name"]
            .into_iter()
            .find_map(|name| first_line(repo.git_dir.join(name)))?
            .strip_prefix("refs/heads/")
            .map(String::from),
        Kind::CherryPick | Kind::Revert => {
            let args = ["log", "-1", "--no-show-signature", "--format=%h %s"];
            let raw = read_git(&repo.top, &[&args[..], &[repo.picked()?]].concat()).ok()?;
            Some(raw.trim().to_owned()).filter(|name| !name.is_empty())
        }
        Kind::Other => None,
    }
}

fn merge_state(dir: &Path) -> Reply<Option<MergeState>> {
    let repo = Repo::read(dir)?;
    let kind = repo.operation.unwrap_or(Kind::Other);
    if kind == Kind::Other && repo.unmerged.is_empty() {
        return Ok(None);
    }
    let conflicts: Vec<Conflict> = repo
        .unmerged
        .iter()
        .filter_map(|file| {
            Some(Conflict {
                path: file.path.strip_prefix(&repo.prefix)?.to_owned(),
                code: file.code().to_owned(),
            })
        })
        .collect();
    Ok(Some(MergeState {
        kind,
        other: other_name(&repo, kind),
        outside: repo.unmerged.len() - conflicts.len(),
        conflicts,
    }))
}

/// Where `path` is on disk, without following a link at its end. `None`: its folder is gone.
fn on_disk(dir: &Path, path: &str) -> Option<PathBuf> {
    let rel = Path::new(path);
    let name = rel.file_name()?;
    let parent = levity::paths::resolve(dir, rel.parent()?).ok()?;
    Some(parent.join(name))
}

/// The bytes of a regular file, `None` for anything else.
fn read_regular(dir: &Path, path: &str, limit: u64) -> Option<Vec<u8>> {
    let path = on_disk(dir, path)?;
    let meta = path.symlink_metadata().ok()?;
    if !meta.is_file() || meta.len() > limit {
        return None;
    }
    std::fs::read(path).ok()
}

/// A bare `=======` is fine: it also underlines headings in Markdown.
fn has_markers(bytes: &[u8]) -> bool {
    bytes
        .split(|b| *b == b'\n')
        .any(|line| line.starts_with(b"<<<<<<< ") || line.starts_with(b">>>>>>> "))
}

fn conflict_file(dir: &Path, path: &str) -> Reply<ConflictFile> {
    let repo = Repo::read(dir)?;
    let file = repo.unmerged_file(path)?;
    let text = read_regular(dir, path, MAX_TEXT)
        .filter(|bytes| file.only_files() && !bytes.contains(&0))
        .and_then(|bytes| String::from_utf8(bytes).ok());
    Ok(ConflictFile {
        path: path.to_owned(),
        code: file.code().to_owned(),
        text,
        has_ours: file.versions[1].is_some(),
        has_theirs: file.versions[2].is_some(),
    })
}

fn resolve(
    dir: &Path,
    path: &str,
    how: &str,
    text: Option<&str>,
    base_sha256: Option<&str>,
) -> Reply<()> {
    let repo = Repo::read(dir)?;
    let file = repo.unmerged_file(path)?;
    match how {
        "text" => {
            let text = text.ok_or("Missing text")?;
            write_text(dir, path, file, text, base_sha256)
        }
        "ours" | "theirs" => {
            if let Some(expected) = base_sha256 {
                let now =
                    read_regular(dir, path, u64::MAX).ok_or_else(|| changed("was deleted"))?;
                if fs_safe::sha256_hex(&now) != expected {
                    return Err(changed("has changed"));
                }
            }
            take_side(dir, path, file, how)
        }
        _ => Err("Unsupported way to resolve a conflict".into()),
    }
}

/// The words of a refused save, which the UI knows by their prefix.
fn changed(what: &str) -> String {
    format!(
        "{}File {what} on disk since you opened it.",
        fs_safe::CONFLICT_PREFIX
    )
}

fn write_text(
    dir: &Path,
    path: &str,
    file: &Unmerged,
    text: &str,
    base_sha256: Option<&str>,
) -> Reply<()> {
    if has_markers(text.as_bytes()) {
        return Err(format!(
            "{path} still has conflict markers (<<<<<<< or >>>>>>>). Remove them first."
        ));
    }
    // Writing would follow a link and change another file.
    let is_link = on_disk(dir, path).is_some_and(|path| path.is_symlink());
    if is_link || !file.only_files() {
        return Err(format!(
            "{path} is a link or submodule. Choose one of the two sides."
        ));
    }
    fs_safe::write_workspace_file(dir, Path::new(path), text.as_bytes(), base_sha256)?;
    crate::git_in(dir, &["add", "--", path]).map(|_| ())
}

fn take_side(dir: &Path, path: &str, file: &Unmerged, side: &str) -> Reply<()> {
    let version = &file.versions[if side == "ours" { 1 } else { 2 }];
    let git = |args: &[&str]| crate::git_in(dir, args).map(|_| ());
    // The folder of a submodule is left as it is: it can hold work of its own.
    if file.has_submodule() {
        return match version {
            Some(v) => {
                let entry = format!("{},{},{}", v.mode, v.object, file.path);
                git(&["update-index", "--cacheinfo", &entry])
            }
            None => git(&["update-index", "--force-remove", "--", path]),
        };
    }
    // Git would delete a folder in the way, with everything in it.
    if on_disk(dir, path).is_some_and(|path| path.is_dir() && !path.is_symlink()) {
        return Err(format!(
            "There is a folder at {path}. Move it away first, then choose again."
        ));
    }
    if version.is_none() {
        return git(&["rm", "-q", "-f", "--", path]);
    }
    git(&["restore", &format!("--{side}"), "--worktree", "--", path])?;
    git(&["add", "--", path])
}

/// Stops a commit while files are unmerged.
pub fn refuse_unmerged(dir: &Path) -> Reply<()> {
    Repo::read(dir)?.refuse_unmerged()
}

/// Stops staging, unstaging and discarding from hiding a conflict that is not resolved: git
/// takes any of them as the resolution, or answers with a riddle.
pub fn check_index_action(dir: &Path, action: &str, path: Option<&str>) -> Reply<()> {
    let repo = Repo::read(dir)?;
    let target: PathBuf = Path::new(&repo.prefix)
        .join(path.unwrap_or_default())
        .components()
        .filter(|c| matches!(c, Component::Normal(_)))
        .collect();
    let staging = action.starts_with("stage");
    let blocked: Vec<&str> = repo
        .unmerged
        .iter()
        .filter(|file| Path::new(&file.path).starts_with(&target))
        .filter(|file| {
            if !staging {
                return true;
            }
            let bytes = read_regular(&repo.top, &file.path, u64::MAX);
            // Someone who stages just this file has decided. For a whole folder, only files
            // that were clearly edited count: there is no telling for a binary or deleted one.
            let undecided = Path::new(&file.path) != target
                && (!matches!(file.code(), "UU" | "AA")
                    || !file.only_files()
                    || bytes.as_ref().is_none_or(|b| b.contains(&0)));
            undecided || bytes.is_some_and(|b| has_markers(&b))
        })
        .map(|file| file.path.as_str())
        .collect();
    if blocked.is_empty() {
        return Ok(());
    }
    Err(format!(
        "Resolve the conflicts first: {}",
        repo.name_files(blocked)
    ))
}

async fn read_repo(dir: &Path) -> Reply<Repo> {
    let dir = dir.to_owned();
    blocking(move || Repo::read(&dir)).await
}

/// Git replaces ignored files (`.env`) without asking when a merge brings a file of that name.
fn refuse_overwriting_ignored(repo: &Repo, commit: &str) -> Reply<()> {
    let added = [
        "diff-tree",
        "-r",
        "--name-only",
        "--diff-filter=A",
        "-z",
        "HEAD",
        commit,
    ];
    let added = read_paths(&repo.top, &added)
        // No commits here yet.
        .or_else(|_| read_paths(&repo.top, &["ls-tree", "-r", "--name-only", "-z", commit]))?;
    let present: Vec<&str> = added
        .iter()
        .map(String::as_str)
        .filter(|path| repo.top.join(path).symlink_metadata().is_ok())
        .collect();
    if present.is_empty() {
        return Ok(());
    }
    let mut args = vec![
        "ls-files",
        "--others",
        "--ignored",
        "--exclude-standard",
        "-z",
        "--",
    ];
    args.extend(present);
    let ignored = read_paths(&repo.top, &args)?;
    if ignored.is_empty() {
        return Ok(());
    }
    Err(format!(
        "The merge would overwrite files that git ignores here: {}. Move or rename them first.",
        repo.name_files(ignored.iter().map(String::as_str))
    ))
}

async fn start(dir: PathBuf, branch: Option<String>) -> Reply<MergeOutcome> {
    if branch
        .as_ref()
        .is_some_and(|b| b.trim().is_empty() || b.starts_with('-'))
    {
        return Err("Invalid branch name".into());
    }
    let repo = read_repo(&dir).await?;
    if let Some(kind) = repo.operation {
        let name = match kind {
            Kind::Other => "git am",
            kind => kind.name(),
        };
        return Err(format!(
            "A {name} is already in progress. Finish or abort it first."
        ));
    }
    repo.refuse_unmerged()?;
    let target = match branch {
        Some(branch) => branch,
        None => {
            let folder = dir.clone();
            let upstream =
                blocking(move || read_git(&folder, &["rev-parse", "--abbrev-ref", "@{u}"])).await?;
            // Not `git pull`: what it is about to merge must be known first, to check for
            // ignored files in the way.
            git_slow_in(dir.clone(), &["fetch"]).await?;
            upstream.trim().to_owned()
        }
    };
    let name = target.clone();
    let (before, fast_forward) = blocking(move || {
        let commit = format!("{name}^{{commit}}");
        let commit = read_git(&repo.top, &["rev-parse", "--verify", "--quiet", &commit])
            .map_err(|_| format!("There is no branch or commit named {name}"))?;
        refuse_overwriting_ignored(&repo, commit.trim())?;
        // `--ff` lifts an `only` from the settings; a wish for merge commits is kept.
        let setting = read_git(&repo.top, &["config", "--type=bool", "--get", "merge.ff"]);
        let never = setting.is_ok_and(|value| value.trim() == "false");
        Ok((head(&repo.top), if never { "--no-ff" } else { "--ff" }))
    })
    .await?;
    let args = [
        &NO_AUTO_STAGE[..],
        &["merge", "--no-edit", fast_forward, "--", &target],
    ]
    .concat();
    let result = git_slow_in(dir.clone(), &args).await;
    let repo = read_repo(&dir).await?;
    if !repo.unmerged.is_empty() {
        let files = repo.name_unmerged();
        return Ok(MergeOutcome {
            conflicts: true,
            message: match repo.operation {
                Some(_) => format!("Merging {target} has conflicts: {files}"),
                None => saved_changes_conflict(&format!("Merged {target}"), &files),
            },
        });
    }
    if let Err(e) = result {
        return Err(match repo.operation {
            // For example a hook or the signing failed.
            Some(_) => format!(
                "{e}\n\nThe merge is ready but not committed. Finish it to try again, or abort it."
            ),
            None => e,
        });
    }
    let unchanged = blocking(move || Ok(head(&repo.top) == before)).await?;
    Ok(MergeOutcome {
        conflicts: false,
        message: if unchanged && repo.operation.is_none() {
            "Already up to date".into()
        } else {
            format!("Merged {target}")
        },
    })
}

fn head(dir: &Path) -> Option<String> {
    read_git(dir, &["rev-parse", "--verify", "--quiet", "HEAD"]).ok()
}

/// With `autoStash` on, git puts unsaved changes back at the end, which can conflict.
fn saved_changes_conflict(done: &str, files: &str) -> String {
    format!("{done}, but your own unsaved changes now conflict with it: {files}")
}

/// The answer once nothing is in progress any more.
fn ended(repo: &Repo, done: String) -> String {
    if repo.unmerged.is_empty() {
        done
    } else {
        saved_changes_conflict(&done, &repo.name_unmerged())
    }
}

async fn finish(dir: PathBuf) -> Reply<String> {
    let mut repo = read_repo(&dir).await?;
    let kind = repo.known_operation()?;
    repo.refuse_unmerged()?;
    if kind == Kind::Merge {
        // Git lists the conflicts as comments in its message; they only go away with `strip`.
        git_slow_in(dir.clone(), &["commit", "--no-edit", "--cleanup=strip"]).await?;
        return Ok(ended(&read_repo(&dir).await?, "Merge finished".into()));
    }
    let name = kind.name();
    loop {
        let step = repo.step();
        // A rebase drops an empty step on `--continue`, except its older `apply` way.
        let skip = blocking(move || {
            let skip = !repo.git_dir.join("rebase-merge").exists() && repo.is_empty_step();
            if skip {
                repo.refuse_unstaged_step()?;
            }
            Ok(skip)
        })
        .await?;
        let go_on = if skip { "--skip" } else { "--continue" };
        let args = [&NO_AUTO_STAGE[..], &[name, go_on]].concat();
        let result = git_slow_in(dir.clone(), &args).await;
        repo = read_repo(&dir).await?;
        if repo.operation.is_none() && result.is_ok() {
            let done = if skip {
                format!(
                    "Nothing was left to commit, so that step was skipped. The {name} is finished"
                )
            } else {
                format!("The {name} is finished")
            };
            return Ok(ended(&repo, done));
        }
        if !repo.unmerged.is_empty() {
            return Ok(format!(
                "The next commit has conflicts too: {}",
                repo.name_unmerged()
            ));
        }
        let Err(e) = result else {
            return Ok(format!(
                "The {name} stopped at its next step. Finish it again to go on."
            ));
        };
        // Git also stops at a later commit that turns out empty. Anything else is a failure.
        let moved = repo.step() != step;
        let (back, empty) = blocking(move || {
            let empty = repo.picked().is_some() && repo.is_empty_step();
            Ok((repo, empty))
        })
        .await?;
        repo = back;
        if !(moved && empty) {
            return Err(e);
        }
    }
}

async fn abort(dir: PathBuf) -> Reply<String> {
    let repo = read_repo(&dir).await?;
    let kind = repo.known_operation()?;
    blocking(move || repo.refuse_losing_other_work(kind)).await?;
    let name = kind.name();
    git_slow_in(dir.clone(), &[name, "--abort"]).await?;
    Ok(ended(
        &read_repo(&dir).await?,
        format!("The {name} is aborted"),
    ))
}

#[tauri::command]
pub async fn git_merge_state(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<Option<MergeState>> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || merge_state(&dir)).await
}
#[tauri::command]
pub async fn git_conflict_file(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    project_path: Option<String>,
) -> Reply<ConflictFile> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || conflict_file(&dir, &path)).await
}
#[tauri::command]
pub async fn git_conflict_resolve(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    path: String,
    how: String,
    text: Option<String>,
    base_sha256: Option<String>,
    project_path: Option<String>,
) -> Reply<()> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    blocking(move || resolve(&dir, &path, &how, text.as_deref(), base_sha256.as_deref())).await
}
#[tauri::command]
pub async fn git_merge_start(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    branch: Option<String>,
    project_path: Option<String>,
) -> Reply<MergeOutcome> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    start(dir, branch).await
}
#[tauri::command]
pub async fn git_merge_finish(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    finish(dir).await
}
#[tauri::command]
pub async fn git_merge_abort(
    window: tauri::WebviewWindow,
    state: State<'_, Workspace>,
    project_path: Option<String>,
) -> Reply<String> {
    let dir = state.resolve_root(window.label(), project_path.as_deref())?;
    abort(dir).await
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{git_in, git_index_action, prepare_commit};
    use tempfile::TempDir;

    fn git(dir: &Path, args: &[&str]) -> String {
        git_in(dir, args).unwrap_or_else(|e| panic!("git {args:?}: {e}"))
    }
    fn write(dir: &Path, file: &str, content: impl AsRef<[u8]>) {
        let path = dir.join(file);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(path, content).unwrap();
    }
    fn read(dir: &Path, file: &str) -> String {
        std::fs::read_to_string(dir.join(file)).unwrap()
    }
    /// Nothing here may depend on the settings of whoever runs the tests.
    fn configure(dir: &Path) {
        for (key, value) in [
            ("user.email", "test@example.com"),
            ("user.name", "Test"),
            ("commit.gpgsign", "false"),
            ("core.autocrlf", "false"),
            ("core.hooksPath", ".git/hooks"),
            ("merge.autoStash", "false"),
            ("merge.conflictStyle", "merge"),
            ("merge.ff", "true"),
            ("rebase.autoStash", "false"),
            ("rebase.backend", "merge"),
            ("rerere.enabled", "false"),
        ] {
            git(dir, &["config", key, value]);
        }
    }
    fn commit(dir: &Path, message: &str) {
        git(dir, &["add", "-A"]);
        git(dir, &["commit", "-q", "-m", message]);
    }
    fn repo(files: &[(&str, &str)]) -> TempDir {
        let dir = tempfile::tempdir().unwrap();
        git(dir.path(), &["init", "-q", "-b", "main"]);
        configure(dir.path());
        for (file, text) in files {
            write(dir.path(), file, text);
        }
        commit(dir.path(), "init");
        dir
    }
    type Change<'a> = (&'a str, Option<&'a str>);
    fn change(dir: &Path, files: &[Change], message: &str) {
        for (file, text) in files {
            match text {
                Some(text) => write(dir, file, text),
                None => std::fs::remove_file(dir.join(file)).unwrap(),
            }
        }
        commit(dir, message);
    }
    /// Commits `theirs` on `side` and `ours` on `main`, and stays on `main`.
    fn diverge(dir: &Path, ours: &[Change], theirs: &[Change]) {
        git(dir, &["switch", "-q", "-c", "side"]);
        change(dir, theirs, "their work");
        git(dir, &["switch", "-q", "main"]);
        change(dir, ours, "our work");
    }
    /// `a.txt` changed on both sides, and on the other one also `clean.txt`.
    fn conflicted_branches() -> TempDir {
        let dir = repo(&[("a.txt", "base\n"), ("clean.txt", "x\n"), ("k.txt", "k\n")]);
        diverge(
            dir.path(),
            &[("a.txt", Some("ours\n"))],
            &[("a.txt", Some("theirs\n")), ("clean.txt", Some("new\n"))],
        );
        dir
    }
    async fn merge(dir: &Path, branch: &str) -> Reply<MergeOutcome> {
        start(dir.to_owned(), Some(branch.to_owned())).await
    }
    async fn merge_conflicting(dir: &Path) {
        let outcome = merge(dir, "side").await.unwrap();
        assert!(outcome.conflicts, "{outcome:?}");
    }
    async fn finish_in(dir: &Path) -> Reply<String> {
        finish(dir.to_owned()).await
    }
    async fn abort_in(dir: &Path) -> Reply<String> {
        abort(dir.to_owned()).await
    }
    fn state(dir: &Path) -> MergeState {
        merge_state(dir).unwrap().expect("something in progress")
    }
    fn idle(dir: &Path) -> bool {
        merge_state(dir).unwrap().is_none()
    }
    fn codes(dir: &Path) -> Vec<String> {
        state(dir)
            .conflicts
            .iter()
            .map(|c| format!("{} {}", c.code, c.path))
            .collect()
    }
    fn take(dir: &Path, path: &str, side: &str) -> Reply<()> {
        resolve(dir, path, side, None, None)
    }
    fn status(dir: &Path) -> String {
        git(dir, &["status", "--porcelain"])
    }

    #[tokio::test]
    async fn a_text_conflict_is_resolved_by_text_and_finished() {
        let dir = conflicted_branches();
        let d = dir.path();
        assert!(idle(d));
        merge_conflicting(d).await;
        let now = state(d);
        assert_eq!((now.kind, now.outside), (Kind::Merge, 0));
        assert_eq!(now.other.as_deref(), Some("side"));
        assert_eq!(codes(d), ["UU a.txt"]);
        assert_eq!(
            serde_json::to_value(&now).unwrap(),
            serde_json::json!({
                "kind": "merge", "other": "side", "outside": 0,
                "conflicts": [{ "path": "a.txt", "code": "UU" }]
            })
        );

        let file = conflict_file(d, "a.txt").unwrap();
        let text = file.text.clone().unwrap();
        assert_eq!(text, read(d, "a.txt"));
        assert!(file.has_ours && file.has_theirs && text.contains("<<<<<<< "));
        let json = serde_json::to_value(&file).unwrap();
        assert!(json["hasOurs"] == true && json["hasTheirs"] == true);

        // Nothing goes on before it is resolved.
        let e = finish_in(d).await.unwrap_err();
        assert_eq!(e, "Resolve the conflicts first: a.txt");
        assert!(merge(d, "side").await.is_err());
        let by_text =
            |text: &str, base: Option<&str>| resolve(d, "a.txt", "text", Some(text), base);
        for bad in [text.as_str(), "ok\n<<<<<<< HEAD\n", ">>>>>>> side"] {
            assert!(by_text(bad, None).unwrap_err().contains("markers"));
        }
        assert_eq!(read(d, "a.txt"), text);

        // An agent edits the file after the user opened it.
        let base = fs_safe::sha256_hex(text.as_bytes());
        write(d, "a.txt", "by an agent\n");
        for how in ["text", "ours", "theirs"] {
            let e = resolve(d, "a.txt", how, Some("mine\n"), Some(&base)).unwrap_err();
            assert!(e.starts_with(fs_safe::CONFLICT_PREFIX), "{e}");
        }
        assert_eq!(read(d, "a.txt"), "by an agent\n");
        let base = fs_safe::sha256_hex(b"by an agent\n");
        by_text("Title\r\n=======\r\nboth\r\n", Some(&base)).unwrap();
        assert_eq!(read(d, "a.txt"), "Title\r\n=======\r\nboth\r\n");
        assert!(
            by_text("again\n", None)
                .unwrap_err()
                .contains("no conflict")
        );
        assert!(codes(d).is_empty());

        finish_in(d).await.unwrap();
        assert!(idle(d) && status(d).is_empty());
        assert_eq!(git(d, &["log", "-1", "--format=%P"]).split(' ').count(), 2);
        // Without git's comments about the conflicts.
        let message = git(d, &["log", "-1", "--format=%B"]);
        assert_eq!(message.trim(), "Merge branch 'side'");
        let again = merge(d, "side").await.unwrap();
        assert_eq!(again.message, "Already up to date");
        for e in [finish_in(d).await, abort_in(d).await] {
            assert_eq!(e.unwrap_err(), "No merge is in progress");
        }
    }

    #[tokio::test]
    async fn sides_are_taken_whole_also_deleted_added_and_binary_ones() {
        let dir = repo(&[
            ("gone here", "1\n"),
            ("gone there", "2\n"),
            ("é b.bin", "\0"),
        ]);
        let d = dir.path();
        diverge(
            d,
            &[
                ("gone here", None),
                ("gone there", Some("ours\n")),
                ("é b.bin", Some("\0ours")),
                ("new.txt", Some("ours\n")),
            ],
            &[
                ("gone here", Some("theirs\n")),
                ("gone there", None),
                ("é b.bin", Some("\0theirs")),
                ("new.txt", Some("theirs\n")),
            ],
        );
        for side in ["ours", "theirs"] {
            merge_conflicting(d).await;
            assert_eq!(
                codes(d),
                ["DU gone here", "UD gone there", "AA new.txt", "UU é b.bin"]
            );
            let file = conflict_file(d, "gone here").unwrap();
            assert!(!file.has_ours && file.has_theirs);
            assert_eq!(file.text.as_deref(), Some("theirs\n"));
            assert!(!conflict_file(d, "gone there").unwrap().has_theirs);
            assert_eq!(conflict_file(d, "é b.bin").unwrap().text, None);
            for path in ["gone here", "gone there", "é b.bin", "new.txt"] {
                take(d, path, side).unwrap();
            }
            let ours = side == "ours";
            assert_eq!(d.join("gone here").exists(), !ours);
            assert_eq!(d.join("gone there").exists(), ours);
            assert_eq!(read(d, "é b.bin"), format!("\0{side}"));
            assert_eq!(read(d, "new.txt"), format!("{side}\n"));
            assert!(codes(d).is_empty());
            // Fully resolved, it can still be aborted.
            abort_in(d).await.unwrap();
            assert!(idle(d) && status(d).is_empty());
            assert_eq!(read(d, "gone there"), "ours\n");
        }
    }

    #[tokio::test]
    async fn files_that_are_no_text_are_not_offered_as_text() {
        let dir = repo(&[("latin.txt", "1\n"), ("big.txt", "1\n"), ("t.txt", "1\n")]);
        let d = dir.path();
        let link = |target: &str| {
            let _ = std::fs::remove_file(d.join("link"));
            std::os::unix::fs::symlink(target, d.join("link")).unwrap();
        };
        link("t.txt");
        commit(d, "link");
        git(d, &["switch", "-q", "-c", "side"]);
        link("big.txt");
        change(
            d,
            &[("latin.txt", Some("2\n")), ("big.txt", Some("2\n"))],
            "theirs",
        );
        git(d, &["switch", "-q", "main"]);
        link("latin.txt");
        write(d, "latin.txt", b"\xe9\n");
        write(d, "big.txt", "long line\n".repeat(250_000));
        commit(d, "ours");
        merge_conflicting(d).await;
        for path in ["latin.txt", "big.txt", "link"] {
            assert_eq!(conflict_file(d, path).unwrap().text, None, "{path}");
        }
        // Text for the link would end up in the file it points to.
        assert!(resolve(d, "link", "text", Some("x\n"), None).is_err());
        take(d, "link", "theirs").unwrap();
        assert_eq!(
            std::fs::read_link(d.join("link")).unwrap(),
            Path::new("big.txt")
        );
        // A folder the user made at that place is not deleted.
        std::fs::remove_file(d.join("latin.txt")).unwrap();
        write(d, "latin.txt/keep.txt", "keep\n");
        assert!(
            take(d, "latin.txt", "theirs")
                .unwrap_err()
                .contains("folder")
        );
        assert_eq!(read(d, "latin.txt/keep.txt"), "keep\n");
    }

    #[tokio::test]
    async fn a_subfolder_sees_its_own_conflicts_and_counts_the_others() {
        let dir = repo(&[("a.txt", "1\n"), ("my app/a.txt", "1\n")]);
        let d = dir.path();
        let both = |text| [("a.txt", Some(text)), ("my app/a.txt", Some(text))];
        diverge(d, &both("ours\n"), &both("theirs\n"));
        let sub = d.join("my app");
        merge_conflicting(&sub).await;
        assert_eq!(
            (codes(&sub), state(&sub).outside),
            (vec!["UU a.txt".to_owned()], 1)
        );
        for bad in ["../a.txt", "/etc/hosts", "", ".", "nope"] {
            assert!(conflict_file(&sub, bad).is_err(), "{bad}");
            assert!(take(&sub, bad, "ours").is_err(), "{bad}");
        }
        let e = finish_in(&sub).await.unwrap_err();
        assert_eq!(e, "Resolve the conflicts first: a.txt and 1 more");
        take(&sub, "a.txt", "theirs").unwrap();
        assert_eq!(read(&sub, "a.txt"), "theirs\n");
        assert!(read(d, "a.txt").contains("<<<<<<< "));
        assert_eq!((codes(&sub).len(), state(&sub).outside), (0, 1));
        let e = prepare_commit(&sub, false).unwrap_err();
        assert!(e.contains("a.txt. Open the repository's top folder"), "{e}");
        take(d, "a.txt", "ours").unwrap();
        finish_in(&sub).await.unwrap();
        assert!(idle(d) && status(d).is_empty());
    }

    #[tokio::test]
    async fn aborting_never_takes_other_work_along() {
        let dir = conflicted_branches();
        let d = dir.path();
        write(d, "k.txt", "not saved in git\n");
        merge_conflicting(d).await;
        write(d, "new.txt", "new\n");
        git(d, &["add", "k.txt", "new.txt"]);
        let e = abort_in(d).await.unwrap_err();
        assert!(e.contains("k.txt and 1 more. Unstage"), "{e}");
        git(d, &["restore", "--staged", "k.txt", "new.txt"]);
        abort_in(d).await.unwrap();
        assert!(idle(d));
        assert_eq!(read(d, "k.txt"), "not saved in git\n");
        assert_eq!(read(d, "new.txt"), "new\n");
        assert_eq!(read(d, "a.txt"), "ours\n");

        // A rebase resets unstaged changes too.
        git(d, &["restore", "k.txt"]);
        for backend in ["merge", "apply"] {
            git(d, &["config", "rebase.backend", backend]);
            git(d, &["switch", "-q", "side"]);
            assert!(git_in(d, &["rebase", "main"]).is_err());
            write(d, "k.txt", "edited\n");
            let e = abort_in(d).await.unwrap_err();
            assert!(e.contains("not part of it: k.txt. Stash"), "{e}");
            assert_eq!(read(d, "k.txt"), "edited\n");
            git(d, &["restore", "k.txt"]);
            abort_in(d).await.unwrap();
            assert_eq!(read(d, "a.txt"), "theirs\n");
            assert!(idle(d));
        }
    }

    #[tokio::test]
    async fn a_rebase_goes_from_conflict_to_conflict() {
        for backend in ["merge", "apply"] {
            let dir = conflicted_branches();
            let d = dir.path();
            git(d, &["config", "rebase.backend", backend]);
            git(d, &["switch", "-q", "side"]);
            change(d, &[("a.txt", Some("theirs 2\n"))], "second");
            change(d, &[("a.txt", Some("theirs 3\n"))], "third");
            assert!(git_in(d, &["rebase", "main"]).is_err());
            let now = state(d);
            assert_eq!(now.kind, Kind::Rebase);
            assert_eq!(now.other.as_deref(), Some("side"));

            // Here `ours` is the branch below and `theirs` the commit being moved.
            take(d, "a.txt", "ours").unwrap();
            assert_eq!(read(d, "a.txt"), "ours\n");
            let message = finish_in(d).await.unwrap();
            assert_eq!(message, "The next commit has conflicts too: a.txt");
            // Nothing is left of this one: it is skipped.
            take(d, "a.txt", "ours").unwrap();
            let message = finish_in(d).await.unwrap();
            assert!(message.starts_with("The next commit"), "{message}");
            take(d, "a.txt", "theirs").unwrap();
            let message = finish_in(d).await.unwrap();
            assert_eq!(message, "The rebase is finished");
            assert!(idle(d) && status(d).is_empty());
            assert_eq!(read(d, "a.txt"), "theirs 3\n");
            assert_eq!(
                git(d, &["log", "--format=%s", "main..side"]),
                "third\ntheir work\n"
            );
        }
    }

    #[tokio::test]
    async fn empty_steps_of_a_cherry_pick_are_skipped() {
        let dir = conflicted_branches();
        let d = dir.path();
        git(d, &["switch", "-q", "side"]);
        change(d, &[("k.txt", Some("same\n"))], "already there");
        change(d, &[("last.txt", Some("last\n"))], "last");
        git(d, &["switch", "-q", "main"]);
        change(
            d,
            &[("k.txt", Some("same\n")), ("clean.txt", Some("new\n"))],
            "same",
        );
        assert!(git_in(d, &["cherry-pick", "main~2..side"]).is_err());
        let now = state(d);
        assert_eq!(now.kind, Kind::CherryPick);
        assert!(now.other.unwrap().ends_with(" their work"));
        take(d, "a.txt", "ours").unwrap();
        // The result is not staged but still in the folder: it must not be dropped.
        write(d, "a.txt", "resolved here\n");
        let e = finish_in(d).await.unwrap_err();
        assert_eq!(e, "Stage or discard your changes first: a.txt");
        git(d, &["restore", "a.txt"]);
        // Skips the first, then the second, which turns out empty, and applies the third.
        finish_in(d).await.unwrap();
        assert!(idle(d) && status(d).is_empty());
        assert_eq!(git(d, &["log", "-2", "--format=%s"]), "last\nsame\n");

        // A single one, and a revert.
        assert!(git_in(d, &["cherry-pick", "side~2"]).is_err());
        take(d, "a.txt", "ours").unwrap();
        let message = finish_in(d).await.unwrap();
        assert!(message.contains("skipped"), "{message}");
        change(d, &[("a.txt", Some("later\n"))], "later");
        assert!(git_in(d, &["revert", "--no-edit", "main~3"]).is_err());
        assert_eq!(state(d).kind, Kind::Revert);
        take(d, "a.txt", "theirs").unwrap();
        finish_in(d).await.unwrap();
        assert!(idle(d));
        assert_eq!(read(d, "a.txt"), "base\n");
    }

    #[tokio::test]
    async fn a_pull_merges_whatever_the_settings_say() {
        let remote = tempfile::tempdir().unwrap();
        git(remote.path(), &["init", "-q", "--bare", "-b", "main"]);
        let dir = repo(&[("a.txt", "base\n"), ("b.txt", "b\n")]);
        let d = dir.path();
        let pull = || start(d.to_owned(), None);
        let e = pull().await.unwrap_err();
        assert!(e.contains("upstream"), "{e}");
        let url = remote.path().to_str().unwrap();
        git(d, &["remote", "add", "origin", url]);
        git(d, &["push", "-q", "-u", "origin", "main"]);
        let other = tempfile::tempdir().unwrap();
        let o = other.path();
        git(o, &["clone", "-q", url, "."]);
        configure(o);
        let publish = |file: &str, text: &str| {
            change(o, &[(file, Some(text))], "elsewhere");
            git(o, &["push", "-q", "origin", "main"]);
        };

        for (key, value) in [
            ("pull.ff", "only"),
            ("merge.ff", "only"),
            ("pull.rebase", "true"),
        ] {
            git(d, &["config", key, value]);
        }
        publish("b.txt", "theirs\n");
        change(d, &[("a.txt", Some("ours\n"))], "here");
        let outcome = pull().await.unwrap();
        assert_eq!(outcome.message, "Merged origin/main");
        assert!(!outcome.conflicts && idle(d));
        assert_eq!(read(d, "b.txt"), "theirs\n");
        assert_eq!(git(d, &["log", "-1", "--format=%P"]).split(' ').count(), 2);

        publish("a.txt", "theirs\n");
        let outcome = pull().await.unwrap();
        assert!(outcome.conflicts, "{outcome:?}");
        assert_eq!(state(d).other.as_deref(), Some("origin/main"));
        take(d, "a.txt", "theirs").unwrap();
        finish_in(d).await.unwrap();
        // `git pull` in a terminal names an address; the branch says more.
        change(d, &[("a.txt", Some("ours 2\n"))], "here");
        publish("a.txt", "theirs 2\n");
        assert!(git_in(d, &["pull", "--no-rebase", "--ff"]).is_err());
        assert_eq!(state(d).other.as_deref(), Some("origin/main"));
        abort_in(d).await.unwrap();
        assert!(idle(d));
    }

    #[tokio::test]
    async fn a_merge_does_not_start_over_unsaved_files() {
        let dir = conflicted_branches();
        let d = dir.path();
        write(d, "clean.txt", "not saved in git\n");
        let e = merge(d, "side").await.unwrap_err();
        assert!(e.contains("clean.txt"), "{e}");
        assert!(idle(d));
        assert_eq!(read(d, "clean.txt"), "not saved in git\n");
        git(d, &["restore", "clean.txt"]);

        // Git itself would replace an ignored file without a word.
        git(d, &["switch", "-q", "-c", "secrets"]);
        change(d, &[("my.env", Some("theirs\n"))], "env");
        git(d, &["switch", "-q", "main"]);
        change(d, &[(".gitignore", Some("*.env\n"))], "ignore");
        write(d, "my.env", "mine\n");
        let e = merge(d, "secrets").await.unwrap_err();
        assert!(e.contains("ignores here: my.env"), "{e}");
        assert_eq!(read(d, "my.env"), "mine\n");
        for bad in ["-s", "", " ", "nope"] {
            assert!(merge(d, bad).await.is_err(), "{bad}");
        }
        assert!(idle(d));
    }

    #[tokio::test]
    async fn a_merge_that_a_hook_stops_can_be_finished_later() {
        use std::os::unix::fs::PermissionsExt;
        let dir = repo(&[("a.txt", "1\n")]);
        let d = dir.path();
        diverge(d, &[("b.txt", Some("b\n"))], &[("c.txt", Some("c\n"))]);
        let hook = d.join(".git/hooks/pre-merge-commit");
        write(
            d,
            ".git/hooks/pre-merge-commit",
            "#!/bin/sh\necho no >&2\nexit 1\n",
        );
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        let e = merge(d, "side").await.unwrap_err();
        assert!(e.starts_with("no") && e.contains("not committed"), "{e}");
        assert!(codes(d).is_empty());
        finish_in(d).await.unwrap();
        assert!(idle(d) && d.join("c.txt").exists());
    }

    #[tokio::test]
    async fn conflicts_without_a_merge_can_only_be_resolved() {
        let dir = repo(&[("a.txt", "base\n")]);
        let d = dir.path();
        write(d, "a.txt", "stashed\n");
        git(d, &["stash", "push", "-q"]);
        change(d, &[("a.txt", Some("newer\n"))], "newer");
        assert!(git_in(d, &["stash", "pop"]).is_err());
        let now = state(d);
        assert_eq!((now.kind, now.other), (Kind::Other, None));
        for e in [finish_in(d).await, abort_in(d).await] {
            assert!(e.unwrap_err().contains("do not come from a merge"));
        }
        assert!(merge(d, "main").await.is_err());
        take(d, "a.txt", "theirs").unwrap();
        assert!(idle(d));
        assert_eq!(read(d, "a.txt"), "stashed\n");
    }

    #[tokio::test]
    async fn unresolved_files_are_never_staged_or_committed() {
        let dir = repo(&[("a.txt", "1\n"), ("b.txt", "1\n"), ("c/d.txt", "1\n")]);
        let d = dir.path();
        diverge(
            d,
            &[
                ("a.txt", Some("ours\n")),
                ("b.txt", Some("ours\n")),
                ("c/d.txt", Some("ours\n")),
            ],
            &[
                ("a.txt", Some("theirs\n")),
                ("b.txt", None),
                ("c/d.txt", Some("theirs\n")),
            ],
        );
        merge_conflicting(d).await;
        let act = |action: &str, path: Option<&str>| {
            git_index_action(d, action, path.map(String::from)).map(|_| ())
        };
        let before = status(d);
        let all = "Resolve the conflicts first: a.txt and 2 more";
        for amend in [false, true] {
            assert_eq!(prepare_commit(d, amend).unwrap_err(), all);
        }
        for action in ["stage-all", "unstage-all"] {
            assert_eq!(act(action, None).unwrap_err(), all);
        }
        for action in ["stage", "unstage", "discard"] {
            for path in ["a.txt", "./a.txt", "c", "c/d.txt"] {
                let e = act(action, Some(path)).unwrap_err();
                assert!(e.starts_with("Resolve the conflicts"), "{action} {path}");
            }
        }
        assert!(git_diff::apply_hunk(d, "a.txt", 0, false).is_err());
        assert_eq!(status(d), before);

        // Edited by hand elsewhere, a file can be staged; the deleted one still needs a choice.
        write(d, "a.txt", "both\n");
        write(d, "c/d.txt", "both\n");
        let e = act("stage-all", None).unwrap_err();
        assert_eq!(e, "Resolve the conflicts first: b.txt");
        act("stage", Some("b.txt")).unwrap();
        act("stage-all", None).unwrap();
        assert!(codes(d).is_empty());
        prepare_commit(d, false).unwrap();
    }

    #[tokio::test]
    async fn a_merge_resolved_to_our_side_takes_nothing_else_along() {
        let dir = repo(&[("a.txt", "1\n")]);
        let d = dir.path();
        diverge(d, &[("a.txt", Some("ours\n"))], &[("a.txt", Some("2\n"))]);
        write(d, "notes.txt", "private\n");
        merge_conflicting(d).await;
        take(d, "a.txt", "ours").unwrap();
        prepare_commit(d, false).unwrap();
        git(d, &["commit", "-q", "-m", "merged"]);
        assert_eq!(status(d), "?? notes.txt\n");
        assert!(idle(d));
    }

    #[tokio::test]
    async fn linked_worktrees_have_their_own_merge() {
        let dir = conflicted_branches();
        let d = dir.path();
        let place = tempfile::tempdir().unwrap();
        let linked = place.path().join("linked");
        let path = linked.to_str().unwrap();
        git(d, &["worktree", "add", "-q", "-b", "third", path, "main"]);
        merge_conflicting(&linked).await;
        assert_eq!(state(&linked).other.as_deref(), Some("side"));
        assert_eq!(codes(&linked), ["UU a.txt"]);
        assert!(idle(d));
        abort_in(&linked).await.unwrap();
        assert!(idle(&linked));
        merge_conflicting(&linked).await;
        resolve(&linked, "a.txt", "text", Some("both\n"), None).unwrap();
        finish_in(&linked).await.unwrap();
        assert!(idle(&linked));

        git(&linked, &["switch", "-q", "--detach", "side"]);
        assert!(git_in(&linked, &["rebase", "main"]).is_err());
        let now = state(&linked);
        assert_eq!((now.kind, now.other), (Kind::Rebase, None));
        abort_in(&linked).await.unwrap();
    }

    #[tokio::test]
    async fn submodules_are_resolved_without_touching_their_folder() {
        let dir = repo(&[("a.txt", "1\n")]);
        let d = dir.path();
        let point = |n: char| {
            let entry = format!("160000,{},lib", n.to_string().repeat(40));
            git(d, &["update-index", "--add", "--cacheinfo", &entry]);
            git(d, &["commit", "-q", "-m", "lib"]);
        };
        std::fs::create_dir(d.join("lib")).unwrap();
        point('1');
        git(d, &["switch", "-q", "-c", "side"]);
        point('2');
        git(d, &["switch", "-q", "main"]);
        point('3');
        write(d, "lib/work.txt", "work\n");
        merge_conflicting(d).await;
        assert_eq!(conflict_file(d, "lib").unwrap().text, None);
        take(d, "lib", "theirs").unwrap();
        assert!(git(d, &["ls-files", "-s", "lib"]).contains(&"2".repeat(40)));
        assert_eq!(read(d, "lib/work.txt"), "work\n");
    }

    #[test]
    fn names_in_merge_messages() {
        for (message, name) in [
            ("Merge branch 'a b' into dev", Some("a b")),
            ("Merge remote-tracking branch 'origin/x'", Some("origin/x")),
            ("Merge branch 'it's' into dev", Some("it's")),
            ("Merge branch 'main' of github.com:a/b", Some("main")),
            ("Something else 'x'", None),
            ("Merge ''", None),
        ] {
            assert_eq!(quoted_name(message), name, "{message}");
        }
    }
}
