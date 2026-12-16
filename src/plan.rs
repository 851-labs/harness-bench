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
}

impl Suite {
    pub fn strategies(self) -> &'static [Strategy] {
        match self {
            Self::Lifecycle => &Strategy::LIFECYCLE,
            Self::Idle => &Strategy::IDLE,
        }
    }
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
        label
    }
}
