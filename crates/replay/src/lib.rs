//! A loopback-only ADEMark server with a unique script for each conversation.

use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::Path;
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize, de::DeserializeOwned};
use serde_json::json;
use tempfile::TempDir;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Lines};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use tokio::time::timeout;

pub const ADEMARK_REVISION: &str = "eb03592b4bd622a1a50d0f75c0cb9a7fd17ea2e6";
const CONTROL_TIMEOUT: Duration = Duration::from_secs(10);

pub fn prompt(session: usize) -> String {
    format!("replay:harness-bench-{session:04}")
}

pub fn answer(session: usize, turn: usize) -> String {
    format!("harness-bench session={session:04} turn={turn:04}")
}

fn write_session(mut writer: impl Write, session: usize, turns: usize) -> Result<()> {
    writeln!(
        writer,
        "{}",
        json!({
            "type": "session", "name": prompt(session), "api": "openai",
            "match": prompt(session), "pacing": "none", "stand_in": true
        })
    )?;
    for turn in 1..=turns {
        writeln!(
            writer,
            "{}",
            json!({
                "type": "turn", "index": turn - 1,
                "blocks": [{"type": "text", "text": answer(session, turn)}],
                "stop_reason": "end_turn", "usage": {"input_tokens": 12, "output_tokens": 8}
            })
        )?;
    }
    writer.flush()?;
    Ok(())
}

fn install(root: &Path, sessions: usize, turns: usize) -> Result<()> {
    for name in ["core", "replay", "sessions"] {
        fs::create_dir(root.join(name))?;
    }
    fs::write(root.join("host.ts"), include_str!("host.ts"))?;
    fs::write(
        root.join("core/clock.ts"),
        "export const nowNs = () => BigInt(Math.trunc(Bun.nanoseconds()));\n",
    )?;
    macro_rules! install_js {
        ($($name:literal),+) => {
            $(fs::write(
                root.join("replay").join($name),
                include_bytes!(concat!("../vendor/ademark/replay/", $name)),
            )?;)+
        };
    }
    install_js!(
        "server.ts",
        "openai.ts",
        "anthropic.ts",
        "session.ts",
        "normalize.ts"
    );
    for session in 1..=sessions {
        let file = File::create(root.join(format!("sessions/{session}.jsonl")))?;
        write_session(BufWriter::new(file), session, turns)?;
    }
    Ok(())
}

#[derive(Deserialize)]
struct Ready {
    port: u16,
    bun: String,
}

#[derive(Debug, Deserialize, Serialize)]
pub struct Stats {
    pub requests: usize,
    pub by_session: BTreeMap<String, usize>,
    pub unknown: usize,
    pub rewrite_misses: usize,
}

impl Stats {
    pub fn verify(&self, sessions: usize, turns: usize) -> Result<()> {
        ensure!(
            self.requests == sessions * turns
                && self.unknown == 0
                && self.rewrite_misses == 0
                && self.by_session.len() == sessions
                && (1..=sessions).all(|s| self.by_session.get(&prompt(s)) == Some(&turns)),
            "unexpected replay counts for {sessions} sessions × {turns} turns: {self:?}"
        );
        Ok(())
    }
}

pub struct Replay {
    child: Child,
    input: ChildStdin,
    output: Lines<BufReader<ChildStdout>>,
    _dir: TempDir,
    port: u16,
    pub bun_version: String,
}

async fn read<T: DeserializeOwned>(lines: &mut Lines<BufReader<ChildStdout>>) -> Result<T> {
    let line = lines
        .next_line()
        .await?
        .context("Bun exited before replying")?;
    serde_json::from_str(&line).context("invalid response from replay host")
}

impl Replay {
    pub async fn start(bun: &Path, sessions: usize, turns: usize) -> Result<Self> {
        let dir = tempfile::tempdir()?;
        install(dir.path(), sessions, turns)?;
        // Resolve version-manager shims before switching to a throwaway home.
        let exec = timeout(
            CONTROL_TIMEOUT,
            Command::new(bun)
                .args([
                    "--no-install",
                    "--no-env-file",
                    "-e",
                    "console.log(process.execPath)",
                ])
                .kill_on_drop(true)
                .output(),
        )
        .await
        .context("Bun lookup timed out")?
        .with_context(|| format!("cannot run {} (install Bun or supply --bun)", bun.display()))?;
        ensure!(
            exec.status.success(),
            "Bun lookup failed: {}",
            String::from_utf8_lossy(&exec.stderr)
        );
        let path = String::from_utf8(exec.stdout)?;
        let mut child = Command::new(path.trim())
            .args(["--no-install", "--no-env-file", "host.ts"])
            .current_dir(dir.path())
            .env_clear()
            .env("HOME", dir.path())
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("launching ADEMark replay with Bun")?;
        let input = child.stdin.take().context("missing replay stdin")?;
        let mut output =
            BufReader::new(child.stdout.take().context("missing replay stdout")?).lines();
        let ready: Ready = timeout(CONTROL_TIMEOUT, read(&mut output))
            .await
            .context("timed out starting replay")??;
        ensure!(ready.port != 0, "replay did not bind a port");
        Ok(Self {
            child,
            input,
            output,
            _dir: dir,
            port: ready.port,
            bun_version: ready.bun,
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://127.0.0.1:{}/v1", self.port)
    }

    /// Take and reset the per-trial counters only after all workers have stopped.
    pub async fn take_stats(&mut self) -> Result<Stats> {
        timeout(CONTROL_TIMEOUT, async {
            self.input.write_all(b"take\n").await?;
            read(&mut self.output).await
        })
        .await
        .context("timed out reading replay counters")?
    }

    pub async fn stop(mut self) -> Result<()> {
        drop(self.input);
        let status = timeout(CONTROL_TIMEOUT, self.child.wait())
            .await
            .context("timed out stopping replay")??;
        ensure!(status.success(), "replay exited with {status}");
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_identifies_both_session_and_turn() {
        let mut bytes = Vec::new();
        write_session(&mut bytes, 2, 3).unwrap();
        let lines: Vec<serde_json::Value> = String::from_utf8(bytes)
            .unwrap()
            .lines()
            .map(|line| serde_json::from_str(line).unwrap())
            .collect();
        assert_eq!(lines.len(), 4);
        assert_eq!(lines[0]["match"], prompt(2));
        assert_eq!(lines[3]["blocks"][0]["text"], answer(2, 3));
        assert_ne!(answer(2, 1), answer(1, 1));
    }

    #[test]
    fn rejects_fallbacks_and_cross_session_skew() {
        let mut stats = Stats {
            requests: 4,
            by_session: BTreeMap::from([(prompt(1), 2), (prompt(2), 2)]),
            unknown: 0,
            rewrite_misses: 0,
        };
        stats.verify(2, 2).unwrap();
        stats.unknown = 1;
        assert!(stats.verify(2, 2).is_err());
        stats.unknown = 0;
        stats.by_session.insert(prompt(1), 1);
        stats.by_session.insert(prompt(2), 3);
        assert!(stats.verify(2, 2).is_err());
    }
}
