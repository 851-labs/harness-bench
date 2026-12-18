//! Paired release-mode benchmark for the two public session managers. Keeping
//! this opt-in lets the regular CLI retain an independent Rust control client.
use std::{
    fs::File,
    io::Write,
    path::Path,
    time::{Duration, Instant},
};

use anyhow::{Context, Result, ensure};
use harness_bench_clients::Turn;
use harness_bench_replay::{self as replay, Replay};
use harness_kit::{ApprovalPolicy, Event, Placement, SessionManager, SessionRef, Status};
use serde::Serialize;
use serde_json::json;
use tokio::{task::JoinSet, time::timeout};

use crate::{
    cli::{self, Action},
    environment::{self, TrialEnv},
    harness::Harness,
    memory, node,
    plan::Plan,
    policy::Strategy,
    sdk_replay,
    trial::ms,
};

#[derive(Clone, Copy, Debug, Serialize)]
#[serde(rename_all = "lowercase")]
enum Sdk {
    Rust,
    Typescript,
}

#[derive(Serialize)]
struct Sample {
    session: usize,
    first_ms: f64,
    complete_ms: f64,
}

#[derive(Serialize)]
struct Wave {
    turn: usize,
    elapsed_ms: f64,
    samples: Vec<Sample>,
}

#[derive(Serialize)]
struct Trial {
    sdk: Sdk,
    node: Option<node::Versions>,
    workers: usize,
    cli_bytes: Option<u64>,
    waves: Vec<Wave>,
    replay: serde_json::Value,
}

fn plan(harness: Harness, parallel: bool) -> Result<Plan> {
    let strategy = if harness == Harness::Claude {
        "per-session"
    } else {
        "shared"
    };
    let mut args = vec![
        "--harness",
        harness.binary(),
        "--driver",
        "typescript-manager",
        "--strategy",
        strategy,
        "--sessions",
        "4",
        "--workspaces",
        "2",
        "--turns",
        "6",
        "--repeats",
        "1",
    ];
    if parallel {
        args.extend([
            "--suite",
            "concurrency",
            "--scenario",
            "steady",
            "--concurrency",
            "4",
            "--first-token-ms",
            "50",
        ]);
    } else {
        args.extend(["--lru-size", "4"]);
    }
    let Action::Run(mut run) =
        cli::parse_run(&args.into_iter().map(Into::into).collect::<Vec<_>>())?
    else {
        anyhow::bail!("expected a run plan")
    };
    ensure!(run.plans.len() == 1);
    Ok(run.plans.remove(0))
}

async fn rust_turn(
    manager: SessionManager,
    cwd: std::path::PathBuf,
    id: usize,
    prompt: String,
) -> Result<(Sample, SessionRef, String)> {
    let start = Instant::now();
    let session = manager.session("replay", id.to_string(), cwd)?;
    let mut turn = session.prompt(prompt)?;
    let mut first = None;
    let mut text = String::new();
    while let Some(event) = turn.next_event().await? {
        if let Event::TextDelta { text: delta } = event.as_ref()
            && !delta.is_empty()
        {
            first.get_or_insert_with(|| ms(start.elapsed()));
            text.push_str(delta);
        }
    }
    let result = turn.result().await?;
    ensure!(
        result.status == Status::Completed && result.text == text,
        "incorrect Rust stream"
    );
    let reference = session.reference().context("missing session reference")?;
    ensure!(result.reference.as_ref() == Some(&reference));
    let complete_ms = ms(start.elapsed());
    Ok((
        Sample {
            session: id,
            first_ms: first.context("no text")?,
            complete_ms,
        },
        reference,
        text,
    ))
}

async fn run(plan: &Plan, sdk: Sdk) -> Result<Trial> {
    let harness = plan.harness;
    let strategy = plan.strategies[0];
    let replay = Replay::configured(plan.replay())?;
    let mut env = match sdk {
        Sdk::Rust => TrialEnv::new(&replay.base_url(), plan.workspaces, harness, false)?,
        Sdk::Typescript => {
            TrialEnv::for_plan(&replay.base_url(), plan, Path::new(harness.binary())).await?
        }
    };
    let manager = match sdk {
        Sdk::Rust => {
            let mut config = sdk_replay::agent(&env, harness);
            if harness == Harness::Codex {
                config.approval_policy = ApprovalPolicy::Never;
            }
            config.policy.placement = match strategy {
                Strategy::Shared => Placement::Shared,
                Strategy::PerSession => Placement::PerSession,
                _ => anyhow::bail!("unsupported worker placement"),
            };
            config.policy.max_idle = plan.lru_size;
            Some(
                SessionManager::builder()
                    .register("replay", config)
                    .build()?,
            )
        }
        Sdk::Typescript => {
            env.host()?
                .configure_application(strategy, plan, true)
                .await?;
            None
        }
    };
    let mut waves = Vec::new();
    let mut pids = Vec::new();
    let mut refs = vec![None; plan.sessions];
    let sessions = (1..=plan.sessions).collect::<Vec<_>>();
    for turn in 1..=plan.turns {
        for ids in sessions.chunks(plan.concurrency) {
            let cwds = ids
                .iter()
                .map(|id| env.workspaces[(id - 1) % plan.workspaces].as_path())
                .collect::<Vec<_>>();
            let inputs = ids
                .iter()
                .map(|&id| Turn {
                    thread: id.to_string(),
                    prompt: replay::input(id, turn, plan.history.bytes()),
                    interrupt: false,
                })
                .collect::<Vec<_>>();
            let mut samples = Vec::new();
            // Both clocks start inside the application, before looking up the
            // chat. Exclude starting Node and the benchmark's request/response IPC.
            let (elapsed_ms, mut live, loaded) = if let Some(manager) = &manager {
                let mut tasks = JoinSet::new();
                let start = Instant::now();
                for ((&id, cwd), input) in ids.iter().zip(cwds).zip(inputs) {
                    tasks.spawn(rust_turn(manager.clone(), cwd.to_owned(), id, input.prompt));
                }
                let mut replies = Vec::new();
                while let Some(result) = tasks.join_next().await {
                    replies.push(result??);
                }
                let elapsed = ms(start.elapsed());
                for (sample, reference, text) in replies {
                    let id = sample.session;
                    ensure!(
                        text == replay::text(id, turn, plan.reply_bytes),
                        "incorrect Rust reply"
                    );
                    ensure!(
                        refs[id - 1].get_or_insert_with(|| reference.clone()) == &reference,
                        "changed native thread"
                    );
                    samples.push(sample);
                }
                let client = manager.client("replay")?;
                (elapsed, client.worker_pids(), client.stats().idle)
            } else {
                let (outcomes, placement) =
                    env.host()?.application_turns(&cwds, &inputs, None).await?;
                for (&id, outcome) in ids.iter().zip(outcomes) {
                    ensure!(
                        outcome.reply.text == replay::text(id, turn, plan.reply_bytes),
                        "incorrect TypeScript reply"
                    );
                    let (first_ms, complete_ms) = outcome
                        .reply
                        .adapter_ms
                        .context("missing host timestamps")?;
                    samples.push(Sample {
                        session: id,
                        first_ms,
                        complete_ms,
                    });
                }
                (placement.wave_ms, placement.retained, placement.loaded)
            };
            let expected = if turn == 1 {
                *ids.last().unwrap()
            } else {
                plan.sessions
            };
            live.sort_unstable();
            ensure!(
                loaded == expected
                    && live.len()
                        == if strategy == Strategy::Shared {
                            1
                        } else {
                            expected
                        },
                "unexpected placement"
            );
            ensure!(
                pids.iter().all(|pid| live.contains(pid)),
                "worker replaced during trial"
            );
            pids = live;
            ensure!(samples.len() == ids.len() && elapsed_ms > 0.);
            samples.sort_by_key(|s| s.session);
            waves.push(Wave {
                turn,
                elapsed_ms,
                samples,
            });
        }
    }
    let cli_bytes = pids
        .iter()
        .map(|&pid| harness.measure(pid, memory::bytes))
        .sum();
    if let Some(manager) = manager {
        manager.close().await?;
        ensure!(manager.client("replay")?.stats().workers == 0);
    } else {
        env.host()?.close_application().await?;
    }
    let node = env.stop_host(plan).await?.map(|stats| stats.versions);
    let receipt = replay.finish()?;
    ensure!(receipt["requests"] == plan.sessions * plan.turns);
    Ok(Trial {
        sdk,
        node,
        workers: pids.len(),
        cli_bytes,
        waves,
        replay: receipt,
    })
}

#[tokio::test]
#[ignore = "requires release build, compiled TypeScript host and five installed agent CLIs"]
async fn compare_managers() -> Result<()> {
    let Some(path) = std::env::var_os("HARNESS_SDK_TRIALS") else {
        eprintln!("Use bun run bench:sdk to run the paired SDK benchmark.");
        return Ok(());
    };
    ensure!(!cfg!(debug_assertions), "use --release for timings");
    let pairs: usize = std::env::var("HARNESS_SDK_PAIRS")?.parse()?;
    ensure!(pairs >= 2 && pairs.is_multiple_of(2));
    let mut output = File::create_new(path)?;
    for harness in [
        Harness::Codex,
        Harness::Claude,
        Harness::OpenCode,
        Harness::Gemini,
        Harness::Antigravity,
    ] {
        let version = environment::version(harness, Path::new(harness.binary())).await?;
        for parallel in [false, true] {
            let plan = plan(harness, parallel)?;
            let case = if parallel { "parallel" } else { "serial" };
            for pair in 0..=pairs {
                let mut order = [Sdk::Rust, Sdk::Typescript];
                if pair % 2 == 0 {
                    order.reverse()
                }
                eprintln!("{} {case} {pair}/{pairs} {order:?}", harness.name());
                let mut trials = Vec::new();
                for sdk in order {
                    let trial = timeout(Duration::from_secs(90), run(&plan, sdk))
                        .await
                        .context("SDK trial timed out")?
                        .with_context(|| format!("{} {case} {pair} {sdk:?}", harness.name()))?;
                    trials.push(trial);
                }
                let record = json!({
                    "agent": harness, "cli_version": version, "case": case, "pair": pair,
                    "strategy": plan.strategies[0], "sessions": plan.sessions, "workspaces": plan.workspaces,
                    "turns": plan.turns, "first_token_ms": plan.first_token_ms, "concurrency": plan.concurrency,
                    "memory_kind": memory::KIND, "trials": trials,
                });
                writeln!(output, "{record}")?;
            }
        }
    }
    Ok(())
}
