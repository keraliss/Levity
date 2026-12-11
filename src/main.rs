use anyhow::{Context, Result, bail};
use levity::agents::{
    protocol::{self, AgentKind},
    transport::Transport,
};
use serde_json::json;
use std::path::Path;
use tokio::io::{AsyncBufReadExt, BufReader};

#[tokio::main]
async fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.len() < 2 || !matches!(args[0].as_str(), "probe" | "drive") {
        eprintln!(
            "Usage: cargo run -- probe codex [folder]\n       cargo run -- drive <claude|codex> [folder]\n\nDrive accepts JSON lines on stdin; /quit stops the child.\nOutput contains only redacted protocol structure. No prompts are sent automatically."
        );
        return Ok(());
    }
    let kind = match args[1].as_str() {
        "claude" => AgentKind::Claude,
        "codex" => AgentKind::Codex,
        _ => bail!("agent must be claude or codex"),
    };
    if args[0] == "probe" && !matches!(kind, AgentKind::Codex) {
        bail!("only Codex has a no-turn handshake probe; use drive claude");
    }
    let root = Path::new(args.get(2).map(String::as_str).unwrap_or("."));
    let mut transport = Transport::spawn(kind, root)?;
    let outcome = async {
        if matches!(kind, AgentKind::Codex) {
            transport.send(&protocol::codex_initialize()).await?;
            loop {
                let response = transport.receive_with_timeout().await?;
                println!("{}", protocol::structural_record(&response));
                if response.get("id") == Some(&json!(1)) {
                    if response.get("error").is_some() {
                        bail!("Codex rejected initialization");
                    }
                    break;
                }
            }
            transport.send(&json!({"method":"initialized"})).await?;
        }
        if args[0] == "probe" {
            return Ok(());
        }
        eprintln!(
            "Ready. Enter protocol JSON lines; /quit exits. Approval replies must be explicit."
        );
        let mut input = BufReader::new(tokio::io::stdin()).lines();
        loop {
            tokio::select! {
                line = input.next_line() => {
                    let Some(line) = line? else { break; };
                    if line.trim() == "/quit" { break; }
                    let value = serde_json::from_str(&line).context("input must be a JSON object")?;
                    transport.send(&value).await?;
                }
                event = transport.next() => {
                    let Some(event) = event? else { break; };
                    println!("{}", protocol::structural_record(&event));
                }
            }
        }
        Ok(())
    }
    .await;
    let stopped = transport.stop().await;
    outcome.and(stopped)
}
