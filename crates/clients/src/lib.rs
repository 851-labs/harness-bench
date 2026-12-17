//! Native, streaming stdio transports. The benchmark owns policy and deadlines.

pub mod claude;
pub mod codex;
pub mod opencode;
pub mod stdio;

use std::time::Instant;

#[derive(Debug)]
pub struct Reply {
    pub text: String,
    pub first_at: Instant,
    pub last_at: Instant,
    pub deltas: usize,
    pub tool_ms: Option<f64>,
    pub adapter_ms: Option<(f64, f64)>,
    pub completed_at: Instant,
}

pub struct Turn {
    pub thread: String,
    pub prompt: String,
    pub interrupt: bool,
}

#[derive(Debug)]
pub struct Outcome {
    pub reply: Reply,
    pub interrupt_at: Option<Instant>,
}

use serde_json::Value;

pub struct ToolCall {
    pub server: Option<&'static str>,
    pub name: &'static str,
    pub id: String,
    pub arguments: Value,
    pub result: String,
}

pub enum Fault<'a> {
    Provider(&'a str),
    Disconnect(&'a str),
}

pub struct Failure {
    pub detected_at: Instant,
    pub completed_at: Instant,
}
