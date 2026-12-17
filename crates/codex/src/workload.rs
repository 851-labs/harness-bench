//! Validation for controlled tools and deliberately failed disposable turns.

use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};

use super::Client;

pub struct ToolCall {
    pub server: Option<&'static str>,
    pub name: &'static str,
    pub id: String,
    pub arguments: Value,
    pub result: String,
}

impl ToolCall {
    pub(super) fn validate_request(&self, params: &Value, thread: &str, turn: &str) -> Result<()> {
        ensure!(
            self.server.is_none()
                && params["namespace"].is_null()
                && params["threadId"] == thread
                && params["turnId"] == turn
                && params["callId"] == self.id
                && params["tool"] == self.name
                && params["arguments"] == self.arguments,
            "unexpected dynamic tool, arguments or routing"
        );
        Ok(())
    }

    pub(super) fn validate_completion(
        &self,
        params: &Value,
        thread: &str,
        turn: &str,
        called: bool,
    ) -> Result<f64> {
        let item = &params["item"];
        ensure!(
            params["threadId"] == thread
                && params["turnId"] == turn
                && item["id"] == self.id
                && item["tool"] == self.name
                && item["arguments"] == self.arguments
                && item["status"] == "completed",
            "wrong tool result or routing: {}",
            item["status"]
        );
        match self.server {
            Some(server) => ensure!(
                !called
                    && item["type"] == "mcpToolCall"
                    && item["server"] == server
                    && item["result"]["content"][0]["text"] == self.result,
                "incorrect MCP receipt"
            ),
            None => ensure!(
                called
                    && item["type"] == "dynamicToolCall"
                    && item["success"] == true
                    && item["contentItems"][0]["text"] == self.result,
                "incorrect dynamic tool receipt"
            ),
        }
        item["durationMs"]
            .as_f64()
            .filter(|ms| *ms >= 0.)
            .context("missing tool duration")
    }
}

pub enum Fault<'a> {
    Provider(&'a str),
    Disconnect(&'a str),
}

pub struct Failure {
    pub detected_at: Instant,
    pub completed_at: Instant,
}

impl Client {
    /// Require the expected non-retryable error and a terminal failed turn.
    /// EOF, a timeout or an unrelated provider failure cannot satisfy the probe.
    pub async fn expect_failure(
        &mut self,
        thread: &str,
        prompt: &str,
        fault: Fault<'_>,
    ) -> Result<Failure> {
        let result = self
            .wire
            .call(
                "turn/start",
                json!({"threadId":thread,"input":[{"type":"text","text":prompt}]}),
            )
            .await?;
        let turn = result["turn"]["id"]
            .as_str()
            .context("missing fault turn ID")?;
        let mut detected_at = None;
        let mut text = String::new();
        loop {
            let frame = self.wire.next().await?;
            let params = &frame.body["params"];
            match frame.body["method"].as_str() {
                Some("item/agentMessage/delta") => {
                    ensure!(
                        params["threadId"] == thread && params["turnId"] == turn,
                        "crossed fault stream"
                    );
                    text.push_str(params["delta"].as_str().context("invalid probe delta")?);
                }
                Some("error") => {
                    ensure!(
                        detected_at.is_none()
                            && params["threadId"] == thread
                            && params["turnId"] == turn
                            && params["willRetry"] == false,
                        "unexpected or retried error during probe"
                    );
                    let message = params["error"]["message"]
                        .as_str()
                        .context("missing probe error")?;
                    match &fault {
                        Fault::Provider(marker) => ensure!(
                            text.is_empty() && message.contains(marker),
                            "unexpected provider error: {message}"
                        ),
                        Fault::Disconnect(partial) => ensure!(
                            text == *partial && message.contains("disconnect"),
                            "unexpected stream termination: {message}"
                        ),
                    }
                    detected_at = Some(frame.at);
                }
                Some("turn/completed") => {
                    ensure!(
                        params["threadId"] == thread
                            && params["turn"]["id"] == turn
                            && params["turn"]["status"] == "failed",
                        "fault probe did not produce the expected failed turn"
                    );
                    return Ok(Failure {
                        detected_at: detected_at.context("missing expected error event")?,
                        completed_at: frame.at,
                    });
                }
                Some("thread/closed" | "item/tool/call") => {
                    bail!("unexpected event during fault probe")
                }
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rejects_crossed_and_unexpected_dynamic_calls() {
        let call = ToolCall {
            server: None,
            name: "echo",
            id: "call1".into(),
            arguments: json!({"n":1}),
            result: "ok".into(),
        };
        let mut args =
            json!({"threadId":"a","turnId":"b","callId":"call1","tool":"echo","arguments":{"n":1}});
        call.validate_request(&args, "a", "b").unwrap();
        assert!(call.validate_request(&args, "c", "b").is_err());
        args["arguments"]["n"] = json!(2);
        assert!(call.validate_request(&args, "a", "b").is_err());
    }
}
