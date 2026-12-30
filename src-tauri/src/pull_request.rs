//! Turns an agent's finished work into a pull request: branch, commit, push, open.
//!
//! Levity runs git and `gh` itself (see `open_pr` / `merge_pr` in mcp.rs and tools.rs) instead of
//! leaving it to each agent. That way it works the same for every agent, including Codex, whose
//! sandbox allows neither writes to `.git` nor network access.

use serde::Deserialize;
use serde_json::{Value, json};
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    time::SystemTime,
};

pub const OPEN_PR: &str = "open_pr";
pub const MERGE_PR: &str = "merge_pr";

/// The workflow of every agent in a project where the user switched on automatic pull requests.
pub const GUIDELINES: &str = "# Levity guidelines: finished work becomes a pull request

Automatic pull requests are ON for this project. The user often forgets to commit, so shipping finished work is your job, without being asked.

When:
- Open one when a whole piece of work is done: a feature, a fix or a refactor that you have run or tested. Not one per message or per file.
- One topic is one pull request. Decide it by this test: would the user want to merge or reject the two together? Follow-ups, fixes, review comments and further parts of the same feature or screen are the same topic. So are several small fixes of one kind, such as interface polish. Then add to the open pull request: call `open_pr` again, with `pull_request` and its number if it is not the one of the current branch.
- A different topic gets its own pull request, never a place in an unrelated one: pass `separate_from` with the numbers of all open pull requests, after comparing the work with each. It starts from the main branch, without the unmerged work; run the tests again there. That you did it later, or in another conversation, does not make it a different topic.
- Decide this yourself. Do not ask the user where work belongs or whether to merge or close other pull requests; they see them in Levity.
- Not for questions, plans, reviews, experiments, tiny edits, or work that is unfinished or failing. If you are unsure whether it is done, do not open one; ask.
- Keep it small enough to review: aim below 200 changed lines, and above 400 split it or say in the description why not. Keep refactoring apart from behavior changes.

How:
- Call the `open_pr` tool of the `levity` MCP server. Levity creates the branch, commits, pushes and opens the pull request; do not run git commit, git push or gh for this.
- `files` lists exactly the files of this work. Leave out changes that were there before you started, and tell the user about them.
- End your reply with the link. Call `merge_pr` only when the user explicitly asks you to merge.

Title (also the commit message):
- Follow the style of the recent subjects in `git log` (`fix: …`, `wallet: …` or plain). Imperative, at most 72 characters, no period at the end, no quotes, backticks, $ or !.
- Name the behavior that changes: `Reject duplicate proofs before a swap`, never `Update code` or `Fix bug`.

Description:
- If the repository has a pull request template, fill it in. Otherwise, in this order: the problem and why it matters (1-3 sentences); what behaves differently now; risks or where to look first, if any; `Verified:` with the commands you really ran and their results, and what you did not test.
- At most about 200 words, in plain language. No list of files, no retelling of the diff, no story of how you worked, no filler such as comprehensive or robust, no empty headings.
- Claim only what the change or a command you ran shows.

Never credit or mention an AI tool in a title, description, commit or branch name: no Co-Authored-By, Signed-off-by or Generated with lines. If the project's contribution rules restrict AI-written changes or require disclosing them, do not open a pull request; tell the user what the rules say.

If the user or the project's own instructions say otherwise, follow those.";

/// The rules for a project where automatic pull requests are off, which is the default.
pub const OFF_GUIDELINES: &str = "# Levity guidelines: automatic pull requests are OFF for this project

The user decides when anything leaves this machine. Leave finished work uncommitted in the working tree. Do not commit, push, open or merge a pull request, with any tool or command, unless the user explicitly asks for it in this conversation. The `open_pr` and `merge_pr` tools refuse to work here; do not work around that.";

/// For MCP clients that read server instructions. It cannot know the project, so it says both.
pub const MCP_INSTRUCTIONS: &str = "`open_pr` ships finished work, but only in projects where the user switched on Open PRs automatically in Levity. Where it is off (the default) it refuses: then leave the work uncommitted, and do not commit, push or open a pull request with git or gh unless the user explicitly asks. Call `merge_pr` only when the user explicitly asks to merge.";

pub fn open_pr_description() -> &'static str {
    "Ship finished work, in projects where the user switched on automatic pull requests (it refuses elsewhere): creates a branch when needed, commits the listed files, pushes, and opens a pull request, or adds to an open one. One topic is one pull request: work on the topic of an open one joins it, a different topic gets its own. Not for questions, plans, tiny edits or unfinished work."
}

pub fn merge_pr_description() -> &'static str {
    "Merge a pull request on GitHub, in projects where the user switched on automatic pull requests. Only when the user explicitly asked to merge."
}

pub fn open_pr_properties() -> Value {
    json!({
        "title": {"type": "string", "description": "Imperative summary in the style of the recent git log, at most 72 characters, plain text; also the commit message."},
        "body": {"type": "string", "description": "Why the change is needed, what behaves differently, and Verified: what you ran. At most about 200 words. No file list, no AI credits."},
        "files": {
            "type": "array",
            "items": {"type": "string"},
            "description": "Every file that belongs to this work, relative to the project folder, including new and deleted ones. No folders. Pass [] only to publish commits that already exist."
        },
        "branch": {"type": "string", "description": "Name for a new branch, e.g. fix/login-timeout. Default: made from the title."},
        "pull_request": {"type": "integer", "description": "Add the work to this open pull request: Levity switches the folder to its branch and takes the uncommitted changes along. Default: the one of the current branch."},
        "separate_from": {"type": "array", "items": {"type": "integer"}, "description": "Only for a different topic than every open pull request: the numbers of all of them, after comparing. Starts a new branch from the main branch with its own pull request."}
    })
}

pub fn merge_pr_properties() -> Value {
    json!({
        "number": {"type": "integer", "description": "Pull request number. Default: the one of the current branch."},
        "ignore_checks": {"type": "boolean", "description": "Merge although checks are failing or still running. Only if the user said so."}
    })
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct OpenRequest {
    pub title: String,
    pub body: String,
    pub files: Vec<String>,
    pub branch: String,
    pub pull_request: Option<u64>,
    pub separate_from: Option<Vec<u64>>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default)]
pub struct MergeRequest {
    pub number: Option<u64>,
    pub ignore_checks: bool,
}

/// Runs `open_pr` or `merge_pr` in `dir` with the arguments of a tool call.
pub async fn call(name: &str, args: &Value, dir: &Path) -> Result<String, String> {
    // The one gate for every agent. It looks at the folder the call is about, so an agent cannot
    // reach into another project either.
    let project = dir.to_owned();
    if !crate::blocking(move || Ok(enabled(&project))).await? {
        return Err("Refused: automatic pull requests are off for this project, so nothing was committed, pushed or merged. Leave the work uncommitted and do not use git or gh instead. The user can switch on Open PRs automatically below the commit box in Levity.".into());
    }
    let gh = crate::cli::discover("gh").ok();
    let bad = |e: serde_json::Error| format!("Invalid arguments for {name}: {e}");
    match name {
        OPEN_PR => {
            let req = OpenRequest::deserialize(args).map_err(bad)?;
            open(dir, gh.as_deref(), &req).await
        }
        MERGE_PR => {
            let req = MergeRequest::deserialize(args).map_err(bad)?;
            merge(dir, gh.as_deref(), &req).await
        }
        _ => Err(format!("Unknown tool: {name}")),
    }
}

/// Branch switches and commits of two agents in one folder must not interleave.
static BUSY: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

async fn git(dir: &Path, args: &[&str]) -> Result<String, String> {
    crate::git_slow_in(dir.to_owned(), args).await
}

async fn git_line(dir: &Path, args: &[&str]) -> Option<String> {
    let out = git(dir, args).await.ok()?;
    Some(out.trim().to_owned()).filter(|s| !s.is_empty())
}

async fn with_paths(dir: &Path, args: &[&str], files: &[String]) -> Result<String, String> {
    let mut all = args.to_vec();
    all.push("--");
    all.extend(files.iter().map(String::as_str));
    git(dir, &all).await
}

/// The GitHub repository behind `origin`. For a fork this is the fork, never its parent: agents
/// must not send pull requests to other people's projects by themselves.
#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Repo {
    name_with_owner: String,
    viewer_permission: String,
    default_branch_ref: BranchRef,
    merge_commit_allowed: bool,
    squash_merge_allowed: bool,
}

#[derive(Debug, Deserialize)]
struct BranchRef {
    name: String,
}

impl Repo {
    fn can_push(&self) -> bool {
        matches!(
            self.viewer_permission.as_str(),
            "ADMIN" | "MAINTAIN" | "WRITE"
        )
    }
}

#[derive(Debug, Deserialize)]
#[serde(rename_all = "camelCase")]
struct Pr {
    number: u64,
    state: String,
    url: String,
    is_cross_repository: bool,
}

/// An open pull request of the user.
#[derive(Debug, Default, Deserialize)]
#[serde(default, rename_all = "camelCase")]
struct OpenPr {
    number: u64,
    title: String,
    url: String,
    head_ref_name: String,
    head_ref_oid: String,
    is_cross_repository: bool,
    files: Vec<PrFile>,
}

#[derive(Debug, Deserialize)]
struct PrFile {
    path: String,
}

impl OpenPr {
    fn has(&self, file: &str) -> bool {
        self.files.iter().any(|f| f.path == file)
    }
}

/// `gh` for one repository.
struct GitHub<'a> {
    gh: &'a Path,
    dir: &'a Path,
    repo: Repo,
}

impl<'a> GitHub<'a> {
    /// Fails with the reason why nothing can be published from here.
    async fn connect(dir: &'a Path, gh: Option<&'a Path>) -> Result<Self, String> {
        let origin = git_line(dir, &["remote", "get-url", "origin"])
            .await
            .ok_or("this repository has no `origin` remote. The user can publish it to GitHub from Levity's Git panel")?;
        let gh = gh.ok_or("the GitHub CLI (gh) is not installed")?;
        let fields =
            "nameWithOwner,viewerPermission,defaultBranchRef,mergeCommitAllowed,squashMergeAllowed";
        let out = crate::slow_in(
            gh,
            dir.to_owned(),
            &["repo", "view", &origin, "--json", fields],
        )
        .await
        .map_err(|e| format!("GitHub could not be asked about `origin`: {e}"))?;
        let repo =
            serde_json::from_str(&out).map_err(|e| format!("unexpected reply from gh: {e}"))?;
        Ok(GitHub { gh, dir, repo })
    }

    async fn pr(&self, args: &[&str]) -> Result<String, String> {
        let mut all = vec!["pr", args[0], "--repo", &self.repo.name_with_owner];
        all.extend(&args[1..]);
        crate::slow_in(self.gh, self.dir.to_owned(), &all).await
    }

    async fn my_open_prs(&self) -> Result<Vec<OpenPr>, String> {
        let out = self
            .pr(&[
                "list",
                "--author",
                "@me",
                "--state",
                "open",
                "--json",
                "number,title,url,headRefName,headRefOid,isCrossRepository,files",
            ])
            .await?;
        let mut prs: Vec<OpenPr> =
            serde_json::from_str(&out).map_err(|e| format!("Unexpected reply from gh: {e}"))?;
        // The branch of a fork is not on `origin`.
        prs.retain(|pr| !pr.is_cross_repository);
        Ok(prs)
    }

    /// Adds what was added to a pull request to its description.
    async fn describe(&self, number: u64, title: &str, text: &str) -> Result<(), String> {
        let number = number.to_string();
        let out = self.pr(&["view", &number, "--json", "body"]).await?;
        let pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
        let old = pr["body"].as_str().unwrap_or("").trim_end();
        // A second try after a failed one says the same again.
        if old.contains(text.trim()) {
            return Ok(());
        }
        let body = format!("{old}\n\n### {title}\n\n{}", text.trim());
        self.pr(&["edit", &number, "--body", body.trim_start()])
            .await
            .map(|_| ())
    }

    /// Pull requests from `branch`, newest first, without those of forks that share its name.
    async fn prs_of(&self, branch: &str) -> Result<Vec<Pr>, String> {
        let out = self
            .pr(&[
                "list",
                "--head",
                branch,
                "--state",
                "all",
                "--json",
                "number,state,url,isCrossRepository",
            ])
            .await?;
        let mut prs: Vec<Pr> =
            serde_json::from_str(&out).map_err(|e| format!("Unexpected reply from gh: {e}"))?;
        prs.retain(|pr| !pr.is_cross_repository);
        Ok(prs)
    }
}

/// The pull request in `open` whose commits are also in `HEAD` and not in `main` yet. Another one
/// from here would show and merge the same commits again.
async fn builds_on<'a>(dir: &Path, main: &str, open: &'a [OpenPr]) -> Option<&'a OpenPr> {
    for pr in open {
        // Fails for commits this clone does not have, which are not in `HEAD` either.
        let Some(shared) = git_line(dir, &["merge-base", "HEAD", &pr.head_ref_oid]).await else {
            continue;
        };
        if git(dir, &["merge-base", "--is-ancestor", &shared, main])
            .await
            .is_err()
        {
            return Some(pr);
        }
    }
    None
}

/// Switches to the branch of an open pull request, with its newest commits, and takes the
/// uncommitted changes along. Changes nothing if they do not fit there.
async fn join(dir: &Path, pr: &OpenPr, previous: Option<&str>) -> Result<(), String> {
    let branch = &pr.head_ref_name;
    let fail = |e: String| {
        format!(
            "Nothing was committed: the folder cannot switch to `{branch}`, the branch of pull request #{}: {e}. If uncommitted files differ there, or another folder has this branch open, tell the user.",
            pr.number
        )
    };
    let remote = format!("origin/{branch}");
    git(dir, &["fetch", "-q", "origin", branch])
        .await
        .map_err(fail)?;
    let local = format!("refs/heads/{branch}");
    if git(dir, &["rev-parse", "-q", "--verify", &local])
        .await
        .is_ok()
    {
        git(dir, &["switch", "-q", branch]).await.map_err(fail)?;
    } else {
        git(dir, &["switch", "-q", "--track", "-c", branch, &remote])
            .await
            .map_err(fail)?;
    }
    if let Err(e) = git(dir, &["merge", "-q", "--ff-only", &remote]).await {
        go_back(dir, previous).await;
        return Err(fail(e));
    }
    Ok(())
}

/// Returns the folder to where it was before a switch that turned out to be in vain.
async fn go_back(dir: &Path, previous: Option<&str>) -> bool {
    match previous {
        Some(branch) => git(dir, &["switch", "-q", branch]).await,
        None => git(dir, &["switch", "-q", "--detach"]).await,
    }
    .is_ok()
}

async fn current_branch(dir: &Path) -> Option<String> {
    git_line(dir, &["symbolic-ref", "--short", "-q", "HEAD"]).await
}

async fn check_ready(dir: &Path) -> Result<(), String> {
    git(dir, &["rev-parse", "--git-dir"])
        .await
        .map_err(|_| "This folder is not a git repository.")?;
    if git(dir, &["rev-parse", "--verify", "-q", "HEAD"])
        .await
        .is_err()
    {
        return Err("This repository has no commits yet. Ask the user before making the first one on the main branch; pull requests work after that.".into());
    }
    for name in [
        "MERGE_HEAD",
        "CHERRY_PICK_HEAD",
        "REVERT_HEAD",
        "rebase-merge",
        "rebase-apply",
    ] {
        if let Some(path) = git_line(dir, &["rev-parse", "--git-path", name]).await
            && dir.join(path).exists()
        {
            return Err(
                "A merge, rebase or cherry-pick is in progress. Finish or abort it first.".into(),
            );
        }
    }
    // Like after `git stash pop`, where nothing is in progress.
    crate::git_merge::refuse_unmerged(dir)
}

fn check_files(dir: &Path, files: &[String]) -> Result<(), String> {
    for file in files {
        crate::git_diff::validate_relative(file)
            .map_err(|_| format!("`{file}` must be a path relative to {}", dir.display()))?;
        let path = dir.join(file);
        if path.is_dir() && !path.is_symlink() {
            return Err(format!("`{file}` is a folder. List its files one by one."));
        }
        if is_secret_file(file) {
            return Err(format!(
                "`{file}` looks like it holds secrets, so nothing was committed. Leave it out (and suggest adding it to .gitignore)."
            ));
        }
    }
    Ok(())
}

fn is_secret_file(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path).to_lowercase();
    let env = (name == ".env" || name.starts_with(".env."))
        && !["example", "sample", "template"]
            .iter()
            .any(|ok| name.ends_with(ok));
    env || [".pem", ".key", ".p12", ".macaroon"]
        .iter()
        .any(|ext| name.ends_with(ext))
        || ["id_rsa", "id_ed25519", "id_ecdsa", "wallet.dat"].contains(&name.as_str())
}

/// The kind of credential an added line of `diff` seems to contain.
fn find_secret(diff: &str) -> Option<&'static str> {
    const TOKENS: [(&str, &str); 9] = [
        ("ghp_", "GitHub token"),
        ("gho_", "GitHub token"),
        ("github_pat_", "GitHub token"),
        ("sk-ant-", "Anthropic API key"),
        ("sk-proj-", "OpenAI API key"),
        ("sk-or-v1-", "OpenRouter API key"),
        ("AIza", "Google API key"),
        ("AKIA", "AWS access key"),
        ("xoxb-", "Slack token"),
    ];
    let token = |c: char| c.is_ascii_alphanumeric() || c == '_' || c == '-';
    diff.lines()
        .filter(|l| l.starts_with('+') && !l.starts_with("+++"))
        .find_map(|line| {
            if line.contains("-----BEGIN") && line.contains(concat!("PRIVATE", " KEY-----")) {
                return Some("private key");
            }
            TOKENS.iter().find_map(|(prefix, kind)| {
                line.match_indices(prefix)
                    .any(|(at, _)| {
                        let starts = !line[..at].ends_with(token);
                        let rest = &line[at + prefix.len()..];
                        starts && rest.chars().take_while(|c| token(*c)).count() >= 16
                    })
                    .then_some(*kind)
            })
        })
}

/// Whether a line only credits an AI tool, like `Co-Authored-By: Claude <…>`. Credits for people
/// and ordinary sentences about these tools stay.
fn is_ai_credit(line: &str) -> bool {
    const CREDITS: [&str; 10] = [
        "co-authored-by",
        "co-developed-by",
        "signed-off-by",
        "assisted-by",
        "generated-by",
        "generated with",
        "generated by",
        "created with",
        "created by",
        "written by",
    ];
    const TOOLS: [&str; 13] = [
        "claude",
        "anthropic",
        "codex",
        "openai",
        "chatgpt",
        "gemini",
        "antigravity",
        "copilot",
        "cursor",
        "devin",
        "levity",
        "ai agent",
        "an ai",
    ];
    let line = line.to_lowercase();
    // Skips emoji, list marks and emphasis in front.
    let text = line.trim_start_matches(|c: char| !c.is_ascii_alphanumeric());
    CREDITS.iter().any(|credit| {
        text.strip_prefix(credit)
            .is_some_and(|rest| rest.len() < 120 && TOOLS.iter().any(|tool| rest.contains(tool)))
    })
}

/// `text` without lines that credit an AI tool.
fn without_ai_credits(text: &str) -> String {
    let kept: Vec<&str> = text.lines().filter(|l| !is_ai_credit(l)).collect();
    kept.join("\n").trim().to_owned()
}

/// A branch name from free text: `Fix: the login timeout` → `fix-the-login-timeout`.
fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.chars().flat_map(char::to_lowercase) {
        if c.is_ascii_alphanumeric() {
            out.push(c);
        } else if !out.is_empty() && !out.ends_with('-') {
            out.push('-');
        }
        if out.len() > 50 {
            // Whole words only.
            out.truncate(out.rfind('-').unwrap_or(50));
            break;
        }
    }
    let out = out.trim_matches('-');
    if out.is_empty() {
        "agent-work".into()
    } else {
        out.into()
    }
}

/// `wanted` (or a name from the title), numbered if a local or remote branch has it already.
async fn free_branch(dir: &Path, wanted: &str, title: &str) -> Result<String, String> {
    let wanted = wanted.trim();
    let base = if wanted.is_empty() {
        slug(title)
    } else {
        git(dir, &["check-ref-format", "--branch", wanted])
            .await
            .map_err(|_| format!("`{wanted}` is not a valid branch name"))?;
        wanted.to_owned()
    };
    for n in 1..100 {
        let name = if n == 1 {
            base.clone()
        } else {
            format!("{base}-{n}")
        };
        let mut taken = false;
        for space in ["refs/heads/", "refs/remotes/origin/"] {
            let full = format!("{space}{name}");
            taken |= git(dir, &["show-ref", "--verify", "-q", &full])
                .await
                .is_ok();
        }
        if !taken {
            return Ok(name);
        }
    }
    Err(format!("No free branch name like `{base}`"))
}

/// Uncommitted files below the repository, as paths from its top.
fn parse_status(raw: &str) -> Vec<String> {
    let mut files = Vec::new();
    let mut entries = raw.split('\0');
    while let Some(entry) = entries.next() {
        let (Some(code), Some(path)) = (entry.get(..2), entry.get(3..)) else {
            continue;
        };
        files.push(path.to_owned());
        if code.contains(['R', 'C']) {
            files.extend(entries.next().map(str::to_owned));
        }
    }
    files
}

async fn uncommitted(dir: &Path) -> Vec<String> {
    git(
        dir,
        &["status", "--porcelain=v1", "-z", "--untracked-files=all"],
    )
    .await
    .map(|raw| parse_status(&raw))
    .unwrap_or_default()
}

fn list_some(files: &[String]) -> String {
    let mut out: String = files.iter().take(30).map(|f| format!("\n- {f}")).collect();
    if files.len() > 30 {
        out.push_str(&format!("\n- … and {} more", files.len() - 30));
    }
    out
}

/// Commits exactly `files`; whatever else is staged stays staged.
fn list_prs(prs: &[OpenPr]) -> String {
    prs.iter()
        .map(|pr| {
            format!(
                "\n- #{} {} (branch {})",
                pr.number, pr.title, pr.head_ref_name
            )
        })
        .collect()
}

/// Asks the agent to compare its work with every open pull request.
fn which_topic(prs: &[OpenPr], files: &[String]) -> String {
    let list: String = prs
        .iter()
        .map(|pr| {
            let shared: Vec<&str> = files
                .iter()
                .filter(|f| pr.has(f))
                .map(String::as_str)
                .collect();
            let shared = match shared.len() {
                0 => "no file in common".to_owned(),
                n => format!("{n} of your {} files: {}", files.len(), shared.join(", ")),
            };
            format!("{}; {shared}", list_prs(std::slice::from_ref(pr)))
        })
        .collect();
    let numbers: Vec<String> = prs.iter().map(|pr| pr.number.to_string()).collect();
    format!(
        "Nothing was committed yet. Compare this work with the open pull requests of the user:{list}\n\nWould the user want to merge or reject it together with one of them? A follow-up, a fix or another part of the same feature or screen is the same topic: call open_pr again with `pull_request` and that number. A file in common alone does not make it the same topic. If it is a different topic than all of them, call open_pr again with `separate_from: [{}]`; it gets its own pull request. Decide it yourself, without asking the user.",
        numbers.join(", ")
    )
}

async fn commit(dir: &Path, title: &str, body: &str, files: &[String]) -> Result<(), String> {
    with_paths(dir, &["add", "-A"], files).await?;
    let diff = with_paths(dir, &["diff", "--cached", "--no-ext-diff", "-U0"], files).await?;
    if let Some(kind) = find_secret(&diff) {
        let _ = with_paths(dir, &["reset", "-q"], files).await;
        return Err(format!(
            "The changes seem to contain a secret ({kind}), so nothing was committed. Remove it, or ask the user if it is a harmless test value."
        ));
    }
    let mut args = vec!["commit", "--only", "-q", "-m", title];
    if !body.trim().is_empty() {
        args.extend(["-m", body.trim()]);
    }
    with_paths(dir, &args, files).await.map(|_| ())
}

const MAX_TITLE: usize = 72;
const MAX_BODY: usize = 2500;

fn check_text(title: &str, body: &str) -> Result<(), String> {
    let problem = if title.is_empty() || title.contains('\n') {
        "`title` must be one line of text".to_owned()
    } else if title.chars().count() > MAX_TITLE {
        format!(
            "`title` has {} characters; the limit is {MAX_TITLE}",
            title.chars().count()
        )
    } else if title.ends_with('.') || title.contains(['"', '\'', '`', '$', '!']) {
        "`title` must not end with a period or contain quotes, backticks, $ or !".to_owned()
    } else if body.is_empty() {
        "`body` must say why this change is needed, what behaves differently, and how it was verified".to_owned()
    } else if body.chars().count() > MAX_BODY {
        format!(
            "`body` is too long (limit {MAX_BODY} characters). Drop file lists and anything the diff already shows"
        )
    } else {
        return Ok(());
    };
    Err(format!(
        "{problem}. Nothing was committed; fix it and call open_pr again."
    ))
}

async fn open(dir: &Path, gh: Option<&Path>, req: &OpenRequest) -> Result<String, String> {
    let title = req.title.trim();
    let description = without_ai_credits(&req.body);
    check_text(title, &description)?;
    let _busy = BUSY.lock().await;
    check_ready(dir).await?;
    check_files(dir, &req.files)?;
    let changed = if req.files.is_empty() {
        String::new()
    } else {
        with_paths(
            dir,
            &["status", "--porcelain=v1", "--untracked-files=all"],
            &req.files,
        )
        .await?
    };
    if !req.files.is_empty() && changed.trim().is_empty() {
        return Err(format!(
            "None of these files has uncommitted changes. Pass `files: []` to publish commits that already exist. Uncommitted files:{}",
            list_some(&uncommitted(dir).await)
        ));
    }

    let github = GitHub::connect(dir, gh).await;
    let default = match &github {
        Ok(g) => g.repo.default_branch_ref.name.clone(),
        Err(_) => git_line(
            dir,
            &["symbolic-ref", "--short", "-q", "refs/remotes/origin/HEAD"],
        )
        .await
        .and_then(|b| b.strip_prefix("origin/").map(str::to_owned))
        .unwrap_or_else(|| "main".into()),
    };
    let remote_default = format!("origin/{default}");
    let ahead = format!("{remote_default}..HEAD");
    let count_ahead = || async {
        git_line(dir, &["rev-list", "--count", &ahead])
            .await
            .and_then(|n| n.parse::<u32>().ok())
    };
    let start = current_branch(dir).await;
    let mut joined = None;
    if let Some(number) = req.pull_request {
        if req.separate_from.is_some() {
            return Err("Pass either `pull_request` or `separate_from`, not both.".into());
        }
        let g = github
            .as_ref()
            .map_err(|e| format!("Cannot add to pull request #{number}: {e}."))?;
        let mine = g.my_open_prs().await?;
        let pr = mine.iter().find(|pr| pr.number == number).ok_or_else(|| {
            format!(
                "Nothing was committed: #{number} is not an open pull request of the user.{}",
                list_prs(&mine)
            )
        })?;
        if start.as_ref() != Some(&pr.head_ref_name) {
            if req.files.is_empty() {
                return Err(format!(
                    "Nothing was published: the commits of this branch are not on `{}`, the branch of pull request #{number}. Only uncommitted files can be moved there; list them in `files`.",
                    pr.head_ref_name
                ));
            }
            join(dir, pr, start.as_deref()).await?;
            joined = Some(number);
        }
    }
    if req.files.is_empty() && count_ahead().await.unwrap_or(0) == 0 {
        return Err(format!(
            "There is nothing to publish: no files were listed and no commits are missing from {remote_default}. Uncommitted files:{}",
            list_some(&uncommitted(dir).await)
        ));
    }

    // Commits the agent made itself. Those on the remote already are not ours to judge.
    let unpublished = git(dir, &["log", "--format=%B", "HEAD", "--not", "--remotes"]).await?;
    if github.is_ok() && unpublished.lines().any(is_ai_credit) {
        return Err("Nothing was published: a commit on this branch credits an AI tool in its message (for example Co-Authored-By). Remove that line from the message, then call open_pr again.".into());
    }

    let previous = current_branch(dir).await;
    let mut existing = None;
    let mut finished = false;
    if let (Ok(g), Some(branch)) = (&github, &previous) {
        let prs = g.prs_of(branch).await?;
        finished = !prs.is_empty();
        existing = prs.into_iter().find(|pr| pr.state == "OPEN");
    }
    let on_main = |b: &String| *b == default || b == "main" || b == "master";
    let start_new = req.separate_from.is_some()
        || previous.as_ref().is_none_or(on_main)
        // Its pull request was merged or closed: more commits there would reach nobody.
        || (finished && existing.is_none());
    if start_new {
        existing = None;
    }
    let mine = match &github {
        Ok(g) if g.repo.can_push() => g.my_open_prs().await?,
        _ => Vec::new(),
    };
    // Pull requests are relative to the repository, `files` to the project folder.
    let prefix = git_line(dir, &["rev-parse", "--show-prefix"])
        .await
        .unwrap_or_default();
    let files: Vec<String> = req
        .files
        .iter()
        .map(|f| format!("{prefix}{}", f.trim_start_matches("./")))
        .collect();
    // Both mistakes are easy to make: a pull request for every bit of work, and unrelated work in
    // whatever is open. So where it is not evident, the agent has to compare before it goes on.
    let evident = match (&req.separate_from, &existing) {
        (Some(compared), _) => mine.iter().all(|pr| compared.contains(&pr.number)),
        _ if req.pull_request.is_some() => true,
        // Work on the files of the current pull request continues it.
        (None, Some(current)) => mine
            .iter()
            .find(|pr| pr.number == current.number)
            .is_none_or(|pr| files.iter().filter(|f| pr.has(f)).count() * 2 >= files.len()),
        (None, None) => false,
    };
    if !mine.is_empty() && !evident {
        return Err(which_topic(&mine, &files));
    }
    let new_name = if start_new {
        Some(free_branch(dir, &req.branch, title).await?)
    } else {
        None
    };
    // Separate work starts from the main branch, not from the unmerged work in the folder. Git takes
    // the uncommitted changes along, or changes nothing if they are to files that differ there.
    let mut moved = false;
    if let Some(name) = &new_name
        && !req.files.is_empty()
        && previous.as_ref().is_some_and(|b| !on_main(b))
    {
        let _ = git(dir, &["fetch", "-q", "origin", &default]).await;
        moved = git(
            dir,
            &["switch", "-q", "--no-track", "-c", name, &remote_default],
        )
        .await
        .is_ok();
    }
    // No commit is in two pull requests.
    if existing.is_none()
        && let Some(pr) = builds_on(dir, &remote_default, &mine).await
    {
        return Err(format!(
            "Nothing was committed: this work needs pull request #{} ({}), because its files differ on {default} or its commits are already part of it. If it is the same topic, call open_pr again with `pull_request: {}`. If not, leave it uncommitted and tell the user that it can get its own pull request once #{} is merged.",
            pr.number, pr.url, pr.number, pr.number
        ));
    }
    let branch = match (new_name, &previous) {
        (Some(name), _) => {
            if !moved {
                git(dir, &["switch", "-q", "-c", &name]).await?;
            }
            name
        }
        (None, Some(branch)) => branch.clone(),
        (None, None) => return Err("There is no branch to commit to".into()),
    };
    let github = github.and_then(|g| {
        if g.repo.can_push() {
            Ok(g)
        } else {
            Err(format!(
                "the user cannot push to {}. They can fork it first",
                g.repo.name_with_owner
            ))
        }
    });
    // The pull request holds the description; without one, the commit has to.
    let body = if github.is_ok() { "" } else { &description };
    if !req.files.is_empty()
        && let Err(e) = commit(dir, title, body, &req.files).await
    {
        // Nothing was committed, so the new branch holds nothing: go back.
        if (start_new || joined.is_some()) && go_back(dir, start.as_deref()).await && start_new {
            let _ = git(dir, &["branch", "-q", "-D", &branch]).await;
        }
        return Err(format!("Not committed: {e}"));
    }

    let mut report = if req.files.is_empty() {
        format!("Branch: {branch}")
    } else {
        let hash = git_line(dir, &["rev-parse", "--short", "HEAD"])
            .await
            .unwrap_or_default();
        format!("Committed {hash} on branch {branch}")
    };
    if let (true, Some(old)) = (moved, &previous) {
        report.push_str(&format!(
            "\nThe folder moved from {old} to {branch}, which starts from {default}. Work on {old} that is not merged yet is no longer in the folder. Run the tests again, and tell the user."
        ));
        if !unpublished.trim().is_empty() {
            report.push_str(&format!(" {old} also has commits that were never pushed."));
        }
    }
    if joined.is_some() {
        report.push_str(&format!(
            "\nThe folder moved from {} to {branch}. Run the tests again, and tell the user.",
            start.as_deref().unwrap_or("a commit without a branch")
        ));
    }
    match github {
        Err(why) => report.push_str(&format!(
            "\nOnly committed locally, no pull request: {why}. Tell the user."
        )),
        Ok(g) => {
            let kept = |e: String| {
                format!(
                    "{report}, but publishing failed: {e}\nThe work is safe on that branch. Call open_pr with `files: []` to try again."
                )
            };
            let target = format!("HEAD:refs/heads/{branch}");
            git(dir, &["push", "-q", "-u", "origin", &target])
                .await
                .map_err(kept)?;
            if let Some(pr) = existing {
                report.push_str(&format!("\nAdded to pull request: {}", pr.url));
                if let Err(e) = g.describe(pr.number, title, &description).await {
                    report.push_str(&format!(
                        "\nIts description does not mention this work yet: {e}"
                    ));
                }
            } else {
                let mut args = vec![
                    "create",
                    "--base",
                    &default,
                    "--head",
                    &branch,
                    "--title",
                    title,
                    "--body",
                    &description,
                ];
                // Shared projects have other maintainers: leave asking for review to the user.
                let draft = g.repo.viewer_permission != "ADMIN";
                if draft {
                    args.push("--draft");
                }
                let out = g.pr(&args).await.map_err(kept)?;
                let url = out.lines().rev().find(|l| l.starts_with("https://"));
                report.push_str(&format!(
                    "\n{} opened: {}",
                    if draft {
                        "Draft pull request"
                    } else {
                        "Pull request"
                    },
                    url.unwrap_or(out.trim())
                ));
                if let Some(n) = count_ahead().await.filter(|n| *n > 1) {
                    report.push_str(&format!(
                        "\nIt contains {n} commits, because the branch started from work that is not in {default} yet. Tell the user."
                    ));
                }
            }
        }
    }
    let rest = uncommitted(dir).await;
    if !rest.is_empty() {
        report.push_str(&format!(
            "\n\nStill uncommitted ({}). If any belong to this work, call open_pr again with them; otherwise mention them to the user:{}",
            rest.len(),
            list_some(&rest)
        ));
    }
    Ok(report)
}

/// Checks of a pull request that failed, and those that are not done, by name and state.
fn checks(rollup: &Value) -> (Vec<String>, Vec<String>) {
    let text = |c: &Value, key: &str| c[key].as_str().unwrap_or("").to_owned();
    let (mut failed, mut running) = (Vec::new(), Vec::new());
    for check in rollup.as_array().into_iter().flatten() {
        // Check runs have status + conclusion; commit statuses only a state.
        let (done, state) = match (text(check, "status"), text(check, "conclusion")) {
            (status, _) if !status.is_empty() && status != "COMPLETED" => (false, status),
            (_, conclusion) if !conclusion.is_empty() => (true, conclusion),
            _ => {
                let state = text(check, "state");
                (!matches!(state.as_str(), "PENDING" | "EXPECTED"), state)
            }
        };
        if matches!(state.as_str(), "SUCCESS" | "NEUTRAL" | "SKIPPED") {
            continue;
        }
        let name = [text(check, "name"), text(check, "context")].concat();
        let line = format!("{name}: {}", state.to_lowercase().replace('_', " "));
        if done { &mut failed } else { &mut running }.push(line);
    }
    (failed, running)
}

async fn merge(dir: &Path, gh: Option<&Path>, req: &MergeRequest) -> Result<String, String> {
    let _busy = BUSY.lock().await;
    let github = GitHub::connect(dir, gh)
        .await
        .map_err(|e| format!("Cannot merge: {e}."))?;
    let current = current_branch(dir).await;
    let number = match (req.number, &current) {
        (Some(n), _) => n,
        (None, Some(branch)) => {
            github
                .prs_of(branch)
                .await?
                .into_iter()
                .find(|pr| pr.state == "OPEN")
                .ok_or_else(|| {
                    format!("Branch `{branch}` has no open pull request. Pass its number.")
                })?
                .number
        }
        _ => return Err("No branch is checked out. Pass the pull request number.".into()),
    }
    .to_string();
    let fields = "state,isDraft,mergeable,url,headRefName,baseRefName,statusCheckRollup";
    let out = github.pr(&["view", &number, "--json", fields]).await?;
    let pr: Value = serde_json::from_str(&out).map_err(|e| e.to_string())?;
    let url = pr["url"].as_str().unwrap_or("");
    if pr["state"] != "OPEN" {
        return Err(format!("{url} is not open."));
    }
    if pr["isDraft"] == true {
        return Err(format!("{url} is a draft. The user has to mark it ready."));
    }
    if pr["mergeable"] == "CONFLICTING" {
        return Err(format!("{url} has conflicts. Resolve them first."));
    }
    let (mut open, running) = checks(&pr["statusCheckRollup"]);
    open.extend(running);
    if !open.is_empty() && !req.ignore_checks {
        return Err(format!(
            "Not merged: checks of {url} are failing or still running. Tell the user:{}",
            list_some(&open)
        ));
    }
    let method = if github.repo.merge_commit_allowed {
        "--merge"
    } else if github.repo.squash_merge_allowed {
        "--squash"
    } else {
        "--rebase"
    };
    github.pr(&["merge", &number, method]).await?;
    let mut report = format!("Merged {url}");

    // Bring the folder back to the main branch, unless there is work in it.
    let base = pr["baseRefName"].as_str().unwrap_or("main");
    if current.is_some() && current.as_deref() == pr["headRefName"].as_str() {
        let update = async {
            if !uncommitted(dir).await.is_empty() {
                return Err("it has uncommitted changes".to_owned());
            }
            git(dir, &["fetch", "-q", "origin", base]).await?;
            git(dir, &["switch", "-q", base]).await?;
            git(
                dir,
                &["merge", "-q", "--ff-only", &format!("origin/{base}")],
            )
            .await
        };
        match update.await {
            Ok(_) => report.push_str(&format!("\nThe folder is on {base}, up to date.")),
            Err(e) => report.push_str(&format!(
                "\nThe folder was not updated to the new {base}: {e}. The next open_pr starts a new branch by itself."
            )),
        }
    }
    Ok(report)
}

/// The open pull requests of the project, for the panel in the window.
#[derive(Debug, Default, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    /// Why GitHub has nothing to show; the list is empty then.
    unavailable: Option<String>,
    can_merge: bool,
    prs: Vec<Value>,
}

pub async fn overview(dir: &Path) -> Result<Overview, String> {
    list(dir, crate::cli::discover("gh").ok().as_deref()).await
}

async fn list(dir: &Path, gh: Option<&Path>) -> Result<Overview, String> {
    let github = match GitHub::connect(dir, gh).await {
        Ok(github) => github,
        Err(e) => {
            return Ok(Overview {
                unavailable: Some(e),
                ..Default::default()
            });
        }
    };
    let fields = "number,title,url,body,isDraft,mergeable,headRefName,baseRefName,additions,deletions,updatedAt,isCrossRepository,author,files,statusCheckRollup";
    let out = github
        .pr(&["list", "--state", "open", "--limit", "50", "--json", fields])
        .await?;
    let mut prs: Vec<Value> =
        serde_json::from_str(&out).map_err(|e| format!("Unexpected reply from gh: {e}"))?;
    for pr in &mut prs {
        let (failed, running) = checks(&pr["statusCheckRollup"]);
        pr["checks"] = json!({
            "total": pr["statusCheckRollup"].as_array().map_or(0, Vec::len),
            "failed": failed,
            "running": running,
        });
        if let Some(fields) = pr.as_object_mut() {
            fields.remove("statusCheckRollup");
        }
    }
    Ok(Overview {
        unavailable: None,
        can_merge: github.repo.can_push(),
        prs,
    })
}

/// The user's own click on Merge, so it does not depend on the switch for agents.
pub async fn merge_by_user(dir: &Path, number: u64, ignore_checks: bool) -> Result<String, String> {
    let gh = crate::cli::discover("gh").ok();
    let req = MergeRequest {
        number: Some(number),
        ignore_checks,
    };
    merge(dir, gh.as_deref(), &req).await
}

/// The project switch, kept in the repository's own git config: it stays on this machine, is
/// never committed, and goes with the folder. Only `--local` counts, so no global config can
/// switch on every project.
const SWITCH: &str = "levity.autoPr";

fn local_config(dir: &Path, args: &[&str]) -> Option<String> {
    let mut all = vec!["config", "--local"];
    all.extend(args);
    crate::git_in(dir, &all).ok()
}

pub fn in_repository(dir: &Path) -> bool {
    dir.ancestors().any(|d| d.join(".git").exists())
}

/// Whether agents may publish work of the project in `dir`. Off unless the user switched it on.
pub fn enabled(dir: &Path) -> bool {
    in_repository(dir)
        && local_config(dir, &["--type=bool", "--get", SWITCH])
            .is_some_and(|value| value.trim() == "true")
}

pub fn set_enabled(dir: &Path, on: bool) -> Result<(), String> {
    let value = if on { "true" } else { "false" };
    crate::git_in(dir, &["config", "--local", SWITCH, value]).map(|_| ())
}

/// The rules for work in `dir`, if it is in a git repository.
pub fn guidelines(dir: &Path) -> Option<&'static str> {
    in_repository(dir).then(|| rules(enabled(dir)))
}

pub fn rules(on: bool) -> &'static str {
    if on { GUIDELINES } else { OFF_GUIDELINES }
}

/// Uncommitted files with what is needed to notice that they changed.
pub type Snapshot = HashMap<String, Option<(SystemTime, u64)>>;

pub async fn snapshot(dir: PathBuf) -> Option<Snapshot> {
    let top = PathBuf::from(git_line(&dir, &["rev-parse", "--show-toplevel"]).await?);
    let files = uncommitted(&top).await;
    crate::blocking(move || {
        Ok(files
            .into_iter()
            .map(|file| {
                let meta = std::fs::symlink_metadata(top.join(&file)).ok();
                let mark = meta.and_then(|m| Some((m.modified().ok()?, m.len())));
                (file, mark)
            })
            .collect())
    })
    .await
    .ok()
}

/// Fewer changed files than this are not worth a reminder.
const WORTH_A_REMINDER: usize = 3;

/// What to tell the user when a turn left its changes uncommitted.
pub fn reminder(before: &Snapshot, after: &Snapshot, on: bool) -> Option<String> {
    let left = after
        .iter()
        .filter(|(file, mark)| before.get(*file) != Some(*mark))
        .count();
    (left >= WORTH_A_REMINDER).then(|| {
        let hint = if on {
            "When the work is ready, ask the agent to open a pull request."
        } else {
            "Automatic pull requests are off for this project."
        };
        format!("{left} files changed in this turn are not committed yet. {hint}")
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// A clone of a bare `origin`, and a fake `gh` that logs its calls and answers from files.
    struct Fixture {
        _tmp: tempfile::TempDir,
        root: PathBuf,
        dir: PathBuf,
        gh: PathBuf,
    }

    fn run(dir: &Path, args: &[&str]) -> String {
        let out = std::process::Command::new("git")
            .args(args)
            .current_dir(dir)
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "git {args:?}: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        String::from_utf8_lossy(&out.stdout).trim().to_owned()
    }

    impl Fixture {
        fn new(permission: &str) -> Self {
            let tmp = tempfile::tempdir().unwrap();
            let root = tmp.path().canonicalize().unwrap();
            run(&root, &["init", "-q", "--bare", "-b", "main", "origin.git"]);
            run(&root, &["clone", "-q", "origin.git", "work"]);
            let dir = root.join("work");
            for (key, value) in [
                ("user.name", "T"),
                ("user.email", "t@example.com"),
                ("commit.gpgsign", "false"),
            ] {
                run(&dir, &["config", key, value]);
            }
            run(&dir, &["checkout", "-q", "-B", "main"]);
            std::fs::write(dir.join("a.txt"), "one\n").unwrap();
            run(&dir, &["add", "."]);
            run(&dir, &["commit", "-q", "-m", "first"]);
            run(&dir, &["push", "-q", "-u", "origin", "main"]);
            let gh = root.join("gh");
            std::fs::write(
                &gh,
                format!(
                    r#"#!/bin/sh
cd '{}'
echo "$*" >> log
case "$1 $2" in
  "repo view") echo '{{"nameWithOwner":"me/app","viewerPermission":"{permission}","defaultBranchRef":{{"name":"main"}},"mergeCommitAllowed":true,"squashMergeAllowed":true}}' ;;
  "pr list") case "$*" in *--author*) cat mine 2>/dev/null || echo '[]'; exit ;; esac; cat prs 2>/dev/null || echo '[]' ;;
  "pr view") cat pr ;;
  "pr edit") ;;
  "pr create") echo 'https://github.com/me/app/pull/7' ;;
esac
"#,
                    root.display()
                ),
            )
            .unwrap();
            std::fs::set_permissions(&gh, std::fs::Permissions::from_mode(0o755)).unwrap();
            Fixture {
                _tmp: tmp,
                root,
                dir,
                gh,
            }
        }
        fn write(&self, name: &str, text: &str) {
            std::fs::write(self.dir.join(name), text).unwrap();
        }
        fn prs(&self, state: &str) {
            let json = format!(
                r#"[{{"number":7,"state":"{state}","url":"https://github.com/me/app/pull/7","isCrossRepository":false}}]"#
            );
            std::fs::write(self.root.join("prs"), json).unwrap();
        }
        /// The user's open pull requests, by number and branch.
        fn mine(&self, prs: &[(u64, &str)]) {
            let prs: Vec<Value> = prs
                .iter()
                .map(|(n, branch)| {
                    json!({
                        "number": n,
                        "title": format!("Title of {branch}"),
                        "url": format!("https://github.com/me/app/pull/{n}"),
                        "headRefName": branch,
                        "headRefOid": run(&self.dir, &["rev-parse", branch]),
                        "files": run(&self.dir, &["diff", "--name-only", &format!("origin/main...{branch}")])
                            .lines()
                            .map(|path| json!({ "path": path }))
                            .collect::<Vec<_>>(),
                    })
                })
                .collect();
            std::fs::write(self.root.join("mine"), json!(prs).to_string()).unwrap();
        }
        fn log(&self) -> String {
            std::fs::read_to_string(self.root.join("log")).unwrap_or_default()
        }
        fn branch(&self) -> String {
            run(&self.dir, &["branch", "--show-current"])
        }
        async fn open(&self, title: &str, files: &[&str]) -> Result<String, String> {
            self.open_with(title, files, None).await
        }
        async fn add_to(&self, number: u64, files: &[&str]) -> Result<String, String> {
            let req = OpenRequest {
                title: "Add to it".into(),
                body: "Why and how.".into(),
                files: files.iter().map(|f| f.to_string()).collect(),
                pull_request: Some(number),
                ..Default::default()
            };
            open(&self.dir, Some(&self.gh), &req).await
        }
        async fn open_with(
            &self,
            title: &str,
            files: &[&str],
            separate_from: Option<&[u64]>,
        ) -> Result<String, String> {
            let req = OpenRequest {
                title: title.into(),
                body: "Why and how.".into(),
                files: files.iter().map(|f| f.to_string()).collect(),
                separate_from: separate_from.map(<[u64]>::to_vec),
                ..Default::default()
            };
            open(&self.dir, Some(&self.gh), &req).await
        }
    }

    #[tokio::test]
    async fn conflicts_of_a_stash_stop_a_pull_request() {
        let f = Fixture::new("WRITE");
        std::fs::write(f.dir.join("a.txt"), "stashed\n").unwrap();
        run(&f.dir, &["stash", "-q"]);
        std::fs::write(f.dir.join("a.txt"), "two\n").unwrap();
        run(&f.dir, &["commit", "-q", "-am", "second"]);
        check_ready(&f.dir).await.unwrap();
        let pop = std::process::Command::new("git")
            .args(["stash", "pop"])
            .current_dir(&f.dir)
            .output()
            .unwrap();
        assert!(!pop.status.success());
        let error = check_ready(&f.dir).await.unwrap_err();
        assert!(error.contains("a.txt"), "{error}");
    }

    #[tokio::test]
    async fn work_on_main_becomes_a_branch_and_a_pull_request() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        f.write("new.txt", "new\n");
        f.write("other.txt", "not mine\n");
        run(&f.dir, &["add", "other.txt"]);
        let report = f
            .open("Add: the new thing", &["a.txt", "new.txt"])
            .await
            .unwrap();
        assert!(
            report.contains("https://github.com/me/app/pull/7"),
            "{report}"
        );
        assert!(report.contains("- other.txt"), "{report}");
        assert_eq!(f.branch(), "add-the-new-thing");
        assert_eq!(
            run(&f.dir, &["show", "--name-only", "--format=%s", "HEAD"]),
            "Add: the new thing\n\na.txt\nnew.txt"
        );
        assert_eq!(run(&f.dir, &["log", "-1", "--format=%b"]), "");
        // Only the branch was pushed; main is where it was, and other work is still staged.
        let head = run(&f.dir, &["rev-parse", "HEAD"]);
        assert_eq!(run(&f.dir, &["rev-parse", "@{u}"]), head);
        assert_eq!(
            run(&f.dir, &["rev-parse", "origin/main"]),
            run(&f.dir, &["rev-parse", "HEAD~"])
        );
        assert_eq!(run(&f.dir, &["status", "--porcelain"]), "A  other.txt");
        assert!(
            f.log()
                .contains("pr create --repo me/app --base main --head add-the-new-thing")
        );
        assert!(!f.log().contains("--draft"));
    }

    #[tokio::test]
    async fn follow_ups_join_the_open_pull_request_and_finished_ones_are_left_alone() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        f.open("Topic", &["a.txt"]).await.unwrap();
        f.prs("OPEN");
        f.write("a.txt", "three\n");
        let report = f.open("More", &["a.txt"]).await.unwrap();
        assert!(report.contains("Added to pull request"), "{report}");
        assert_eq!(f.branch(), "topic");
        assert_eq!(f.log().matches("pr create").count(), 1);

        // Separate work starts from main and has only its own commit.
        f.mine(&[(7, "topic")]);
        f.write("b.txt", "b\n");
        let report = f
            .open_with("Unrelated", &["b.txt"], Some(&[7]))
            .await
            .unwrap();
        assert_eq!(f.branch(), "unrelated");
        assert_eq!(
            run(&f.dir, &["log", "--format=%s", "origin/main..HEAD"]),
            "Unrelated"
        );
        assert!(report.contains("moved from topic"), "{report}");
        assert!(!report.contains("commits"), "{report}");

        f.prs("MERGED");
        f.mine(&[]);
        f.write("b.txt", "c\n");
        f.open("Unrelated", &["b.txt"]).await.unwrap();
        assert_eq!(f.branch(), "unrelated-2");
    }

    #[tokio::test]
    async fn no_commit_is_in_two_open_pull_requests() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        f.open("Topic", &["a.txt"]).await.unwrap();
        f.prs("OPEN");
        f.mine(&[(7, "topic")]);
        let head = run(&f.dir, &["rev-parse", "HEAD"]);

        // It changes a file of the open pull request, so it belongs there.
        f.write("a.txt", "three\n");
        let err = f
            .open_with("More", &["a.txt"], Some(&[7]))
            .await
            .unwrap_err();
        assert!(
            err.contains("#7") && err.contains("`pull_request: 7`"),
            "{err}"
        );
        assert_eq!(f.branch(), "topic");
        assert_eq!(run(&f.dir, &["rev-parse", "HEAD"]), head);
        assert_eq!(run(&f.dir, &["status", "--porcelain"]), "M a.txt");
        assert_eq!(run(&f.dir, &["branch", "--list", "more"]), "");
        // Neither can its commits be published a second time.
        assert!(f.open_with("Again", &[], Some(&[7])).await.is_err());

        // A branch that an agent made from there by itself, even after the topic went on.
        run(&f.dir, &["commit", "-qam", "Topic goes on"]);
        f.mine(&[(7, "topic")]);
        run(&f.dir, &["switch", "-q", "-c", "stacked", &head]);
        std::fs::write(f.root.join("prs"), "[]").unwrap();
        f.write("b.txt", "b\n");
        let err = f.open("Stacked", &["b.txt"]).await.unwrap_err();
        assert!(
            err.contains("branch topic") && err.contains("`separate_from: [7]`"),
            "{err}"
        );
        assert_eq!(f.log().matches("pr create").count(), 1);
        f.open_with("Stacked", &["b.txt"], Some(&[7]))
            .await
            .unwrap();
        assert_eq!(
            run(&f.dir, &["rev-list", "--count", "origin/main..HEAD"]),
            "1"
        );
        assert_eq!(f.log().matches("pr create").count(), 2);

        // A refused commit brings the folder back.
        run(&f.dir, &["switch", "-q", "topic"]);
        f.write("c.txt", &format!("token = \"ghp_{}\"\n", "a1".repeat(18)));
        let err = f
            .open_with("Secret", &["c.txt"], Some(&[7]))
            .await
            .unwrap_err();
        assert!(err.contains("secret"), "{err}");
        assert_eq!(f.branch(), "topic");
        assert_eq!(run(&f.dir, &["branch", "--list", "secret"]), "");
    }

    #[tokio::test]
    async fn work_is_kept_locally_when_it_cannot_be_published() {
        let f = Fixture::new("READ");
        f.write("a.txt", "two\n");
        let report = f.open("Patch upstream", &["a.txt"]).await.unwrap();
        assert!(report.contains("Only committed locally"), "{report}");
        assert_eq!(run(&f.dir, &["log", "-1", "--format=%b"]), "Why and how.");
        assert_eq!(f.branch(), "patch-upstream");
        assert!(!f.log().contains("pr create"));
        assert_eq!(
            run(&f.dir, &["ls-remote", "--heads", "origin"])
                .lines()
                .count(),
            1
        );

        run(&f.dir, &["remote", "remove", "origin"]);
        f.write("a.txt", "three\n");
        let report = f.open("Again", &["a.txt"]).await.unwrap();
        assert!(report.contains("no `origin` remote"), "{report}");
    }

    #[tokio::test]
    async fn work_joins_its_topic_and_other_topics_get_their_own() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        f.open("Topic", &["a.txt"]).await.unwrap();
        f.mine(&[(7, "topic")]);
        run(&f.dir, &["switch", "-q", "main"]);

        // Not evident where it belongs: nothing is committed until the agent has compared.
        f.write("b.txt", "b\n");
        let err = f.open("One more", &["b.txt"]).await.unwrap_err();
        assert!(
            err.contains("- #7 Title of topic (branch topic); no file in common"),
            "{err}"
        );
        // Saying that it is separate counts only after a look at every open one.
        let err = f.open_with("One more", &["b.txt"], Some(&[])).await;
        assert!(err.unwrap_err().contains("`separate_from: [7]`"));
        assert_eq!(f.branch(), "main");
        assert_eq!(run(&f.dir, &["status", "--porcelain"]), "?? b.txt");
        assert_eq!(run(&f.dir, &["branch", "--list", "one-more"]), "");
        assert_eq!(f.log().matches("pr create").count(), 1);

        // It joins the open one, from any branch, on top of what was pushed there since.
        run(&f.root, &["clone", "-q", "origin.git", "other"]);
        let other = f.root.join("other");
        run(&other, &["switch", "-q", "topic"]);
        run(
            &other,
            &[
                "-c",
                "user.name=O",
                "-c",
                "user.email=o@example.com",
                "commit",
                "-q",
                "--allow-empty",
                "-m",
                "Elsewhere",
            ],
        );
        run(&other, &["push", "-q"]);
        f.prs("OPEN");
        std::fs::write(f.root.join("pr"), r#"{"body":"First."}"#).unwrap();
        assert!(f.add_to(8, &["b.txt"]).await.unwrap_err().contains("#8"));
        let report = f.add_to(7, &["b.txt"]).await.unwrap();
        assert!(report.contains("Added to pull request"), "{report}");
        assert!(report.contains("moved from main to topic"), "{report}");
        assert!(
            f.log()
                .contains("pr edit --repo me/app 7 --body First.\n\n### Add to it\n\nWhy and how."),
            "{}",
            f.log()
        );
        assert_eq!(f.branch(), "topic");
        assert_eq!(
            run(&f.dir, &["log", "--format=%s", "origin/main..origin/topic"]),
            "Add to it\nElsewhere\nTopic"
        );
        assert_eq!(f.log().matches("pr create").count(), 1);

        // On its branch, its own files go on without a question, but unrelated work does not slip in.
        f.mine(&[(7, "topic")]);
        f.write("a.txt", "three\n");
        f.write("a_test.txt", "t\n");
        let report = f.open("Goes on", &["a.txt", "a_test.txt"]).await.unwrap();
        assert!(report.contains("Added to pull request"), "{report}");
        for name in ["x.txt", "y.txt"] {
            f.write(name, "other\n");
        }
        f.write("a.txt", "four\n");
        let err = f.open("Voice", &["a.txt", "x.txt", "y.txt"]).await;
        let err = err.unwrap_err();
        assert!(err.contains("1 of your 3 files: a.txt"), "{err}");
        assert_eq!(run(&f.dir, &["log", "-1", "--format=%s"]), "Goes on");
        run(&f.dir, &["checkout", "-q", "a.txt"]);
        std::fs::remove_file(f.dir.join("x.txt")).unwrap();
        std::fs::remove_file(f.dir.join("y.txt")).unwrap();

        // Changes that do not fit there stay where they are, and so does the folder.
        run(&f.dir, &["switch", "-q", "main"]);
        f.write("a.txt", "different\n");
        assert!(f.add_to(7, &["a.txt"]).await.is_err());
        assert_eq!(f.branch(), "main");
        assert_eq!(run(&f.dir, &["status", "--porcelain"]), "M a.txt");
        run(&f.dir, &["checkout", "-q", "a.txt"]);
        f.write("c.txt", &format!("token = \"ghp_{}\"\n", "a1".repeat(18)));
        assert!(
            f.add_to(7, &["c.txt"])
                .await
                .unwrap_err()
                .contains("secret")
        );
        assert_eq!(f.branch(), "main");

        // A different topic gets its own.
        std::fs::remove_file(f.dir.join("c.txt")).unwrap();
        std::fs::write(f.root.join("prs"), "[]").unwrap();
        f.write("d.txt", "d\n");
        f.open_with("Separate", &["d.txt"], Some(&[7]))
            .await
            .unwrap();
        assert_eq!(f.branch(), "separate");
        assert_eq!(f.log().matches("pr create").count(), 2);
    }

    #[tokio::test]
    async fn the_panel_lists_open_pull_requests_with_their_checks() {
        let f = Fixture::new("ADMIN");
        let prs = json!([{
            "number": 7, "title": "Topic", "mergeable": "MERGEABLE",
            "statusCheckRollup": [
                {"name": "lint", "status": "COMPLETED", "conclusion": "SUCCESS"},
                {"name": "mac", "status": "IN_PROGRESS", "conclusion": ""},
                {"name": "linux", "status": "COMPLETED", "conclusion": "TIMED_OUT"},
                {"context": "deploy", "state": "PENDING"},
            ],
        }]);
        std::fs::write(f.root.join("prs"), prs.to_string()).unwrap();
        let shown = list(&f.dir, Some(&f.gh)).await.unwrap();
        assert!(shown.can_merge && shown.unavailable.is_none());
        assert_eq!(
            shown.prs[0]["checks"],
            json!({"total": 4, "failed": ["linux: timed out"], "running": ["mac: in progress", "deploy: pending"]})
        );
        assert_eq!(shown.prs[0]["statusCheckRollup"], Value::Null);

        let shown = list(&f.dir, None).await.unwrap();
        assert!(shown.unavailable.unwrap().contains("gh"));
        run(&f.dir, &["remote", "remove", "origin"]);
        let shown = list(&f.dir, Some(&f.gh)).await.unwrap();
        assert!(shown.unavailable.unwrap().contains("no `origin` remote"));
    }

    #[test]
    fn titles_and_descriptions_are_checked() {
        assert_eq!(
            check_text("wallet: Reject duplicate proofs", "Why."),
            Ok(())
        );
        for (title, body, why) in [
            ("", "x", "one line"),
            ("Fix it.", "x", "period"),
            ("Don't crash", "x", "quotes"),
            ("Fix", "", "body"),
            (&"x".repeat(73), "x", "73 characters"),
            ("Fix", &"x".repeat(3000), "too long"),
        ] {
            let err = check_text(title, body).unwrap_err();
            assert!(err.contains(why), "{title}: {err}");
        }
    }

    #[tokio::test]
    async fn shared_projects_get_drafts() {
        let f = Fixture::new("WRITE");
        f.write("a.txt", "two\n");
        let report = f.open("Shared", &["a.txt"]).await.unwrap();
        assert!(report.contains("Draft pull request opened"), "{report}");
        assert!(f.log().contains("--draft"));
    }

    #[tokio::test]
    async fn refusals_change_nothing() {
        let f = Fixture::new("ADMIN");
        let key = format!("token = \"ghp_{}\"\n", "a1".repeat(18));
        f.write("config.txt", &key);
        f.write(".env", "X=1\n");
        std::fs::create_dir(f.dir.join("sub")).unwrap();
        for (files, why) in [
            (vec!["config.txt"], "GitHub token"),
            (vec![".env"], "secrets"),
            (vec!["sub"], "folder"),
            (vec!["../x"], "relative"),
            (vec!["a.txt"], "None of these files"),
            (vec![], "nothing to publish"),
        ] {
            let err = f.open("Try", &files).await.unwrap_err();
            assert!(err.contains(why), "{files:?}: {err}");
        }
        assert_eq!(f.branch(), "main");
        assert_eq!(
            run(&f.dir, &["branch", "--format=%(refname:short)"]),
            "main"
        );
        assert_eq!(
            run(&f.dir, &["status", "--porcelain"]),
            "?? .env\n?? config.txt"
        );

        // A failing hook also goes back to where it was.
        let hook = f.dir.join(".git/hooks/pre-commit");
        std::fs::write(&hook, "#!/bin/sh\necho lint failed >&2\nexit 1\n").unwrap();
        std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).unwrap();
        f.write("a.txt", "two\n");
        let err = f.open("Try", &["a.txt"]).await.unwrap_err();
        assert!(err.contains("lint failed"), "{err}");
        assert_eq!(f.branch(), "main");
        assert_eq!(
            std::fs::read_to_string(f.dir.join("a.txt")).unwrap(),
            "two\n"
        );
    }

    #[tokio::test]
    async fn merging_waits_for_checks_and_returns_to_main() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        f.open("Topic", &["a.txt"]).await.unwrap();
        f.prs("OPEN");
        let pr = |conclusion: &str| {
            let json = json!({
                "state": "OPEN", "isDraft": false, "mergeable": "MERGEABLE",
                "url": "https://github.com/me/app/pull/7", "headRefName": "topic", "baseRefName": "main",
                "statusCheckRollup": [{"name": "test", "status": "COMPLETED", "conclusion": conclusion}]
            });
            std::fs::write(f.root.join("pr"), json.to_string()).unwrap();
        };
        let req = MergeRequest::default();
        pr("FAILURE");
        let err = merge(&f.dir, Some(&f.gh), &req).await.unwrap_err();
        assert!(err.contains("test: failure"), "{err}");
        assert!(!f.log().contains("pr merge"));

        pr("SUCCESS");
        // What GitHub would do on merge.
        run(&f.dir, &["push", "-q", "origin", "topic:main"]);
        let report = merge(&f.dir, Some(&f.gh), &req).await.unwrap();
        assert!(report.contains("up to date"), "{report}");
        assert!(f.log().contains("pr merge --repo me/app 7 --merge"));
        assert_eq!(f.branch(), "main");
        assert_eq!(
            std::fs::read_to_string(f.dir.join("a.txt")).unwrap(),
            "two\n"
        );
    }

    #[tokio::test]
    async fn reminds_only_about_changes_of_the_turn() {
        let f = Fixture::new("ADMIN");
        for name in ["old1", "old2", "old3"] {
            f.write(name, "x");
        }
        let before = snapshot(f.dir.clone()).await.unwrap();
        assert_eq!(reminder(&before, &before, true), None);
        f.write("old1", "changed");
        f.write("new1", "x");
        let after = snapshot(f.dir.clone()).await.unwrap();
        assert_eq!(reminder(&before, &after, true), None);
        f.write("a.txt", "changed");
        let after = snapshot(f.dir.clone()).await.unwrap();
        assert!(
            reminder(&before, &after, true)
                .unwrap()
                .starts_with("3 files")
        );
    }

    #[tokio::test]
    async fn ai_tools_are_never_credited() {
        for line in [
            "Co-Authored-By: Claude Opus <noreply@anthropic.com>",
            "🤖 Generated with [Claude Code](https://claude.com/claude-code)",
            "Signed-off-by: ChatGPT",
            "_Created by Gemini_",
            "- Assisted-by: Codex",
        ] {
            assert!(is_ai_credit(line), "{line}");
        }
        for line in [
            "Co-authored-by: Ada <ada@example.com>",
            "Signed-off-by: Ada <ada@example.com>",
            "Pass the guidelines to Claude and Codex",
            "Generated by the build script",
        ] {
            assert!(!is_ai_credit(line), "{line}");
        }

        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        let mut req = OpenRequest {
            title: "Topic".into(),
            body: "Real text.\n\n🤖 Generated with [Claude Code](x)\nCo-Authored-By: Claude <c@x>"
                .into(),
            files: vec!["a.txt".into()],
            ..Default::default()
        };
        open(&f.dir, Some(&f.gh), &req).await.unwrap();
        assert!(f.log().contains("--body Real text.\n"), "{}", f.log());
        assert!(!f.log().contains("Claude"));

        // A commit the agent made by itself is caught before it is pushed.
        run(&f.dir, &["checkout", "-q", "-b", "own", "main"]);
        f.write("a.txt", "three\n");
        run(
            &f.dir,
            &["commit", "-qam", "Own\n\nCo-Authored-By: Codex <c@x>"],
        );
        req.files.clear();
        let err = open(&f.dir, Some(&f.gh), &req).await.unwrap_err();
        assert!(err.contains("credits an AI tool"), "{err}");
        assert_eq!(f.log().matches("pr create").count(), 1);
    }

    #[tokio::test]
    async fn nothing_is_published_unless_the_project_is_switched_on() {
        let f = Fixture::new("ADMIN");
        f.write("a.txt", "two\n");
        let args = json!({"title": "Topic", "body": "Why.", "files": ["a.txt"]});
        let untouched = || {
            assert_eq!(f.branch(), "main");
            assert_eq!(run(&f.dir, &["rev-list", "--count", "--all"]), "1");
            assert_eq!(run(&f.dir, &["status", "--porcelain"]), "M a.txt");
        };
        for value in [None, Some("false"), Some("nonsense")] {
            if let Some(value) = value {
                run(&f.dir, &["config", "--local", SWITCH, value]);
            }
            assert!(!enabled(&f.dir));
            assert_eq!(guidelines(&f.dir), Some(OFF_GUIDELINES));
            for tool in [OPEN_PR, MERGE_PR] {
                let err = call(tool, &args, &f.dir).await.unwrap_err();
                assert!(err.contains("off for this project"), "{err}");
            }
            untouched();
        }

        set_enabled(&f.dir, true).unwrap();
        assert!(enabled(&f.dir));
        assert_eq!(guidelines(&f.dir), Some(GUIDELINES));
        // One project says nothing about another one, and a folder without git has no rules.
        assert!(!enabled(&Fixture::new("ADMIN").dir));
        assert_eq!(guidelines(&f.root), None);
        set_enabled(&f.dir, false).unwrap();
        assert!(!enabled(&f.dir));
    }

    #[test]
    fn names_and_secrets() {
        assert_eq!(slug("Fix: the  Login (timeout)!"), "fix-the-login-timeout");
        assert_eq!(slug("ঠিক"), "agent-work");
        assert_eq!(
            slug("Add subtract, multiply and divide operations with tests"),
            "add-subtract-multiply-and-divide-operations-with"
        );
        assert!(is_secret_file("a/.env.local") && is_secret_file("x/id_rsa"));
        assert!(!is_secret_file(".env.example") && !is_secret_file("keys.rs"));
        assert_eq!(find_secret("-ghp_aaaaaaaaaaaaaaaaaaaaaaaa"), None);
        assert_eq!(find_secret("+prefix ghp_ only"), None);
        assert_eq!(
            parse_status("R  new\0old\0 M a b\0?? c\0"),
            ["new", "old", "a b", "c"]
        );
    }
}
