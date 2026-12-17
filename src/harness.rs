//! Resolve native capabilities before starting a trial. In particular a
//! Claude Code stream cannot share its process with a second conversation.
use std::path::Path;
use std::time::Instant;

use anyhow::{Context, Result, bail, ensure};
use harness_bench_clients::{Failure, Fault, Outcome, Reply, ToolCall, Turn, acp, claude, codex};
use harness_bench_replay::Api;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::{
    environment::{OPEN_CODE_MODEL, PROVIDER},
    memory,
    plan::{Scenario, Suite},
    policy::Strategy,
};

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Deserialize, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Harness {
    #[default]
    Codex,
    #[serde(alias = "claude-code")]
    Claude,
    OpenCode,
    #[serde(alias = "gemini-cli")]
    Gemini,
    #[serde(alias = "agy")]
    Antigravity,
}

impl Harness {
    /// Model IDs exposed by ACP can differ from the provider's wire IDs.
    pub fn acp_settings(self) -> Option<(&'static str, Option<&'static str>)> {
        match self {
            Self::OpenCode => Some((OPEN_CODE_MODEL, None)),
            Self::Gemini => Some((self.api().model(), None)),
            Self::Antigravity => Some(("gemini-3.1-pro", Some("gemini-api-key"))),
            _ => None,
        }
    }
    pub fn measure<T: std::ops::Add<Output = T>>(
        self,
        pid: u32,
        read: fn(u32) -> Option<T>,
    ) -> Option<T> {
        let root = read(pid)?;
        if self == Self::OpenCode {
            return Some(root + read(memory::private_server(pid)?)?);
        }
        Some(root)
    }
    pub fn name(self) -> &'static str {
        match self {
            Self::Codex => "Codex",
            Self::Claude => "Claude Code",
            Self::OpenCode => "OpenCode",
            Self::Gemini => "Gemini CLI",
            Self::Antigravity => "Antigravity",
        }
    }
    pub fn binary(self) -> &'static str {
        match self {
            Self::Codex => "codex",
            Self::Claude => "claude",
            Self::OpenCode => "opencode",
            Self::Gemini => "gemini",
            Self::Antigravity => "agy",
        }
    }
    pub fn transport(self) -> &'static str {
        match self {
            Self::Codex => "app-server",
            Self::Claude => "stream-json",
            Self::OpenCode | Self::Gemini | Self::Antigravity => "acp",
        }
    }
    pub fn api(self) -> Api {
        match self {
            Self::Codex => Api::Responses,
            Self::Claude => Api::Claude,
            Self::OpenCode => Api::OpenCode,
            Self::Gemini => Api::Gemini,
            Self::Antigravity => Api::Antigravity,
        }
    }
    pub fn memory_scope(self) -> &'static str {
        match self {
            Self::OpenCode => "ACP client and private server",
            Self::Gemini => "Gemini CLI",
            Self::Antigravity => "Antigravity CLI",
            Self::Codex => "Codex app-server",
            Self::Claude => "Claude Code CLI",
        }
    }
    pub fn strategies(self, suite: Suite) -> &'static [Strategy] {
        if self != Self::Claude {
            return suite.strategies();
        }
        match suite {
            Suite::Lifecycle | Suite::Workloads => &[Strategy::PerTurn, Strategy::PerSession],
            Suite::Idle => &[Strategy::KeepAlive, Strategy::ShutdownAfterIdle],
            Suite::Concurrency => &[Strategy::PerSession],
        }
    }
    pub fn scenarios(self, suite: Suite) -> &'static [Scenario] {
        use Scenario::*;
        match (suite, self) {
            (Suite::Workloads, Self::Claude) => &[Text, Stream, LongContext, Mcp],
            (Suite::Workloads, Self::OpenCode) => &[Text, Stream, LongContext, Mcp, ProviderError],
            (Suite::Workloads, Self::Gemini | Self::Antigravity) => &[Text, Stream, LongContext],
            (Suite::Workloads, Self::Codex) => &Scenario::WORKLOADS,
            (Suite::Concurrency, Self::Claude | Self::Gemini | Self::Antigravity) => {
                &[Steady, HeadOfLine, Cancel]
            }
            (Suite::Concurrency, _) => &Scenario::CONCURRENCY,
            _ => &[Steady],
        }
    }
    pub fn slot(
        self,
        strategy: Strategy,
        session: usize,
        workspace: usize,
        pool_size: usize,
    ) -> usize {
        if self == Self::Claude && strategy != Strategy::PerTurn {
            session
        } else {
            strategy.slot(session, workspace, pool_size)
        }
    }
}

pub enum Client {
    Node(crate::node::Worker),
    Codex(codex::Client),
    Claude(claude::Client),
    Acp(acp::Client, Harness),
}

impl Client {
    pub async fn launch(
        harness: Harness,
        mut cmd: Command,
        cwd: &Path,
        session: usize,
        existing: Option<&str>,
    ) -> Result<Self> {
        Ok(match harness {
            Harness::Codex => Self::Codex(codex::Client::launch(cmd).await?),
            Harness::OpenCode | Harness::Gemini | Harness::Antigravity => {
                let (model, auth) = harness.acp_settings().context("missing ACP settings")?;
                Self::Acp(acp::Client::launch(cmd, model, auth).await?, harness)
            }
            Harness::Claude => {
                cmd.current_dir(cwd);
                // A UUID is unique within the fresh, private trial home.
                let id = format!("00000000-0000-4000-8000-{session:012x}");
                ensure!(
                    existing.is_none_or(|old| old == id),
                    "wrong Claude Code session"
                );
                Self::Claude(claude::Client::launch(cmd, &id, existing.is_some()).await?)
            }
        })
    }

    pub fn pid(&self) -> Option<u32> {
        match self {
            Self::Node(worker) => Some(worker.pid),
            Self::Codex(c) => c.pid(),
            Self::Claude(c) => c.pid(),
            Self::Acp(c, _) => c.pid(),
        }
    }
    fn measure<T: std::ops::Add<Output = T>>(&self, read: fn(u32) -> Option<T>) -> Option<T> {
        let pid = self.pid()?;
        match self {
            Self::Acp(_, harness) => harness.measure(pid, read),
            Self::Node(worker) => worker.harness.measure(pid, read),
            _ => read(pid),
        }
    }
    pub fn bytes(&self) -> Option<u64> {
        self.measure(memory::bytes)
    }
    pub fn cpu_ms(&self) -> Option<f64> {
        self.measure(memory::cpu_ms)
    }

    pub async fn open(
        &mut self,
        cwd: &Path,
        existing: Option<&str>,
        tool: Option<Value>,
    ) -> Result<String> {
        match self {
            Self::Node(worker) => worker.open(cwd, existing).await,
            Self::Codex(c) => c.open_with(cwd, PROVIDER, existing, tool).await,
            Self::Acp(c, _) => c.open(cwd, existing).await,
            Self::Claude(c) => Ok(c.session().to_owned()),
        }
    }
    pub async fn unload(&mut self, thread: &str) -> Result<()> {
        match self {
            Self::Node(worker) => worker.unload(thread).await,
            Self::Codex(c) => c.unload(thread).await,
            Self::Acp(c, _) => c.close(thread).await,
            Self::Claude(_) => bail!("Claude Code cannot unload an individual session"),
        }
    }
    pub async fn stop(self) -> Result<()> {
        match self {
            Self::Node(worker) => worker.stop().await,
            Self::Codex(c) => c.stop().await,
            Self::Claude(c) => c.stop().await,
            Self::Acp(c, _) => c.stop().await,
        }
    }
    pub async fn turn(
        &mut self,
        thread: &str,
        prompt: &str,
        tool: Option<ToolCall>,
    ) -> Result<Reply> {
        let single = || {
            [Turn {
                thread: thread.to_owned(),
                prompt: prompt.to_owned(),
                interrupt: false,
            }]
        };
        let results = match self {
            Self::Codex(c) => return c.turn_with(thread, prompt, tool).await,
            Self::Claude(c) => return Ok(c.run(thread, prompt, false, tool.as_ref()).await?.reply),
            Self::Acp(c, _) => c.batch(&single(), tool.as_ref()).await?,
            Self::Node(c) => c.batch(&single(), tool.as_ref()).await?,
        };
        Ok(results.into_iter().next().context("missing reply")?.reply)
    }
    pub async fn batch(&mut self, turns: &[Turn]) -> Result<Vec<Outcome>> {
        match self {
            Self::Node(c) => c.batch(turns, None).await,
            Self::Codex(c) => c.batch(turns).await,
            Self::Acp(c, _) => c.batch(turns, None).await,
            Self::Claude(c) => {
                let [turn] = turns else {
                    bail!("only one Claude Code turn per process")
                };
                Ok(vec![
                    c.run(&turn.thread, &turn.prompt, turn.interrupt, None)
                        .await?,
                ])
            }
        }
    }
    pub async fn crash_during_turn(
        self,
        thread: &str,
        prompt: &str,
        expected: &str,
    ) -> Result<Instant> {
        match self {
            Self::Node(_) => bail!("crash probe requires a native driver"),
            Self::Codex(c) => c.crash_during_turn(thread, prompt, expected).await,
            Self::Acp(c, _) => c.crash_during_turn(thread, prompt, expected).await,
            Self::Claude(_) => bail!("Claude Code cannot run an isolated crash probe"),
        }
    }
    pub async fn expect_failure(
        &mut self,
        thread: &str,
        prompt: &str,
        fault: Fault<'_>,
    ) -> Result<Failure> {
        match (self, fault) {
            (Self::Codex(c), f) => c.expect_failure(thread, prompt, f).await,
            (Self::Acp(c, _), Fault::Provider(marker)) => {
                c.expect_provider_error(thread, prompt, marker).await
            }
            _ => bail!("unsupported fault probe"),
        }
    }
}
