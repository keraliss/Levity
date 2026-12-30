//! Codex exec can report lifetime thread totals, including turns outside Levity.
//! Match the CLI snapshot to a task in that thread's local rollout. A task can
//! contain several model calls, so last_token_usage alone isn't the turn cost.
use super::{Agent, Record};
use serde::Deserialize;
use std::{
    collections::HashMap,
    fs,
    io::{BufRead, BufReader},
    os::unix::fs::OpenOptionsExt,
    path::{Path, PathBuf},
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

struct Task {
    started: u64,
    total: Counts,
    delta: Counts,
    context: u64,
}

fn tasks(mut reader: impl BufRead) -> Vec<Task> {
    let mut tasks = vec![];
    let mut previous = None;
    let mut start = None;
    let mut baseline = None;
    let mut line = String::new();
    loop {
        line.clear();
        match reader.read_line(&mut line) {
            Ok(0) => break,
            Err(_) => return vec![],
            _ => {}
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

fn apply(row: &mut Record, tasks: &[Task]) -> Option<u64> {
    let start = row.ended.saturating_sub(row.ms) / 1000;
    let task = tasks.iter().rev().find(|t| {
        (start..=row.ended / 1000).contains(&t.started)
            && row.input == Some(t.total.input_tokens)
            && row.output == Some(t.total.output_tokens)
            && row.cached.is_none_or(|c| c == t.total.cached_input_tokens)
    })?;
    row.input = Some(task.delta.input_tokens);
    row.cached = Some(task.delta.cached_input_tokens);
    row.output = Some(task.delta.output_tokens);
    row.per_turn = true;
    Some(task.context)
}

pub fn resumed(row: &mut Record, thread: &str) -> Option<u64> {
    apply(row, &rollout(thread)?)
}

#[derive(Deserialize)]
struct Header {
    #[serde(rename = "codexThread")]
    thread: String,
}

pub fn repair(dir: &Path, rows: &mut [Record]) -> bool {
    let mut by_session = HashMap::new();
    let mut changed = false;
    for row in rows
        .iter_mut()
        .filter(|r| r.agent == Agent::Codex && !r.per_turn && r.input.is_some())
    {
        let tasks = by_session.entry(row.session.clone()).or_insert_with(|| {
            uuid::Uuid::parse_str(&row.session).ok()?;
            let file = open(&dir.join(format!("{}.json", row.session)))?;
            let header: Header = serde_json::from_reader(BufReader::new(file)).ok()?;
            rollout(&header.thread)
        });
        if let Some(tasks) = tasks {
            changed |= apply(row, tasks).is_some()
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
