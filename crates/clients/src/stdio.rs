//! Bounded JSON lines shared by stream-json and ACP. Drain stdout during
//! large writes so a second long prompt cannot block an earlier response.
use std::collections::VecDeque;
use std::process::Stdio;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::process::{Child, ChildStdin, ChildStdout, Command};

use crate::Reply;

const LIMIT: usize = 16 * 1024 * 1024;
pub struct Frame {
    pub body: Value,
    pub at: Instant,
}

struct Reader {
    input: BufReader<ChildStdout>,
    line: Vec<u8>,
}

impl Reader {
    // read_until is cancellation safe. A write can win the select with the
    // beginning of a frame still in line.
    async fn read(&mut self) -> Result<Frame> {
        let available = LIMIT - self.line.len();
        let n = (&mut self.input)
            .take(available as u64)
            .read_until(b'\n', &mut self.line)
            .await?;
        let at = Instant::now();
        ensure!(n > 0, "harness closed stdout");
        ensure!(
            self.line.ends_with(b"\n"),
            "oversized or incomplete harness frame"
        );
        let body = serde_json::from_slice(&self.line).context("invalid harness JSON")?;
        self.line.clear();
        Ok(Frame { body, at })
    }
}

pub struct Process {
    child: Child,
    stdin: Option<ChildStdin>,
    reader: Reader,
    early: VecDeque<Frame>,
}

impl Process {
    pub fn launch(command: &mut Command) -> Result<Self> {
        // OpenCode starts a private server. Keep it in a group we own so
        // cancellation cannot leave a worker behind.
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        command.process_group(0);
        let mut child = command
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("launching harness")?;
        let stdout = child.stdout.take().context("missing stdout")?;
        Ok(Self {
            stdin: child.stdin.take(),
            child,
            reader: Reader {
                input: BufReader::new(stdout),
                line: Vec::new(),
            },
            early: VecDeque::new(),
        })
    }
    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    pub async fn send(&mut self, body: Value) -> Result<()> {
        self.send_all([body]).await
    }

    pub async fn send_all(&mut self, frames: impl IntoIterator<Item = Value>) -> Result<()> {
        let mut bytes = Vec::new();
        for body in frames {
            serde_json::to_writer(&mut bytes, &body)?;
            bytes.push(b'\n');
        }
        let write = self
            .stdin
            .as_mut()
            .context("closed stdin")?
            .write_all(&bytes);
        tokio::pin!(write);
        loop {
            tokio::select! {
                biased;
                r=&mut write => return Ok(r?),
                f=self.reader.read() => {
                    ensure!(self.early.len()<8192,"too many pending harness events");
                    self.early.push_back(f?);
                }
            }
        }
    }

    pub async fn next(&mut self) -> Result<Frame> {
        if let Some(frame) = self.early.pop_front() {
            return Ok(frame);
        }
        self.reader.read().await
    }

    pub async fn stop(mut self, interrupted: bool) -> Result<()> {
        drop(self.stdin.take());
        let status = self.child.wait().await?;
        ensure!(
            status.success() || (interrupted && status.code() == Some(1)),
            "harness exited with {status}"
        );
        Ok(())
    }
    pub async fn crash(&mut self) -> Result<Instant> {
        let at = Instant::now();
        self.kill_group();
        self.child.kill().await?;
        Ok(at)
    }
    fn kill_group(&self) {
        #[cfg(any(target_os = "macos", target_os = "linux"))]
        if let Some(id) = self
            .pid()
            .and_then(|n| i32::try_from(n).ok())
            .filter(|id| *id > 1)
        {
            // SAFETY: the unreaped child is leader of a private group set at spawn.
            unsafe {
                libc::killpg(id, libc::SIGKILL);
            }
        }
    }
}
impl Drop for Process {
    fn drop(&mut self) {
        self.kill_group();
    }
}

#[derive(Default)]
pub struct Stream {
    pub text: String,
    pub first: Option<Instant>,
    last: Option<Instant>,
    count: usize,
    pub tool_start: Option<Instant>,
    pub tool_ms: Option<f64>,
}

impl Stream {
    pub fn push(&mut self, at: Instant, text: &str) {
        if !text.is_empty() {
            self.first.get_or_insert(at);
            self.last = Some(at);
            self.count += 1;
            self.text.push_str(text);
        }
    }
    pub fn tool_start(&mut self, at: Instant) -> Result<()> {
        ensure!(
            self.tool_start.replace(at).is_none() && self.first.is_none(),
            "unexpected or repeated tool call"
        );
        Ok(())
    }
    pub fn tool_done(&mut self, at: Instant) -> Result<()> {
        ensure!(self.tool_ms.is_none(), "duplicate tool completion");
        self.tool_ms = Some(
            at.duration_since(self.tool_start.context("unmatched tool completion")?)
                .as_secs_f64()
                * 1000.,
        );
        Ok(())
    }
    pub fn finish(self, completed_at: Instant, tool: bool) -> Result<Reply> {
        ensure!(
            tool == self.tool_ms.is_some() && tool == self.tool_start.is_some(),
            "missing or unexpected tool"
        );
        Ok(Reply {
            adapter_ms: None,
            text: self.text,
            first_at: self.first.context("no streamed reply")?,
            last_at: self.last.context("no final text")?,
            deltas: self.count,
            completed_at,
            tool_ms: self.tool_ms,
        })
    }
}
