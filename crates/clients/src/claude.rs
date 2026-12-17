//! One bidirectional Claude Code stream per conversation. The CLI persists
//! the transcript on disk, including when --bare is used.
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    Outcome, ToolCall,
    stdio::{Process, Stream},
};

pub struct Client {
    process: Process,
    session: String,
    interrupted: bool,
}

fn control(id: &str, kind: &str) -> Value {
    json!({"type":"control_request","request_id":id,"request":{"subtype":kind}})
}

fn acknowledged(body: &Value, id: &str) -> Result<()> {
    let reply = &body["response"];
    ensure!(
        reply["request_id"] == id && reply["subtype"] == "success",
        "Claude Code did not acknowledge {id}"
    );
    Ok(())
}

impl Client {
    pub async fn launch(mut cmd: Command, session: &str, resume: bool) -> Result<Self> {
        cmd.args([
            "--bare",
            "--print",
            "--verbose",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--include-partial-messages",
            "--strict-mcp-config",
            "--tools",
            "",
            "--system-prompt",
            "Reply with benchmark text.",
            if resume { "--resume" } else { "--session-id" },
            session,
        ]);
        let mut process = Process::launch(&mut cmd)?;
        process.send(control("boot", "initialize")).await?;
        loop {
            let body = process.next().await?.body;
            match body["type"].as_str() {
                Some("control_response") => {
                    acknowledged(&body, "boot")?;
                    break;
                }
                Some("system") => continue,
                _ => bail!("unexpected frame during Claude Code initialization"),
            }
        }
        Ok(Self {
            process,
            session: session.to_owned(),
            interrupted: false,
        })
    }

    pub fn pid(&self) -> Option<u32> {
        self.process.pid()
    }
    pub fn session(&self) -> &str {
        &self.session
    }
    pub async fn stop(self) -> Result<()> {
        self.process.stop(self.interrupted).await
    }

    pub async fn run(
        &mut self,
        session: &str,
        prompt: &str,
        interrupt: bool,
        tool: Option<&ToolCall>,
    ) -> Result<Outcome> {
        ensure!(
            session == self.session && !self.interrupted,
            "invalid Claude Code session"
        );
        self.process
            .send(
                json!({"type":"user","session_id":session,"parent_tool_use_id":null,
            "message":{"role":"user","content":prompt}}),
            )
            .await?;
        let mut stream = Stream::default();
        let mut interrupt_at = None;
        let mut acknowledged_stop = false;
        let mut interrupted_user = false;
        loop {
            let frame = self.process.next().await?;
            let body = frame.body;
            let kind = body["type"]
                .as_str()
                .context("missing Claude Code event type")?;
            if kind == "control_response" {
                ensure!(
                    interrupt_at.is_some() && !acknowledged_stop,
                    "unsolicited Claude Code control reply"
                );
                acknowledged(&body, "stop")?;
                acknowledged_stop = true;
                continue;
            }
            if kind == "system" {
                continue;
            }
            ensure!(
                body["session_id"] == session,
                "Claude Code switched sessions"
            );
            match kind {
                "stream_event" => {
                    let event = &body["event"];
                    if event["type"] == "content_block_delta"
                        && event["delta"]["type"] == "text_delta"
                    {
                        stream.push(
                            frame.at,
                            event["delta"]["text"]
                                .as_str()
                                .context("invalid Claude Code delta")?,
                        );
                        if interrupt && interrupt_at.is_none() && stream.first.is_some() {
                            interrupt_at = Some(Instant::now());
                            self.process.send(control("stop", "interrupt")).await?;
                        }
                    }
                }
                "assistant" => {
                    let part = &body["message"]["content"][0];
                    if part["type"] == "tool_use" {
                        let expected = tool.context("unexpected Claude Code tool")?;
                        ensure!(
                            part["id"] == expected.id
                                && part["name"] == expected.name
                                && part["input"] == expected.arguments,
                            "wrong Claude Code MCP call"
                        );
                        stream.tool_start(frame.at)?;
                    }
                }
                "user" => {
                    let part = &body["message"]["content"][0];
                    if part["type"] == "tool_result" {
                        let expected = tool.context("unexpected Claude Code tool output")?;
                        ensure!(
                            part["tool_use_id"] == expected.id
                                && part["is_error"] != true
                                && part["content"][0]["text"] == expected.result,
                            "wrong Claude Code MCP result"
                        );
                        stream.tool_done(frame.at)?;
                    } else if part["text"] == "[Request interrupted by user]" {
                        interrupted_user = true;
                    } else {
                        bail!("unsolicited Claude Code user message");
                    }
                }
                "result" => {
                    if interrupt {
                        ensure!(
                            acknowledged_stop
                                && interrupted_user
                                && body["is_error"] == true
                                && body["subtype"] == "error_during_execution",
                            "unconfirmed Claude Code interruption"
                        );
                        self.interrupted = true;
                    } else {
                        ensure!(
                            body["is_error"] == false
                                && body["subtype"] == "success"
                                && body["stop_reason"] == "end_turn"
                                && body["result"] == stream.text,
                            "Claude Code did not complete a matching turn ({})",
                            body["subtype"]
                        );
                    }
                    return Ok(Outcome {
                        reply: stream.finish(frame.at, tool.is_some())?,
                        interrupt_at,
                    });
                }
                "control_request" => bail!("unexpected Claude Code permission or control request"),
                _ => {}
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_acknowledgements_are_correlated_and_checked() {
        let mut frame = json!({"response":{"request_id":"boot","subtype":"success"}});
        assert!(acknowledged(&frame, "boot").is_ok());
        assert!(acknowledged(&frame, "stop").is_err());
        frame["response"]["subtype"] = json!("error");
        assert!(acknowledged(&frame, "boot").is_err());
    }
}
