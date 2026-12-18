//! ACP has two model interfaces. Prefer the typed select option, including
//! agent-specific config IDs and grouped provider choices.
use serde::Serialize;
use serde_json::{Value, json};

use super::Worker;
use crate::{
    Error, Result,
    error::{identifier, protocol},
};

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Model {
    pub id: String,
    pub name: String,
}

/// Snapshot of the options advertised for one loaded ACP session.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct SessionModels {
    pub current: String,
    pub available: Vec<Model>,
    #[serde(skip)]
    config_id: Option<String>,
}

fn choices(options: &Value, out: &mut Vec<Model>) -> Result<()> {
    if let Some(options) = options.as_array() {
        for item in options {
            if item["options"].is_array() {
                choices(&item["options"], out)?;
                continue;
            }
            let id = identifier(
                item.get("value").unwrap_or(&item["modelId"]),
                "ACP model ID",
            )?;
            if out.len() >= 4096 {
                return Err(Error::Limit("ACP model choices"));
            }
            out.push(Model {
                id: id.into(),
                name: item["name"]
                    .as_str()
                    .unwrap_or(id)
                    .chars()
                    .take(512)
                    .collect(),
            });
        }
    }
    Ok(())
}

impl SessionModels {
    pub(crate) fn read(state: &Value) -> Result<Option<Self>> {
        let option = state["configOptions"].as_array().and_then(|items| {
            items
                .iter()
                .find(|o| (o["category"] == "model" || o["id"] == "model") && o["type"] == "select")
        });
        let (config_id, current, options) = if let Some(option) = option {
            (
                Some(identifier(&option["id"], "ACP model config ID")?.into()),
                &option["currentValue"],
                &option["options"],
            )
        } else if let Some(models) = state.get("models").filter(|m| !m.is_null()) {
            (None, &models["currentModelId"], &models["availableModels"])
        } else {
            return Ok(None);
        };
        let mut available = vec![];
        choices(options, &mut available)?;
        Ok(Some(Self {
            current: identifier(current, "current ACP model")?.into(),
            available,
            config_id,
        }))
    }

    pub(crate) async fn select(&mut self, worker: &Worker, id: &str, model: &str) -> Result<()> {
        if self.current == model {
            return Ok(());
        }
        if !self.available.iter().any(|item| item.id == model) {
            return Err(Error::Unsupported("requested ACP model"));
        }
        if let Some(config_id) = &self.config_id {
            let response = worker
                .call(
                    "session/set_config_option",
                    json!({
                        "sessionId":id, "configId":config_id, "value":model
                    }),
                )
                .await?;
            let updated = Self::read(&response)?
                .filter(|m| m.config_id == self.config_id && m.current == model)
                .ok_or_else(|| protocol("ACP did not confirm model selection"))?;
            *self = updated;
        } else {
            worker
                .call(
                    "session/set_model",
                    json!({"sessionId":id, "modelId":model}),
                )
                .await?;
            self.current = model.into();
        }
        Ok(())
    }
}
