//! OpenCode v2 ACP. One agent owns a private server and can multiplex
//! sessions. Prompt acknowledgements are terminal and can arrive out of order.
use std::collections::BTreeMap;
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use serde_json::{Value, json};
use tokio::process::Command;

use crate::{
    Failure, Outcome, ToolCall, Turn,
    stdio::{Frame, Process, Stream},
};

pub struct Client {
    process: Process,
    seq: u64,
    model: String,
}

fn request(id: u64, method: &str, params: Value) -> Value {
    json!({"jsonrpc":"2.0","id":id,"method":method,"params":params})
}

fn prompt(id: u64, session: &str, text: &str) -> Value {
    request(
        id,
        "session/prompt",
        json!({"sessionId":session,"prompt":[{"type":"text","text":text}]}),
    )
}

fn check_model(result: &Value, model: &str) -> Result<()> {
    ensure!(
        result["configOptions"]
            .as_array()
            .is_some_and(|options| options
                .iter()
                .any(|o| o["id"] == "model" && o["currentValue"] == model)),
        "OpenCode did not select the isolated local replay model. Use OpenCode v2 with ACP config options"
    );
    Ok(())
}

fn result(body: &Value) -> Result<&Value> {
    if let Some(error) = body.get("error") {
        bail!("OpenCode ACP error: {}", error["message"]);
    }
    body.get("result").context("missing ACP result")
}

fn update(body: &Value) -> Result<(&str, &Value)> {
    ensure!(
        body["method"] == "session/update" && body.get("id").is_none(),
        "unexpected ACP request {}",
        body["method"]
    );
    let params = &body["params"];
    let change = &params["update"];
    ensure!(
        change["_meta"].get("opencode/retry").is_none(),
        "OpenCode retried a request"
    );
    Ok((
        params["sessionId"]
            .as_str()
            .context("missing ACP session id")?,
        change,
    ))
}

fn content(change: &Value) -> Result<&str> {
    ensure!(
        change["content"]["type"] == "text",
        "unexpected ACP content"
    );
    change["content"]["text"]
        .as_str()
        .context("missing ACP text")
}

#[derive(Default)]
struct Active {
    stream: Stream,
    interrupt_at: Option<Instant>,
    outcome: Option<Outcome>,
}

impl Active {
    fn update(&mut self, at: Instant, change: &Value, tool: Option<&ToolCall>) -> Result<()> {
        match change["sessionUpdate"].as_str() {
            Some("agent_message_chunk") => self.stream.push(at, content(change)?),
            Some("tool_call") => {
                let expected = tool.context("unexpected OpenCode tool call")?;
                ensure!(
                    change["toolCallId"] == expected.id && change["name"] == expected.name,
                    "unexpected OpenCode tool"
                );
                self.stream.tool_start(at)?;
            }
            Some("tool_call_update") => {
                let expected = tool.context("unexpected OpenCode tool update")?;
                ensure!(
                    change["toolCallId"] == expected.id,
                    "wrong OpenCode tool call id"
                );
                if change["status"] == "completed" {
                    ensure!(
                        change["content"][0]["content"]["text"] == expected.result,
                        "wrong OpenCode tool result"
                    );
                    self.stream.tool_done(at)?;
                } else {
                    ensure!(
                        change["status"] == "in_progress"
                            && change["rawInput"] == expected.arguments,
                        "bad OpenCode MCP arguments or status"
                    );
                }
            }
            _ => {}
        }
        Ok(())
    }
}

impl Client {
    pub async fn launch(mut command: Command, model: &str) -> Result<Self> {
        let mut client = Self {
            process: Process::launch(command.arg("acp"))?,
            seq: 0,
            model: model.to_owned(),
        };
        let init=client.call("initialize",json!({
            "protocolVersion":1,"clientCapabilities":{},"clientInfo":{"name":"harness-bench","version":env!("CARGO_PKG_VERSION")}
        })).await?;
        ensure!(init["protocolVersion"] == 1, "unsupported ACP protocol");
        Ok(client)
    }
    pub fn pid(&self) -> Option<u32> {
        self.process.pid()
    }
    pub async fn stop(self) -> Result<()> {
        self.process.stop(false).await
    }

    async fn next(&mut self) -> Result<Frame> {
        let f = self.process.next().await?;
        ensure!(f.body["jsonrpc"] == "2.0", "invalid ACP frame");
        Ok(f)
    }

    async fn call(&mut self, method: &str, params: Value) -> Result<Value> {
        self.seq += 1;
        self.process.send(request(self.seq, method, params)).await?;
        loop {
            let frame = self.next().await?;
            if frame.body.get("method").is_some() {
                let (_, change) = update(&frame.body)?;
                ensure!(!is_output(change), "unexpected ACP output outside a prompt");
                continue;
            }
            ensure!(frame.body["id"] == self.seq, "uncorrelated ACP reply");
            return Ok(result(&frame.body)?.clone());
        }
    }

    pub async fn open(&mut self, cwd: &Path, existing: Option<&str>) -> Result<String> {
        let mut params = json!({"cwd":cwd,"mcpServers":[]});
        let method = if let Some(id) = existing {
            params["sessionId"] = json!(id);
            "session/resume"
        } else {
            "session/new"
        };
        let response = self.call(method, params).await?;
        check_model(&response, &self.model)?;
        let returned = response["sessionId"].as_str();
        let id = returned
            .or(existing)
            .filter(|s| !s.is_empty())
            .context("missing OpenCode session ID")?;
        ensure!(
            existing.is_none_or(|wanted| wanted == id),
            "OpenCode resumed the wrong session"
        );
        Ok(id.to_owned())
    }

    pub async fn close(&mut self, session: &str) -> Result<()> {
        self.call("session/close", json!({"sessionId":session}))
            .await?;
        Ok(())
    }

    pub async fn batch(&mut self, turns: &[Turn], tool: Option<&ToolCall>) -> Result<Vec<Outcome>> {
        let mut routes = BTreeMap::new();
        let base = self.seq + 1;
        let mut frames = Vec::new();
        for (i, turn) in turns.iter().enumerate() {
            ensure!(
                routes.insert(turn.thread.as_str(), i).is_none(),
                "duplicate active ACP session"
            );
            self.seq += 1;
            frames.push(prompt(self.seq, &turn.thread, &turn.prompt));
        }
        self.process.send_all(frames).await?;
        let mut states: Vec<_> = turns.iter().map(|_| Active::default()).collect();
        let mut pending = states.len();
        while pending > 0 {
            let frame = self.next().await?;
            let at = frame.at;
            let body = &frame.body;
            if body.get("method").is_some() {
                let (session, change) = update(body)?;
                if change["sessionUpdate"] == "config_option_update" {
                    check_model(change, &self.model)?;
                }
                if !is_output(change) {
                    continue;
                }
                let i = *routes
                    .get(session)
                    .context("output for an inactive ACP session")?;
                let state = &mut states[i];
                ensure!(state.outcome.is_none(), "ACP output after completion");
                state.update(at, change, tool)?;
                if turns[i].interrupt
                    && state.stream.first.is_some()
                    && state.interrupt_at.is_none()
                {
                    state.interrupt_at = Some(Instant::now());
                    self.process.send(json!({"jsonrpc":"2.0","method":"session/cancel","params":{"sessionId":session}})).await?;
                }
            } else {
                let index = body["id"]
                    .as_u64()
                    .and_then(|id| id.checked_sub(base))
                    .and_then(|n| usize::try_from(n).ok())
                    .context("invalid ACP prompt id")?;
                let state = states.get_mut(index).context("unknown ACP prompt id")?;
                ensure!(state.outcome.is_none(), "duplicate ACP completion");
                let reason = &result(body)?["stopReason"];
                let cancelled = state.interrupt_at.is_some();
                ensure!(
                    cancelled == turns[index].interrupt
                        && reason == if cancelled { "cancelled" } else { "end_turn" },
                    "unexpected ACP stop reason {reason}"
                );
                let reply = std::mem::take(&mut state.stream).finish(at, tool.is_some())?;
                state.outcome = Some(Outcome {
                    reply,
                    interrupt_at: state.interrupt_at,
                });
                pending -= 1;
            }
        }
        states
            .into_iter()
            .map(|s| s.outcome.context("missing ACP outcome"))
            .collect()
    }

    pub async fn expect_provider_error(
        &mut self,
        session: &str,
        text: &str,
        marker: &str,
    ) -> Result<Failure> {
        self.seq += 1;
        self.process.send(prompt(self.seq, session, text)).await?;
        loop {
            let frame = self.next().await?;
            if frame.body.get("method").is_some() {
                let (_, change) = update(&frame.body)?;
                ensure!(
                    !is_output(change),
                    "unexpected output during provider error"
                );
                continue;
            }
            let err = &frame.body["error"];
            ensure!(
                frame.body["id"] == self.seq
                    && err["data"]["status"] == 400
                    && err["message"].as_str().is_some_and(|s| s.contains(marker)),
                "unexpected OpenCode provider error"
            );
            return Ok(Failure {
                detected_at: frame.at,
                completed_at: frame.at,
            });
        }
    }
    pub async fn crash_during_turn(
        mut self,
        session: &str,
        text: &str,
        expected: &str,
    ) -> Result<Instant> {
        self.seq += 1;
        self.process.send(prompt(self.seq, session, text)).await?;
        loop {
            let frame = self.next().await?;
            let (id, change) = update(&frame.body)?;
            if !is_output(change) {
                continue;
            }
            ensure!(
                id == session && change["sessionUpdate"] == "agent_message_chunk",
                "unexpected ACP crash probe event"
            );
            let partial = content(change)?;
            ensure!(
                !partial.is_empty() && expected.starts_with(partial) && expected != partial,
                "unexpected ACP crash probe text"
            );
            return self.process.crash().await;
        }
    }
}

fn is_output(change: &Value) -> bool {
    matches!(
        change["sessionUpdate"].as_str(),
        Some("agent_message_chunk" | "tool_call" | "tool_call_update")
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn refuse_an_unrelated_model_or_permission_request() {
        let chosen = json!({"configOptions":[{"id":"model","currentValue":"bench/test"}]});
        assert!(check_model(&chosen, "bench/test").is_ok());
        assert!(check_model(&chosen, "other/model").is_err());
        assert!(check_model(&json!({}), "bench/test").is_err());
        assert!(update(&json!({"id":1,"method":"session/request_permission"})).is_err());
    }
    #[test]
    fn reject_retries_and_unsolicited_tools() {
        assert!(update(&json!({"method":"session/update","params":{"sessionId":"abc","update":{"_meta":{"opencode/retry":{"attempt":1}}}}})).is_err());
        assert!(
            Active::default()
                .update(Instant::now(), &json!({"sessionUpdate":"tool_call"}), None)
                .is_err()
        );
    }
}
