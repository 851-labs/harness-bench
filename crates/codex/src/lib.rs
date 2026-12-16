//! Thin stdio client for Codex app-server. The caller supplies a configured
//! command and controls the process, thread and timeout policies independently.

mod batch;
mod wire;
pub use batch::{Outcome, Turn};

use std::path::Path;
use std::process::Stdio;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde_json::json;
use tokio::process::{Child, ChildStdin, ChildStdout, Command};
use wire::{Frame, Wire};

pub struct Client {
    child: Child,
    wire: Wire<ChildStdout, ChildStdin>,
}

#[derive(Debug)]
pub struct Reply {
    pub text: String,
    pub first_at: Instant,
    pub completed_at: Instant,
}

impl Client {
    /// The program must be a Codex CLI. Drop kills a client that could not
    /// shut down cleanly, including on cancellation or an outer timeout.
    pub async fn launch(mut command: Command) -> Result<Self> {
        let mut child = command
            .arg("app-server")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .kill_on_drop(true)
            .spawn()
            .context("spawning codex app-server")?;
        let mut wire = Wire::new(
            child.stdout.take().context("missing Codex stdout")?,
            child.stdin.take().context("missing Codex stdin")?,
        );
        wire.initialize().await.context("initializing Codex")?;
        Ok(Self { child, wire })
    }

    pub fn pid(&self) -> Option<u32> {
        self.child.id()
    }

    /// Open a new thread or resume exactly the requested persisted thread.
    pub async fn open(
        &mut self,
        cwd: &Path,
        provider: &str,
        existing: Option<&str>,
    ) -> Result<String> {
        let mut params = json!({
            "cwd":cwd, "modelProvider":provider,
            "approvalPolicy":"never", "sandbox":"read-only",
        });
        let method = match existing {
            Some(id) => {
                params["threadId"] = json!(id);
                "thread/resume"
            }
            None => "thread/start",
        };
        let result = self.wire.call(method, params).await?;
        let id = result["thread"]["id"]
            .as_str()
            .context("Codex returned no thread id")?;
        ensure!(
            !id.is_empty() && existing.is_none_or(|expected| expected == id),
            "{method} returned a different or empty thread id"
        );
        ensure!(
            result["modelProvider"] == provider,
            "Codex did not select the local replay provider, aborting before turn/start"
        );
        Ok(id.to_owned())
    }

    pub async fn turn(&mut self, thread: &str, prompt: &str) -> Result<Reply> {
        let result = self
            .wire
            .call(
                "turn/start",
                json!({
                    "threadId":thread, "input":[{"type":"text","text":prompt}]
                }),
            )
            .await?;
        let id = result["turn"]["id"].as_str().context("missing turn id")?;
        let mut stream = StreamedReply::default();
        loop {
            if let Some(reply) = stream.push(self.wire.next().await?, thread, id)? {
                return Ok(reply);
            }
        }
    }

    /// Unsubscription is acknowledged before teardown completes. Wait for
    /// thread/closed so the next resume never races an unloading thread.
    pub async fn unload(&mut self, thread: &str) -> Result<()> {
        let result = self
            .wire
            .call("thread/unsubscribe", json!({"threadId":thread}))
            .await?;
        ensure!(
            result["status"] == "unsubscribed",
            "unexpected unsubscribe result {result}"
        );
        loop {
            let body = self.wire.next().await?.body;
            match body["method"].as_str() {
                Some("thread/closed") if body["params"]["threadId"] == thread => return Ok(()),
                Some("error") => bail!("error while unloading: {}", body["params"]["error"]),
                _ => {}
            }
        }
    }

    pub async fn stop(mut self) -> Result<()> {
        self.wire.close().await?;
        let status = self.child.wait().await?;
        ensure!(status.success(), "Codex app-server exited with {status}");
        Ok(())
    }
}

#[derive(Default)]
struct StreamedReply {
    first_at: Option<Instant>,
    text: String,
}

impl StreamedReply {
    fn push(&mut self, frame: Frame, thread: &str, turn: &str) -> Result<Option<Reply>> {
        self.push_for(frame, thread, turn, "completed")
    }

    fn push_for(
        &mut self,
        frame: Frame,
        thread: &str,
        turn: &str,
        status: &str,
    ) -> Result<Option<Reply>> {
        let params = &frame.body["params"];
        match frame.body["method"].as_str() {
            Some("item/agentMessage/delta") => {
                ensure!(
                    params["threadId"] == thread && params["turnId"] == turn,
                    "text arrived for a different thread or turn"
                );
                let delta = params["delta"].as_str().context("invalid text delta")?;
                if !delta.is_empty() {
                    self.first_at.get_or_insert(frame.at);
                    self.text.push_str(delta);
                }
            }
            Some("turn/completed") => {
                let done = &params["turn"];
                ensure!(
                    params["threadId"] == thread && done["id"] == turn,
                    "completion arrived for a different thread or turn"
                );
                ensure!(
                    done["status"] == status,
                    "Codex turn did not complete: {} {}",
                    done["status"],
                    done["error"]
                );
                return Ok(Some(Reply {
                    text: std::mem::take(&mut self.text),
                    first_at: self
                        .first_at
                        .context("Codex completed without a text delta")?,
                    completed_at: frame.at,
                }));
            }
            Some("error") => bail!("Codex reported an error: {}", params["error"]),
            Some("thread/closed") if params["threadId"] == thread => {
                bail!("thread closed during a turn")
            }
            _ => {}
        }
        Ok(None)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn delta(text: &str) -> Frame {
        Frame {
            at: Instant::now(),
            body: json!({"method":"item/agentMessage/delta",
            "params":{"threadId":"a","turnId":"b","delta":text}}),
        }
    }

    fn done(status: &str) -> Frame {
        Frame {
            at: Instant::now(),
            body: json!({"method":"turn/completed",
            "params":{"threadId":"a","turn":{"id":"b","status":status}}}),
        }
    }

    #[test]
    fn joins_chunks_without_changing_first_text_time() {
        let mut stream = StreamedReply::default();
        stream.push(delta(""), "a", "b").unwrap();
        let first = delta("he");
        let at = first.at;
        stream.push(first, "a", "b").unwrap();
        stream.push(delta("llo"), "a", "b").unwrap();
        let r = stream.push(done("completed"), "a", "b").unwrap().unwrap();
        assert_eq!(r.text, "hello");
        assert_eq!(r.first_at, at);
    }

    #[test]
    fn rejects_incomplete_or_crossed_streams() {
        let mut s = StreamedReply::default();
        assert!(s.push(delta("x"), "a", "other").is_err());
        assert!(s.push(delta("x"), "other", "b").is_err());
        assert!(s.push(done("completed"), "a", "b").is_err());
        s.push(delta("x"), "a", "b").unwrap();
        assert!(s.push(done("failed"), "a", "b").is_err());
        assert!(s.push(done("completed"), "other", "b").is_err());
    }
}
