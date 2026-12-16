use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Result, ensure};
use clap::{Args, Parser, Subcommand, ValueEnum};
use serde::Serialize;

use crate::policy::Strategy;

#[derive(Debug, Parser)]
#[command(name = "harness-bench", version, about)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Action,
}

#[derive(Debug, Subcommand)]
pub enum Action {
    /// Run serialized Codex lifecycle trials against local scripted responses.
    Run(Run),
    /// Print the comparison from a completed result directory.
    Report { directory: PathBuf },
}

#[derive(Debug, Args)]
pub struct Run {
    /// Number of independent conversations.
    #[arg(long, default_value = "4")]
    pub sessions: NonZeroU16,

    /// Number of round-robin working directories [default: min(2, sessions)].
    #[arg(long)]
    pub workspaces: Option<NonZeroU16>,

    /// Prompts per conversation, including the first.
    #[arg(long, default_value = "3")]
    pub turns: NonZeroU16,

    /// Complete trials per strategy. The starting strategy rotates each repetition.
    #[arg(long, default_value = "5")]
    pub repeats: NonZeroU16,

    /// Comma-separated list of policies [default: all five].
    #[arg(long, value_enum, value_delimiter = ',')]
    pub strategy: Vec<Strategy>,

    /// Timeout for a single turn including setup and release, or final shutdown.
    #[arg(long, default_value = "30")]
    pub timeout_secs: NonZeroU16,

    /// New output directory [default: results/<timestamp>-<pid>].
    #[arg(long, visible_alias = "out")]
    pub output: Option<PathBuf>,

    /// Codex CLI executable.
    #[arg(long, default_value = "codex")]
    pub codex: PathBuf,

    /// Bun executable for the embedded ADEMark replay source.
    #[arg(long, default_value = "bun")]
    pub bun: PathBuf,
}

#[derive(Debug, Serialize)]
pub struct Plan {
    pub sessions: usize,
    pub workspaces: usize,
    pub turns: usize,
    pub repeats: usize,
    pub strategies: Vec<Strategy>,
    pub timeout_secs: u16,
}

impl Plan {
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
}

impl Run {
    pub fn plan(&self) -> Result<Plan> {
        let sessions = usize::from(self.sessions.get());
        let workspaces = self
            .workspaces
            .map_or(sessions.min(2), |n| usize::from(n.get()));
        ensure!(
            workspaces <= sessions,
            "--workspaces cannot exceed --sessions"
        );
        let strategies = if self.strategy.is_empty() {
            Strategy::value_variants().to_vec()
        } else {
            self.strategy.clone()
        };
        for (i, strategy) in strategies.iter().enumerate() {
            ensure!(
                !strategies[..i].contains(strategy),
                "duplicate strategy {}",
                strategy.name()
            );
        }
        Ok(Plan {
            sessions,
            workspaces,
            turns: self.turns.get().into(),
            repeats: self.repeats.get().into(),
            strategies,
            timeout_secs: self.timeout_secs.get(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn defaults_and_rotation() {
        let Action::Run(run) = Cli::parse_from(["harness-bench", "run", "--sessions", "1"]).command
        else {
            unreachable!()
        };
        let plan = run.plan().unwrap();
        assert_eq!(plan.workspaces, 1);
        assert_eq!(plan.strategies.len(), 5);
        let mut expected = plan.strategies.clone();
        expected.rotate_left(1);
        assert_eq!(plan.order(2).collect::<Vec<_>>(), expected);
        assert_eq!(plan.order(6).collect::<Vec<_>>(), plan.strategies);
    }

    #[test]
    fn rejects_invalid_workloads() {
        assert!(Cli::try_parse_from(["harness-bench", "run", "--turns", "0"]).is_err());
        for args in [["--strategy", "shared,shared"], ["--workspaces", "5"]] {
            let Action::Run(run) =
                Cli::parse_from(["harness-bench", "run", args[0], args[1]]).command
            else {
                unreachable!()
            };
            assert!(run.plan().is_err());
        }
    }
}
