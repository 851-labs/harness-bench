mod acp;
mod claude;
mod codex;
pub(crate) mod requests;
mod stream;

use std::{path::Path, sync::Arc};

use serde_json::{Value, json};
use tokio::{sync::OwnedSemaphorePermit, time::timeout};

use crate::{
    Agent, Error, Protocol, Result,
    error::{identifier, invalid, protocol, uid},
    transport::{Route, Wire},
};

pub(crate) struct Worker {
    pub wire: Wire,
    pub config: Arc<Agent>,
    claude_id: Option<String>,
    restore: Option<&'static str>,
    acp_close: bool,
}

impl Worker {
    fn protocol(&self) -> Protocol {
        self.config.protocol
    }

    pub fn resumable(&self) -> bool {
        self.protocol() != Protocol::Acp || self.restore.is_some()
    }

    pub async fn launch(
        config: Arc<Agent>,
        cwd: &Path,
        existing: Option<&str>,
        permit: OwnedSemaphorePermit,
    ) -> Result<Self> {
        let mut cmd = config.command(cwd);
        let mut claude_id = None;
        match config.protocol {
            Protocol::Codex => {
                cmd.arg("app-server");
            }
            Protocol::Acp => {}
            Protocol::ClaudeCode => {
                let id = match existing {
                    Some(id) => id.to_owned(),
                    None => uid()?,
                };
                if !claude::valid_id(&id) {
                    return Err(invalid("invalid Claude Code session UUID"));
                }
                cmd.args([
                    "--print",
                    "--verbose",
                    "--input-format",
                    "stream-json",
                    "--output-format",
                    "stream-json",
                    "--include-partial-messages",
                    "--permission-prompts",
                    "host",
                    if existing.is_some() {
                        "--resume"
                    } else {
                        "--session-id"
                    },
                    &id,
                ]);
                if let Some(model) = &config.model {
                    cmd.arg("--model").arg(model);
                }
                claude_id = Some(id);
            }
        }
        let wire = Wire::spawn(&mut cmd, config.protocol, &config.limits, permit)?;
        let mut agent = Self {
            wire,
            config,
            claude_id,
            restore: None,
            acp_close: false,
        };
        if let Err(error) = agent.initialize().await {
            agent.wire.abort(error.clone());
            agent.wire.close().await;
            return Err(error);
        }
        Ok(agent)
    }

    async fn initialize(&mut self) -> Result<()> {
        let info = json!({"name":"harness-kit","version":env!("CARGO_PKG_VERSION")});
        match self.protocol() {
            Protocol::Codex => {
                let res = self
                    .call(
                        "initialize",
                        json!({"clientInfo":info,"capabilities":{"experimentalApi":true}}),
                    )
                    .await?;
                if !res.is_object() {
                    return Err(protocol("invalid Codex initialization"));
                }
                self.wire.send(&json!({"method":"initialized"}))?;
            }
            Protocol::ClaudeCode => {
                self.call("initialize", json!({"subtype":"initialize"}))
                    .await?;
            }
            Protocol::Acp => {
                let init = self
                    .call(
                        "initialize",
                        json!({"protocolVersion":1,"clientInfo":info,
                    "clientCapabilities":{"elicitation":{"form":{}}}}),
                    )
                    .await?;
                if init["protocolVersion"] != 1 {
                    return Err(protocol("expected ACP v1"));
                }
                let caps = &init["agentCapabilities"];
                let sessions = &caps["sessionCapabilities"];
                self.acp_close = sessions["close"].is_object();
                self.restore = if sessions["resume"].is_object() {
                    Some("session/resume")
                } else if caps["loadSession"] == true {
                    Some("session/load")
                } else {
                    None
                };
                for server in &self.config.mcp_servers {
                    if let Some(kind @ ("http" | "sse")) = server["type"].as_str()
                        && caps["mcpCapabilities"][kind] != true
                    {
                        return Err(Error::Unsupported("MCP transport"));
                    }
                }
                if let Some(id) = &self.config.auth_method {
                    if !init["authMethods"]
                        .as_array()
                        .is_some_and(|list| list.iter().any(|m| m["id"] == *id))
                    {
                        return Err(Error::Unsupported("ACP authentication method"));
                    }
                    self.call("authenticate", json!({"methodId":id})).await?;
                }
            }
        }
        Ok(())
    }

    async fn call(&self, method: &'static str, params: Value) -> Result<Value> {
        self.wire
            .call(method, params, self.config.limits.startup)
            .await
    }

    pub async fn open(&self, cwd: &Path, existing: Option<&str>) -> Result<Route> {
        let id = match self.protocol() {
            Protocol::Codex => {
                let mut params = json!({"cwd":cwd,"sandbox":self.config.sandbox,"approvalPolicy":self.config.approval_policy});
                if let Some(model) = &self.config.model {
                    params["model"] = json!(model)
                }
                if let Some(provider) = &self.config.model_provider {
                    params["modelProvider"] = json!(provider)
                }
                let method = if let Some(id) = existing {
                    params["threadId"] = json!(id);
                    "thread/resume"
                } else {
                    params["allowProviderModelFallback"] = Value::Bool(false);
                    if !self.config.dynamic_tools.is_empty() {
                        params["dynamicTools"] = json!(self.config.dynamic_tools);
                    }
                    "thread/start"
                };
                let reply = self.call(method, params).await?;
                if let Some(provider) = &self.config.model_provider
                    && reply["modelProvider"] != *provider
                {
                    return Err(protocol("Codex selected a different provider"));
                }
                identifier(&reply["thread"]["id"], "thread ID")?.to_owned()
            }
            Protocol::ClaudeCode => self.claude_id.clone().ok_or(Error::Closed)?,
            Protocol::Acp => {
                let mut params = json!({"cwd":cwd,"mcpServers":self.config.mcp_servers});
                let method = if let Some(id) = existing {
                    params["sessionId"] = json!(id);
                    self.restore
                        .ok_or_else(|| Error::ResumeFailed("ACP agent cannot resume".into()))?
                } else {
                    "session/new"
                };
                let state = self.call(method, params).await?;
                if !state.is_object() {
                    return Err(protocol("invalid ACP session response"));
                }
                let id = match (state.get("sessionId"), existing) {
                    (None, Some(id)) => id.to_owned(),
                    (Some(value), _) => identifier(value, "session ID")?.to_owned(),
                    _ => return Err(protocol("missing ACP session ID")),
                };
                if existing.is_some_and(|prev| prev != id) {
                    return Err(Error::ResumeFailed("different ACP session ID".into()));
                }
                // Claim the route before changing the model. A duplicate ID
                // must never mutate a different chat on the same ACP worker.
                let route = self.wire.route(&id)?;
                if let Some(model) = &self.config.model
                    && let Err(error) = acp::select(self, &id, &state, model).await
                {
                    let _ = self.unload(&route).await;
                    return Err(error);
                }
                return Ok(route);
            }
        };
        if existing.is_some_and(|prev| prev != id) {
            return Err(Error::ResumeFailed("different native session ID".into()));
        }
        self.wire.route(&id)
    }

    pub async fn unload(&self, route: &Route) -> Result<()> {
        if route.closed() || !self.wire.alive() {
            return Ok(());
        }
        let limit = self.config.limits.shutdown;
        timeout(limit, async {
            match self.protocol() {
                Protocol::Codex => {
                    let mut inbox = route.listen()?;
                    let reply = self
                        .call("thread/unsubscribe", json!({"threadId":route.id}))
                        .await?;
                    match reply["status"].as_str() {
                        Some("unsubscribed") => {
                            while self.config.wait_for_thread_closed && !route.closed() {
                                if inbox.recv().await?.value["method"] == "thread/closed" {
                                    break;
                                }
                            }
                        }
                        Some("notLoaded" | "notSubscribed") => {}
                        _ => return Err(protocol("unexpected unsubscribe response")),
                    }
                }
                Protocol::Acp if self.acp_close => {
                    self.call("session/close", json!({"sessionId":route.id}))
                        .await?;
                }
                _ => {}
            }
            Ok(())
        })
        .await
        .map_err(|_| Error::Timeout("session release"))?
    }
}
