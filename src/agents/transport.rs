use super::{env, protocol::AgentKind};
use anyhow::{Context, Result, bail};
use serde_json::Value;
use std::{path::Path, process::Stdio, time::Duration};
use tokio::{
    io::{AsyncBufReadExt, AsyncWriteExt, BufReader},
    process::{Child, ChildStdin, ChildStdout, Command},
};

pub struct Transport {
    child: Child,
    stdin: ChildStdin,
    stdout: tokio::io::Lines<BufReader<ChildStdout>>,
}

impl Transport {
    pub fn spawn(kind: AgentKind, root: &Path) -> Result<Self> {
        let root = root.canonicalize().context("cannot open workspace")?;
        if !root.is_dir() {
            bail!("workspace must be a directory");
        }
        let mut command = Command::new(kind.executable());
        command
            .args(kind.arguments())
            .current_dir(root)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            // Do not persist stderr: CLI diagnostics may contain credentials.
            .stderr(Stdio::null())
            .kill_on_drop(true);
        env::scrub(&mut command);
        let mut child = command
            .spawn()
            .with_context(|| format!("cannot start {} on PATH", kind.executable()))?;
        let stdin = child.stdin.take().context("missing child stdin")?;
        let stdout = BufReader::new(child.stdout.take().context("missing child stdout")?).lines();
        Ok(Self {
            child,
            stdin,
            stdout,
        })
    }

    pub async fn send(&mut self, value: &Value) -> Result<()> {
        let mut data = serde_json::to_vec(value)?;
        data.push(b'\n');
        self.stdin.write_all(&data).await?;
        self.stdin.flush().await?;
        Ok(())
    }

    pub async fn next(&mut self) -> Result<Option<Value>> {
        match self.stdout.next_line().await? {
            Some(line) => Ok(Some(
                serde_json::from_str(&line)
                    .context("CLI returned a non-JSON line (payload omitted)")?,
            )),
            None => Ok(None),
        }
    }

    pub async fn stop(&mut self) -> Result<()> {
        if self.child.try_wait()?.is_none() {
            self.child.kill().await?;
        }
        self.child.wait().await?;
        Ok(())
    }

    pub async fn receive_with_timeout(&mut self) -> Result<Value> {
        tokio::time::timeout(Duration::from_secs(20), self.next())
            .await
            .context("CLI response timed out after 20 seconds")??
            .context("CLI exited before responding")
    }
}
