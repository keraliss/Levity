//! One local record per finished turn, independent of conversation retention.
use crate::chat::Agent;
use serde::{Deserialize, Serialize};
use std::{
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
    pub session: String,
    pub project: Option<String>,
    pub agent: Agent,
    pub model: String,
    pub ended: u64,
    pub ms: u64,
    pub input: Option<u64>,
    pub cached: Option<u64>,
    pub output: Option<u64>,
    #[serde(default)]
    pub billing: Billing,
    pub api_estimate: Option<f64>,
}

static ACCESS: Mutex<()> = Mutex::new(());

pub fn append(dir: &Path, record: &Record) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(record)?;
    bytes.push(b'\n');
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    fs::create_dir_all(dir)?;
    fs::OpenOptions::new()
        .create(true)
        .append(true)
        .open(dir.join("usage.jsonl"))?
        .write_all(&bytes)
}

pub fn history(dir: &Path) -> io::Result<Vec<Record>> {
    let _guard = ACCESS.lock().unwrap_or_else(|e| e.into_inner());
    let file = match fs::File::open(dir.join("usage.jsonl")) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(vec![]),
        other => other?,
    };
    let mut rows = Vec::new();
    for line in io::BufReader::new(file).lines() {
        // A torn write must not hide the rest of the history.
        if let Ok(row) = serde_json::from_str(&line?) {
            rows.push(row);
        }
    }
    Ok(rows)
}
