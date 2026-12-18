//! Only explicitly supported one-shot decisions cross the client boundary.
//! Handler futures run outside the I/O pump and are owned by one turn.
use std::{
    collections::{HashMap, HashSet},
    time::Duration,
};

use serde_json::{Value, json};
use tokio::{
    task::{AbortHandle, Id, JoinSet},
    time::timeout,
};

use super::Worker;
use crate::{Action, Decision, Error, Protocol, Request, Result, error::protocol, events::Handler};

const COMMAND: &str = "item/commandExecution/requestApproval";
const FILE: &str = "item/fileChange/requestApproval";
const ACP_PERMISSION: &str = "session/request_permission";

fn kind(proto: Protocol, v: &Value) -> Option<(&Value, &str, &Value)> {
    if proto == Protocol::ClaudeCode {
        if v["type"] != "control_request" {
            return None;
        }
        Some((
            v.get("request_id")?,
            v["request"]["subtype"].as_str()?,
            &v["request"],
        ))
    } else {
        Some((v.get("id")?, v["method"].as_str()?, &v["params"]))
    }
}

fn acp_option(params: &Value, target: &str) -> Option<String> {
    let mut ids = HashSet::new();
    let mut found = None;
    for option in params["options"].as_array()? {
        let key = option["optionId"].as_str()?;
        if key.is_empty() || !ids.insert(key) {
            return None;
        }
        if option["kind"] == target && found.replace(key.to_owned()).is_some() {
            return None;
        }
    }
    found
}

fn action(worker: &Worker, method: &str, p: &Value) -> Option<Action> {
    match (worker.protocol(), method) {
        (Protocol::Codex, COMMAND | FILE) => {
            if let Some(choices) = p.get("availableDecisions").filter(|x| !x.is_null())
                && !choices.as_array()?.iter().any(|x| x == "accept")
            {
                return None;
            }
            Some(if method == COMMAND {
                Action::Command
            } else {
                Action::FileChange
            })
        }
        (Protocol::Codex, "item/tool/requestUserInput") => Some(Action::Question),
        (Protocol::Codex, "item/tool/call")
            if p["tool"].is_string()
                && worker
                    .config
                    .dynamic_tools
                    .iter()
                    .any(|t| t["name"] == p["tool"] && t["namespace"] == p["namespace"]) =>
        {
            Some(Action::DynamicTool)
        }
        (Protocol::Acp, ACP_PERMISSION) => {
            acp_option(p, "allow_once")?;
            p["toolCall"].as_object()?;
            Some(match p["toolCall"]["kind"].as_str() {
                Some("execute") => Action::Command,
                Some("edit" | "delete" | "move") => Action::FileChange,
                _ => Action::Tool,
            })
        }
        (Protocol::ClaudeCode, "can_use_tool")
            if p["input"].is_object() && p["tool_name"].is_string() =>
        {
            Some(match p["tool_name"].as_str() {
                Some("AskUserQuestion") => Action::Question,
                Some("Bash" | "PowerShell") => Action::Command,
                Some("Edit" | "Write" | "NotebookEdit") => Action::FileChange,
                _ => Action::Tool,
            })
        }
        (Protocol::Acp, "elicitation/create")
        | (Protocol::Codex, "mcpServer/elicitation/request")
            if p["mode"] == "form"
                && p["requestedSchema"].is_object()
                && p["message"].is_string() =>
        {
            Some(Action::Question)
        }
        _ => None,
    }
}

fn answer(proto: Protocol, v: &Value, decision: Decision) -> Option<Value> {
    let (id, method, p) = kind(proto, v)?;
    let allow = matches!(decision, Decision::AllowOnce);
    if proto == Protocol::ClaudeCode {
        let payload = if method == "can_use_tool" {
            let mut updated = p["input"].clone();
            let accepted = if p["tool_name"] == "AskUserQuestion" {
                if let Decision::Answer(answers) = decision
                    && answers.as_object().is_some_and(|answers| {
                        !answers.is_empty() && answers.values().all(Value::is_string)
                    })
                    && updated.is_object()
                {
                    updated["answers"] = answers;
                    true
                } else {
                    false
                }
            } else {
                allow
            };
            let response = if accepted {
                json!({"behavior":"allow","updatedInput":updated})
            } else {
                json!({"behavior":"deny","message":"Permission denied"})
            };
            json!({"subtype":"success","request_id":id,"response":response})
        } else {
            json!({"subtype":"error","request_id":id,"error":"Unsupported request"})
        };
        return Some(json!({"type":"control_response","response":payload}));
    }
    let mut response = json!({"id":id});
    if proto == Protocol::Acp {
        response["jsonrpc"] = json!("2.0")
    }
    let result = match (proto, method) {
        (Protocol::Codex, COMMAND | FILE) => json!({"decision":if allow {"accept"}else{"decline"}}),
        (Protocol::Codex, "item/permissions/requestApproval") => {
            json!({"permissions":{},"scope":"turn"})
        }
        (Protocol::Codex, "item/tool/requestUserInput") => match decision {
            Decision::Answer(answers) if answers.is_object() => json!({"answers":answers}),
            _ => json!({"answers":{}}),
        },
        (Protocol::Codex, "item/tool/call") => match decision {
            Decision::ToolResult { success, text } => {
                json!({"success":success,"contentItems":[{"type":"inputText","text":text}]})
            }
            _ => json!({"success":false,"contentItems":[]}),
        },
        (Protocol::Acp, ACP_PERMISSION) => {
            match acp_option(p, if allow { "allow_once" } else { "reject_once" }) {
                Some(option) => json!({"outcome":{"outcome":"selected","optionId":option}}),
                None => json!({"outcome":{"outcome":"cancelled"}}),
            }
        }
        (Protocol::Acp, "elicitation/create")
        | (Protocol::Codex, "mcpServer/elicitation/request") => match decision {
            Decision::Answer(content) if content.is_object() => {
                json!({"action":"accept","content":content})
            }
            _ => json!({"action":"decline"}),
        },
        _ => {
            response["error"] = json!({"code":-32601,"message":"Unsupported method"});
            return Some(response);
        }
    };
    response["result"] = result;
    Some(response)
}

pub(crate) fn reject(proto: Protocol, v: &Value) -> Option<Value> {
    answer(proto, v, Decision::Deny)
}

#[derive(Default)]
pub(super) struct Requests {
    jobs: JoinSet<Decision>,
    pending: HashMap<Id, (Value, AbortHandle)>,
}

impl Requests {
    pub fn active(&self) -> bool {
        !self.jobs.is_empty()
    }

    pub fn withdraw(&mut self, proto: Protocol, id: &Value) {
        self.pending.retain(|_, (frame, task)| {
            let withdrawn = kind(proto, frame).is_some_and(|(key, _, _)| key == id);
            if withdrawn {
                task.abort()
            }
            !withdrawn
        });
    }

    pub fn deny_all(&mut self, worker: &Worker) -> Result<()> {
        self.jobs.abort_all();
        for (_, (message, _)) in self.pending.drain() {
            if let Some(response) = reject(worker.protocol(), &message) {
                worker.wire.send(&response)?
            }
        }
        Ok(())
    }

    pub async fn next(&mut self, worker: &Worker) -> Result<()> {
        if let Some(done) = self.jobs.join_next_with_id().await {
            let (job, decision) = done.unwrap_or_else(|err| (err.id(), Decision::Deny));
            if let Some((message, _)) = self.pending.remove(&job)
                && let Some(response) = answer(worker.protocol(), &message, decision)
            {
                worker.wire.send(&response)?;
            }
        }
        Ok(())
    }

    pub fn handle(
        &mut self,
        worker: &Worker,
        message: &Value,
        turn: &str,
        session: &str,
        handler: Option<&Handler>,
    ) -> Result<bool> {
        let proto = worker.protocol();
        let Some((id, method, params)) = kind(proto, message) else {
            return Ok(false);
        };
        if self
            .pending
            .values()
            .any(|(v, _)| kind(proto, v).is_some_and(|(key, _, _)| key == id))
        {
            return Err(protocol("duplicate server request ID"));
        }
        let Some((handler, action)) = handler.zip(action(worker, method, params)) else {
            if let Some(reply) = reject(proto, message) {
                worker.wire.send(&reply)?
            }
            return Ok(true);
        };
        if self.jobs.len() >= 8 {
            return Err(Error::Limit("pending agent requests"));
        }
        let description = [
            &params["command"],
            &params["reason"],
            &params["tool_name"],
            &params["toolCall"]["title"],
            &params["message"],
            &params["tool"],
        ]
        .into_iter()
        .find_map(Value::as_str)
        .unwrap_or(method);
        let req = Request {
            id: id
                .as_str()
                .map(str::to_owned)
                .unwrap_or_else(|| id.to_string()),
            turn_id: turn.into(),
            session_id: session.into(),
            action,
            description: description.into(),
            details: params.clone(),
        };
        let handler = handler.clone();
        let limit: Duration = worker.config.limits.request;
        let task = self
            .jobs
            .spawn(async move { timeout(limit, handler(req)).await.unwrap_or(Decision::Deny) });
        self.pending.insert(task.id(), (message.clone(), task));
        Ok(true)
    }
}
