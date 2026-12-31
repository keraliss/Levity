//! One local record per finished turn, independent of conversation retention.
pub mod codex;
pub mod prices;
use crate::chat::Agent;
use serde::{Deserialize, Serialize};
use std::{
    collections::HashMap,
    fs,
    io::{self, BufRead, Write},
    path::Path,
    sync::Mutex,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Billing {
    Plan,
    Api,
    #[default]
    Unknown,
}

#[derive(Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Record {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub team: Option<crate::team::Report>,
    pub session: String,
    pub project: Option<String>,
    pub agent: Agent,
    pub model: String,
    pub ended: u64,
    pub ms: u64,
    #[serde(default)]
    pub per_turn: bool,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    #[serde(default)]
    pub billing: Billing,
    pub api_estimate: Option<f64>,
}

impl Record {
    pub fn hide_unverified(&mut self) {
        // A request always reads something, so zero means nothing was reported.
        let empty = self.input.unwrap_or(0) == 0 && self.output.unwrap_or(0) == 0;
        if empty || (self.agent == Agent::Codex && !self.per_turn) {
            self.input = None;
            self.cached = None;
            self.output = None;
        }
    }
}

/// Gemini rows of Levity 0.1.2 and older hold the running total of their
/// conversation. They can be told by their missing `cached`, which newer rows have.
fn split_running_totals(rows: &mut [Record]) {
    let mut totals = HashMap::new();
    for row in rows {
        let (Agent::Agy, None, Some(input), Some(output)) =
            (row.agent, row.cached, row.input, row.output)
        else {
            continue;
        };
        if input == 0 && output == 0 {
            continue;
        }
        let (read, written) = totals
            .insert(row.session.clone(), (input, output))
            .unwrap_or_default();
        // A smaller total belongs to a new conversation.
        if input >= read && output >= written {
            row.input = Some(input - read);
            row.output = Some(output - written);
        }
    }
}

static ACCESS: Mutex<()> = Mutex::new(());

use std::os::unix::fs::{MetadataExt, OpenOptionsExt, PermissionsExt};
const LOG: &str = "usage.jsonl";
const CONFIG: &str = "usage-privacy";

#[derive(Serialize, Deserialize, Clone, Copy)]
pub struct Policy {
    pub enabled: bool,
    pub days: u32,
}

fn policy(dir: &Path) -> io::Result<Policy> {
    let mut opts = fs::OpenOptions::new();
    let p: Policy = match opts
        .read(true)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(CONFIG))
    {
        Err(e) if e.kind() == io::ErrorKind::NotFound => Policy {
            enabled: true,
            days: 0,
        },
        f => serde_json::from_reader(f?)?,
    };
    validate(p)?;
    Ok(p)
}
fn validate(p: Policy) -> io::Result<()> {
    if matches!(p.days, 0 | 7 | 30 | 90) {
        Ok(())
    } else {
        Err(io::Error::other("Invalid retention period"))
    }
}

fn open(dir: &Path, append: bool) -> io::Result<Option<fs::File>> {
    let file = match fs::OpenOptions::new()
        .read(true)
        .append(append)
        .create(append)
        .mode(0o600)
        .custom_flags(libc::O_NOFOLLOW | libc::O_NONBLOCK)
        .open(dir.join(LOG))
    {
        Err(e) if !append && e.kind() == io::ErrorKind::NotFound => return Ok(None),
        result => result?,
    };
    let meta = file.metadata()?;
    if !meta.is_file() || meta.nlink() != 1 {
        return Err(io::Error::other("Expected a private usage file"));
    }
    if meta.permissions().mode() & 0o777 != 0o600 {
        file.set_permissions(fs::Permissions::from_mode(0o600))?;
    }
    Ok(Some(file))
}

fn read(dir: &Path, days: u32, repair: bool) -> io::Result<Vec<Record>> {
    let Some(file) = open(dir, false)? else {
        return Ok(vec![]);
    };
    let cutoff = crate::chat::now_ms().saturating_sub(u64::from(days) * 86_400_000);
    let mut rows = Vec::new();
    let mut expired = false;
    let mut malformed = false;
    for line in io::BufReader::new(file).lines() {
        if let Ok(row) = serde_json::from_str::<Record>(&line?) {
            if days > 0 && row.ended < cutoff {
                expired = true;
            } else {
                rows.push(row)
            }
        } else {
            malformed = true;
        }
    }
    let corrected = repair && codex::repair(dir, &mut rows);
    // A correction must not discard malformed or partially written records.
    if expired || (corrected && !malformed) {
        rewrite(dir, &rows)?;
    }
    Ok(rows)
}

fn rewrite(dir: &Path, rows: &[Record]) -> io::Result<()> {
    let mut bytes = Vec::new();
    for row in rows {
        serde_json::to_writer(&mut bytes, row)?;
        bytes.push(b'\n');
    }
    crate::chat::write_private(&dir.join(LOG), &bytes).map_err(io::Error::other)
}

pub fn maintain(dir: &Path) -> io::Result<()> {
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let p = policy(dir)?;
    if p.days > 0 {
        read(dir, p.days, false)?;
    } else {
        open(dir, false)?;
    }
    Ok(())
}

pub fn append(dir: &Path, record: &Record) -> io::Result<()> {
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let p = policy(dir)?;
    if !p.enabled {
        return Ok(());
    }
    if p.days > 0 {
        read(dir, p.days, false)?;
    }
    fs::create_dir_all(dir)?;
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    open(dir, true)?
        .ok_or_else(|| io::Error::other("Could not create usage file"))?
        .write_all(&bytes)
}

pub fn history(dir: &Path) -> io::Result<Vec<Record>> {
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let mut rows = read(dir, policy(dir)?.days, true)?;
    // The log keeps what the agents reported; only the copy for the UI changes.
    split_running_totals(&mut rows);
    // Keep unresolved snapshots on disk for a later retry, never count them.
    for r in &mut rows {
        r.hide_unverified();
    }
    Ok(rows)
}

pub fn privacy(dir: &Path, next: Option<Policy>, clear: bool) -> io::Result<Policy> {
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    if clear {
        match fs::remove_file(dir.join(LOG)) {
            Err(e) if e.kind() != io::ErrorKind::NotFound => return Err(e),
            _ => {}
        }
    }
    if let Some(p) = next {
        validate(p)?;
        crate::chat::write_private(&dir.join(CONFIG), &serde_json::to_vec(&p)?)
            .map_err(io::Error::other)?;
        if p.days > 0 {
            read(dir, p.days, false)?;
        }
    }
    policy(dir)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn gemini_totals_become_turns_and_zero_is_not_a_count() {
        let temp = tempfile::tempdir().unwrap();
        let rows = [
            ("a", "null", 40_000, 3_000),
            ("b", "null", 500, 20),
            ("a", "null", 0, 0),
            ("a", "null", 110_000, 18_000),
            ("a", "null", 9_000, 100),
            ("a", "7000", 12_000, 90),
        ]
        .map(|(session, cached, input, output)| {
            format!(r#"{{"session":"{session}","agent":"agy","model":"","ended":1,"ms":2,"perTurn":true,"input":{input},"cached":{cached},"output":{output}}}"#)
        });
        let log = rows.join("\n") + "\n";
        fs::write(temp.path().join(LOG), &log).unwrap();
        for _ in 0..2 {
            let seen: Vec<_> = history(temp.path())
                .unwrap()
                .iter()
                .map(|r| r.input.zip(r.output))
                .collect();
            assert_eq!(
                seen,
                [
                    Some((40_000, 3_000)),
                    Some((500, 20)),
                    None,
                    Some((70_000, 15_000)),
                    Some((9_000, 100)),
                    Some((12_000, 90)),
                ]
            );
        }
        assert_eq!(fs::read_to_string(temp.path().join(LOG)).unwrap(), log);
    }
    #[test]
    fn history_is_private_optional_and_expires() {
        let temp = tempfile::tempdir().unwrap();
        let d = temp.path();
        let path = d.join(LOG);
        let mut r = Record {
            team: None,
            session: "demo".into(),
            project: None,
            agent: Agent::Codex,
            model: "".into(),
            ended: 1,
            ms: 2,
            per_turn: true,
            input: None,
            output: None,
            cached: None,
            billing: Billing::Unknown,
            api_estimate: None,
        };
        append(d, &r).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
        maintain(d).unwrap();
        assert_eq!(path.metadata().unwrap().mode() & 0o777, 0o600);
        privacy(
            d,
            Some(Policy {
                enabled: false,
                days: 0,
            }),
            false,
        )
        .unwrap();
        append(d, &r).unwrap();
        assert_eq!(history(d).unwrap().len(), 1);
        privacy(
            d,
            Some(Policy {
                enabled: true,
                days: 7,
            }),
            false,
        )
        .unwrap();
        r.ended = crate::chat::now_ms();
        append(d, &r).unwrap();
        assert_eq!(history(d).unwrap().len(), 1);
        privacy(d, None, true).unwrap();
        assert!(!path.exists());
        assert_eq!(policy(d).unwrap().days, 7);
        fs::write(d.join(CONFIG), "broken").unwrap();
        assert!(append(d, &r).is_err());
        assert!(!path.exists());
    }
}
