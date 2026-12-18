//! One Node host per trial. Its command IDs multiplex concurrent workers over
//! a single pair of pipes. The host and each measured CLI have distinct PIDs.
use anyhow::{Context, Result, bail, ensure};
use harness_bench_clients::{
    Outcome, ToolCall, Turn,
    stdio::{Frame, Process, Stream},
};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{collections::BTreeMap, path::Path, time::Instant};
use tokio::{process::Command, sync::mpsc, task::JoinHandle};

use crate::{plan::Plan, policy::Strategy, trial::ms};

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Versions {
    pub version: String,
    pub adapter_version: String,
    pub sdk_version: Option<String>,
}

#[derive(Clone, Serialize)]
pub struct Stats {
    pub pid: u32,
    #[serde(flatten)]
    pub versions: Versions,
    pub startup_ms: f64,
    pub ping_ms: f64,
    pub shutdown_ms: f64,
}

struct Request {
    body: Value,
    response: mpsc::Sender<Frame>,
}

#[derive(Clone)]
struct Link(mpsc::Sender<Request>);

impl Link {
    async fn send(&self, body: Value) -> Result<mpsc::Receiver<Frame>> {
        let (response, stream) = mpsc::channel(64);
        self.0
            .send(Request { body, response })
            .await
            .map_err(|_| anyhow::anyhow!("TypeScript driver exited"))?;
        Ok(stream)
    }

    async fn call(&self, body: Value) -> Result<Value> {
        let mut stream = self.send(body).await?;
        let frame = receive(&mut stream).await?;
        ensure!(frame.body["event"] == "ok", "unexpected driver response");
        Ok(frame.body)
    }
}

async fn receive(stream: &mut mpsc::Receiver<Frame>) -> Result<Frame> {
    let frame = stream
        .recv()
        .await
        .context("TypeScript driver closed its output")?;
    if frame.body["event"] == "error" {
        bail!(
            "TypeScript driver: {}",
            frame.body["message"].as_str().unwrap_or("unknown error")
        );
    }
    Ok(frame)
}

async fn dispatch(mut process: Process, mut requests: mpsc::Receiver<Request>) -> Result<()> {
    let mut next = 0_u64;
    let mut pending = BTreeMap::new();
    loop {
        tokio::select! {
            request = requests.recv() => {
                let Some(mut request) = request else {
                    ensure!(pending.is_empty(), "driver closed with unfinished requests");
                    return process.stop(false).await;
                };
                next += 1;
                request.body["seq"] = json!(next);
                pending.insert(next, request.response);
                process.send(request.body).await?;
            }
            frame = process.next() => {
                let frame = frame?;
                let seq = frame.body["seq"].as_u64().context("missing driver request ID")?;
                let terminal = matches!(frame.body["event"].as_str(), Some("ok" | "error"));
                let response = pending.get(&seq).context("unexpected driver response ID")?;
                response.send(frame).await.context("driver receiver dropped")?;
                if terminal {
                    pending.remove(&seq);
                }
            }
        }
    }
}

pub struct Host {
    harness: crate::harness::Harness,
    pub stats: Stats,
    link: Option<Link>,
    pump: JoinHandle<Result<()>>,
}

/// Observed by wrapping the same public harness factories for both applications.
/// The process which served the turn may already have been released at settlement.
#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Placement {
    #[cfg(test)]
    pub wave_ms: f64,
    pub observations: Vec<Observation>,
    pub servers: usize,
    pub retained: Vec<u32>,
    pub loaded: usize,
    pub evicted: Option<usize>,
}

impl Placement {
    pub fn bytes(&self, harness: crate::harness::Harness) -> Option<u64> {
        self.retained
            .iter()
            .copied()
            .map(|pid| harness.measure(pid, crate::memory::bytes))
            .sum()
    }
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct Observation {
    pub pid: u32,
    pub startup_ms: Option<f64>,
    pub open_ms: Option<f64>,
}

impl Drop for Host {
    fn drop(&mut self) {
        // Process::drop tears down the whole group if the trial timed out.
        self.pump.abort();
    }
}

impl Host {
    pub async fn start(plan: &Plan, agent: Command) -> Result<Self> {
        let script = Path::new(env!("CARGO_MANIFEST_DIR")).join("bench/dist/host.js");
        ensure!(
            script.is_file(),
            "build the TypeScript driver first with bun install --frozen-lockfile && bun run build"
        );
        let src = agent.as_std();
        let mut cmd = Command::new("node");
        cmd.env_clear()
            .envs(src.get_envs().filter_map(|(k, v)| v.map(|v| (k, v))))
            .current_dir(src.get_current_dir().context("expected isolated home")?)
            .arg(script)
            .arg(plan.driver.name())
            .arg(plan.harness.binary())
            .arg(src.get_program());
        if let Some((model, auth)) = plan.harness.acp_settings() {
            cmd.arg(model).arg(auth.unwrap_or_default());
        }
        cmd.args(src.get_args());
        let start = Instant::now();
        let mut process = Process::launch(&mut cmd)
            .context("starting Node.js. Install Node.js 22.14+ and run bun install --frozen-lockfile && bun run build")?;
        let pid = process.pid().context("missing Node PID")?;
        let boot = process.next().await?.body;
        let startup_ms = ms(start.elapsed());
        ensure!(
            boot["event"] == "ready"
                && boot["protocol"] == 1
                && boot["pid"] == pid
                && boot["driver"] == plan.driver.name(),
            "wrong TypeScript driver handshake"
        );
        let mut pings = [0.; 5];
        for (i, value) in pings.iter_mut().enumerate() {
            let started = Instant::now();
            process.send(json!({"seq":i,"method":"ping"})).await?;
            let pong = process.next().await?.body;
            ensure!(
                pong["event"] == "ok" && pong["seq"] == i,
                "wrong driver ping"
            );
            *value = ms(started.elapsed());
        }
        pings.sort_by(f64::total_cmp);
        let (tx, rx) = mpsc::channel(64);
        Ok(Self {
            harness: plan.harness,
            stats: Stats {
                pid,
                versions: Versions {
                    version: boot["node"]
                        .as_str()
                        .context("missing Node version")?
                        .into(),
                    adapter_version: boot["adapter"]
                        .as_str()
                        .context("missing adapter version")?
                        .into(),
                    sdk_version: boot["sdk"].as_str().map(str::to_owned),
                },
                startup_ms,
                ping_ms: pings[2],
                shutdown_ms: 0.,
            },
            link: Some(Link(tx)),
            pump: tokio::spawn(dispatch(process, rx)),
        })
    }

    pub async fn launch(&self, cwd: &Path, existing: Option<&str>) -> Result<Worker> {
        let link = self.link.as_ref().context("driver closed")?.clone();
        let reply = link
            .call(json!({"method":"launch","cwd":cwd,"existing":existing}))
            .await?;
        let pid = u32::try_from(reply["pid"].as_u64().context("missing CLI PID")?)?;
        ensure!(pid > 1 && pid != self.stats.pid, "wrong CLI PID");
        Ok(Worker {
            pid,
            link,
            harness: self.harness,
        })
    }

    pub async fn configure(&self, strategy: Strategy, plan: &Plan) -> Result<()> {
        self.configure_application(strategy, plan, false).await
    }

    pub async fn configure_application(
        &self,
        strategy: Strategy,
        plan: &Plan,
        buffer_events: bool,
    ) -> Result<()> {
        self.link
            .as_ref()
            .context("driver closed")?
            .call(json!({
                "method": "configure",
                "strategy": strategy,
                "maxIdle": plan.lru_size,
                "poolSize": plan.pool_size,
                "bufferEvents": buffer_events,
            }))
            .await?;
        Ok(())
    }

    pub async fn application_turns(
        &self,
        cwds: &[&Path],
        turns: &[Turn],
        tool: Option<&ToolCall>,
    ) -> Result<(Vec<Outcome>, Placement)> {
        let link = self.link.as_ref().context("driver closed")?;
        let (outcomes, response) = link.prompts(turns, tool, None, Some(cwds)).await?;
        let placement: Placement = serde_json::from_value(response)?;
        let valid = |pid: &u32| *pid > 1 && *pid != self.stats.pid;
        ensure!(
            placement.observations.len() == turns.len()
                && placement.observations.iter().all(|o| valid(&o.pid))
                && placement.retained.iter().all(valid),
            "missing or invalid application PID"
        );
        Ok((outcomes, placement))
    }

    pub async fn close_application(&self) -> Result<()> {
        self.link
            .as_ref()
            .context("driver closed")?
            .call(json!({"method":"close"}))
            .await?;
        Ok(())
    }

    pub async fn stop(mut self) -> Result<Stats> {
        let start = Instant::now();
        self.link.take();
        (&mut self.pump).await??;
        self.stats.shutdown_ms = ms(start.elapsed());
        // The host's Drop guard must remain armed until the join finishes.
        Ok(self.stats.clone())
    }
}

pub struct Worker {
    pub pid: u32,
    pub harness: crate::harness::Harness,
    link: Link,
}

impl Worker {
    pub async fn open(&self, cwd: &Path, existing: Option<&str>) -> Result<String> {
        let result = self
            .link
            .call(json!({"method":"open","pid":self.pid,"cwd":cwd,"existing":existing}))
            .await?;
        let id = result["id"].as_str().context("missing session ID")?;
        ensure!(
            !id.is_empty() && existing.is_none_or(|old| old == id),
            "driver returned wrong session ID"
        );
        Ok(id.to_owned())
    }

    pub async fn unload(&self, id: &str) -> Result<()> {
        self.link
            .call(json!({"method":"unload","pid":self.pid,"id":id}))
            .await?;
        Ok(())
    }

    pub async fn stop(self) -> Result<()> {
        self.link
            .call(json!({"method":"stop","pid":self.pid}))
            .await?;
        Ok(())
    }

    pub async fn batch(&self, turns: &[Turn], tool: Option<&ToolCall>) -> Result<Vec<Outcome>> {
        Ok(self
            .link
            .prompts(turns, tool, Some(self.pid), None)
            .await?
            .0)
    }
}

impl Link {
    async fn prompts(
        &self,
        turns: &[Turn],
        tool: Option<&ToolCall>,
        pid: Option<u32>,
        cwds: Option<&[&Path]>,
    ) -> Result<(Vec<Outcome>, Value)> {
        let inputs: Vec<_> = turns
            .iter()
            .map(|t| json!({"id":t.thread,"text":t.prompt,"interrupt":t.interrupt}))
            .collect();
        let mut frames = self
            .send(json!({"method":"prompt","pid":pid,"cwds":cwds,"turns":inputs}))
            .await?;
        let mut streams: Vec<_> = turns.iter().map(|_| Some(Stream::default())).collect();
        let mut interrupts = vec![None; turns.len()];
        let mut results: Vec<Option<Outcome>> = turns.iter().map(|_| None).collect();
        let response = loop {
            let frame = receive(&mut frames).await?;
            let b = frame.body;
            if b["event"] == "ok" {
                break b;
            }
            let i = b["index"].as_u64().context("missing turn index")? as usize;
            let turn = turns.get(i).context("bad turn index")?;
            ensure!(
                b["id"] == turn.thread && b["pid"] == json!(pid),
                "crossed driver reply"
            );
            let stream = streams[i].as_mut().context("event after turn completed")?;
            match b["event"].as_str() {
                Some("text.delta") => stream.push(
                    frame.at,
                    b["text"].as_str().context("invalid driver delta")?,
                ),
                Some("tool.started") => {
                    let expected = tool.context("unexpected driver tool")?;
                    ensure!(
                        b["toolId"] == expected.id
                            && b["name"] == expected.name
                            && b["input"] == expected.arguments,
                        "wrong driver tool call"
                    );
                    stream.tool_start(frame.at)?;
                }
                Some("tool.finished") => {
                    let expected = tool.context("unexpected driver tool output")?;
                    let output = b["output"].get("content").unwrap_or(&b["output"]);
                    ensure!(
                        b["toolId"] == expected.id
                            && b["outcome"] == "success"
                            && output[0]["text"] == expected.result,
                        "wrong driver tool receipt"
                    );
                    stream.tool_done(frame.at)?;
                }
                Some("interrupt") => {
                    ensure!(
                        turn.interrupt
                            && stream.first.is_some()
                            && interrupts[i].replace(frame.at).is_none(),
                        "unexpected driver interrupt"
                    );
                }
                Some("result") => {
                    let cancelled = interrupts[i].is_some();
                    ensure!(
                        cancelled == turn.interrupt
                            && b["status"] == if cancelled { "cancelled" } else { "completed" },
                        "wrong driver turn outcome"
                    );
                    let mut reply = streams[i]
                        .take()
                        .context("duplicate result")?
                        .finish(frame.at, tool.is_some())?;
                    let first = b["firstMs"].as_f64().context("missing adapter latency")?;
                    let complete = b["completeMs"]
                        .as_f64()
                        .context("missing adapter duration")?;
                    ensure!(
                        first >= 0. && complete >= first,
                        "inconsistent adapter timestamps"
                    );
                    reply.adapter_ms = Some((first, complete));
                    results[i] = Some(Outcome {
                        reply,
                        interrupt_at: interrupts[i],
                    });
                }
                _ => bail!("unexpected driver event {}", b["event"]),
            }
        };
        let outcomes = results
            .into_iter()
            .map(|r| r.context("missing driver result"))
            .collect::<Result<_>>()?;
        Ok((outcomes, response))
    }
}
