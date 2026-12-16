//! Each active conversation has its own stream, keyed by thread and checked
//! against the acknowledged turn ID. No two turns share a thread in a wave.

use std::collections::BTreeMap;
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use serde_json::{Value, json};

use super::{Client, Reply, StreamedReply};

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

fn input(thread: &str, prompt: &str) -> Value {
    json!({"threadId":thread, "input":[{"type":"text","text":prompt}]})
}

#[derive(Default)]
struct Active {
    stream: StreamedReply,
    interrupt_at: Option<Instant>,
    outcome: Option<Outcome>,
}

impl Client {
    pub async fn batch(&mut self, turns: &[Turn]) -> Result<Vec<Outcome>> {
        let mut routes = BTreeMap::new();
        for (i, turn) in turns.iter().enumerate() {
            ensure!(
                routes.insert(turn.thread.as_str(), i).is_none(),
                "duplicate active thread"
            );
        }
        let params = turns.iter().map(|t| input(&t.thread, &t.prompt)).collect();
        let acks = self.wire.pipeline("turn/start", params).await?;
        let ids: Vec<_> = acks
            .iter()
            .map(|r| r["turn"]["id"].as_str().context("missing turn ID"))
            .collect::<Result<_>>()?;
        let mut states: Vec<_> = turns.iter().map(|_| Active::default()).collect();
        let mut remaining = turns.len();
        while remaining > 0 {
            let frame = self.wire.next().await?;
            match frame.body["method"].as_str() {
                Some("item/agentMessage/delta" | "turn/completed" | "thread/closed" | "error") => {}
                _ => continue,
            }
            let thread = frame.body["params"]["threadId"]
                .as_str()
                .context("missing event thread")?;
            let i = *routes.get(thread).context("event for an inactive thread")?;
            let turn = &turns[i];
            let state = &mut states[i];
            ensure!(state.outcome.is_none(), "event after turn completion");
            let status = if state.interrupt_at.is_some() {
                "interrupted"
            } else {
                "completed"
            };
            if let Some(reply) = state.stream.push_for(frame, &turn.thread, ids[i], status)? {
                ensure!(
                    turn.interrupt == state.interrupt_at.is_some(),
                    "turn finished before interrupt"
                );
                state.outcome = Some(Outcome {
                    reply,
                    interrupt_at: state.interrupt_at,
                });
                remaining -= 1;
            } else if turn.interrupt
                && state.stream.first_at.is_some()
                && state.interrupt_at.is_none()
            {
                state.interrupt_at = Some(Instant::now());
                self.wire
                    .call(
                        "turn/interrupt",
                        json!({"threadId":turn.thread,"turnId":ids[i]}),
                    )
                    .await?;
            }
        }
        states
            .into_iter()
            .map(|s| s.outcome.context("missing outcome"))
            .collect()
    }

    /// Kill only the child owned by this client, after verifying that the
    /// dedicated probe is streaming. Do not damage a measured conversation.
    pub async fn crash_during_turn(
        mut self,
        thread: &str,
        prompt: &str,
        expected: &str,
    ) -> Result<Instant> {
        let ack = self.wire.call("turn/start", input(thread, prompt)).await?;
        let id = ack["turn"]["id"]
            .as_str()
            .context("missing crash probe turn ID")?;
        let mut stream = StreamedReply::default();
        while stream.first_at.is_none() {
            ensure!(
                stream.push(self.wire.next().await?, thread, id)?.is_none(),
                "probe unexpectedly completed"
            );
        }
        ensure!(
            expected.starts_with(&stream.text),
            "unexpected crash probe reply"
        );
        let killed = Instant::now();
        self.child.kill().await?;
        Ok(killed)
    }
}
