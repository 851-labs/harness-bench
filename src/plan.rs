//! Every combination is its own case. Never pool timing samples across cases.

use std::time::Duration;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::harness::Harness;
use crate::policy::Strategy;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Driver {
    #[default]
    Rust,
    Typescript,
    TypescriptCli,
    TypescriptPrimitives,
    TypescriptManager,
}

impl Driver {
    pub fn name(self) -> &'static str {
        match self {
            Self::Rust => "rust",
            Self::Typescript => "typescript",
            Self::TypescriptCli => "typescript-cli",
            Self::TypescriptPrimitives => "typescript-primitives",
            Self::TypescriptManager => "typescript-manager",
        }
    }

    pub fn is_rust(&self) -> bool {
        *self == Self::Rust
    }

    pub fn application(self) -> bool {
        matches!(self, Self::TypescriptPrimitives | Self::TypescriptManager)
    }

    pub fn strategies(self, harness: Harness, suite: Suite) -> &'static [Strategy] {
        if !self.application() || suite == Suite::Concurrency {
            return harness.strategies(suite);
        }
        use Strategy::*;
        match harness {
            Harness::Codex | Harness::OpenCode | Harness::Gemini | Harness::Antigravity => {
                &[Shared, PerWorkspace, PerSession, PerTurn]
            }
            Harness::Claude => &[PerSession, PerTurn],
        }
    }

    pub fn scenarios(self, harness: Harness, suite: Suite) -> &'static [Scenario] {
        use Scenario::*;
        match (self, suite) {
            (Self::Rust, _) => harness.scenarios(suite),
            (_, Suite::Concurrency) => &[Steady, HeadOfLine, Cancel],
            (_, Suite::Workloads) if matches!(harness, Harness::Gemini | Harness::Antigravity) => {
                harness.scenarios(suite)
            }
            (_, Suite::Workloads) => &[Text, Stream, LongContext, Mcp],
            _ => &[Steady],
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suite {
    #[default]
    Lifecycle,
    Idle,
    Concurrency,
    #[serde(alias = "workload")]
    Workloads,
}

impl Suite {
    pub fn strategies(self) -> &'static [Strategy] {
        match self {
            Self::Lifecycle => &Strategy::LIFECYCLE,
            Self::Idle => &Strategy::IDLE,
            Self::Concurrency => &Strategy::CONCURRENT,
            Self::Workloads => &Strategy::LIFECYCLE,
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Scenario {
    #[default]
    Steady,
    HeadOfLine,
    Cancel,
    Crash,
    Text,
    Stream,
    LongContext,
    Tool,
    Mcp,
    ProviderError,
    Disconnect,
}

impl Scenario {
    pub const WORKLOADS: [Self; 7] = [
        Self::Text,
        Self::Stream,
        Self::LongContext,
        Self::Tool,
        Self::Mcp,
        Self::ProviderError,
        Self::Disconnect,
    ];
    pub fn fault(self) -> bool {
        matches!(self, Self::ProviderError | Self::Disconnect)
    }
    pub const CONCURRENCY: [Self; 4] = [Self::Steady, Self::HeadOfLine, Self::Cancel, Self::Crash];
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum History {
    #[default]
    Short,
    Medium,
    Long,
}

impl History {
    pub fn bytes(self) -> usize {
        match self {
            Self::Short => 0,
            Self::Medium => 16 * 1024,
            Self::Long => 128 * 1024,
        }
    }
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Plan {
    #[serde(default, skip_serializing_if = "Driver::is_rust")]
    pub driver: Driver,
    #[serde(default)]
    pub harness: Harness,
    pub case_id: usize,
    pub suite: Suite,
    pub sessions: usize,
    pub workspaces: usize,
    pub turns: usize,
    pub repeats: usize,
    pub strategies: Vec<Strategy>,
    pub timeout_secs: u16,
    pub history: History,
    pub idle_ms: u64,
    pub idle_after_ms: u64,
    pub sample_ms: u64,
    pub pool_size: usize,
    pub lru_size: usize,
    #[serde(default)]
    pub scenario: Scenario,
    #[serde(default)]
    pub concurrency: usize,
    #[serde(default)]
    pub first_token_ms: u64,
    #[serde(default)]
    pub straggler_ms: u64,
    #[serde(default)]
    pub chunk_ms: u64,
    #[serde(default)]
    pub chunk_bytes: usize,
    #[serde(default)]
    pub reply_bytes: usize,
}

impl Plan {
    pub fn replay(&self) -> harness_bench_replay::Config {
        use harness_bench_replay::{Config, Scenario as Replay};
        let scenario = match self.scenario {
            Scenario::Steady | Scenario::Text | Scenario::Stream | Scenario::LongContext => {
                Replay::Normal
            }
            Scenario::HeadOfLine => Replay::Straggler(self.straggler_ms),
            Scenario::Cancel => Replay::Cancel,
            Scenario::Crash => Replay::Crash,
            Scenario::Tool => Replay::Tool,
            Scenario::Mcp => Replay::Mcp,
            Scenario::ProviderError => Replay::ProviderError,
            Scenario::Disconnect => Replay::Disconnect,
        };
        Config {
            api: self.harness.api(),
            sessions: self.sessions,
            turns: self.turns,
            concurrency: self.concurrency,
            history_bytes: self.history.bytes(),
            first_token_ms: self.first_token_ms,
            chunk_ms: self.chunk_ms,
            chunk_bytes: self.chunk_bytes,
            reply_bytes: self.reply_bytes,
            scenario,
        }
    }

    pub fn validate(&self) -> Result<()> {
        ensure!(
            self.driver != Driver::TypescriptCli || self.harness == Harness::Claude,
            "--driver typescript-cli requires --harness claude"
        );
        ensure!(
            !self.driver.application() || self.suite != Suite::Idle,
            "the {} driver supports lifecycle, concurrency and workloads",
            self.driver.name()
        );
        ensure!(
            self.driver
                .scenarios(self.harness, self.suite)
                .contains(&self.scenario),
            "{:?} is not supported by the {} driver for {} in {:?}",
            self.scenario,
            self.driver.name(),
            self.harness.name(),
            self.suite
        );
        ensure!(!self.strategies.is_empty(), "each plan requires a strategy");
        for strategy in &self.strategies {
            ensure!(
                self.driver
                    .strategies(self.harness, self.suite)
                    .contains(strategy),
                "{} is not supported for {} in {:?} with the {} driver. Check --dry-run for available strategies",
                strategy.name(),
                self.harness.name(),
                self.suite,
                self.driver.name()
            );
        }
        ensure!(
            self.reply_bytes == 0 || self.reply_bytes >= 48,
            "--reply-bytes must be at least 48"
        );
        if self.scenario == Scenario::Cancel {
            ensure!(
                self.chunk_bytes
                    < harness_bench_replay::text(1, self.turns, self.reply_bytes).len(),
                "cancel needs more than one text chunk"
            );
        }
        ensure!(
            self.workspaces <= self.sessions,
            "--workspaces cannot exceed --sessions"
        );
        if self.suite == Suite::Idle {
            ensure!(
                self.turns >= 2,
                "idle requires at least two turns per session"
            );
        }
        if self.suite == Suite::Concurrency {
            if self.driver.application() {
                ensure!(
                    self.lru_size >= self.sessions,
                    "application concurrency requires capacity for all sessions"
                );
                ensure!(
                    self.scenario != Scenario::Cancel || self.turns >= 2,
                    "application driver cancellation requires one completed turn per session"
                );
            }
            ensure!(
                self.scenario != Scenario::Cancel || self.turns > 1 || self.sessions > 1,
                "cancellation requires another turn or session to measure"
            );
            ensure!(
                Scenario::CONCURRENCY.contains(&self.scenario),
                "invalid concurrency scenario"
            );
            ensure!(
                self.concurrency <= self.sessions,
                "--concurrency cannot exceed --sessions"
            );
            if self.scenario == Scenario::Crash {
                ensure!(
                    self.turns >= 2,
                    "crash requires a completed turn before recovery"
                );
            }
            if self.scenario == Scenario::HeadOfLine {
                ensure!(
                    self.concurrency >= 2 && self.straggler_ms > 0,
                    "head-of-line needs at least two concurrent turns and a positive --straggler-ms"
                );
            }
        }
        Ok(())
    }

    pub fn timeout(&self) -> Duration {
        Duration::from_secs(self.timeout_secs.into())
    }

    pub fn order(&self, repeat: usize) -> impl Iterator<Item = Strategy> + '_ {
        let offset = (repeat - 1) % self.strategies.len();
        self.strategies[offset..]
            .iter()
            .chain(&self.strategies[..offset])
            .copied()
    }

    pub fn trials(&self) -> usize {
        self.repeats * self.strategies.len()
    }

    pub fn label(&self) -> String {
        let mut label = format!(
            "{} · {:?} · sessions={} workspaces={} turns={} history={:?}",
            self.harness.name(),
            self.suite,
            self.sessions,
            self.workspaces,
            self.turns,
            self.history
        );
        if !self.driver.is_rust() {
            label.push_str(&format!(" driver={}", self.driver.name()));
        }
        if self.driver.application() {
            label.push_str(&format!(" max-idle-sessions={}", self.lru_size));
        }
        if self.suite == Suite::Idle {
            label.push_str(&format!(
                " gap={}ms threshold={}ms pool={} lru={}",
                self.idle_ms, self.idle_after_ms, self.pool_size, self.lru_size
            ));
        }
        if self.suite == Suite::Concurrency {
            label.push_str(&format!(
                " {:?} width={} pool={} delay={}ms",
                self.scenario, self.concurrency, self.pool_size, self.first_token_ms
            ));
        }
        if self.suite == Suite::Workloads {
            label.push_str(&format!(
                " {:?} delay={}ms chunk-gap={}ms",
                self.scenario, self.first_token_ms, self.chunk_ms
            ));
        }
        label
    }
}
