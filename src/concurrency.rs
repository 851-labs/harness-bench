//! Native drivers prepare all threads before timing. Application drivers open on demand. A wave submits independent turns
//! together. Every server has a separate async driver, including during a
//! crash, so a replacement server cannot serialize work on healthy peers.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{Context, Result, ensure};
use harness_bench_clients::{Outcome, Turn};
use harness_bench_replay::{self as replay, Replay};
use serde::Serialize;
use tokio::process::Command;
use tokio::task::JoinSet;
use tokio::time::timeout;

use crate::environment::TrialEnv;
use crate::harness::{Client, Harness};
use crate::plan::{Plan, Scenario};
use crate::policy::Strategy;
use crate::trial::{Sample, Trial, ms};

#[derive(Serialize)]
pub struct Parallel {
    pub setup_ms: f64,
    pub starts: usize,
    pub waves: Vec<Wave>,
    pub cancellation: Option<Cancellation>,
    pub recovery: Option<Recovery>,
    pub peer_first_text_ms: Vec<f64>,
    pub peers_completed_before_target: usize,
}

#[derive(Serialize)]
pub struct Wave {
    pub wave: usize,
    pub turn: usize,
    pub sessions: Vec<usize>,
    pub elapsed_ms: f64,
    pub completed: usize,
}

#[derive(Serialize)]
pub struct Cancellation {
    pub pid: u32,
    pub wave: usize,
    pub first_text_ms: f64,
    pub interrupt_ms: f64,
    pub completed_ms: f64,
}

#[derive(Serialize)]
pub struct Recovery {
    pub previous_pid: u32,
    pub replacement_pid: u32,
    pub restored_sessions: Vec<usize>,
    pub unaffected_sessions: usize,
    pub restore_ms: f64,
    pub first_text_ms: f64,
}

struct Worker {
    client: Client,
    threads: BTreeMap<usize, (PathBuf, String)>,
    probe: Option<String>,
}

struct Group {
    worker: Worker,
    outcomes: Vec<(usize, Outcome)>,
    recovery: Option<Recovery>,
}

// Issue a partial response on a disposable thread, then terminate that
// process. Measured threads all have at least one committed turn by now.
async fn run_group(
    worker: Worker,
    turns: Vec<(usize, Turn)>,
    restart: Option<(Harness, Command)>,
    sessions: usize,
) -> Result<Group> {
    let Worker {
        mut client,
        threads,
        probe,
    } = worker;
    let mut crash = None;
    if let Some((harness, cmd)) = restart {
        let old_pid = client.pid().context("missing victim PID")?;
        let probe = probe.as_deref().context("missing dedicated crash probe")?;
        let killed = client
            .crash_during_turn(probe, replay::PROBE, &replay::answer(0, 1))
            .await?;
        let (&session, (cwd, id)) = threads.first_key_value().context("missing victim thread")?;
        client = Client::launch(harness, cmd, cwd, session, Some(id)).await?;
        for (cwd, id) in threads.values() {
            client.open(cwd, Some(id), None).await?;
        }
        let replacement = client.pid().context("missing replacement PID")?;
        ensure!(
            replacement != old_pid,
            "expected a fresh server after crash"
        );
        crash = Some((old_pid, replacement, killed, ms(killed.elapsed())));
    }
    let (keys, requests): (Vec<_>, Vec<_>) = turns.into_iter().unzip();
    let results = client.batch(&requests).await?;
    let recovery = crash.map(
        |(previous_pid, replacement_pid, killed, restore_ms)| Recovery {
            previous_pid,
            replacement_pid,
            restore_ms,
            restored_sessions: threads.keys().copied().collect(),
            unaffected_sessions: sessions - threads.len(),
            first_text_ms: results
                .iter()
                .map(|o| ms(o.reply.first_at.duration_since(killed)))
                .fold(f64::INFINITY, f64::min),
        },
    );
    Ok(Group {
        worker: Worker {
            client,
            threads,
            probe,
        },
        outcomes: keys.into_iter().zip(results).collect(),
        recovery,
    })
}

struct Batch {
    start: Instant,
    replies: BTreeMap<usize, (u32, Outcome)>,
    servers: usize,
    loaded_threads: usize,
    bytes: Option<u64>,
}

struct Runner<'a> {
    workers: BTreeMap<usize, Worker>,
    env: TrialEnv,
    binary: &'a Path,
    plan: &'a Plan,
    repeat: usize,
    strategy: Strategy,
}

impl Runner<'_> {
    fn workspace(&self, session: usize) -> usize {
        (session - 1) % self.plan.workspaces + 1
    }

    fn slot(&self, session: usize) -> usize {
        self.plan.harness.slot(
            self.strategy,
            session,
            self.workspace(session),
            self.plan.pool_size,
        )
    }

    async fn setup(&mut self) -> Result<()> {
        if self.plan.driver.application() {
            return timeout(
                self.plan.timeout(),
                self.env.host()?.configure(self.strategy, self.plan),
            )
            .await
            .context("application setup timed out")?;
        }
        for session in 1..=self.plan.sessions {
            let slot = self.slot(session);
            let cwd = &self.env.workspaces[self.workspace(session) - 1];
            let worker = match self.workers.entry(slot) {
                std::collections::btree_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::btree_map::Entry::Vacant(e) => {
                    let client = timeout(
                        self.plan.timeout(),
                        self.env.launch(self.binary, cwd, session, None),
                    )
                    .await
                    .context("worker launch timed out")??;
                    e.insert(Worker {
                        client,
                        threads: BTreeMap::new(),
                        probe: None,
                    })
                }
            };
            let id = timeout(self.plan.timeout(), worker.client.open(cwd, None, None))
                .await
                .context("thread setup timed out")??;
            worker.threads.insert(session, (cwd.clone(), id));
            if session == 1 && self.plan.scenario == Scenario::Crash {
                worker.probe = Some(
                    timeout(self.plan.timeout(), worker.client.open(cwd, None, None))
                        .await
                        .context("probe setup timed out")??,
                );
            }
        }
        Ok(())
    }

    async fn dispatch(
        &mut self,
        sessions: &[usize],
        turn: usize,
        target_wave: bool,
        stats: &mut Parallel,
    ) -> Result<Batch> {
        let plan = self.plan;
        let request = |session, thread| Turn {
            thread,
            prompt: replay::input(session, turn, plan.history.bytes()),
            interrupt: target_wave && session == 1 && plan.scenario == Scenario::Cancel,
        };
        if plan.driver.application() {
            let turns: Vec<_> = sessions
                .iter()
                .map(|&session| request(session, session.to_string()))
                .collect();
            let cwds: Vec<_> = sessions
                .iter()
                .map(|&session| self.env.workspaces[self.workspace(session) - 1].as_path())
                .collect();
            let start = Instant::now();
            let (outcomes, placement) = self
                .env
                .host()?
                .application_turns(&cwds, &turns, None)
                .await?;
            let visited = if turn == 1 {
                *sessions.last().context("empty wave")?
            } else {
                plan.sessions
            };
            ensure!(
                placement.evicted.is_none() && placement.loaded == visited,
                "unexpected eviction during a wave"
            );
            let mut replies = BTreeMap::new();
            for ((&session, outcome), observation) in
                sessions.iter().zip(outcomes).zip(&placement.observations)
            {
                ensure!(
                    observation.open_ms.is_some() == (turn == 1)
                        && placement.retained.contains(&observation.pid),
                    "unexpected worker change during a wave"
                );
                stats.starts += usize::from(observation.startup_ms.is_some());
                replies.insert(session, (observation.pid, outcome));
            }
            ensure!(
                stats.starts == placement.retained.len(),
                "unexpected process restart during a wave"
            );
            return Ok(Batch {
                start,
                replies,
                servers: placement.servers,
                loaded_threads: placement.loaded,
                bytes: placement.bytes(plan.harness),
            });
        }
        let mut groups: BTreeMap<usize, Vec<(usize, Turn)>> = BTreeMap::new();
        for &session in sessions {
            let slot = self.slot(session);
            let thread = self.workers[&slot].threads[&session].1.clone();
            groups
                .entry(slot)
                .or_default()
                .push((session, request(session, thread)));
        }
        let mut tasks = JoinSet::new();
        let mut replies = BTreeMap::new();
        let start = Instant::now();
        for (slot, turns) in groups {
            let worker = self
                .workers
                .remove(&slot)
                .context("missing concurrent worker")?;
            let restart = (target_wave && slot == self.slot(1) && plan.scenario == Scenario::Crash)
                .then(|| (plan.harness, self.env.command(self.binary)));
            let count = plan.sessions;
            tasks.spawn(async move {
                run_group(worker, turns, restart, count)
                    .await
                    .map(|result| (slot, result))
            });
        }
        while let Some(task) = tasks.join_next().await {
            let (slot, group) = task.context("concurrent driver stopped")??;
            if let Some(recovery) = group.recovery {
                stats.starts += 1;
                stats.recovery = Some(recovery);
            }
            let pid = group.worker.client.pid().context("missing server PID")?;
            self.workers.insert(slot, group.worker);
            for (session, outcome) in group.outcomes {
                ensure!(
                    replies.insert(session, (pid, outcome)).is_none(),
                    "duplicate session result"
                );
            }
        }
        Ok(Batch {
            start,
            replies,
            servers: self.workers.len(),
            loaded_threads: plan.sessions,
            bytes: self.workers.values().map(|w| w.client.bytes()).sum(),
        })
    }

    async fn wave(
        &mut self,
        sessions: &[usize],
        turn: usize,
        stats: &mut Parallel,
        samples: &mut Vec<Sample>,
    ) -> Result<()> {
        let plan = self.plan;
        let target_wave = turn == plan.turns && sessions[0] == 1;
        let index = stats.waves.len() + 1;
        let Batch {
            start,
            replies,
            servers,
            loaded_threads,
            bytes,
        } = self.dispatch(sessions, turn, target_wave, stats).await?;
        ensure!(
            replies.len() == sessions.len(),
            "incomplete concurrent wave"
        );
        let elapsed_ms = ms(replies
            .values()
            .map(|(_, o)| o.reply.completed_at)
            .max()
            .context("empty wave")?
            .duration_since(start));
        let node_bytes = self.env.node_bytes();
        let target_end = replies.get(&1).map(|(_, r)| r.reply.completed_at);
        let mut completed = 0;
        for (session, (pid, outcome)) in replies {
            let first_text_ms = ms(outcome.reply.first_at.duration_since(start));
            let turn_complete_ms = ms(outcome.reply.completed_at.duration_since(start));
            let expected = replay::text(session, turn, plan.reply_bytes);
            if let Some(interrupted) = outcome.interrupt_at {
                ensure!(
                    session == 1 && target_wave && plan.scenario == Scenario::Cancel,
                    "unexpected interruption"
                );
                ensure!(
                    expected.starts_with(&outcome.reply.text) && expected != outcome.reply.text,
                    "interrupted text was not a partial reply"
                );
                stats.cancellation = Some(Cancellation {
                    pid,
                    wave: index,
                    first_text_ms,
                    completed_ms: turn_complete_ms,
                    interrupt_ms: ms(outcome.reply.completed_at.duration_since(interrupted)),
                });
                continue;
            }
            ensure!(
                expected == outcome.reply.text,
                "crossed or corrupt concurrent reply for session {session}, turn {turn}"
            );
            if target_wave && session != 1 {
                stats.peer_first_text_ms.push(first_text_ms);
                if target_end.is_some_and(|at| outcome.reply.completed_at < at) {
                    stats.peers_completed_before_target += 1;
                }
            }
            completed += 1;
            samples.push(Sample {
                node_bytes,
                stream: crate::workload::Stream::from(&outcome.reply),
                case_id: plan.case_id,
                repeat: self.repeat,
                strategy: self.strategy,
                session,
                workspace: self.workspace(session),
                turn,
                pid,
                server_start_ms: None,
                thread_open_ms: None,
                first_text_ms,
                turn_complete_ms,
                release_ms: 0.,
                servers,
                server_bytes: bytes,
                retained_bytes: bytes,
                loaded_threads,
                evicted_session: None,
                after_idle: false,
                blocked_ms: 0.,
                wave: Some(index),
            });
        }
        stats.waves.push(Wave {
            wave: index,
            turn,
            sessions: sessions.to_vec(),
            elapsed_ms,
            completed,
        });
        Ok(())
    }
}

pub async fn run(plan: &Plan, repeat: usize, strategy: Strategy, binary: &Path) -> Result<Trial> {
    let replay = Replay::configured(plan.replay())?;
    let mut runner = Runner {
        workers: BTreeMap::new(),
        env: TrialEnv::for_plan(&replay.base_url(), plan, binary).await?,
        binary,
        plan,
        repeat,
        strategy,
    };
    let start = Instant::now();
    runner.setup().await?;
    let mut stats = Parallel {
        setup_ms: ms(start.elapsed()),
        starts: runner.workers.len(),
        waves: Vec::new(),
        cancellation: None,
        recovery: None,
        peer_first_text_ms: Vec::new(),
        peers_completed_before_target: 0,
    };
    let mut samples = Vec::new();
    let sessions: Vec<_> = (1..=plan.sessions).collect();
    for turn in 1..=plan.turns {
        for group in sessions.chunks(plan.concurrency) {
            timeout(
                plan.timeout(),
                runner.wave(group, turn, &mut stats, &mut samples),
            )
            .await
            .with_context(|| format!("wave timed out at turn {turn}, session {}", group[0]))?
            .with_context(|| format!("concurrent turn {turn}, session {}", group[0]))?;
        }
    }
    ensure!(
        stats.cancellation.is_some() == (plan.scenario == Scenario::Cancel),
        "missing interrupt acknowledgement"
    );
    ensure!(
        stats.recovery.is_some() == (plan.scenario == Scenario::Crash),
        "missing crash recovery"
    );
    let start = Instant::now();
    if plan.driver.application() {
        timeout(plan.timeout(), runner.env.host()?.close_application())
            .await
            .context("application shutdown timed out")??;
    }
    while let Some((_, worker)) = runner.workers.pop_first() {
        timeout(plan.timeout(), worker.client.stop())
            .await
            .context("concurrent shutdown timed out")??;
    }
    let shutdown_ms = ms(start.elapsed());
    let node = runner.env.stop_host(plan).await?;
    Ok(Trial {
        node,
        fault: None,
        case_id: plan.case_id,
        repeat,
        strategy,
        replay: replay.finish()?,
        shutdown_ms,
        samples,
        idle: None,
        parallel: Some(stats),
    })
}
