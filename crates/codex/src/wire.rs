//! The benchmark deliberately runs one RPC at a time. A turn can start streaming
//! before the response to turn/start, so timestamp and save those events here.

use std::collections::VecDeque;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::io::{AsyncBufReadExt, AsyncRead, AsyncReadExt, AsyncWrite, AsyncWriteExt, BufReader};

const FRAME_LIMIT: u64 = 16 * 1024 * 1024;

pub struct Frame {
    pub at: Instant,
    pub body: Value,
}

pub struct Wire<R, W> {
    reader: BufReader<R>,
    writer: W,
    next_id: u64,
    pending: VecDeque<Frame>,
}

impl<R: AsyncRead + Unpin, W: AsyncWrite + Unpin> Wire<R, W> {
    pub fn new(read: R, write: W) -> Self {
        Self {
            reader: BufReader::new(read),
            writer: write,
            next_id: 1,
            pending: VecDeque::new(),
        }
    }

    async fn send(&mut self, body: Value) -> Result<()> {
        let mut bytes = serde_json::to_vec(&body)?;
        bytes.push(b'\n');
        self.writer.write_all(&bytes).await?;
        self.writer.flush().await?;
        Ok(())
    }

    pub async fn initialize(&mut self) -> Result<()> {
        self.call("initialize", json!({
            "clientInfo": {"name": "harness-bench", "title":"harness-bench", "version":env!("CARGO_PKG_VERSION")},
            "capabilities": {"experimentalApi": true}
        })).await?;
        self.send(json!({"method":"initialized"})).await
    }

    async fn read(&mut self) -> Result<Frame> {
        let mut line = Vec::new();
        let count = (&mut self.reader)
            .take(FRAME_LIMIT)
            .read_until(b'\n', &mut line)
            .await?;
        let at = Instant::now();
        ensure!(count > 0, "Codex app-server closed stdout");
        ensure!(
            line.ends_with(b"\n"),
            "truncated or oversized app-server frame"
        );
        let body: Value = serde_json::from_slice(&line).context("invalid app-server JSON")?;
        if let Some(method) = body["method"].as_str() {
            ensure!(
                body.get("id").is_none(),
                "unexpected Codex server request {method}"
            );
        } else {
            ensure!(body.get("id").is_some(), "missing method or request id");
        }
        Ok(Frame { at, body })
    }

    pub async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        let id = self.next_id;
        self.next_id += 1;
        self.send(json!({"id":id,"method":method,"params":params}))
            .await?;
        loop {
            let frame = self
                .read()
                .await
                .with_context(|| format!("waiting for {method}"))?;
            if let Some(name) = frame.body["method"].as_str() {
                if matches!(
                    name,
                    "item/agentMessage/delta" | "turn/completed" | "thread/closed" | "error"
                ) {
                    self.pending.push_back(frame);
                }
                continue;
            }
            ensure!(
                frame.body["id"] == id,
                "unexpected RPC id while waiting for {method}"
            );
            if let Some(error) = frame.body.get("error") {
                bail!("Codex {method} failed: {error}");
            }
            let mut body = frame.body;
            ensure!(
                body.get("result").is_some(),
                "missing RPC result for {method}"
            );
            return Ok(body["result"].take());
        }
    }

    pub async fn next(&mut self) -> Result<Frame> {
        if let Some(frame) = self.pending.pop_front() {
            return Ok(frame);
        }
        let frame = self.read().await?;
        ensure!(frame.body["method"].is_string(), "unexpected RPC response");
        Ok(frame)
    }

    pub async fn close(mut self) -> Result<()> {
        drop(self.writer);
        tokio::io::copy(&mut self.reader, &mut tokio::io::sink()).await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn preserves_early_events_across_the_rpc_reply() {
        let mut wire = Wire::new(
            &br#"{"method":"turn/started"}
{"method":"item/agentMessage/delta","params":{"delta":"early"}}
{"id":1,"result":{"turn":{"id":"t"}}}
{"method":"turn/completed"}
"#[..],
            Vec::new(),
        );
        let result = wire.call("turn/start", json!({})).await.unwrap();
        let ack = Instant::now();
        assert_eq!(result["turn"]["id"], "t");
        let first = wire.next().await.unwrap();
        assert!(first.at <= ack);
        assert_eq!(first.body["params"]["delta"], "early");
        assert_eq!(wire.next().await.unwrap().body["method"], "turn/completed");
        assert!(wire.next().await.is_err());
    }

    #[tokio::test]
    async fn refuses_corrupt_or_unexpected_replies() {
        for line in [
            "bad json",
            r#"{"id":2,"result":{}}"#,
            r#"{"id":1,"error":{"message":"failure"}}"#,
            r#"{"id":1,"method":"item/fileChange/requestApproval"}"#,
            r#"{"id":1}"#,
        ] {
            let input = format!("{line}\n");
            let mut wire = Wire::new(input.as_bytes(), Vec::new());
            assert!(
                wire.call("thread/start", json!({})).await.is_err(),
                "{line}"
            );
        }
    }
}
