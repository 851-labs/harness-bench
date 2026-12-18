//! Opt-in conformance tests. Only the public SDK API is used to drive the
//! installed agents. The benchmark remains an independent implementation.
use std::{path::Path, time::Duration};

use anyhow::{Context, Result, ensure};
use harness_bench_replay::{Config, Replay, Scenario, answer, input};
use harness_kit::{
    Action, Agent, Client, Decision, Event, Prompt, Session, SessionManager, SessionRef, Status,
    ToolStatus,
};

use crate::{
    environment::{PROVIDER, TrialEnv},
    harness::Harness,
};

pub(super) fn agent(env: &TrialEnv, harness: Harness) -> Agent {
    let binary = Path::new(harness.binary());
    let cmd = env.command(binary);
    let mut agent = match harness {
        Harness::Codex => {
            let mut agent = Agent::codex().model(harness.api().model());
            agent.model_provider = Some(PROVIDER.into());
            agent
        }
        Harness::Claude => Agent::claude_code()
            .model(harness.api().model())
            .arg("--bare")
            .arg("--strict-mcp-config")
            .arg("--tools")
            .arg("")
            .arg("--system-prompt")
            .arg("Reply with benchmark text."),
        _ => {
            let (model, auth) = harness.acp_settings().unwrap();
            let mut agent = match harness {
                Harness::Gemini => Agent::gemini(),
                Harness::Antigravity => Agent::antigravity(),
                Harness::OpenCode => Agent::opencode(),
                _ => unreachable!(),
            }
            .model(model);
            agent.auth_method = auth.map(str::to_owned);
            agent
        }
    }
    .env_clear()
    .scope("replay");
    assert_eq!(agent.executable, binary);
    let mut args = cmd.as_std().get_args();
    if harness == Harness::Claude {
        assert_eq!(args.next().unwrap(), "--model");
        assert_eq!(args.next().unwrap(), harness.api().model());
    } else {
        for arg in &agent.args {
            assert_eq!(args.next(), Some(arg.as_os_str()));
        }
    }
    agent.args.extend(args.map(|v| v.to_owned()));
    for (name, value) in cmd.as_std().get_envs() {
        if let Some(value) = value {
            agent = agent.env(name, value);
        }
    }
    agent.limits.turn = Duration::from_secs(20);
    agent.limits.startup = Duration::from_secs(25);
    agent
}

async fn ask(chat: &Session, id: usize, n: usize) -> Result<SessionRef> {
    ask_sized(chat, id, n, 0, 0).await
}

async fn ask_sized(
    chat: &Session,
    id: usize,
    n: usize,
    history: usize,
    reply: usize,
) -> Result<SessionRef> {
    let mut turn = chat.prompt(input(id, n, history))?;
    let mut streamed = String::new();
    while let Some(event) = turn.next_event().await? {
        if let Event::TextDelta { text } = event.as_ref() {
            streamed.push_str(text)
        }
    }
    let result = turn
        .result()
        .await
        .with_context(|| format!("session {id}, turn {n}"))?;
    ensure!(result.status == Status::Completed);
    ensure!(
        result.text == harness_bench_replay::text(id, n, reply) && result.text == streamed,
        "wrong reply for chat {id}, turn {n} (stream {} bytes, result {} bytes)",
        streamed.len(),
        result.text.len()
    );
    let saved = result.reference.clone().context("no reference")?;
    ensure!(chat.reference().as_ref() == Some(&saved));
    Ok(saved)
}

async fn lifecycle(harness: Harness) -> Result<()> {
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 1,
        turns: 3,
        concurrency: 1,
        scenario: Scenario::Normal,
        ..Config::default()
    })?;
    let env = TrialEnv::new(&replay.base_url(), 1, harness, false)?;
    let config = agent(&env, harness);
    let client = Client::new(config.clone())?;
    let chat = client.session("chat", &env.workspaces[0])?;
    let reference = ask(&chat, 1, 1).await?;
    if let Some((model, _)) = harness.acp_settings() {
        let catalog = chat.models().context("missing advertised ACP models")?;
        ensure!(catalog.current == model);
        chat.select_model(model).await?;
    }
    ensure!(ask(&chat, 1, 2).await? == reference);
    let stored = serde_json::to_vec(&reference)?;
    client.close().await?;
    ensure!(client.stats().workers == 0);
    let client = Client::new(config)?;
    let chat = client.resume(&serde_json::from_slice(&stored)?).await?;
    ensure!(ask(&chat, 1, 3).await? == reference);
    client.close().await?;
    let empty = TrialEnv::new(&replay.base_url(), 1, harness, false)?;
    let cold = Client::new(agent(&empty, harness))?;
    let attempt = cold.resume(&reference).await;
    cold.close().await?;
    // Claude Code can close stdout before returning an initialization reply.
    ensure!(
        matches!(attempt, Err(harness_kit::Error::ResumeFailed(_)))
            || (harness == Harness::Claude
                && matches!(attempt, Err(harness_kit::Error::Transport(_)))),
        "agent accepted a missing transcript or failed for an unexpected reason"
    );
    ensure!(replay.finish()?["requests"] == 3);
    Ok(())
}

// Force an actual process restart between two requests. The replay checks
// the full first input and all output chunks on the second request.
async fn managed_eviction(harness: Harness) -> Result<()> {
    // End on a complete line. Antigravity strips trailing whitespace
    // before sending a title request, and replay checks every byte.
    const HISTORY: usize = 16 * 1024 + 6;
    const REPLY: usize = 4096;
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 1,
        turns: 2,
        concurrency: 1,
        scenario: Scenario::Normal,
        history_bytes: HISTORY,
        reply_bytes: REPLY,
        chunk_bytes: 64,
        ..Config::default()
    })?;
    let env = TrialEnv::new(&replay.base_url(), 1, harness, false)?;
    let mut config = agent(&env, harness);
    config.policy.max_idle = 0;
    config.limits.workers = 1;
    let manager = SessionManager::builder().register("test", config).build()?;
    let chat = manager.session("test", "app-key", &env.workspaces[0])?;
    let first = ask_sized(&chat, 1, 1, HISTORY, REPLY).await?;
    ensure!(manager.client("test")?.stats().idle == 0);
    let second = ask_sized(&chat, 1, 2, HISTORY, REPLY).await?;
    ensure!(first == second);
    manager.close().await?;
    ensure!(manager.client("test")?.stats().workers == 0);
    ensure!(replay.finish()?["requests"] == 2);
    Ok(())
}

async fn cancel_one(harness: Harness) -> Result<()> {
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 2,
        turns: 2,
        concurrency: 2,
        scenario: Scenario::Cancel,
        first_token_ms: 40,
        chunk_bytes: 8,
        ..Config::default()
    })?;
    let env = TrialEnv::new(&replay.base_url(), 2, harness, false)?;
    let client = Client::new(agent(&env, harness))?;
    let chat = client.session("target", &env.workspaces[0])?;
    let peer = client.session("peer", &env.workspaces[1])?;
    let (one, two) = tokio::try_join!(ask(&chat, 1, 1), ask(&peer, 2, 1))?;
    ensure!(one.id != two.id);
    let mut turn = chat.prompt(input(1, 2, 0))?;
    while let Some(event) = turn.next_event().await? {
        if matches!(event.as_ref(), Event::TextDelta { .. }) {
            break;
        }
    }
    let Some(subscriber) = chat.active_turn() else {
        anyhow::bail!(
            "agent did not stream a partial reply: {:?}",
            turn.result().await
        )
    };
    ensure!(subscriber.id() == turn.id());
    drop(turn);
    // The first request is held open. A blocked worker cannot fake overlap.
    ensure!(ask(&peer, 2, 2).await? == two);
    subscriber.cancel();
    let result = subscriber.result().await?;
    ensure!(
        result.status == Status::Cancelled
            && !result.text.is_empty()
            && answer(1, 2).starts_with(&result.text)
    );
    client.close().await?;
    let receipt = replay.finish()?;
    ensure!(receipt["max_connections"] == 2 && receipt["requests"] == 4);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the installed Codex CLI"]
async fn dynamic_tool() -> Result<()> {
    use harness_bench_replay::tool;
    let harness = Harness::Codex;
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 1,
        turns: 1,
        concurrency: 1,
        scenario: Scenario::Tool,
        ..Config::default()
    })?;
    let env = TrialEnv::new(&replay.base_url(), 1, harness, false)?;
    let mut config = agent(&env, harness);
    config
        .dynamic_tools
        .push(crate::workload::registration(crate::plan::Scenario::Tool).unwrap());
    let client = Client::new(config)?;
    let chat = client.start(&env.workspaces[0]).await?;
    let prompt = Prompt::new(input(1, 1, 0)).on_request(|request| async move {
        if request.action == Action::DynamicTool
            && request.details["tool"] == tool::NAME
            && let Some(text) = tool::execute(&request.details["arguments"])
        {
            return Decision::ToolResult {
                success: true,
                text,
            };
        }
        Decision::Deny
    });
    let mut turn = chat.prompt(prompt)?;
    let mut calls = vec![];
    while let Some(event) = turn.next_event().await? {
        match event.as_ref() {
            Event::ToolStarted { id, name, input } => {
                ensure!(name == tool::NAME && *input == tool::arguments(1, 1));
                calls.push(id.clone())
            }
            Event::ToolFinished { id, status, output } => {
                ensure!(*status == ToolStatus::Success && output[0]["text"] == tool::result(1, 1));
                calls.push(id.clone())
            }
            _ => {}
        }
    }
    ensure!(turn.result().await?.text == answer(1, 1));
    ensure!(calls == vec![tool::call_id(1, 1); 2]);
    client.close().await?;
    ensure!(replay.finish()?["tool_calls"] == 1);
    Ok(())
}

macro_rules! agents {
    ($($test:ident => $agent:ident),+ $(,)?) => {$(
        mod $test {
            use super::*;
            #[tokio::test]
            #[ignore = "requires the installed CLI on PATH"]
            async fn resume() -> Result<()> {
                lifecycle(Harness::$agent).await
            }
            #[tokio::test]
            #[ignore = "requires the installed CLI on PATH"]
            async fn evict_and_resume_long_context() -> Result<()> {
                managed_eviction(Harness::$agent).await
            }
            #[tokio::test]
            #[ignore = "requires the installed CLI on PATH"]
            async fn concurrent_cancel() -> Result<()> {
                cancel_one(Harness::$agent).await
            }
            #[tokio::test]
            #[ignore = "requires the installed CLI and a built harness-bench binary"]
            async fn mcp() -> Result<()> {
                echo(Harness::$agent).await
            }
        }
    )+}
}

agents!(
    codex => Codex,
    claude => Claude,
    opencode => OpenCode,
    gemini => Gemini,
    antigravity => Antigravity,
);

// A shared worker must keep the second conversation live when the first
// unloads. Reclaim the same native ID immediately, with no grace-period sleep.
async fn shared_rebind(harness: Harness) -> Result<()> {
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 2,
        turns: 5,
        concurrency: 2,
        scenario: Scenario::Normal,
        first_token_ms: 20,
        ..Config::default()
    })?;
    let env = TrialEnv::new(&replay.base_url(), 2, harness, false)?;
    if harness == Harness::Codex {
        // Check the SDK's unload policy independently of the benchmark's
        // fast local setting. This is the generated, isolated trial home.
        let path = env.workspaces[0]
            .parent()
            .unwrap()
            .join(".codex/config.toml");
        let settings = std::fs::read_to_string(&path)?;
        std::fs::write(
            path,
            settings.replace(
                "thread_unload_delay_secs = 0",
                "thread_unload_delay_secs = 60",
            ),
        )?;
    }
    let mut config = agent(&env, harness);
    config.policy.placement = harness_kit::Placement::Shared;
    config.limits.workers = 1;
    let client = Client::new(config)?;
    let a = client.session("a", &env.workspaces[0])?;
    let b = client.session("b", &env.workspaces[1])?;
    let saved = tokio::try_join!(ask(&a, 1, 1), ask(&b, 2, 1))?;
    ensure!(saved.0.id != saved.1.id);
    let pids = client.worker_pids();
    ensure!(pids.len() == 1);
    for n in 2..=5 {
        let victim = if n % 2 == 0 { &a } else { &b };
        victim.release().await?;
        ensure!(client.stats().idle == 1);
        let current = tokio::try_join!(ask(&a, 1, n), ask(&b, 2, n))?;
        ensure!(current == saved);
        ensure!(pids == client.worker_pids());
    }
    client.close().await?;
    let receipt = replay.finish()?;
    ensure!(receipt["requests"] == 10);
    Ok(())
}

#[tokio::test]
#[ignore = "requires the installed Codex CLI"]
async fn shared_rebind_codex() -> Result<()> {
    shared_rebind(Harness::Codex).await
}

#[tokio::test]
#[ignore = "requires the installed OpenCode CLI"]
async fn shared_rebind_opencode() -> Result<()> {
    shared_rebind(Harness::OpenCode).await
}

#[tokio::test]
#[ignore = "requires the installed Gemini CLI"]
async fn shared_rebind_gemini() -> Result<()> {
    shared_rebind(Harness::Gemini).await
}

#[tokio::test]
#[ignore = "requires the installed Antigravity CLI"]
async fn shared_rebind_antigravity() -> Result<()> {
    shared_rebind(Harness::Antigravity).await
}

// A disposable probe takes down the process that also owns a saved chat.
// The probe must fail exactly once and the other chat must recover its history.
#[cfg(any(target_os = "macos", target_os = "linux"))]
#[tokio::test]
#[ignore = "requires the installed Codex and OpenCode CLIs"]
async fn shared_worker_crash() -> Result<()> {
    use harness_kit::{Error, Placement};
    for harness in [Harness::Codex, Harness::OpenCode] {
        let replay = Replay::configured(Config {
            api: harness.api(),
            sessions: 1,
            turns: 2,
            concurrency: 1,
            scenario: Scenario::Crash,
            ..Config::default()
        })?;
        let env = TrialEnv::new(&replay.base_url(), 1, harness, false)?;
        let mut config = agent(&env, harness);
        config.policy.placement = Placement::Shared;
        let client = Client::new(config)?;
        let chat = client.session("preserved", &env.workspaces[0])?;
        let reference = ask(&chat, 1, 1).await?;
        let probe = client.session("probe", &env.workspaces[0])?;
        let mut turn = probe.prompt(harness_bench_replay::PROBE)?;
        loop {
            let event = turn.next_event().await?.context("missing probe output")?;
            if matches!(event.as_ref(), Event::TextDelta { .. }) {
                break;
            }
        }
        let pids = client.worker_pids();
        ensure!(pids.len() == 1);
        let pid = i32::try_from(pids[0])?;
        ensure!(pid > 1);
        // SAFETY: this test owns one worker blocked in the isolated replay stream.
        // No await between identifying and signalling that child on this runtime.
        ensure!(unsafe { libc::kill(pid, libc::SIGKILL) } == 0);
        let failure = tokio::time::timeout(Duration::from_secs(4), turn.result()).await?;
        ensure!(
            matches!(failure, Err(Error::Transport(_))),
            "unexpected crash outcome for {harness:?}: {failure:?}"
        );
        ensure!(ask(&chat, 1, 2).await? == reference);
        client.close().await?;
        let receipt = replay.finish()?;
        ensure!(receipt["probes"] == 1 && receipt["requests"] == 3);
    }
    Ok(())
}

async fn echo(harness: Harness) -> Result<()> {
    use serde_json::json;
    let replay = Replay::configured(Config {
        api: harness.api(),
        sessions: 1,
        turns: 1,
        concurrency: 1,
        scenario: Scenario::Mcp,
        ..Config::default()
    })?;
    let binary = std::env::var_os("HARNESS_BENCH_BIN")
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| Path::new(env!("CARGO_MANIFEST_DIR")).join("target/debug/harness-bench"))
        .canonicalize()
        .context("build the MCP fixture with cargo build --locked --bin harness-bench")?;
    let env = TrialEnv::with_fixture(&replay.base_url(), 1, harness, Some(binary.clone()))?;
    let mut config = agent(&env, harness);
    let args = [crate::mock_mcp::ARG];
    match harness {
        Harness::Gemini => {
            config
                .mcp_servers
                .push(json!({"name":"bench","command":binary,"args":args,"env":[]}));
        }
        Harness::Antigravity => {
            let root = env.workspaces[0].parent().unwrap().join(".gemini/config");
            config
                .args
                .push(format!("--gemini_dir={}", root.parent().unwrap().display()).into());
            std::fs::create_dir_all(&root)?;
            std::fs::write(
                root.join("mcp_config.json"),
                json!({"mcpServers":{"bench":{"command":binary,"args":args}}}).to_string(),
            )?;
        }
        _ => {}
    }
    let client = Client::new(config)?;
    let chat = client.start(&env.workspaces[0]).await?;
    // Antigravity discovers its home-configured MCP servers asynchronously
    // after session/new. The readiness event is not exposed on this ACP stream.
    if harness == Harness::Antigravity {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }
    let mut turn = chat.prompt(Prompt::new(input(1, 1, 0)).on_request(
        move |request| async move {
            // This fixture is the only permitted tool, and only for one invocation.
            let call = &request.details["toolCall"];
            let gemini = &call["_meta"]["gemini-cli"]["mcp"];
            let permitted = match harness {
                Harness::Gemini => {
                    gemini["server_name"] == "bench" && gemini["tool_name"] == "bench_echo"
                }
                Harness::Antigravity => {
                    call["name"] == "call_mcp_tool"
                        && call["rawInput"]
                            == json!({
                                "ServerName": "bench", "ToolName": "bench_echo",
                                "Arguments": {"session": 1, "turn": 1}
                            })
                }
                _ => false,
            };
            if permitted {
                Decision::AllowOnce
            } else {
                Decision::Deny
            }
        },
    ))?;
    let mut calls = vec![];
    while let Some(event) = turn.next_event().await? {
        match event.as_ref() {
            Event::ToolStarted { id, .. } => calls.push(id.clone()),
            Event::ToolFinished { id, status, output } => {
                ensure!(
                    *status == ToolStatus::Success
                        && output
                            .to_string()
                            .contains(&harness_bench_replay::tool::result(1, 1)),
                    "unexpected echo result {event:?}"
                );
                calls.push(id.clone())
            }
            _ => {}
        }
    }
    let result = turn.result().await;
    client.close().await?;
    let result = result?;
    ensure!(result.text == answer(1, 1), "unexpected result {result:?}");
    ensure!(
        calls.len() == 2 && calls[0] == calls[1],
        "unexpected tools {calls:?}"
    );
    let receipt = replay.finish()?;
    ensure!(receipt["tool_calls"] == 1 && receipt["requests"] == 2);
    Ok(())
}
