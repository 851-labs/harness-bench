//! Publish a typed projection of completed runs. Never copy arbitrary
//! manifest fields, terminal output, trial records, IDs or paths to the web.
use std::collections::BTreeSet;
use std::fs::{self, File};
use std::io::{self, BufRead, BufReader, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};

use super::{Summary, load};
use crate::{
    harness::Harness,
    plan::{Driver, Plan, Scenario, Suite},
    policy::Strategy,
};

#[derive(Deserialize)]
struct Manifest {
    #[serde(default)]
    driver: Driver,
    schema_version: u32,
    started_unix_ms: u64,
    harness_bench: String,
    harness: Harness,
    harness_version: String,
    os: String,
    arch: String,
    build: String,
    memory_kind: String,
    replay: String,
    plans: Vec<Plan>,
}

#[derive(Serialize)]
struct Run {
    started_unix_ms: u64,
    harness_bench: String,
    os: String,
    arch: String,
    build: String,
    transport: &'static str,
    memory_scope: &'static str,
    replay: &'static str,
    summary: Summary,
}

#[derive(Deserialize)]
struct Receipt {
    case_id: usize,
    repeat: usize,
    strategy: Strategy,
    replay: Counts,
}

#[derive(Deserialize)]
struct Counts {
    requests: usize,
    probes: usize,
    tool_calls: usize,
    unknown: usize,
    rewrite_misses: usize,
}

fn version(raw: &str) -> Result<String> {
    // A custom executable can print arbitrary text, including a path.
    // Only copy a numeric version from its banner.
    let number = raw
        .split_whitespace()
        .map(|v| v.strip_prefix('v').unwrap_or(v))
        .find(|v| {
            let mut parts = v.split('.');
            (0..3).all(|_| {
                parts.next().is_some_and(|n| {
                    !n.is_empty() && n.len() <= 9 && n.bytes().all(|c| c.is_ascii_digit())
                })
            }) && parts.next().is_none()
        })
        .context("expected a numeric x.y.z version")?;
    Ok(number.to_owned())
}

fn validate(summary: &Summary, directory: &Path) -> Result<()> {
    let mut expected_rows = 0;
    let mut expected_trials = 0;
    for (idx, plan) in summary.plans.iter().enumerate() {
        ensure!(
            plan.case_id == idx + 1
                && plan.harness == summary.harness
                && !plan.strategies.is_empty(),
            "inconsistent case or harness"
        );
        plan.validate()?;
        ensure!(
            [plan.sessions, plan.turns, plan.repeats, plan.workspaces]
                .iter()
                .all(|&n| (1..=65535).contains(&n)),
            "invalid run dimensions"
        );
        let cancelled = usize::from(plan.scenario == Scenario::Cancel);
        let expected = (plan.sessions * plan.turns - cancelled)
            .checked_mul(plan.repeats)
            .context("sample count overflow")?;
        for strategy in &plan.strategies {
            let row = summary
                .strategies
                .get(expected_rows)
                .context("missing strategy")?;
            ensure!(
                row.case_id == plan.case_id
                    && row.strategy == *strategy
                    && row.trials == plan.repeats
                    && row.completed.n == expected
                    && row.initial_first_text.n + row.follow_up_first_text.n == expected
                    && row.idle.is_some() == (plan.suite == Suite::Idle)
                    && row.parallel.is_some() == (plan.suite == Suite::Concurrency)
                    && row.workload.is_some() == (plan.suite == Suite::Workloads),
                "incomplete summary for case {} / {}",
                plan.case_id,
                strategy.name()
            );
            expected_rows += 1;
            expected_trials += plan.repeats;
        }
    }
    ensure!(
        expected_rows > 0 && expected_rows == summary.strategies.len(),
        "inconsistent strategy count"
    );
    let mut receipts = BTreeSet::new();
    for line in BufReader::new(File::open(directory.join("trials.jsonl"))?).lines() {
        let r: Receipt = serde_json::from_str(&line?)?;
        let plan = summary
            .plans
            .get(r.case_id.wrapping_sub(1))
            .context("unknown case")?;
        ensure!(
            (1..=plan.repeats).contains(&r.repeat)
                && plan.strategies.contains(&r.strategy)
                && receipts.insert((r.case_id, r.repeat, r.strategy.name())),
            "unexpected or duplicate trial"
        );
        let n = plan.sessions * plan.turns;
        let tools = if matches!(plan.scenario, Scenario::Tool | Scenario::Mcp) {
            n
        } else {
            0
        };
        let probes = usize::from(plan.scenario.fault() || plan.scenario == Scenario::Crash);
        let counts = r.replay;
        ensure!(
            counts.unknown == 0
                && counts.rewrite_misses == 0
                && counts.probes == probes
                && counts.tool_calls == tools
                && counts.requests == n + tools + probes,
            "inconsistent replay receipt for case {}",
            r.case_id
        );
    }
    ensure!(
        receipts.len() == expected_trials,
        "missing completed trials"
    );
    Ok(())
}

fn prepare(directory: &Path) -> Result<Run> {
    let mut summary = load(directory)?;
    let manifest: Manifest = serde_json::from_slice(&fs::read(directory.join("manifest.json"))?)
        .context("expected a harness-bench run manifest")?;
    ensure!(
        manifest.driver.is_rust()
            && manifest.plans.iter().all(|plan| plan.driver.is_rust())
            && summary.node.is_none()
            && summary.strategies.iter().all(|row| row.node.is_none()),
        "site exports currently support only the Rust driver. Use report for TypeScript runs"
    );
    let harness = manifest.harness;
    let engine = harness.api().engine();
    ensure!(
        manifest.schema_version == summary.schema_version
            && manifest.plans == summary.plans
            && manifest.memory_kind == summary.memory_kind
            && manifest.harness_version == summary.harness_version
            && harness == summary.harness
            && manifest.replay == engine,
        "manifest and summary do not match this replay version"
    );
    ensure!(
        matches!(manifest.os.as_str(), "macos" | "linux" | "windows")
            && matches!(
                manifest.arch.as_str(),
                "aarch64" | "x86_64" | "arm" | "x86" | "riscv64"
            )
            && matches!(manifest.build.as_str(), "release" | "debug")
            && matches!(
                manifest.memory_kind.as_str(),
                "macos_phys_footprint" | "linux_vm_rss" | "unavailable"
            ),
        "unrecognized build or platform"
    );
    validate(&summary, directory)?;
    summary.harness_version = version(&summary.harness_version)?;
    Ok(Run {
        started_unix_ms: manifest.started_unix_ms,
        harness_bench: version(&manifest.harness_bench)?,
        os: manifest.os,
        arch: manifest.arch,
        build: manifest.build,
        transport: harness.transport(),
        memory_scope: harness.memory_scope(),
        replay: engine,
        summary,
    })
}

#[derive(Serialize)]
struct Publication {
    format: u32,
    runs: Vec<Run>,
}

pub fn publish(directories: &[PathBuf], output: Option<&Path>) -> Result<()> {
    let mut runs = Vec::new();
    let mut seen = BTreeSet::new();
    for directory in directories {
        let run =
            prepare(directory).with_context(|| format!("cannot export {}", directory.display()))?;
        ensure!(
            seen.insert((run.started_unix_ms, run.summary.harness.binary())),
            "duplicate input run"
        );
        runs.push(run);
    }
    let mut data = serde_json::to_vec(&Publication { format: 1, runs })?;
    data.push(b'\n');
    if let Some(path) = output {
        let tmp = path.with_extension(format!("tmp-{}", std::process::id()));
        let mut file = File::create_new(&tmp)?;
        if let Err(err) = file.write_all(&data).and_then(|()| fs::rename(&tmp, path)) {
            let _ = fs::remove_file(&tmp);
            return Err(err.into());
        }
    } else {
        io::stdout().lock().write_all(&data)?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn never_export_raw_executable_output() {
        for (banner, expected) in [
            ("2.1.348 (Claude Code)", "2.1.348"),
            ("opencode v2.5.1", "2.5.1"),
            ("codex-cli 0.178.0 /home/person", "0.178.0"),
        ] {
            assert_eq!(version(banner).unwrap(), expected);
        }
        for bad in ["", "local /user/bin", "1.2.3/other", "1.2.3.4"] {
            assert!(version(bad).is_err());
        }
    }
}
