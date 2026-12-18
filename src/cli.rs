use std::collections::BTreeSet;
use std::ffi::{OsStr, OsString};
use std::num::NonZeroU16;
use std::path::PathBuf;

use crate::harness::Harness;
use crate::plan::{Driver, History, Plan, Scenario, Suite};
use anyhow::{Context, Result, bail, ensure};
use serde::de::DeserializeOwned;

use crate::policy::Strategy;

const VERSION: &str = concat!(env!("CARGO_PKG_NAME"), " ", env!("CARGO_PKG_VERSION"));
const HELP: &str = r#"Compare coding agent process lifetimes using deterministic local replies.

  harness-bench run [OPTIONS]       Run benchmark trials
  harness-bench report <DIRECTORY>  Print a saved comparison
  harness-bench export [OPTIONS] <DIRECTORY>...  Export completed runs for the site
  harness-bench help [COMMAND]      Show usage
  harness-bench --version           Print version"#;

const EXPORT_HELP: &str = r#"Export validated summaries and run settings as a single public JSON file.

  harness-bench export [--output FILE] <DIRECTORY>...

Without --output, write JSON to stdout. Use directories from the same host.
An output file is replaced only after every input has passed validation."#;
const REPORT_HELP: &str =
    "Print a saved comparison from a completed run.\n\n  harness-bench report <DIRECTORY>";
const RUN_HELP: &str = r#"Run a harness against deterministic local responses.

  harness-bench run [OPTIONS]

  --suite NAME        lifecycle (default), idle, concurrency or workloads
  --harness NAME      codex (default), claude, opencode, gemini or antigravity
  --driver NAME       rust (default), typescript, typescript-cli (Claude only),
                      typescript-primitives or typescript-manager
                      Build TS drivers with bun install --frozen-lockfile
                      followed by bun run build. Codex uses app-server.
                      Claude uses the SDK or the direct CLI control.
                      OpenCode, Gemini and Antigravity use ACP.
  --sessions LIST     Conversations per case (default 4)
  --workspaces N      Working directories in rotation (default min(2, sessions))
  --turns N           Prompts per conversation (default 3)
  --repeats N         Trials per strategy (lifecycle 5, other suites 1)
  --strategy LIST     Repeatable. Defaults depend on harness and suite
  --history LIST      short,medium,long initial context (default short)
  --timeout-secs N    Deadline per operation, excluding idle waits (default 30)
  --output, --out DIR New result directory (default results/<timestamp>-<pid>)
  --codex PATH        Codex executable (default codex)
  --claude PATH       Claude Code executable (default claude)
  --opencode PATH     OpenCode v2 executable (default opencode)
  --gemini PATH       Gemini CLI executable (default gemini)
  --agy PATH          Antigravity CLI executable (default agy)
  --dry-run           Print the resolved plan as JSON without starting a harness
  -h, --help          Print help

Lifecycle strategies
  per-turn, per-session, per-workspace, shared, shared-evict

Idle strategies
  keep-alive, unload-after-idle, shutdown-after-idle, lru, bounded-pool

  --idle-ms LIST      Idle gaps before the final round (default 1000)
  --idle-secs LIST    Specify the gaps in whole seconds instead
  --idle-after-ms N   Unload or shut down at this threshold (default 500)
  --sample-ms N       Idle sampling period (default 250)
  --lru-size N        Maximum number of resident threads under LRU (default 2)
  --pool-size N       Maximum app-servers under bounded-pool (default 2)
  --sweep             Idle matrix of 1,8,32,64 sessions × 0,5,30,60,300 seconds
                      × short,medium,long histories. Explicit lists override axes.

Concurrency strategies
  shared, bounded-pool, per-workspace, per-session

  --concurrency LIST  Maximum turns in a wave (default min(4, sessions))
  --scenario LIST     steady,head-of-line,cancel,crash (default all at width >= 2)
  --straggler-ms N    Extra delay for the head-of-line probe (default 250)

Workloads (use any lifecycle strategy)
  --scenario LIST     text,stream,long-context,tool,mcp,provider-error,disconnect

Replay controls for all suites
  --first-token-ms N  Delay before text (default 50 for concurrency, 75 for stream)
  --chunk-ms N        Delay between deltas (default 10 for stream, otherwise 0)
  --chunk-bytes N     Bytes per text delta (default 32 for stream, else two deltas)
  --reply-bytes N     Total reply size >= 48 (default 512 for stream, else short)

Claude Code supports per-turn and per-session, keep-alive and shutdown-after-idle,
per-session concurrency without crash, and text, stream, long-context and mcp.
OpenCode v2 supports all strategies and scenarios except tool and disconnect.
Gemini CLI and Antigravity support all lifecycle and idle strategies, steady,
head-of-line and cancel, and text, stream and long-context via GenerateContent.
TypeScript supports lifecycle, idle, steady, head-of-line, cancel, text, stream,
long-context and mcp, subject to each agent's capabilities.
The primitives and manager drivers let the application own native sessions.
Lifecycle and workloads support shared, per-workspace, per-session or per-turn
for Codex and ACP, and per-session or per-turn for Claude. --lru-size caps idle sessions
(default 32 for Codex, 4 otherwise). Per-turn always retains zero. Concurrency
retains all sessions and includes native setup in the first wave of each chat.
Lists use commas. Use --dry-run to check the number of trials and idle time."#;

#[derive(Debug)]
pub enum Action {
    Run(Run),
    Report {
        directory: PathBuf,
    },
    Export {
        directories: Vec<PathBuf>,
        output: Option<PathBuf>,
    },
    Print(&'static str),
}

#[derive(Debug)]
pub struct Run {
    pub plans: Vec<Plan>,
    pub dry_run: bool,
    pub output: Option<PathBuf>,
    pub binary: PathBuf,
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
        Some("help") if args == ["export"] => Ok(Action::Print(EXPORT_HELP)),
        Some("run") => parse_run(args),
        Some("export") => {
            let mut directories = Vec::new();
            let mut output = None;
            let mut args = args.iter();
            while let Some(arg) = args.next() {
                match arg.to_str() {
                    Some("--help" | "-h") => return Ok(Action::Print(EXPORT_HELP)),
                    Some("--output" | "--out") => {
                        ensure!(output.is_none(), "duplicate --output");
                        let path = args
                            .next()
                            .filter(|v| !v.is_empty() && !v.as_encoded_bytes().starts_with(b"-"))
                            .context("missing --output file")?;
                        output = Some(path.into());
                    }
                    Some("--") => {
                        directories.extend(args.map(PathBuf::from));
                        break;
                    }
                    Some(s) if s.starts_with('-') => bail!("unknown export option {s}"),
                    _ => directories.push(arg.into()),
                }
            }
            ensure!(!directories.is_empty(), EXPORT_HELP);
            Ok(Action::Export {
                directories,
                output,
            })
        }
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

fn choice<T: DeserializeOwned>(value: &str, flag: &str) -> Result<T> {
    serde_json::from_value(serde_json::Value::String(value.to_owned()))
        .with_context(|| format!("invalid {flag} value '{value}'. See harness-bench run --help"))
}

fn count(s: &str, flag: &str) -> Result<u16> {
    s.parse::<NonZeroU16>()
        .map(NonZeroU16::get)
        .with_context(|| format!("{flag} must be an integer from 1 to 65535"))
}

fn millis(s: &str, flag: &str) -> Result<u64> {
    s.parse::<u32>()
        .map(u64::from)
        .with_context(|| format!("{flag} expects nonnegative whole numbers"))
}

fn list<T: PartialEq>(s: &str, mut parse: impl FnMut(&str) -> Result<T>) -> Result<Vec<T>> {
    let mut values = Vec::new();
    for name in s.split(',') {
        let value = parse(name)?;
        ensure!(!values.contains(&value), "duplicate value '{name}'");
        values.push(value);
    }
    Ok(values)
}

pub(super) fn parse_run(args: &[OsString]) -> Result<Action> {
    let (mut sessions, mut workspaces, mut turns, mut repeats, mut timeout_secs) =
        (None, None, 3, None, 30);
    let (mut suite, mut histories, mut gaps) = (Suite::Lifecycle, None, None);
    let (mut idle_after_ms, mut sample_ms, mut pool_size, mut lru_size) = (500, 250, 2, 2);
    let (mut dry_run, mut sweep) = (false, false);
    let (mut chunk_ms, mut chunk_bytes, mut reply_bytes) = (None, None, None);
    let (mut widths, mut scenarios, mut first_token_ms, mut straggler_ms) = (None, None, None, 250);
    let mut strategies = Vec::new();
    let mut harness = Harness::Codex;
    let mut driver = Driver::Rust;
    let mut path: Option<(&str, PathBuf)> = None;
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
        if matches!(flag, "--dry-run" | "--sweep") {
            ensure!(inline.is_none(), "{flag} takes no value");
            if flag == "--dry-run" {
                dry_run = true;
            } else {
                sweep = true;
            }
            continue;
        }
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
        let text = || {
            value()?
                .to_str()
                .with_context(|| format!("invalid text for {flag}"))
        };
        let number = || count(text()?, flag);
        match flag {
            "--harness" => harness = choice(text()?, flag)?,
            "--driver" => driver = choice(text()?, flag)?,
            "--suite" => suite = choice(text()?, flag)?,
            "--sessions" => sessions = Some(list(text()?, |s| Ok(usize::from(count(s, flag)?)))?),
            "--workspaces" => workspaces = Some(usize::from(number()?)),
            "--turns" => turns = number()?.into(),
            "--repeats" => repeats = Some(usize::from(number()?)),
            "--timeout-secs" => timeout_secs = number()?,
            "--codex" | "--claude" | "--opencode" | "--gemini" | "--agy" | "--antigravity" => {
                ensure!(path.is_none(), "choose a single harness executable");
                path = Some((flag, value()?.into()));
            }
            "--output" => output = Some(value()?.into()),
            "--history" => histories = Some(list(text()?, |s| choice(s, flag))?),
            "--idle-ms" | "--idle-secs" => {
                ensure!(gaps.is_none(), "choose one of --idle-ms and --idle-secs");
                let multiplier = if flag == "--idle-ms" { 1 } else { 1000 };
                gaps = Some(list(text()?, |s| Ok(millis(s, flag)? * multiplier))?);
            }
            "--idle-after-ms" => idle_after_ms = millis(text()?, flag)?,
            "--sample-ms" => sample_ms = number()?.into(),
            "--pool-size" => pool_size = number()?.into(),
            "--lru-size" => lru_size = number()?.into(),
            "--scenario" => scenarios = Some(list(text()?, |s| choice(s, flag))?),
            "--concurrency" => widths = Some(list(text()?, |s| Ok(usize::from(count(s, flag)?)))?),
            "--first-token-ms" => first_token_ms = Some(millis(text()?, flag)?),
            "--chunk-ms" => chunk_ms = Some(millis(text()?, flag)?),
            "--chunk-bytes" => chunk_bytes = Some(usize::from(number()?)),
            "--reply-bytes" => reply_bytes = Some(usize::from(number()?)),
            "--straggler-ms" => straggler_ms = millis(text()?, flag)?,
            "--strategy" => {
                for name in text()?.split(',') {
                    let strategy: Strategy = choice(name, flag)?;
                    ensure!(!strategies.contains(&strategy), "duplicate strategy {name}");
                    strategies.push(strategy);
                }
            }
            _ => bail!("unknown option '{flag}'. See harness-bench run --help"),
        }
    }
    let binary = match path {
        Some((flag, path)) => {
            ensure!(
                flag.trim_start_matches('-') == harness.binary()
                    || (flag == "--antigravity" && harness == Harness::Antigravity),
                "{flag} requires --harness {}",
                flag.trim_start_matches('-')
            );
            path
        }
        None => PathBuf::from(harness.binary()),
    };
    if suite != Suite::Idle {
        for flag in [
            "--idle-ms",
            "--idle-secs",
            "--idle-after-ms",
            "--sample-ms",
            "--sweep",
        ] {
            ensure!(!seen.contains(flag), "{flag} requires --suite idle");
        }
    }
    ensure!(
        suite == Suite::Idle
            || (driver.application() && suite != Suite::Concurrency)
            || !seen.contains("--lru-size"),
        "--lru-size requires --suite idle or an application driver with lifecycle or workloads"
    );
    if driver.application() && !seen.contains("--lru-size") {
        lru_size = if harness == Harness::Codex { 32 } else { 4 };
    }
    ensure!(
        matches!(suite, Suite::Idle | Suite::Concurrency) || !seen.contains("--pool-size"),
        "--pool-size requires idle or concurrency"
    );
    if suite != Suite::Concurrency {
        for flag in ["--concurrency", "--straggler-ms"] {
            ensure!(!seen.contains(flag), "{flag} requires --suite concurrency");
        }
    }
    ensure!(
        matches!(suite, Suite::Concurrency | Suite::Workloads) || scenarios.is_none(),
        "--scenario requires concurrency or workloads"
    );
    if strategies.is_empty() && suite == Suite::Workloads {
        strategies.push(if harness == Harness::Claude {
            Strategy::PerSession
        } else {
            Strategy::Shared
        });
    }
    if strategies.is_empty() {
        strategies.extend_from_slice(driver.strategies(harness, suite));
    }
    let sizes = sessions.unwrap_or_else(|| if sweep { vec![1, 8, 32, 64] } else { vec![4] });
    let histories = histories.unwrap_or_else(|| {
        if sweep {
            vec![History::Short, History::Medium, History::Long]
        } else {
            vec![History::Short]
        }
    });
    let gaps = gaps.unwrap_or_else(|| {
        if sweep {
            vec![0, 5_000, 30_000, 60_000, 300_000]
        } else if suite == Suite::Idle {
            vec![1000]
        } else {
            vec![0]
        }
    });
    let mut plans = Vec::new();
    for sessions in sizes {
        let default_width = if suite == Suite::Concurrency {
            sessions.min(4)
        } else {
            1
        };
        for &concurrency in widths.as_deref().unwrap_or(&[default_width]) {
            let defaults: &[Scenario] =
                if suite == Suite::Workloads || (suite == Suite::Concurrency && concurrency > 1) {
                    driver.scenarios(harness, suite)
                } else {
                    &[Scenario::Steady]
                };
            for &scenario in scenarios.as_deref().unwrap_or(defaults) {
                let stream = scenario == Scenario::Stream;
                let selected: &[History] = if scenario == Scenario::LongContext {
                    &[History::Long]
                } else {
                    &histories
                };
                for &history in selected {
                    for &idle_ms in &gaps {
                        let plan = Plan {
                            driver,
                            harness,
                            case_id: plans.len() + 1,
                            suite,
                            sessions,
                            workspaces: workspaces.unwrap_or(sessions.min(2)),
                            turns,
                            repeats: repeats.unwrap_or(if suite == Suite::Lifecycle {
                                5
                            } else {
                                1
                            }),
                            strategies: strategies.clone(),
                            timeout_secs,
                            history,
                            idle_ms,
                            idle_after_ms,
                            sample_ms,
                            pool_size,
                            lru_size: if driver.application() && suite == Suite::Concurrency {
                                sessions
                            } else {
                                lru_size
                            },
                            concurrency,
                            scenario,
                            straggler_ms,
                            first_token_ms: first_token_ms.unwrap_or(if stream {
                                75
                            } else if suite == Suite::Concurrency {
                                50
                            } else {
                                0
                            }),
                            chunk_ms: chunk_ms.unwrap_or(if stream { 10 } else { 0 }),
                            chunk_bytes: chunk_bytes.unwrap_or(if stream { 32 } else { 0 }),
                            reply_bytes: reply_bytes.unwrap_or(if stream { 512 } else { 0 }),
                        };
                        plan.validate()?;
                        plans.push(plan);
                    }
                }
            }
        }
    }
    Ok(Action::Run(Run {
        plans,
        dry_run,
        binary,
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
        let plan = &run.plans[0];
        assert_eq!(
            (plan.workspaces, plan.turns, plan.repeats, plan.timeout_secs),
            (1, 3, 5, 30)
        );
        assert_eq!(plan.strategies, Strategy::LIFECYCLE);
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
            run.plans[0].strategies,
            [Strategy::PerTurn, Strategy::Shared, Strategy::SharedEvict]
        );
        assert_eq!(run.plans[0].turns, 5);
        assert_eq!(run.binary, PathBuf::from("/path with spaces/codex"));
        assert_eq!(run.output, Some(PathBuf::from("out dir")));
        for s in Strategy::LIFECYCLE {
            assert_eq!(serde_json::to_value(s).unwrap(), s.name());
            assert!(RUN_HELP.contains(s.name()));
        }
    }

    #[test]
    fn rejects_invalid_workloads() {
        for args in [
            "run --turns 0",
            "run --suite idle --turns 1",
            "run --suite idle --strategy shared",
            "run --suite idle --idle-ms 0 --idle-secs 0",
            "run --suite idle --sample-ms 0",
            "run --suite workloads --pool-size 3",
            "run --suite workloads --scenario crash",
            "run --suite workloads --reply-bytes 20",
            "run --suite concurrency --concurrency 5",
            "run --suite concurrency --scenario head-of-line --concurrency 1",
            "run --suite concurrency --scenario crash --turns 1",
            "run --suite concurrency --scenario cancel --chunk-bytes 99",
            "run --suite concurrency --scenario stream",
            "run --harness unknown",
            "run --history short,short",
            "run --idle-ms 500",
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

    #[test]
    fn idle_matrix_and_overrides() {
        let Action::Run(run) =
            parse_args(&["run", "--suite", "idle", "--sweep", "--dry-run"]).unwrap()
        else {
            unreachable!()
        };
        assert_eq!(run.plans.len(), 60);
        assert_eq!(run.plans.iter().map(Plan::trials).sum::<usize>(), 300);
        assert_eq!(
            run.plans
                .iter()
                .map(|p| p.idle_ms * p.trials() as u64)
                .sum::<u64>(),
            23_700_000
        );
        assert!(run.plans.iter().all(|p| p.workspaces <= p.sessions));
        let Action::Run(run) = parse_args(&[
            "run",
            "--suite=idle",
            "--sweep",
            "--sessions=2",
            "--idle-secs=0,1",
            "--history=medium",
        ])
        .unwrap() else {
            unreachable!()
        };
        assert_eq!(run.plans.len(), 2);
        assert_eq!(run.plans[1].idle_ms, 1000);
    }
}
