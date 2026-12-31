//! Helpers that work in the background while their lead goes on, and the files each may change.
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

struct Task {
    id: usize,
    helper: String,
    files: String,
    started: Instant,
    abort: Option<AbortHandle>,
    outcome: Option<(Outcome, Duration)>,
    /// The lead has seen the outcome.
    told: bool,
}

impl Task {
    fn name(&self) -> String {
        let files = if self.files.is_empty() {
            "read-only"
        } else {
            &self.files
        };
        format!("{} (task {}, {files})", self.helper, self.id)
    }
}

/// The background tasks of one message. Dropping it stops them.
pub struct Crew {
    write: AtomicBool,
    commands: AtomicBool,
    /// The lead's turn is over: nobody could stop or hear a new task.
    resting: AtomicBool,
    tasks: Mutex<Vec<Task>>,
    news: Notify,
}

/// Reports a task's end however it comes: an answer, a panic or an abort.
struct Finish(Weak<Crew>, usize, Option<Outcome>);

/// Dropped in this order: the files are free before the lead hears that the work is over.
struct Job<F> {
    work: std::pin::Pin<Box<F>>,
    finish: Finish,
}

impl Drop for Finish {
    fn drop(&mut self) {
        let Some(crew) = self.0.upgrade() else { return };
        let outcome = self
            .2
            .take()
            .unwrap_or_else(|| Err("Stopped before it was done.".into()));
        if let Some(task) = lock(&crew.tasks).iter_mut().find(|t| t.id == self.1) {
            task.outcome = Some((outcome, task.started.elapsed()));
        }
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
        })
    }

    /// The lead's own permissions changed while it works.
    pub fn allow(&self, rights: Rights) {
        self.write.store(rights.write, Ordering::SeqCst);
        self.commands.store(rights.commands, Ordering::SeqCst);
        if !rights.write {
            self.end(|task| !task.files.is_empty());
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
        helper: &str,
        files: String,
        work: impl Future<Output = Outcome> + Send + 'static,
    ) -> Outcome {
        // Checked under the lock that `stop` takes, so no task slips past it.
        let mut tasks = lock(&self.tasks);
        if self.resting() {
            return Err("Your message has ended, so no helper can start now.".into());
        }
        if !files.is_empty() && !self.rights().write {
            return Err("You may only read now, so your helpers only read too.".into());
        }
        let id = tasks.len() + 1;
        let mut job = Job {
            work: Box::pin(work),
            finish: Finish(Arc::downgrade(self), id, None),
        };
        // It reports through the same lock, so it cannot finish before it is listed.
        let handle = tokio::spawn(async move {
            let outcome = job.work.as_mut().await;
            job.finish.2 = Some(outcome);
            drop(job);
        });
        tasks.push(Task {
            id,
            helper: helper.to_owned(),
            files,
            started: Instant::now(),
            abort: Some(handle.abort_handle()),
            outcome: None,
            told: false,
        });
        Ok(tasks[id - 1].name())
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
                let (outcome, took) = t.outcome.as_ref()?;
                t.told = true;
                let (word, text) = match outcome {
                    Ok(text) => ("finished", text),
                    Err(text) => ("FAILED", text),
                };
                Some(format!(
                    "## {} {word} after {} s\n\n{text}",
                    t.name(),
                    took.as_secs()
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
            crew.start("codex", work.list(), async move {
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
        crew.start("codex", "ui".into(), async move {
            let _ = receive.await;
            Ok("Built it".into())
        })
        .unwrap();
        crew.start("agy", "docs".into(), async { Err("No quota".into()) })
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
        crew.start("claude", "src".into(), async move {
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
            crew.start("agy", "src".into(), async { Ok("".into()) })
                .is_err()
        );
        crew.idle().await;
        assert_eq!(Arc::strong_count(&alive), 1);
        assert!(crew.leftovers()[0].contains("Stopped before it was done"));
        crew.allow(Rights::ALL);
        crew.rest(true);
        assert!(
            crew.start("agy", "".into(), async { Ok("".into()) })
                .is_err()
        );
        crew.rest(false);
        let held = alive.clone();
        crew.start("claude", "src".into(), async move {
            let _held = held;
            std::future::pending().await
        })
        .unwrap();
        drop(crew);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(Arc::strong_count(&alive), 1);
    }
}
