//! The runner serializes prompts for every policy. Changing the policy changes
//! only which process owns a thread and what we release after each turn.

use std::collections::BTreeMap;
use std::path::Path;
use std::time::{Duration, Instant};

use anyhow::{Context, Result, ensure};
use harness_bench_codex::Client;
use harness_bench_replay::{self as replay, Replay};
use serde::Serialize;
use tokio::time::timeout;

use crate::cli::Plan;
use crate::environment::{PROVIDER, TrialEnv};
use crate::memory;
use crate::policy::{Release, Strategy};

#[derive(Debug, Serialize)]
pub struct Sample {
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
}

#[derive(Serialize)]
pub struct Trial {
    pub repeat: usize,
    pub strategy: Strategy,
    pub replay: serde_json::Value,
    pub shutdown_ms: f64,
    #[serde(skip)]
    pub samples: Vec<Sample>,
}

type Servers = BTreeMap<usize, Client>;

fn footprint(servers: &Servers) -> Option<u64> {
    servers
        .values()
        .map(|c| c.pid().and_then(memory::bytes))
        .sum()
}

fn ms(duration: Duration) -> f64 {
    duration.as_secs_f64() * 1000.0
}

struct Runner<'a> {
    // On cancellation, drop (and kill) children before cleaning their home.
    servers: Servers,
    env: TrialEnv,
    binary: &'a Path,
    strategy: Strategy,
    repeat: usize,
    threads: Vec<Option<String>>,
}

impl Runner<'_> {
    async fn step(&mut self, session: usize, turn: usize) -> Result<Sample> {
        let workspace = (session - 1) % self.env.workspaces.len() + 1;
        let cwd = &self.env.workspaces[workspace - 1];
        let slot = self.strategy.slot(session, workspace);
        let thread = &mut self.threads[session - 1];
        let release = self.strategy.release();
        let prompt = replay::prompt(session);
        let started = Instant::now();
        let mut server_start_ms = None;
        let client = match self.servers.entry(slot) {
            std::collections::btree_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::btree_map::Entry::Vacant(entry) => {
                let client = Client::launch(self.env.command(self.binary)).await?;
                server_start_ms = Some(ms(started.elapsed()));
                entry.insert(client)
            }
        };
        let mut thread_open_ms = None;
        if thread.is_none() || release != Release::Keep {
            let before = Instant::now();
            *thread = Some(client.open(cwd, PROVIDER, thread.as_deref()).await?);
            thread_open_ms = Some(ms(before.elapsed()));
        }
        let thread_id = thread.as_deref().context("missing thread")?;
        let pid = client.pid().context("missing Codex process")?;
        let reply = client.turn(thread_id, &prompt).await?;
        ensure!(
            reply.text == replay::answer(session, turn),
            "unexpected reply for session {session}, turn {turn}. Check replay routing and restored history"
        );

        // Memory sampling is outside both the response time and release time.
        let servers = self.servers.len();
        let server_bytes = footprint(&self.servers);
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
            Release::Keep => {}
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
            repeat: self.repeat,
            strategy: self.strategy,
            session,
            workspace,
            turn,
            pid,
            server_start_ms,
            thread_open_ms,
            first_text_ms: ms(reply.first_at.duration_since(started)),
            turn_complete_ms: ms(reply.completed_at.duration_since(started)),
            release_ms,
            servers,
            server_bytes,
            retained_bytes,
        })
    }

    async fn stop(&mut self) -> Result<()> {
        while let Some((_, server)) = self.servers.pop_first() {
            server.stop().await?;
        }
        Ok(())
    }
}

pub async fn run(plan: &Plan, repeat: usize, strategy: Strategy, binary: &Path) -> Result<Trial> {
    let replay =
        Replay::start(plan.sessions, plan.turns).context("starting local replay server")?;
    let mut runner = Runner {
        env: TrialEnv::new(&replay.base_url(), plan.workspaces)?,
        binary,
        strategy,
        repeat,
        servers: Servers::new(),
        threads: vec![None; plan.sessions],
    };
    let mut samples = Vec::new();
    for turn in 1..=plan.turns {
        for session in 1..=plan.sessions {
            let sample = timeout(plan.timeout(), runner.step(session, turn))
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
        .context("Codex shutdown timed out")??;
    let shutdown_ms = ms(start.elapsed());
    let stats = replay.finish().context("validating replay")?;
    Ok(Trial {
        repeat,
        strategy,
        replay: stats,
        shutdown_ms,
        samples,
    })
}
