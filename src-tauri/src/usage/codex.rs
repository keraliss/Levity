//! Codex exec can report lifetime thread totals, including turns outside Levity.
//! Match the CLI snapshot to a task in that thread's local rollout. A task can
//! contain several model calls, so last_token_usage alone isn't the turn cost.
use super::{Agent, Record};
use serde::Deserialize;
use std::{
    collections::{HashMap, HashSet},
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
    sync::Mutex,
};

#[derive(Clone, Copy, Default, Deserialize, PartialEq, Eq, Debug)]
struct Counts {
    input_tokens: u64,
    cached_input_tokens: u64,
    output_tokens: u64,
}
impl Counts {
    fn since(self, prior: Self) -> Option<Self> {
        let delta = Self {
            input_tokens: self.input_tokens.checked_sub(prior.input_tokens)?,
            cached_input_tokens: self
                .cached_input_tokens
                .checked_sub(prior.cached_input_tokens)?,
            output_tokens: self.output_tokens.checked_sub(prior.output_tokens)?,
        };
        (delta.cached_input_tokens <= delta.input_tokens).then_some(delta)
    }
}
#[derive(Deserialize)]
struct Event {
    #[serde(rename = "type")]
    kind: String,
    payload: Payload,
}
#[derive(Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
enum Payload {
    TaskStarted { started_at: Option<u64> },
    TokenCount { info: Option<Info> },
}
#[derive(Deserialize)]
struct Info {
    total_token_usage: Counts,
    last_token_usage: Counts,
}

/// Names the model of the calls that follow it.
#[derive(Deserialize)]
struct Context {
    #[serde(rename = "type")]
    kind: String,
    payload: ContextPayload,
}
#[derive(Deserialize)]
struct ContextPayload {
    model: Option<String>,
}

struct Task {
    started: u64,
    model: Option<String>,
    total: Counts,
    delta: Counts,
    context: u64,
}

fn tasks(mut reader: impl BufRead) -> Vec<Task> {
    let mut tasks = vec![];
    let mut previous = None;
    let mut start = None;
    let mut baseline = None;
    let mut model = None;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Err(_) => return vec![],
            _ => {}
        }
        if line.contains("\"turn_context\"")
            && let Ok(context) = serde_json::from_str::<Context>(&line)
            && context.kind == "turn_context"
        {
            model = context.payload.model.or(model);
            continue;
        }
        if !line.contains("\"event_msg\"")
            || !(line.contains("\"task_started\"") || line.contains("\"token_count\""))
        {
            continue;
        }
        let Ok(event) = serde_json::from_str::<Event>(&line) else {
            continue;
        };
        if event.kind != "event_msg" {
            continue;
        }
        match event.payload {
            Payload::TaskStarted { started_at } => {
                start = started_at;
                baseline = previous;
            }
            Payload::TokenCount { info: Some(info) } => {
                let total = info.total_token_usage;
                if previous == Some(total) {
                    continue;
                }
                if previous.is_none() && total == info.last_token_usage {
                    baseline = Some(Counts::default())
                }
                previous = Some(total);
                if let (Some(started), Some(prior)) = (start, baseline)
                    && let Some(delta) = total.since(prior)
                {
                    tasks.push(Task {
                        started,
                        model: model.clone(),
                        total,
                        delta,
                        context: info.last_token_usage.input_tokens,
                    });
                }
            }
            _ => {}
        }
    }
    tasks
}

fn open(path: &Path) -> Option<fs::File> {
    let file = fs::OpenOptions::new()
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(path)
        .ok()?;
    file.metadata().ok()?.is_file().then_some(file)
}

fn rollout(thread: &str) -> Option<Vec<Task>> {
    uuid::Uuid::parse_str(thread).ok()?;
    let home = std::env::var_os("CODEX_HOME")
        .map(PathBuf::from)
        .or_else(|| Some(PathBuf::from(std::env::var_os("HOME")?).join(".codex")))?;
    let suffix = format!("-{thread}.jsonl");
    let entries = ignore::WalkBuilder::new(home.join("sessions"))
        .standard_filters(false)
        .max_depth(Some(4))
        .build();
    let entry = entries
        .flatten()
        .find(|e| e.file_name().to_string_lossy().ends_with(&suffix))?;
    Some(tasks(BufReader::new(open(entry.path())?)))
}

/// Fills in what `codex exec` left out of the row, from the tasks that started
/// during its turn. Returns the size of the context when it found the counts.
fn apply(row: &mut Record, tasks: &[Task]) -> Option<u64> {
    let turn = row.ended.saturating_sub(row.ms) / 1000..=row.ended / 1000;
    let mut during = tasks.iter().rev().filter(|t| turn.contains(&t.started));
    let last = during.clone().next()?;
    if row.model.is_empty() {
        row.model = last.model.clone().unwrap_or_default();
    }
    let task = if stopped(row) {
        // It ended before a report. Only a single task can be told apart.
        during.all(|t| t.started == last.started).then_some(last)?
    } else if !row.per_turn {
        during.find(|t| {
            row.input == Some(t.total.input_tokens)
                && row.output == Some(t.total.output_tokens)
                && row.cached.is_none_or(|c| c == t.total.cached_input_tokens)
        })?
    } else {
        return None;
    };
    row.input = Some(task.delta.input_tokens);
    row.cached = Some(task.delta.cached_input_tokens);
    row.output = Some(task.delta.output_tokens);
    row.per_turn = true;
    Some(task.context)
}

fn stopped(row: &Record) -> bool {
    row.input.is_none() && row.output.is_none()
}

fn incomplete(row: &Record) -> bool {
    row.agent == Agent::Codex && (!row.per_turn || row.model.is_empty() || stopped(row))
}

pub fn complete(row: &mut Record, thread: &str) -> Option<u64> {
    if !incomplete(row) {
        return None;
    }
    apply(row, &rollout(thread)?)
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "codexThread")]
    thread: String,
}

/// Rows that stayed incomplete, so that each start of the app reads them once.
static TRIED: Mutex<Option<HashSet<(String, u64)>>> = Mutex::new(None);

pub fn repair(dir: &Path, rows: &mut [Record]) -> bool {
    let mut by_session = HashMap::new();
    let mut changed = false;
    let mut tried = TRIED.lock().unwrap_or_else(|e| e.into_inner());
    let tried = tried.get_or_insert_default();
    for row in rows.iter_mut().filter(|r| incomplete(r)) {
        let first = tried.insert((row.session.clone(), row.ended));
        let unverified = !row.per_turn && !stopped(row);
        if !first && !unverified {
            continue;
        }
        let tasks = by_session.entry(row.session.clone()).or_insert_with(|| {
            uuid::Uuid::parse_str(&row.session).ok()?;
            let file = open(&dir.join(format!("{}.json", row.session)))?;
            let header: Header = serde_json::from_reader(BufReader::new(file)).ok()?;
            rollout(&header.thread)
        });
        if let Some(tasks) = tasks {
            let unnamed = row.model.is_empty();
            changed |= apply(row, tasks).is_some() | (unnamed && !row.model.is_empty());
        }
    }
    changed
}

#[cfg(test)]
mod tests {
    use super::*;
    fn row() -> Record {
        serde_json::from_str(r#"{"session":"demo","agent":"codex","model":"","ended":20900,"ms":3000,"input":12000,"cached":8200,"output":1082}"#).unwrap()
    }
    fn counters(i: u64, c: u64, o: u64) -> String {
        let total = serde_json::json!({"input_tokens":i,"cached_input_tokens":c,"output_tokens":o});
        serde_json::json!({"type":"event_msg","payload":{"type":"token_count","info":{"total_token_usage":total,"last_token_usage":{"input_tokens":123,"cached_input_tokens":12,"output_tokens":5}}}}).to_string()
    }
    #[test]
    fn includes_all_calls_and_excludes_previous_turns() {
        let log = [
            counters(10000, 8000, 1000),
            r#"{"type":"event_msg","payload":{"type":"task_started","started_at":18}}"#.into(),
            counters(10000, 8000, 1000),
            counters(11877, 8188, 1077),
            counters(12000, 8200, 1082),
        ]
        .join("\n");
        let snapshots = tasks(log.as_bytes());
        let mut r = row();
        assert_eq!(apply(&mut r, &snapshots), Some(123));
        assert_eq!(
            (r.input, r.cached, r.output),
            (Some(2000), Some(200), Some(82))
        );
        r.hide_unverified();
        assert_eq!(r.input.unwrap() + r.output.unwrap(), 2082);
        assert!(r.per_turn);
        let mut other = row();
        other.ended = 30000;
        assert_eq!(apply(&mut other, &snapshots), None);
        other.hide_unverified();
        assert_eq!(
            (other.input, other.cached, other.output),
            (None, None, None)
        );
    }
    fn task(started: u64, model: &str) -> [String; 2] {
        [
            serde_json::json!({"type":"event_msg","payload":{"type":"task_started","started_at":started}}).to_string(),
            serde_json::json!({"type":"turn_context","payload":{"turn_id":"t","model":model}}).to_string(),
        ]
    }
    #[test]
    fn names_the_model_that_the_cli_chose() {
        let mut log = vec![counters(0, 0, 0)];
        log.extend(task(18, "gpt-6.3-astra"));
        log.push(counters(12000, 8200, 1082));
        log.extend(task(40, "gpt-5.4"));
        log.push(counters(13000, 8200, 1182));
        let tasks = tasks(log.join("\n").as_bytes());
        // The counts of a verified row are not touched.
        let mut r = row();
        r.per_turn = true;
        assert_eq!(apply(&mut r, &tasks), None);
        assert_eq!((r.model.as_str(), r.input), ("gpt-6.3-astra", Some(12000)));
        let mut chosen = row();
        chosen.model = "gpt-5-mini".into();
        apply(&mut chosen, &tasks);
        assert_eq!(chosen.model, "gpt-5-mini");
        let mut elsewhere = row();
        elsewhere.ended = 30_000;
        apply(&mut elsewhere, &tasks);
        assert_eq!(elsewhere.model, "");
    }
    #[test]
    fn counts_a_stopped_turn_only_when_it_is_the_only_one() {
        let mut log = vec![counters(10000, 8000, 1000)];
        log.extend(task(18, "gpt-6.3-astra"));
        log.push(counters(11000, 8100, 1050));
        log.push(counters(12000, 8200, 1082));
        let stop = || {
            let mut r = row();
            (r.input, r.cached, r.output) = (None, None, None);
            r
        };
        let mut r = stop();
        assert_eq!(apply(&mut r, &tasks(log.join("\n").as_bytes())), Some(123));
        assert_eq!(
            (r.input, r.cached, r.output),
            (Some(2000), Some(200), Some(82))
        );
        assert!(r.per_turn);
        log.extend(task(19, "gpt-6.3-astra"));
        log.push(counters(13000, 8300, 1090));
        let mut r = stop();
        assert_eq!(apply(&mut r, &tasks(log.join("\n").as_bytes())), None);
        assert!(stopped(&r));
    }
    #[test]
    fn no_guess_with_truncated_or_reset_counters() {
        for prior in [String::new(), counters(14000, 8000, 1100)] {
            let log = [
                prior,
                r#"{"type":"event_msg","payload":{"type":"task_started","started_at":18}}"#.into(),
                counters(12000, 8200, 1082),
            ]
            .join("\n");
            assert!(apply(&mut row(), &tasks(log.as_bytes())).is_none());
        }
    }
}
