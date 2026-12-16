//! Every combination is its own case. Never pool timing samples across cases.

use std::time::Duration;

use anyhow::{Result, ensure};
use serde::{Deserialize, Serialize};

use crate::policy::Strategy;

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Suite {
    #[default]
    Lifecycle,
    Idle,
    Concurrency,
}

impl Suite {
    pub fn strategies(self) -> &'static [Strategy] {
        match self {
            Self::Lifecycle => &Strategy::LIFECYCLE,
            Self::Idle => &Strategy::IDLE,
            Self::Concurrency => &Strategy::CONCURRENT,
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
}

impl Scenario {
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

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Plan {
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
}

impl Plan {
    pub fn validate(&self) -> Result<()> {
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
            "{:?} · sessions={} workspaces={} turns={} history={:?}",
            self.suite, self.sessions, self.workspaces, self.turns, self.history
        );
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
        label
    }
}
