//! Helpers that work in the background while their lead goes on, and the files each may change.
use crate::cli::{TaskStatus, now_ms};
use std::{
    future::Future,
    path::{Component, Path, PathBuf},
    sync::{
        Arc, Mutex, MutexGuard, Weak,
        atomic::{AtomicBool, Ordering},
    },
    time::Duration,
};
use tokio::{sync::Notify, task::AbortHandle, time::Instant};

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(|e| e.into_inner())
}

/// What the lead may do itself. A helper never gets more.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct Rights {
    pub write: bool,
    /// Commands outside a sandbox, without asking.
    pub commands: bool,
}

impl Rights {
    #[cfg(test)]
    pub const ALL: Self = Self {
        write: true,
        commands: true,
    };

    pub fn of_claude(mode: &str) -> Self {
        Self {
            write: mode != "plan",
            commands: matches!(mode, "auto" | "bypassPermissions"),
        }
    }
}

type Outcome = Result<String, String>;

/// One part of the work, as the lead handed it out.
pub struct Part {
    pub helper: String,
    pub title: String,
    /// Empty for a helper that only reads.
    pub files: String,
}

/// A helper as the user sees it.
#[derive(Clone, Debug, PartialEq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Helper {
    pub id: String,
    pub helper: String,
    pub title: String,
    pub files: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub model: Option<String>,
    /// What it did last.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub activity: Option<String>,
    pub tool_uses: u64,
    pub status: TaskStatus,
    pub can_stop: bool,
    pub started_at: u64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub ended_at: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub report: Option<String>,
}

struct Task {
    id: usize,
    shown: Helper,
    abort: Option<AbortHandle>,
    outcome: Option<Outcome>,
    /// The lead has seen the outcome.
    told: bool,
    /// The user stopped this one.
    dismissed: bool,
}

type Watcher = Box<dyn Fn(Vec<Helper>) + Send + Sync>;

/// Something a working helper did.
pub enum Step {
    Model(String),
    Tool(String),
}

tokio::task_local! {
    /// The task that the running code works for.
    static WORKING: (Weak<Crew>, usize);
}

/// Shows the user what the helper that runs this code is doing.
pub fn report(step: Step) {
    let _ = WORKING.try_with(|(crew, id)| {
        let Some(crew) = crew.upgrade() else { return };
        crew.change(*id, |task| match step {
            Step::Model(model) => task.shown.model = Some(model),
            Step::Tool(summary) => {
                task.shown.activity = Some(summary);
                task.shown.tool_uses += 1;
            }
        });
    });
}

impl Task {
    fn name(&self) -> String {
        let files = if self.shown.files.is_empty() {
            "read-only"
        } else {
            &self.shown.files
        };
        format!("{} (task {}, {files})", self.shown.helper, self.id)
    }
}

/// Starts the ids of helpers, which share the stop command with subagents.
pub const TASK_PREFIX: &str = "team-";

/// The background tasks of one message. Dropping it stops them.
pub struct Crew {
    write: AtomicBool,
    commands: AtomicBool,
    /// The lead's turn is over: nobody could stop or hear a new task.
    resting: AtomicBool,
    tasks: Mutex<Vec<Task>>,
    news: Notify,
    watcher: Mutex<Option<Watcher>>,
}

/// Reports a task's end however it comes: an answer, a panic or an abort.
pub struct Finish(Weak<Crew>, usize, Option<Outcome>);

impl Finish {
    pub fn done(mut self, outcome: Outcome) {
        self.2 = Some(outcome);
    }

    /// Runs `work` as this task, so that its steps are shown.
    pub async fn shown<T>(&self, work: impl Future<Output = T>) -> T {
        WORKING.scope((self.0.clone(), self.1), work).await
    }
}

/// Dropped in this order: the files are free before the lead hears that the work is over.
struct Job<F> {
    work: std::pin::Pin<Box<F>>,
    finish: Finish,
}

impl Drop for Finish {
    fn drop(&mut self) {
        let Some(crew) = self.0.upgrade() else { return };
        let outcome = self.2.take();
        crew.change(self.1, |task| {
            task.shown.status = match &outcome {
                Some(Ok(_)) => TaskStatus::Completed,
                Some(Err(_)) => TaskStatus::Failed,
                None => TaskStatus::Stopped,
            };
            task.shown.ended_at = Some(now_ms());
            let outcome = outcome.unwrap_or_else(|| {
                Err(if task.dismissed {
                    "The user stopped this helper. Its files may be half changed; do not start it again for this part."
                } else {
                    "Stopped before it was done."
                }
                .into())
            });
            let (Ok(text) | Err(text)) = &outcome;
            task.shown.report = Some(text.chars().take(4000).collect());
            task.outcome = Some(outcome);
        });
        crew.news.notify_waiters();
    }
}

impl Drop for Crew {
    fn drop(&mut self) {
        self.stop();
    }
}

impl Crew {
    pub fn new(rights: Rights) -> Arc<Self> {
        Arc::new(Self {
            write: AtomicBool::new(rights.write),
            commands: AtomicBool::new(rights.commands),
            resting: AtomicBool::new(false),
            tasks: Mutex::default(),
            news: Notify::new(),
            watcher: Mutex::default(),
        })
    }

    /// The lead's own permissions changed while it works.
    pub fn allow(&self, rights: Rights) {
        self.write.store(rights.write, Ordering::SeqCst);
        self.commands.store(rights.commands, Ordering::SeqCst);
        if !rights.write {
            self.end(|task| !task.shown.files.is_empty());
        }
    }

    pub fn rights(&self) -> Rights {
        Rights {
            write: self.write.load(Ordering::SeqCst),
            commands: self.commands.load(Ordering::SeqCst),
        }
    }

    /// Starts `work` in the background, unless the lead's turn ended or it may no longer write.
    pub fn start(
        self: &Arc<Self>,
        part: Part,
        work: impl Future<Output = Outcome> + Send + 'static,
    ) -> Outcome {
        // Checked under the lock that `stop` takes, so no task slips past it.
        let mut tasks = lock(&self.tasks);
        if self.resting() {
            return Err("Your message has ended, so no helper can start now.".into());
        }
        if !part.files.is_empty() && !self.rights().write {
            return Err("You may only read now, so your helpers only read too.".into());
        }
        let id = tasks.len() + 1;
        let mut job = Job {
            work: Box::pin(work),
            finish: Finish(Arc::downgrade(self), id, None),
        };
        // It reports through the same lock, so it cannot finish before it is listed.
        let handle = tokio::spawn(async move {
            let outcome = job.finish.shown(job.work.as_mut()).await;
            job.finish.2 = Some(outcome);
            drop(job);
        });
        self.list(&mut tasks, part, Some(handle.abort_handle()));
        Ok(tasks[id - 1].name())
    }

    /// Shows a helper whose answer the lead waits for. It works until the result is dropped.
    pub fn follow(self: &Arc<Self>, part: Part) -> Finish {
        let mut tasks = lock(&self.tasks);
        self.list(&mut tasks, part, None);
        Finish(Arc::downgrade(self), tasks.len(), None)
    }

    fn list(&self, tasks: &mut Vec<Task>, part: Part, abort: Option<AbortHandle>) {
        let id = tasks.len() + 1;
        tasks.push(Task {
            id,
            shown: Helper {
                id: format!("{TASK_PREFIX}{id}"),
                helper: part.helper,
                title: part.title,
                files: part.files,
                model: None,
                activity: None,
                tool_uses: 0,
                status: TaskStatus::Running,
                can_stop: abort.is_some(),
                started_at: now_ms(),
                ended_at: None,
                report: None,
            },
            told: abort.is_none(),
            abort,
            outcome: None,
            dismissed: false,
        });
        self.show(tasks);
    }

    /// Calls `watcher` with all helpers after every change.
    pub fn watch(&self, watcher: impl Fn(Vec<Helper>) + Send + Sync + 'static) {
        *lock(&self.watcher) = Some(Box::new(watcher));
    }

    /// Under the lock of the tasks, so the last state is also shown last.
    fn show(&self, tasks: &[Task]) {
        if let Some(watcher) = lock(&self.watcher).as_ref() {
            watcher(tasks.iter().map(|t| t.shown.clone()).collect());
        }
    }

    fn change(&self, id: usize, change: impl FnOnce(&mut Task)) {
        let mut tasks = lock(&self.tasks);
        if let Some(task) = tasks.iter_mut().find(|t| t.id == id) {
            change(task);
            self.show(&tasks);
        }
    }

    /// Stops the helper with this shown id. Its lead reads that the user did it.
    pub fn stop_one(&self, id: &str) -> bool {
        let mut tasks = lock(&self.tasks);
        let Some(task) = tasks
            .iter_mut()
            .find(|t| t.shown.id == id && t.outcome.is_none())
        else {
            return false;
        };
        task.dismissed = true;
        task.abort.take().map(|abort| abort.abort()).is_some()
    }

    pub fn rest(&self, resting: bool) {
        self.resting.store(resting, Ordering::SeqCst);
    }

    pub fn resting(&self) -> bool {
        self.resting.load(Ordering::SeqCst)
    }

    pub fn running(&self) -> bool {
        lock(&self.tasks).iter().any(|t| t.outcome.is_none())
    }

    /// True while there is something to wait for or to read.
    pub fn busy(&self) -> bool {
        lock(&self.tasks).iter().any(|t| !t.told)
    }

    fn unread(&self) -> Vec<String> {
        lock(&self.tasks)
            .iter_mut()
            .filter(|t| !t.told)
            .filter_map(|t| {
                let outcome = t.outcome.as_ref()?;
                let took = t
                    .shown
                    .ended_at
                    .unwrap_or(0)
                    .saturating_sub(t.shown.started_at);
                t.told = true;
                let (word, text) = match outcome {
                    Ok(text) => ("finished", text),
                    Err(text) => ("FAILED", text),
                };
                Some(format!(
                    "## {} {word} after {} s\n\n{text}",
                    t.name(),
                    took / 1000
                ))
            })
            .collect()
    }

    fn still_running(&self) -> String {
        let names: Vec<_> = lock(&self.tasks)
            .iter()
            .filter(|t| t.outcome.is_none())
            .map(Task::name)
            .collect();
        if names.is_empty() {
            "No other helper is working.".into()
        } else {
            format!(
                "Still working: {}. Go on with your own part or call wait_agents again.",
                names.join("; ")
            )
        }
    }

    /// Waits for the next results, at most `limit`.
    pub async fn wait(&self, limit: Duration) -> String {
        let end = Instant::now() + limit;
        loop {
            let news = self.news.notified();
            tokio::pin!(news);
            news.as_mut().enable();
            // In this order: a result that arrives in between is not missed.
            let running = self.running();
            let mut unread = self.unread();
            if !unread.is_empty() || !running {
                unread.push(self.still_running());
                return unread.join("\n\n");
            }
            if tokio::time::timeout_at(end, news).await.is_err() {
                return self.still_running();
            }
        }
    }

    /// Waits until no helper is working.
    pub async fn idle(&self) {
        loop {
            let news = self.news.notified();
            tokio::pin!(news);
            news.as_mut().enable();
            if !self.running() {
                return;
            }
            news.await;
        }
    }

    pub fn stop(&self) {
        self.end(|_| true);
    }

    fn end(&self, which: impl Fn(&Task) -> bool) {
        for task in lock(&self.tasks).iter_mut().filter(|t| which(t)) {
            if let Some(abort) = task.abort.take() {
                abort.abort();
            }
        }
    }

    /// Results the lead never asked for.
    pub fn leftovers(&self) -> Vec<String> {
        self.unread()
    }
}

/// `path` with its links resolved, also when its last parts do not exist yet.
fn resolve(path: &Path) -> PathBuf {
    let mut rest = Vec::new();
    let mut at = path;
    loop {
        if let Ok(real) = at.canonicalize() {
            return rest.iter().rev().fold(real, |p, part| p.join(part));
        }
        match (at.parent(), at.file_name()) {
            (Some(parent), Some(name)) => {
                rest.push(name);
                at = parent;
            }
            _ => return path.to_owned(),
        }
    }
}

/// macOS treats `A.rs` and `a.rs` as one file.
fn folded(path: &Path) -> PathBuf {
    PathBuf::from(path.to_string_lossy().to_lowercase())
}

/// The files and folders one helper may change.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Assignment {
    root: PathBuf,
    files: Vec<PathBuf>,
    /// Whether it may run commands where its CLI has no sandbox.
    pub commands: bool,
}

impl Assignment {
    pub fn new(root: &Path, files: &[String], commands: bool) -> Result<Self, String> {
        let root = resolve(root);
        if files.is_empty() || files.len() > 50 {
            return Err("List the files or folders this helper may change in `files` (1 to 50). Nobody else changes them until it is done.".into());
        }
        let files = files
            .iter()
            .map(|raw| {
                let given = Path::new(raw.trim());
                if raw.contains('*') || given.components().any(|c| c == Component::ParentDir) {
                    return Err(format!(
                        "`{raw}`: use plain paths of files or folders inside the project."
                    ));
                }
                let path = resolve(&root.join(given));
                match path.strip_prefix(&root) {
                    Ok(inside) if inside.as_os_str().is_empty() => Err("Name the files or folders of this part, not the whole project: the others need room to work.".into()),
                    Ok(inside) if !folded(inside).starts_with(".git") => Ok(path),
                    _ => Err(format!("`{raw}` is not a file of this project.")),
                }
            })
            .collect::<Result<_, _>>()?;
        Ok(Self {
            root,
            files,
            commands,
        })
    }

    pub fn list(&self) -> String {
        let names: Vec<_> = self
            .files
            .iter()
            .map(|f| f.strip_prefix(&self.root).unwrap_or(f).to_string_lossy())
            .collect();
        names.join(", ")
    }

    /// The project path of `file` if it belongs to somebody else.
    pub fn stray(&self, file: &str) -> Option<String> {
        let path = resolve(&self.root.join(file));
        let inside = path.strip_prefix(&self.root).ok()?;
        let own = |f: &PathBuf| folded(&path).starts_with(folded(f));
        (!self.files.iter().any(own)).then(|| inside.to_string_lossy().into_owned())
    }

    pub fn brief(&self, task: &str, can_run: bool) -> String {
        let checks = if can_run {
            "Run the checks that cover your part. A failure in somebody else's file may be work in progress: report it, do not fix it."
        } else {
            "Do not run commands: a refused command ends your work. Say which checks the lead should run."
        };
        format!(
            "You are one of several agents changing this project at the same time, in the same folder. Your part is the task below.\n\n\
             You may create, change or delete only: {}\n\
             Every other file belongs to somebody who may be changing it right now. Read what you need, but do not edit, format, move or restore other files, and do not run tools that rewrite the whole project. If your part needs a change elsewhere, describe it in your final message.\n\
             Do not commit, stash, switch branches, reset or open a pull request; the lead does that. Do the work now, without asking for approval. {checks}\n\
             End with a short report for the lead: what you changed, what you checked and its result, and what is left or needed from others.\n\n\
             Task:\n{task}",
            self.list()
        )
    }
}

/// Which agent is changing what, across all chats. A file has one writer at a time.
#[derive(Clone, Default)]
pub struct Desk(Arc<Mutex<Vec<(String, PathBuf)>>>);

/// Files taken from the [`Desk`]; dropping it puts them back.
pub struct Reserved(Desk, Vec<PathBuf>);

impl Desk {
    pub fn reserve(&self, helper: &str, work: &Assignment) -> Result<Reserved, String> {
        let mut taken = lock(&self.0);
        let wanted: Vec<_> = work.files.iter().map(|f| folded(f)).collect();
        for file in &wanted {
            if let Some((owner, other)) = taken
                .iter()
                .find(|(_, other)| file.starts_with(other) || other.starts_with(file))
            {
                let root = folded(&work.root);
                let other = other.strip_prefix(&root).unwrap_or(other);
                return Err(format!(
                    "{owner} is changing {} right now, and a file has one writer at a time. Give this helper other files, or wait for {owner} with wait_agents first.",
                    other.display()
                ));
            }
        }
        taken.extend(wanted.iter().map(|f| (helper.to_owned(), f.clone())));
        Ok(Reserved(self.clone(), wanted))
    }
}

impl Drop for Reserved {
    fn drop(&mut self) {
        // Nobody else can hold the same path.
        lock(&self.0.0).retain(|(_, file)| !self.1.contains(file));
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn piece(helper: &str, files: &str) -> Part {
        Part {
            helper: helper.into(),
            title: format!("Build {files}"),
            files: files.into(),
        }
    }

    fn part(root: &Path, files: &[&str]) -> Result<Assignment, String> {
        let files: Vec<_> = files.iter().map(|f| f.to_string()).collect();
        Assignment::new(root, &files, true)
    }

    #[test]
    fn a_file_has_one_writer_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        std::fs::create_dir(dir.path().join("ui")).unwrap();
        let desk = Desk::default();
        let ui = desk
            .reserve("codex", &part(dir.path(), &["ui/"]).unwrap())
            .unwrap();
        for files in [&["ui/a.ts"][..], &["ui"], &["UI/b.ts"], &["src", "./ui/c"]] {
            let refused = desk.reserve("agy", &part(dir.path(), files).unwrap());
            assert!(refused.err().unwrap().contains("codex is changing ui"));
        }
        // A refused request keeps nothing, and a similar name is another file.
        let _src = desk
            .reserve("agy", &part(dir.path(), &["src", "ui.md"]).unwrap())
            .unwrap();
        drop(ui);
        desk.reserve("claude", &part(dir.path(), &["ui/a.ts"]).unwrap())
            .unwrap();
    }

    #[test]
    fn an_assignment_stays_inside_the_project() {
        let dir = tempfile::tempdir().unwrap();
        let other = tempfile::tempdir().unwrap();
        std::os::unix::fs::symlink(other.path(), dir.path().join("link")).unwrap();
        for bad in [
            "",
            ".",
            "/",
            "../x",
            "src/../../x",
            "src/*.rs",
            "link/x",
            ".git/config",
        ] {
            assert!(part(dir.path(), &[bad]).is_err(), "{bad}");
        }
        assert!(part(dir.path(), &[]).is_err());
        let absolute = dir.path().join("src/new.rs");
        let work = part(dir.path(), &["docs", absolute.to_str().unwrap()]).unwrap();
        assert_eq!(work.list(), "docs, src/new.rs");
        assert_eq!(work.stray("docs/deep/a.md"), None);
        assert_eq!(work.stray(absolute.to_str().unwrap()), None);
        assert_eq!(work.stray("src/old.rs").unwrap(), "src/old.rs");
        assert_eq!(work.stray("/tmp/scratch"), None);
    }

    /// Aborted before it ran at all: the files are free when the lead hears of it.
    #[tokio::test]
    async fn files_are_free_before_the_end_is_reported() {
        let dir = tempfile::tempdir().unwrap();
        let work = part(dir.path(), &["a.rs"]).unwrap();
        let desk = Desk::default();
        let crew = Crew::new(Rights::ALL);
        for _ in 0..50 {
            let reserved = desk.reserve("codex", &work).unwrap();
            crew.start(piece("codex", &work.list()), async move {
                let _reserved = reserved;
                std::future::pending().await
            })
            .unwrap();
            crew.stop();
            crew.idle().await;
        }
    }

    #[tokio::test]
    async fn results_arrive_once_and_stopping_ends_the_work() {
        let crew = Crew::new(Rights::ALL);
        let second = Duration::from_secs(1);
        assert!(crew.wait(second).await.contains("No other helper"));
        let (send, receive) = tokio::sync::oneshot::channel::<()>();
        crew.start(piece("codex", "ui"), async move {
            let _ = receive.await;
            Ok("Built it".into())
        })
        .unwrap();
        crew.start(piece("agy", "docs"), async { Err("No quota".into()) })
            .unwrap();
        let first = crew.wait(second).await;
        assert!(first.contains("agy (task 2, docs) FAILED") && first.contains("No quota"));
        assert!(first.contains("Still working: codex (task 1, ui)"));
        let waiting = crew.wait(Duration::from_millis(20)).await;
        assert!(waiting.starts_with("Still working"), "{waiting}");
        send.send(()).unwrap();
        let last = crew.wait(second).await;
        assert!(last.contains("Built it") && !last.contains("No quota"));
        assert!(!crew.busy());

        // Stopping drops the work itself, which ends its process and frees its files.
        let alive = Arc::new(());
        let held = alive.clone();
        crew.start(piece("claude", "src"), async move {
            let _held = held;
            std::future::pending().await
        })
        .unwrap();
        assert!(crew.running());
        // Switching to plan mode ends the writers, and refuses new ones.
        crew.allow(Rights {
            write: false,
            commands: false,
        });
        assert!(
            crew.start(piece("agy", "src"), async { Ok("".into()) })
                .is_err()
        );
        crew.idle().await;
        assert_eq!(Arc::strong_count(&alive), 1);
        assert!(crew.leftovers()[0].contains("Stopped before it was done"));
        crew.allow(Rights::ALL);
        crew.rest(true);
        assert!(
            crew.start(piece("agy", ""), async { Ok("".into()) })
                .is_err()
        );
        crew.rest(false);
        let held = alive.clone();
        crew.start(piece("claude", "src"), async move {
            let _held = held;
            std::future::pending().await
        })
        .unwrap();
        drop(crew);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(Arc::strong_count(&alive), 1);
    }

    #[tokio::test]
    async fn the_user_sees_every_step_and_can_stop_one_helper() {
        let crew = Crew::new(Rights::ALL);
        let seen = Arc::new(Mutex::new(Vec::new()));
        let log = seen.clone();
        crew.watch(move |helpers| lock(&log).push(helpers));
        let last = || lock(&seen).last().cloned().unwrap();
        crew.start(piece("codex", "ui"), async {
            report(Step::Model("fast".into()));
            report(Step::Tool("Edit ui/a.ts".into()));
            std::future::pending().await
        })
        .unwrap();
        crew.start(piece("agy", "docs"), async { Ok("Wrote it".into()) })
            .unwrap();
        while last().len() < 2
            || last()[1].status == TaskStatus::Running
            || last()[0].tool_uses == 0
        {
            tokio::task::yield_now().await;
        }
        let now = last();
        assert_eq!(now[0].activity.as_deref(), Some("Edit ui/a.ts"));
        assert_eq!(now[0].model.as_deref(), Some("fast"));
        assert_eq!(now[1].status, TaskStatus::Completed);
        assert_eq!(now[1].report.as_deref(), Some("Wrote it"));

        // A question the lead waits for is shown as well, but is not its to collect.
        let asked = crew.follow(piece("claude", ""));
        assert_eq!(last()[2].status, TaskStatus::Running);
        assert!(!last()[2].can_stop && last()[0].can_stop);
        asked.done(Ok("Looks right".into()));
        assert_eq!(last()[2].status, TaskStatus::Completed);

        assert!(crew.stop_one(&now[0].id) && !crew.stop_one("team-9"));
        crew.idle().await;
        assert_eq!(last()[0].status, TaskStatus::Stopped);
        let reports = crew.wait(Duration::from_secs(1)).await;
        assert!(
            reports.contains("The user stopped this helper") && !reports.contains("Looks right")
        );
    }
}
