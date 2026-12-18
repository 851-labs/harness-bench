use std::{future::Future, path::PathBuf, pin::Pin, sync::Arc};

use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::Protocol;

/// Persist this in the application's account-scoped store. The CLI owns the transcript.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SessionRef {
    pub agent: String,
    pub protocol: Protocol,
    pub scope: String,
    pub cwd: PathBuf,
    pub id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Usage {
    pub input_tokens: u64,
    pub output_tokens: u64,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum ToolStatus {
    Success,
    Error,
    Cancelled,
}

/// Normalized events serialize to the same JSON shapes as the TypeScript SDK.
#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "type", rename_all_fields = "camelCase")]
#[non_exhaustive]
pub enum Event {
    #[serde(rename = "text.delta")]
    TextDelta { text: String },
    #[serde(rename = "reasoning.delta")]
    ReasoningDelta { text: String },
    #[serde(rename = "tool.started")]
    ToolStarted {
        id: String,
        name: String,
        input: Value,
    },
    #[serde(rename = "tool.finished")]
    ToolFinished {
        id: String,
        #[serde(rename = "outcome")]
        status: ToolStatus,
        output: Value,
    },
    #[serde(rename = "file.change")]
    FileChange {
        id: String,
        path: String,
        old_text: Option<String>,
        new_text: String,
    },
    #[serde(rename = "usage")]
    Usage(Usage),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum Status {
    Completed,
    Cancelled,
}

/// Terminal result. A cancelled turn can contain partial text.
#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct Outcome {
    pub status: Status,
    pub text: String,
    pub usage: Option<Usage>,
    pub reference: Option<SessionRef>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
#[non_exhaustive]
pub enum Action {
    Command,
    FileChange,
    Tool,
    Question,
    /// A tool explicitly registered through Codex dynamic tools.
    DynamicTool,
}

#[derive(Clone, Debug, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Request {
    #[serde(rename = "requestId")]
    pub id: String,
    pub turn_id: String,
    pub session_id: String,
    pub action: Action,
    pub description: String,
    /// Native parameters. Treat all agent-supplied data as untrusted.
    pub details: Value,
}

/// A handler cannot grant ongoing access. A mismatched decision is declined.
#[derive(Clone, Debug, Default)]
#[non_exhaustive]
pub enum Decision {
    #[default]
    Deny,
    AllowOnce,
    /// Form content, Claude question text to answers, or Codex question IDs to answer objects.
    Answer(Value),
    ToolResult {
        success: bool,
        text: String,
    },
}

pub(crate) type Handler =
    Arc<dyn Fn(Request) -> Pin<Box<dyn Future<Output = Decision> + Send>> + Send + Sync>;

/// Input for a single turn. Permission requests without a handler are denied.
pub struct Prompt {
    pub(crate) text: String,
    pub(crate) handler: Option<Handler>,
}

impl Prompt {
    pub fn new(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            handler: None,
        }
    }

    /// The callback can run concurrently. Cancellation, deadline expiry, or completion
    /// of the turn can drop the future before it finishes.
    pub fn on_request<F, Fut>(mut self, handler: F) -> Self
    where
        F: Fn(Request) -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Decision> + Send + 'static,
    {
        self.handler = Some(Arc::new(move |r| Box::pin(handler(r))));
        self
    }
}

impl From<String> for Prompt {
    fn from(s: String) -> Self {
        Self::new(s)
    }
}

impl From<&str> for Prompt {
    fn from(s: &str) -> Self {
        Self::new(s)
    }
}
