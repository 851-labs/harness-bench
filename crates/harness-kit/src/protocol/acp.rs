use std::collections::HashMap;

use serde_json::{Value, json};

use crate::{
    Error, Event, Result, Status, ToolStatus,
    error::{identifier, protocol},
    turn::Running,
};

use super::Worker;

fn config(state: &Value) -> Option<&Value> {
    state["configOptions"]
        .as_array()?
        .iter()
        .find(|o| (o["category"] == "model" || o["id"] == "model") && o["type"] == "select")
}

fn advertised(options: &Value, id: &str) -> bool {
    options.as_array().is_some_and(|entries| {
        entries.iter().any(|opt| {
            opt["value"] == id || opt["modelId"] == id || advertised(&opt["options"], id)
        })
    })
}

pub(super) async fn select(worker: &Worker, id: &str, state: &Value, model: &str) -> Result<()> {
    let mut params = json!({"sessionId":id});
    if let Some(option) = config(state) {
        if option["currentValue"] == model {
            return Ok(());
        }
        if !advertised(&option["options"], model) {
            return Err(Error::Unsupported("requested ACP model"));
        }
        params["configId"] = json!(identifier(&option["id"], "ACP model config ID")?);
        params["value"] = json!(model);
        let response = worker.call("session/set_config_option", params).await?;
        if config(&response).is_none_or(|value| value["currentValue"] != model) {
            return Err(protocol("ACP did not confirm model selection"));
        }
    } else {
        let models = &state["models"];
        if models["currentModelId"] == model {
            return Ok(());
        }
        if !advertised(&models["availableModels"], model) {
            return Err(Error::Unsupported("requested ACP model"));
        }
        params["modelId"] = json!(model);
        worker.call("session/set_model", params).await?;
    }
    Ok(())
}

pub(super) fn done(run: &mut Running, result: &Value) -> Result<Status> {
    let u = &result["usage"];
    run.tokens(&u["inputTokens"], &u["outputTokens"])?;
    match result["stopReason"].as_str() {
        Some("end_turn") => Ok(Status::Completed),
        Some("cancelled") => Ok(Status::Cancelled),
        Some(reason @ ("max_tokens" | "max_turn_requests" | "refusal")) => {
            Err(Error::Agent(reason.into()))
        }
        _ => Err(protocol("unknown ACP stop reason")),
    }
}

#[derive(Default)]
pub(super) struct State {
    tools: HashMap<String, Tool>,
}

#[derive(Default)]
struct Tool {
    name: Option<String>,
    started: bool,
    finished: bool,
    files: HashMap<String, String>,
}

impl State {
    pub fn update(&mut self, run: &mut Running, change: &Value) -> Result<()> {
        match identifier(&change["sessionUpdate"], "session update type")? {
            kind @ ("agent_message_chunk" | "agent_thought_chunk") => {
                let part = &change["content"];
                if part["type"] == "text" {
                    run.delta(
                        part["text"]
                            .as_str()
                            .ok_or_else(|| protocol("invalid ACP text"))?,
                        kind == "agent_thought_chunk",
                    )?;
                }
            }
            "tool_call" | "tool_call_update" => {
                let id = identifier(&change["toolCallId"], "tool ID")?;
                if self.tools.len() >= 4096 && !self.tools.contains_key(id) {
                    return Err(Error::Limit("tools in a turn"));
                }
                let tool = self.tools.entry(id.into()).or_default();
                if tool.finished {
                    return Ok(());
                }
                if !tool.started {
                    if let Some(name) = change["name"]
                        .as_str()
                        .or(change["title"].as_str())
                        .or(change["kind"].as_str())
                    {
                        tool.name = Some(name.chars().take(256).collect());
                    }
                    if change["status"] == "pending"
                        && (change["rawInput"].is_null()
                            || change["rawInput"].as_object().is_some_and(|o| o.is_empty()))
                    {
                        return Ok(());
                    }
                    run.emit(Event::ToolStarted {
                        id: id.into(),
                        name: tool.name.take().unwrap_or_else(|| "tool".into()),
                        input: change["rawInput"].clone(),
                    })?;
                    tool.started = true;
                }
                let mut content = vec![];
                if let Some(parts) = change["content"].as_array() {
                    for part in parts {
                        if part["type"] == "content" {
                            content.push(part["content"].clone())
                        }
                        if part["type"] == "diff"
                            && let Some(text) = part["newText"].as_str()
                        {
                            let path = identifier(&part["path"], "changed file")?;
                            if tool.files.get(path).is_some_and(|old| old == text) {
                                continue;
                            }
                            run.emit(Event::FileChange {
                                id: id.into(),
                                path: path.into(),
                                old_text: part["oldText"].as_str().map(str::to_owned),
                                new_text: text.into(),
                            })?;
                            tool.files.insert(path.into(), text.into());
                        }
                    }
                }
                let status = match change["status"].as_str() {
                    Some("completed") => ToolStatus::Success,
                    Some("failed") => ToolStatus::Error,
                    Some("cancelled") => ToolStatus::Cancelled,
                    _ => return Ok(()),
                };
                let output = if content.is_empty() {
                    change["rawOutput"].clone()
                } else {
                    Value::Array(content)
                };
                run.emit(Event::ToolFinished {
                    id: id.into(),
                    status,
                    output,
                })?;
                tool.finished = true;
                tool.files.clear();
            }
            _ => {}
        }
        Ok(())
    }
}
