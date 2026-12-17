//! Thin stdio client for Codex app-server. The caller supplies a configured
//! command and controls the process, thread and timeout policies independently.

mod batch;
mod wire;
mod workload;
pub use batch::{Outcome, Turn};
pub use workload::{Failure, Fault, ToolCall};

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
    pub last_at: Instant,
    pub deltas: usize,
    pub tool_ms: Option<f64>,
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
        self.open_with(cwd, provider, existing, None).await
    }

    pub async fn open_with(
        &mut self,
        cwd: &Path,
        provider: &str,
        existing: Option<&str>,
        dynamic_tool: Option<serde_json::Value>,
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
            None => {
                params["useSearchMcp"] = json!(false);
                if let Some(tool) = dynamic_tool {
                    params["dynamicTools"] = json!([tool]);
                }
                "thread/start"
            }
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
        self.turn_with(thread, prompt, None).await
    }

    pub async fn turn_with(
        &mut self,
        thread: &str,
        prompt: &str,
        tool: Option<ToolCall>,
    ) -> Result<Reply> {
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
        let mut called = false;
        let mut tool_ms = None;
        loop {
            let frame = self.wire.next().await?;
            let body = &frame.body;
            let params = &body["params"];
            if body["method"] == "item/tool/call" {
                ensure!(!called, "duplicate dynamic tool call");
                let expected = tool.as_ref().context("unexpected dynamic tool request")?;
                expected.validate_request(params, thread, id)?;
                let rpc_id = body.get("id").context("missing dynamic tool RPC id")?;
                self.wire
                    .send(json!({"id":rpc_id,"result":{
                        "success":true,"contentItems":[{"type":"inputText","text":expected.result}]
                    }}))
                    .await?;
                called = true;
            }
            if body["method"] == "item/completed"
                && matches!(
                    params["item"]["type"].as_str(),
                    Some("dynamicToolCall" | "mcpToolCall")
                )
            {
                ensure!(tool_ms.is_none(), "duplicate tool completion");
                let expected = tool.as_ref().context("unexpected tool completion")?;
                tool_ms = Some(expected.validate_completion(params, thread, id, called)?);
            }
            if let Some(mut reply) = stream.push(frame, thread, id)? {
                ensure!(
                    tool.is_some() == tool_ms.is_some(),
                    "missing verified tool completion"
                );
                reply.tool_ms = tool_ms;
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
    last_at: Option<Instant>,
    deltas: usize,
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
                    self.last_at = Some(frame.at);
                    self.deltas += 1;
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
                    deltas: self.deltas,
                    last_at: self.last_at.context("missing last text delta")?,
                    tool_ms: None,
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
