use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroU16;
use std::path::PathBuf;
use std::time::Duration;

use anyhow::{Context, Result, bail, ensure};
use serde::Serialize;

use crate::policy::Strategy;

const VERSION: &str = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"));
const HELP: &str = r#"Compare Codex process lifetimes using deterministic local replies.

  harness-bench run [OPTIONS]       Run lifecycle trials
  harness-bench report <DIRECTORY>  Print a saved comparison
  harness-bench help [COMMAND]      Show usage
  harness-bench --version           Print version"#;

const REPORT_HELP: &str =
    "Print a saved comparison from a completed run.\n\n  harness-bench report <DIRECTORY>";
const RUN_HELP: &str = r#"Run serialized Codex lifecycle trials against local scripted responses.

  harness-bench run [OPTIONS]

  --sessions N        Independent conversations (default 4)
  --workspaces N      Working directories in rotation (default min(2, sessions))
  --turns N           Prompts per conversation (default 3)
  --repeats N         Trials per strategy with rotating order (default 5)
  --strategy LIST     Comma-separated strategies, repeatable (default all)
  --timeout-secs N    Timeout for each turn and for shutdown (default 30)
  --output, --out DIR New result directory (default results/<timestamp>-<pid>)
  --codex PATH        Codex executable (default codex)
  -h, --help          Print help

Strategies
  per-turn        Restart and resume on each follow-up
  per-session     Keep one server per conversation
  per-workspace   Keep one server per workspace
  shared          Keep one server with all conversations loaded
  shared-evict    Keep one server and unload each thread after use"#;

#[derive(Debug)]
pub enum Action {
    Run(Run),
    Report { directory: PathBuf },
    Print(&'static str),
}

#[derive(Debug)]
pub struct Run {
    pub plan: Plan,
    pub output: Option<PathBuf>,
    pub codex: PathBuf,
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

pub fn parse() -> Action {
    parse_from(&std::env::args_os().skip(1).collect::<Vec<_>>()).unwrap_or_else(|error| {
        eprintln!("error: {error}\n\nRun harness-bench --help for usage.");
        std::process::exit(2)
    })
}

fn parse_from(args: &[OsString]) -> Result<Action> {
    let (command, args) = args.split_first().context(HELP)?;
    match command.to_str() {
        Some("-V" | "--version") if args.is_empty() => Ok(Action::Print(VERSION)),
        Some("-h" | "--help" | "help") if args.is_empty() => Ok(Action::Print(HELP)),
        Some("help") if args == ["run"] => Ok(Action::Print(RUN_HELP)),
        Some("help") if args == ["report"] => Ok(Action::Print(REPORT_HELP)),
        Some("run") => parse_run(args),
        Some("report") => match args {
            [arg] if arg == "--help" || arg == "-h" => Ok(Action::Print(REPORT_HELP)),
            [arg] if !arg.as_encoded_bytes().starts_with(b"-") => Ok(Action::Report {
                directory: arg.into(),
            }),
            [sep, arg] if sep == "--" => Ok(Action::Report {
                directory: arg.into(),
            }),
            _ => bail!(REPORT_HELP),
        },
        _ => bail!(
            "invalid command or arguments for '{}'",
            command.to_string_lossy()
        ),
    }
}

fn parse_run(args: &[OsString]) -> Result<Action> {
    let (mut sessions, mut workspaces, mut turns, mut repeats, mut timeout_secs) =
        (4, None, 3, 5, 30);
    let mut strategies = Vec::new();
    let mut codex = PathBuf::from("codex");
    let mut output = None;
    let mut seen = BTreeSet::new();
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        let raw = arg.to_str().context("invalid option name")?;
        if matches!(raw, "-h" | "--help") {
            return Ok(Action::Print(RUN_HELP));
        }
        let (flag, inline) = raw
            .split_once('=')
            .map_or((raw, None), |(k, v)| (k, Some(OsStr::new(v))));
        let flag = if flag == "--out" { "--output" } else { flag };
        ensure!(
            flag == "--strategy" || seen.insert(flag),
            "duplicate {flag}"
        );
        let supplied = inline.or_else(|| {
            args.next()
                .filter(|arg| !arg.as_encoded_bytes().starts_with(b"-"))
                .map(OsString::as_os_str)
        });
        let value = || {
            supplied
                .filter(|v| !v.is_empty())
                .with_context(|| format!("missing value for {flag}"))
        };
        let number = || {
            value()?
                .to_str()
                .and_then(|s| s.parse::<NonZeroU16>().ok())
                .map(NonZeroU16::get)
                .with_context(|| format!("{flag} must be an integer from 1 to 65535"))
        };
        match flag {
            "--sessions" => sessions = number()?.into(),
            "--workspaces" => workspaces = Some(number()?.into()),
            "--turns" => turns = number()?.into(),
            "--repeats" => repeats = number()?.into(),
            "--timeout-secs" => timeout_secs = number()?,
            "--codex" => codex = value()?.into(),
            "--output" => output = Some(value()?.into()),
            "--strategy" => {
                for name in value()?
                    .to_str()
                    .context("invalid strategy list")?
                    .split(',')
                {
                    let strategy = Strategy::ALL
                        .into_iter()
                        .find(|s| s.name() == name)
                        .with_context(|| {
                            format!("unknown strategy '{name}'. See harness-bench run --help")
                        })?;
                    ensure!(!strategies.contains(&strategy), "duplicate strategy {name}");
                    strategies.push(strategy);
                }
            }
            _ => bail!("unknown option '{flag}'. See harness-bench run --help"),
        }
    }
    let workspaces = workspaces.unwrap_or(sessions.min(2));
    ensure!(
        workspaces <= sessions,
        "--workspaces cannot exceed --sessions"
    );
    if strategies.is_empty() {
        strategies.extend(Strategy::ALL);
    }
    Ok(Action::Run(Run {
        plan: Plan {
            sessions,
            workspaces,
            turns,
            repeats,
            strategies,
            timeout_secs,
        },
        codex,
        output,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn parse_args(args: &[&str]) -> Result<Action> {
        parse_from(&args.iter().map(OsString::from).collect::<Vec<_>>())
    }

    #[test]
    fn defaults_and_rotation() {
        let Action::Run(run) = parse_args(&["run", "--sessions", "1"]).unwrap() else {
            unreachable!()
        };
        let plan = run.plan;
        assert_eq!(
            (plan.workspaces, plan.turns, plan.repeats, plan.timeout_secs),
            (1, 3, 5, 30)
        );
        assert_eq!(plan.strategies, Strategy::ALL);
        let mut expected = plan.strategies.clone();
        expected.rotate_left(1);
        assert_eq!(plan.order(2).collect::<Vec<_>>(), expected);
        assert_eq!(plan.order(6).collect::<Vec<_>>(), plan.strategies);
    }

    #[test]
    fn selects_policies_and_preserves_paths() {
        let Action::Run(run) = parse_args(&[
            "run",
            "--strategy=per-turn,shared",
            "--strategy",
            "shared-evict",
            "--codex",
            "/path with spaces/codex",
            "--out=out dir",
            "--turns=5",
        ])
        .unwrap() else {
            unreachable!()
        };
        assert_eq!(
            run.plan.strategies,
            [Strategy::PerTurn, Strategy::Shared, Strategy::SharedEvict]
        );
        assert_eq!(run.plan.turns, 5);
        assert_eq!(run.codex, PathBuf::from("/path with spaces/codex"));
        assert_eq!(run.output, Some(PathBuf::from("out dir")));
        for s in Strategy::ALL {
            assert_eq!(serde_json::to_value(s).unwrap(), s.name());
            assert!(RUN_HELP.contains(s.name()));
        }
    }

    #[test]
    fn rejects_invalid_workloads() {
        for args in [
            "run --turns 0",
            "run --workspaces 5",
            "run --sessions 65536",
            "run --turns -1",
            "run --strategy shared,shared",
            "run --strategy shared,",
            "run --strategy invalid",
            "run --workspaces",
            "run --out --sessions 2",
            "run --codex=",
            "run --unknown",
            "run --out a --output b",
            "run --turns 1 --turns 2",
            "report",
            "report a b",
        ] {
            assert!(
                parse_args(&args.split_whitespace().collect::<Vec<_>>()).is_err(),
                "{args}"
            );
        }
    }
}
