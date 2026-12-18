use crate::{
    Error, Event, Result, Status, ToolStatus,
    error::{identifier, protocol},
    turn::Running,
};
use serde_json::Value;
use std::collections::HashMap;

#[derive(Default)]
pub(super) struct State {
    streamed: HashMap<String, String>,
}

impl State {
    pub fn update(&mut self, run: &mut Running, method: &str, p: &Value) -> Result<Option<Status>> {
        match method {
            "item/agentMessage/delta" => {
                let text = p["delta"]
                    .as_str()
                    .ok_or_else(|| protocol("invalid Codex delta"))?;
                let id = identifier(&p["itemId"], "item ID")?;
                if !text.is_empty() {
                    if self.streamed.len() >= 4096 && !self.streamed.contains_key(id) {
                        return Err(Error::Limit("open Codex items"));
                    }
                    run.delta(text, false)?;
                    self.streamed.entry(id.into()).or_default().push_str(text);
                }
            }
            "item/reasoning/summaryTextDelta" | "item/reasoning/textDelta" => {
                run.delta(
                    p["delta"]
                        .as_str()
                        .ok_or_else(|| protocol("invalid reasoning delta"))?,
                    true,
                )?;
            }
            "item/started" | "item/completed" => {
                let item = &p["item"];
                let completed = method == "item/completed";
                match item["type"].as_str() {
                    Some("agentMessage") if completed => {
                        let id = identifier(&item["id"], "item ID")?;
                        let prefix = self.streamed.remove(id).unwrap_or_default();
                        if let Some(text) =
                            item["text"].as_str().and_then(|t| t.strip_prefix(&prefix))
                        {
                            run.delta(text, false)?;
                        }
                    }
                    Some(
                        kind @ ("mcpToolCall" | "dynamicToolCall" | "commandExecution"
                        | "fileChange"),
                    ) => {
                        let id = identifier(&item["id"], "tool ID")?.to_owned();
                        if completed {
                            let status = match item["status"].as_str() {
                                Some("declined" | "cancelled") => ToolStatus::Cancelled,
                                Some("completed")
                                    if item["success"] != false && item["error"].is_null() =>
                                {
                                    ToolStatus::Success
                                }
                                _ => ToolStatus::Error,
                            };
                            let output = [
                                "error",
                                "result",
                                "aggregatedOutput",
                                "contentItems",
                                "changes",
                            ]
                            .into_iter()
                            .map(|k| &item[k])
                            .find(|v| !v.is_null())
                            .cloned()
                            .unwrap_or_default();
                            run.emit(Event::ToolFinished { id, status, output })?;
                        } else {
                            let name = item["tool"].as_str().unwrap_or(kind).to_owned();
                            let input = item
                                .get("arguments")
                                .or(item.get("command"))
                                .or(item.get("changes"))
                                .cloned()
                                .unwrap_or_default();
                            run.emit(Event::ToolStarted { id, name, input })?;
                        }
                    }
                    _ => {}
                }
            }
            "thread/tokenUsage/updated" => {
                let u = &p["tokenUsage"]["last"];
                run.tokens(&u["inputTokens"], &u["outputTokens"])?;
            }
            "turn/completed" => {
                let turn = &p["turn"];
                return match turn["status"].as_str() {
                    Some("completed") => Ok(Some(Status::Completed)),
                    Some("interrupted") => Ok(Some(Status::Cancelled)),
                    Some("failed") => Err(Error::Agent(
                        turn["error"]["message"]
                            .as_str()
                            .unwrap_or("Codex turn failed")
                            .chars()
                            .take(1024)
                            .collect(),
                    )),
                    _ => Err(protocol("invalid Codex terminal status")),
                };
            }
            _ => {}
        }
        Ok(None)
    }
}
