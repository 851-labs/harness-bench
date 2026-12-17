//! Serialized suites and the shared per-trial record format.

use std::collections::{BTreeMap, VecDeque};
use std::path::Path;
use std::time::{Duration, Instant};

use crate::harness::Client;
use anyhow::{Context, Result, ensure};
use harness_bench_replay::{self as replay, Replay};
use serde::Serialize;
use tokio::time::timeout;

use crate::environment::TrialEnv;
use crate::idle::{Idle, Point};
use crate::plan::{Plan, Suite};
use crate::policy::{Release, Strategy};
use crate::workload::{self, Probe, Stream};

#[derive(Debug, Serialize)]
pub struct Sample {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node_bytes: Option<u64>,
    pub stream: Stream,
    pub case_id: usize,
    pub repeat: usize,
    pub strategy: Strategy,
    pub session: usize,
    pub workspace: usize,
    pub turn: usize,
    pub pid: u32,
    pub server_start_ms: Option<f64>,
    pub thread_open_ms: Option<f64>,
    pub first_text_ms: f64,
    pub turn_complete_ms: f64,
    pub release_ms: f64,
    pub servers: usize,
    pub server_bytes: Option<u64>,
    pub retained_bytes: Option<u64>,
    pub loaded_threads: usize,
    pub evicted_session: Option<usize>,
    pub after_idle: bool,
    pub blocked_ms: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub wave: Option<usize>,
}

#[derive(Serialize)]
pub struct Trial {
    #[serde(skip_serializing_if = "Option::is_none")]
    pub node: Option<crate::node::Stats>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub fault: Option<Probe>,
    pub case_id: usize,
    pub repeat: usize,
    pub strategy: Strategy,
    pub replay: serde_json::Value,
    pub shutdown_ms: f64,
    pub idle: Option<Idle>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub parallel: Option<crate::concurrency::Parallel>,
    #[serde(skip)]
    pub samples: Vec<Sample>,
}

type Servers = BTreeMap<usize, Client>;

fn footprint(servers: &Servers) -> Option<u64> {
    servers.values().map(Client::bytes).sum()
}

pub fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

struct Runner<'a> {
    // On cancellation, drop (and kill) children before cleaning their home.
    servers: Servers,
    env: TrialEnv,
    binary: &'a Path,
    strategy: Strategy,
    repeat: usize,
    plan: &'a Plan,
    threads: Vec<Option<String>>,
    // Front is the least recently used loaded thread. IDs in threads
    // survive unloading and process exit.
    loaded: VecDeque<usize>,
    fault: Option<Probe>,
}

impl Runner<'_> {
    async fn step(&mut self, session: usize, turn: usize, blocked_ms: f64) -> Result<Sample> {
        let workspace = (session - 1) % self.env.workspaces.len() + 1;
        let cwd = &self.env.workspaces[workspace - 1];
        let slot = self
            .plan
            .harness
            .slot(self.strategy, session, workspace, self.plan.pool_size);
        let release = self.strategy.release();
        let prompt = replay::input(session, turn, self.plan.history.bytes());
        let started = Instant::now();
        let mut server_start_ms = None;
        let client = match self.servers.entry(slot) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let client = self
                    .env
                    .launch(
                        self.binary,
                        cwd,
                        session,
                        self.threads[session - 1].as_deref(),
                    )
                    .await?;
                server_start_ms = Some(ms(started.elapsed()));
                entry.insert(client)
            }
        };
        let mut evicted_session = None;
        let mut thread_open_ms = None;
        if let Some(i) = self.loaded.iter().position(|&s| s == session) {
            self.loaded.remove(i);
        } else {
            if self.strategy == Strategy::Lru && self.loaded.len() == self.plan.lru_size {
                let oldest = self.loaded.pop_front().context("empty LRU")?;
                client
                    .unload(
                        self.threads[oldest - 1]
                            .as_deref()
                            .context("missing LRU thread")?,
                    )
                    .await?;
                evicted_session = Some(oldest);
            }
            let thread = &mut self.threads[session - 1];
            let before = Instant::now();
            *thread = Some(
                client
                    .open(
                        cwd,
                        thread.as_deref(),
                        workload::registration(self.plan.scenario),
                    )
                    .await?,
            );
            thread_open_ms = Some(ms(before.elapsed()));
        }
        let thread_id = self.threads[session - 1]
            .as_deref()
            .context("missing thread")?;
        let pid = client.pid().context("missing harness process")?;
        let probe = if session == 1 && turn == 1 && self.plan.scenario.fault() {
            Some(
                workload::probe(client, cwd, self.plan.scenario)
                    .await
                    .context("validating expected failure")?,
            )
        } else {
            None
        };
        let reply = client
            .turn(
                thread_id,
                &prompt,
                workload::expected(self.plan.harness, self.plan.scenario, session, turn),
            )
            .await?;
        let mut excluded_ms = 0.;
        if let Some((mut probe, failed)) = probe {
            ensure!(
                probe.pid == pid && client.pid() == Some(pid),
                "worker changed during recovery"
            );
            probe.recovery_ms = ms(reply.first_at.duration_since(failed));
            excluded_ms = probe.excluded_ms;
            self.fault = Some(probe);
        }
        ensure!(
            reply.text == replay::text(session, turn, self.plan.reply_bytes),
            "unexpected reply for session {session}, turn {turn}. Check replay routing and restored history"
        );

        // Memory sampling is outside both the response time and release time.
        let servers = self.servers.len();
        let server_bytes = footprint(&self.servers);
        let node_bytes = self.env.node_bytes();
        let before_release = Instant::now();
        match release {
            Release::Stop => {
                self.servers
                    .remove(&slot)
                    .context("missing worker")?
                    .stop()
                    .await?
            }
            Release::Unload => {
                self.servers
                    .get_mut(&slot)
                    .context("missing worker")?
                    .unload(thread_id)
                    .await?
            }
            Release::Keep => self.loaded.push_back(session),
        }
        let release_ms = if release == Release::Keep {
            0.0
        } else {
            ms(before_release.elapsed())
        };
        let retained_bytes = if release == Release::Keep {
            server_bytes
        } else {
            footprint(&self.servers)
        };

        Ok(Sample {
            node_bytes,
            stream: Stream::from(&reply),
            case_id: self.plan.case_id,
            loaded_threads: self.loaded.len(),
            evicted_session,
            after_idle: self.plan.suite == Suite::Idle && turn == self.plan.turns,
            blocked_ms,
            wave: None,
            repeat: self.repeat,
            strategy: self.strategy,
            session,
            workspace,
            turn,
            pid,
            server_start_ms,
            thread_open_ms,
            first_text_ms: blocked_ms + ms(reply.first_at.duration_since(started)) - excluded_ms,
            turn_complete_ms: blocked_ms + ms(reply.completed_at.duration_since(started))
                - excluded_ms,
            release_ms,
            servers,
            server_bytes,
            retained_bytes,
        })
    }

    fn point(&self, start: Instant, phase: &'static str) -> Point {
        Point {
            elapsed_ms: ms(start.elapsed()),
            phase,
            servers: self.servers.len(),
            loaded_threads: self.loaded.len(),
            server_bytes: footprint(&self.servers),
            process_cpu_ms: self.servers.values().map(Client::cpu_ms).sum(),
        }
    }

    async fn expire(&mut self) -> Result<()> {
        if self.strategy == Strategy::ShutdownAfterIdle {
            self.stop().await?;
        } else {
            let server = self.servers.get_mut(&1).context("missing idle server")?;
            for &session in &self.loaded {
                server
                    .unload(
                        self.threads[session - 1]
                            .as_deref()
                            .context("missing idle thread")?,
                    )
                    .await?;
            }
        }
        self.loaded.clear();
        Ok(())
    }

    async fn idle(&mut self) -> Result<Idle> {
        let plan = self.plan;
        let start = Instant::now();
        let end = start + Duration::from_millis(plan.idle_ms);
        let mut points = vec![self.point(start, "start")];
        let mut due = (matches!(
            self.strategy,
            Strategy::ShutdownAfterIdle | Strategy::UnloadAfterIdle
        ) && plan.idle_after_ms <= plan.idle_ms)
            .then(|| start + Duration::from_millis(plan.idle_after_ms));
        let period = Duration::from_millis(plan.sample_ms);
        loop {
            let wake = (Instant::now() + period).min(end).min(due.unwrap_or(end));
            if wake > Instant::now() {
                tokio::time::sleep_until(wake.into()).await;
            }
            if due.is_some_and(|at| at <= Instant::now()) {
                points.push(self.point(start, "before-policy"));
                timeout(plan.timeout(), self.expire())
                    .await
                    .context("idle release timed out")??;
                points.push(self.point(start, "after-policy"));
                due = None;
                continue;
            }
            if Instant::now() >= end {
                break;
            }
            points.push(self.point(start, "sample"));
        }
        points.push(self.point(start, "end"));
        Ok(Idle::from_points(points, plan.idle_ms))
    }

    async fn stop(&mut self) -> Result<()> {
        while let Some((_, server)) = self.servers.pop_first() {
            server.stop().await?;
        }
        Ok(())
    }
}

pub async fn run(plan: &Plan, repeat: usize, strategy: Strategy, binary: &Path) -> Result<Trial> {
    if plan.suite == Suite::Concurrency {
        return crate::concurrency::run(plan, repeat, strategy, binary).await;
    }
    let replay = Replay::configured(plan.replay()).context("starting local replay server")?;
    let env = TrialEnv::for_plan(&replay.base_url(), plan, binary).await?;
    let mut runner = Runner {
        env,
        fault: None,
        binary,
        strategy,
        repeat,
        plan,
        servers: Servers::new(),
        threads: vec![None; plan.sessions],
        loaded: VecDeque::new(),
    };
    let mut samples = Vec::new();
    let mut idle = None;
    for turn in 1..=plan.turns {
        if plan.suite == Suite::Idle && turn == plan.turns {
            idle = Some(runner.idle().await?);
        }
        // Revisit recent sessions first so an LRU has both hits and misses.
        for i in 0..plan.sessions {
            let session = if idle.is_some() {
                plan.sessions - i
            } else {
                i + 1
            };
            let blocked = idle
                .as_ref()
                .filter(|_| i == 0)
                .map_or(0., |gap| gap.blocked_ms);
            let sample = timeout(plan.timeout(), runner.step(session, turn, blocked))
                .await
                .with_context(|| {
                    format!(
                        "session {session}, turn {turn} timed out after {}s",
                        plan.timeout_secs
                    )
                })?
                .with_context(|| format!("session {session}, turn {turn}"))?;
            samples.push(sample);
        }
    }
    let start = Instant::now();
    timeout(plan.timeout(), runner.stop())
        .await
        .context("harness shutdown timed out")??;
    let shutdown_ms = ms(start.elapsed());
    let node = runner.env.stop_host(plan).await?;
    let stats = replay.finish().context("validating replay")?;
    Ok(Trial {
        node,
        fault: runner.fault,
        parallel: None,
        case_id: plan.case_id,
        idle,
        repeat,
        strategy,
        replay: stats,
        shutdown_ms,
        samples,
    })
}
