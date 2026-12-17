//! Orchestrate controlled tools and fault probes outside the normal samples.

use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result};
use harness_bench_clients::{Fault, Reply, ToolCall};
use harness_bench_replay::{self as replay, tool};
use serde::Serialize;
use serde_json::{Value, json};

use crate::{
    harness::{Client, Harness},
    plan::Scenario,
    trial::ms,
};

#[derive(Debug, Serialize)]
pub struct Stream {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter_first_text_ms: Option<f64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub adapter_complete_ms: Option<f64>,
    pub bytes: usize,
    pub deltas: usize,
    pub duration_ms: f64,
    pub tool_ms: Option<f64>,
}

impl From<&Reply> for Stream {
    fn from(reply: &Reply) -> Self {
        Self {
            adapter_first_text_ms: reply.adapter_ms.map(|t| t.0),
            adapter_complete_ms: reply.adapter_ms.map(|t| t.1),
            bytes: reply.text.len(),
            deltas: reply.deltas,
            duration_ms: ms(reply.last_at.duration_since(reply.first_at)),
            tool_ms: reply.tool_ms,
        }
    }
}

pub fn registration(scenario: Scenario) -> Option<Value> {
    (scenario == Scenario::Tool).then(|| {
        json!({
            "type":"function", "name":tool::NAME, "description":tool::DESCRIPTION,
            "inputSchema":tool::schema(), "deferLoading":false,
        })
    })
}

pub fn expected(
    harness: Harness,
    scenario: Scenario,
    session: usize,
    turn: usize,
) -> Option<ToolCall> {
    matches!(scenario, Scenario::Tool | Scenario::Mcp).then(|| ToolCall {
        server: (scenario == Scenario::Mcp).then_some(tool::SERVER),
        name: harness.api().mcp_name(),
        id: tool::call_id(session, turn),
        arguments: tool::arguments(session, turn),
        result: tool::result(session, turn),
    })
}

#[derive(Serialize)]
pub struct Probe {
    pub scenario: Scenario,
    pub pid: u32,
    pub detection_ms: f64,
    pub failure_ms: f64,
    pub recovery_ms: f64,
    pub excluded_ms: f64,
}

pub async fn probe(
    client: &mut Client,
    cwd: &Path,
    scenario: Scenario,
) -> Result<(Probe, Instant)> {
    let before = Instant::now();
    let pid = client.pid().context("missing probe PID")?;
    let thread = client.open(cwd, None, None).await?;
    let text = replay::answer(0, 1);
    let fault = match scenario {
        Scenario::ProviderError => Fault::Provider(replay::PROVIDER_ERROR),
        Scenario::Disconnect => Fault::Disconnect(&text[..16]),
        _ => unreachable!("only fault scenarios need a disposable probe"),
    };
    let started = Instant::now();
    let failure = client.expect_failure(&thread, replay::PROBE, fault).await?;
    client.unload(&thread).await?;
    let probe = Probe {
        scenario,
        pid,
        detection_ms: ms(failure.detected_at.duration_since(started)),
        failure_ms: ms(failure.completed_at.duration_since(started)),
        recovery_ms: 0.,
        excluded_ms: ms(before.elapsed()),
    };
    Ok((probe, failure.completed_at))
}
