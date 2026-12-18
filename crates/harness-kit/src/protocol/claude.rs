use crate::{
    Error, Event, Result, Status, ToolStatus,
    error::{identifier, protocol},
    turn::Running,
};
use serde_json::Value;

pub(super) fn valid_id(id: &str) -> bool {
    id.len() == 36
        && id.bytes().enumerate().all(|(pos, b)| {
            if matches!(pos, 8 | 13 | 18 | 23) {
                b == b'-'
            } else {
                b.is_ascii_hexdigit()
            }
        })
}

#[derive(Default)]
pub(super) struct State {
    pending: String,
    interrupted: bool,
}

impl State {
    pub fn update(&mut self, run: &mut Running, v: &Value) -> Result<Option<Status>> {
        let subagent = !v["parent_tool_use_id"].is_null();
        match v["type"].as_str() {
            Some("stream_event") if !subagent => {
                let event = &v["event"];
                let delta = &event["delta"];
                if event["type"] == "content_block_delta" {
                    match delta["type"].as_str() {
                        Some("text_delta") => {
                            let text = delta["text"]
                                .as_str()
                                .ok_or_else(|| protocol("invalid Claude Code text"))?;
                            run.delta(text, false)?;
                            self.pending.push_str(text);
                        }
                        Some("thinking_delta") => {
                            run.delta(
                                delta["thinking"]
                                    .as_str()
                                    .ok_or_else(|| protocol("invalid thinking delta"))?,
                                true,
                            )?;
                        }
                        _ => {}
                    }
                }
            }
            Some("assistant" | "user") => {
                if let Some(blocks) = v["message"]["content"].as_array() {
                    for part in blocks {
                        match (v["type"].as_str(), part["type"].as_str()) {
                            (Some("assistant"), Some("text")) if !subagent => {
                                let snapshot = part["text"]
                                    .as_str()
                                    .ok_or_else(|| protocol("invalid text snapshot"))?;
                                // A final assistant message may fill the tail of a partial stream.
                                if self.pending.starts_with(snapshot) {
                                    self.pending.drain(..snapshot.len());
                                } else {
                                    run.delta(
                                        snapshot.strip_prefix(&self.pending).unwrap_or(snapshot),
                                        false,
                                    )?;
                                    self.pending.clear();
                                }
                            }
                            (Some("assistant"), Some("tool_use")) => {
                                run.emit(Event::ToolStarted {
                                    id: identifier(&part["id"], "tool ID")?.into(),
                                    name: identifier(&part["name"], "tool name")?.into(),
                                    input: part["input"].clone(),
                                })?
                            }
                            (Some("user"), Some("tool_result")) => {
                                run.emit(Event::ToolFinished {
                                    id: identifier(&part["tool_use_id"], "tool ID")?.into(),
                                    status: if part["is_error"] == true {
                                        ToolStatus::Error
                                    } else {
                                        ToolStatus::Success
                                    },
                                    output: part["content"].clone(),
                                })?
                            }
                            (Some("user"), Some("text"))
                                if !subagent && part["text"] == "[Request interrupted by user]" =>
                            {
                                self.interrupted = true
                            }
                            _ => {}
                        }
                    }
                }
            }
            Some("result") => {
                let u = &v["usage"];
                run.tokens(&u["input_tokens"], &u["output_tokens"])?;
                if matches!(
                    v["terminal_reason"].as_str(),
                    Some("aborted_streaming" | "aborted_tools")
                ) || (self.interrupted && v["is_error"] == true)
                {
                    return Ok(Some(Status::Cancelled));
                }
                if v["subtype"] == "success" && v["is_error"] == false {
                    if run.text.is_empty()
                        && let Some(answer) = v["result"].as_str()
                    {
                        run.delta(answer, false)?;
                    }
                    return Ok(Some(Status::Completed));
                }
                let msg = v["errors"][0]
                    .as_str()
                    .or(v["result"].as_str())
                    .or(v["subtype"].as_str())
                    .unwrap_or("Claude Code failed");
                return Err(Error::Agent(msg.chars().take(1024).collect()));
            }
            _ => {}
        }
        Ok(None)
    }
}
