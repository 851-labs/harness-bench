pub mod export;

use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::harness::Harness;
use crate::memory;
use crate::plan::{Plan, Suite};
use crate::policy::Strategy;
use crate::trial::Trial;

const SCHEMA: u32 = 2;
const MIB: f64 = 1_048_576.0;

#[derive(Debug, Serialize, Deserialize)]
struct Latencies {
    n: usize,
    median_ms: Option<f64>,
    p95_ms: Option<f64>,
}

fn median(sorted: &[f64]) -> Option<f64> {
    let n = sorted.len();
    if n == 0 {
        return None;
    }
    Some((sorted[(n - 1) / 2] + sorted[n / 2]) / 2.0)
}

impl Latencies {
    fn from(times: impl Iterator<Item = f64>) -> Self {
        let mut values: Vec<_> = times.collect();
        values.sort_by(f64::total_cmp);
        let n = values.len();
        Self {
            n,
            median_ms: median(&values),
            p95_ms: (n >= 20).then(|| values[(n * 95).div_ceil(100) - 1]),
        }
    }
}

#[derive(Debug, Serialize, Deserialize)]
struct Summary {
    schema_version: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<crate::node::Versions>,
    #[serde(default)]
    harness: Harness,
    #[serde(default)]
    harness_version: String,
    memory_kind: String,
    #[serde(default)]
    plans: Vec<Plan>,
    strategies: Vec<Row>,
}

#[derive(Debug, Serialize, Deserialize)]
struct NodeRow {
    startup: Latencies,
    ping: Latencies,
    shutdown: Latencies,
    adapter_first_text: Latencies,
    adapter_complete: Latencies,
    median_max_sampled_mib: Option<f64>,
}

#[derive(Debug, Serialize, Deserialize)]
struct IdleRow {
    return_first_text: Latencies,
    first_return_ms: Option<f64>,
    median_gap_end_mib: Option<f64>,
    median_mib_seconds: Option<f64>,
    median_cpu_pct: Option<f64>,
    median_maintenance_ms: Option<f64>,
    resumes: usize,
    evictions: usize,
    policy_triggers: usize,
}

#[derive(Debug, Serialize, Deserialize)]
struct WorkloadRow {
    stream: Latencies,
    tool: Latencies,
    detection: Latencies,
    recovery: Latencies,
    bytes: usize,
    deltas: usize,
    requests: u64,
}

#[derive(Debug, Serialize, Deserialize)]
struct ParallelRow {
    first_text: Latencies,
    peer_first_text: Latencies,
    setup: Latencies,
    wave: Latencies,
    interrupt: Latencies,
    recovery: Latencies,
    median_turns_per_sec: Option<f64>,
    successes: usize,
    peak_connections: u64,
    peers_completed_before_target: usize,
}

impl ParallelRow {
    fn aggregate(runs: &[&Trial]) -> Option<Self> {
        runs.first()?.parallel.as_ref()?;
        let groups = || runs.iter().filter_map(|t| t.parallel.as_ref());
        Some(Self {
            first_text: Latencies::from(
                runs.iter()
                    .flat_map(|r| r.samples.iter().map(|s| s.first_text_ms)),
            ),
            peer_first_text: Latencies::from(
                groups().flat_map(|g| g.peer_first_text_ms.iter().copied()),
            ),
            setup: Latencies::from(groups().map(|g| g.setup_ms)),
            wave: Latencies::from(groups().flat_map(|g| g.waves.iter().map(|w| w.elapsed_ms))),
            interrupt: Latencies::from(
                groups().filter_map(|g| g.cancellation.as_ref().map(|c| c.interrupt_ms)),
            ),
            recovery: Latencies::from(
                groups().filter_map(|g| g.recovery.as_ref().map(|r| r.first_text_ms)),
            ),
            median_turns_per_sec: median_of(groups().map(|g| {
                let elapsed: f64 = g.waves.iter().map(|w| w.elapsed_ms).sum();
                let turns: usize = g.waves.iter().map(|w| w.completed).sum();
                (elapsed > 0.).then_some(turns as f64 * 1000. / elapsed)
            })),
            successes: runs.iter().map(|r| r.samples.len()).sum(),
            peak_connections: runs
                .iter()
                .filter_map(|r| r.replay["max_connections"].as_u64())
                .max()
                .unwrap_or_default(),
            peers_completed_before_target: groups().map(|g| g.peers_completed_before_target).sum(),
        })
    }
}

fn median_of(iter: impl Iterator<Item = Option<f64>>) -> Option<f64> {
    let mut values = iter.collect::<Option<Vec<_>>>()?;
    values.sort_by(f64::total_cmp);
    median(&values)
}

#[derive(Debug, Serialize, Deserialize)]
struct Row {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    node: Option<NodeRow>,
    #[serde(default)]
    case_id: usize,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    idle: Option<IdleRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    parallel: Option<ParallelRow>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    workload: Option<WorkloadRow>,
    strategy: Strategy,
    trials: usize,
    initial_first_text: Latencies,
    follow_up_first_text: Latencies,
    server_start: Latencies,
    new_thread: Latencies,
    resume_thread: Latencies,
    completed: Latencies,
    release: Latencies,
    mean_service_ms_per_turn: Option<f64>,
    starts_per_trial: usize,
    max_servers: usize,
    median_max_sampled_mib: Option<f64>,
    median_retained_mib: Option<f64>,
}

impl Row {
    fn aggregate(suite: Suite, strategy: Strategy, trials: &[Trial]) -> Self {
        let runs: Vec<_> = trials
            .iter()
            .filter(|trial| trial.strategy == strategy)
            .collect();
        let samples = || runs.iter().flat_map(|r| r.samples.iter());
        let memory = |read: fn(&Trial) -> Option<u64>| {
            median_of(runs.iter().map(|r| read(r).map(|v| v as f64 / MIB)))
        };
        let max_memory = memory(|r| {
            r.samples.iter().try_fold(0, |largest, s| {
                Some(largest.max(s.server_bytes?).max(s.retained_bytes?))
            })
        });
        let retained = memory(|r| r.samples.last()?.retained_bytes);
        let service_ms = samples()
            .map(|s| s.turn_complete_ms + s.release_ms)
            .sum::<f64>()
            + runs.iter().map(|r| r.shutdown_ms).sum::<f64>();
        let gaps = || runs.iter().filter_map(|r| r.idle.as_ref());
        let idle = runs[0].idle.as_ref().map(|_| IdleRow {
            return_first_text: Latencies::from(
                samples().filter(|s| s.after_idle).map(|s| s.first_text_ms),
            ),
            first_return_ms: median_of(runs.iter().map(|r| {
                r.samples
                    .iter()
                    .find(|s| s.after_idle)
                    .map(|s| s.first_text_ms)
            })),
            median_gap_end_mib: median_of(gaps().map(|g| g.retained_bytes.map(|n| n as f64 / MIB))),
            median_mib_seconds: median_of(gaps().map(|g| g.mib_seconds)),
            median_cpu_pct: median_of(gaps().map(|g| g.cpu_pct)),
            median_maintenance_ms: median_of(gaps().map(|g| Some(g.maintenance_ms))),
            resumes: samples()
                .filter(|s| s.after_idle && s.thread_open_ms.is_some())
                .count(),
            evictions: samples().filter(|s| s.evicted_session.is_some()).count(),
            policy_triggers: gaps().filter(|g| g.triggered).count(),
        });
        Self {
            node: runs[0].node.as_ref().map(|_| {
                let hosts = || runs.iter().filter_map(|r| r.node.as_ref());
                NodeRow {
                    startup: Latencies::from(hosts().map(|h| h.startup_ms)),
                    ping: Latencies::from(hosts().map(|h| h.ping_ms)),
                    shutdown: Latencies::from(hosts().map(|h| h.shutdown_ms)),
                    adapter_first_text: Latencies::from(
                        samples().filter_map(|s| s.stream.adapter_first_text_ms),
                    ),
                    adapter_complete: Latencies::from(
                        samples().filter_map(|s| s.stream.adapter_complete_ms),
                    ),
                    median_max_sampled_mib: memory(|r| {
                        r.samples
                            .iter()
                            .try_fold(0, |max, s| Some(max.max(s.node_bytes?)))
                    }),
                }
            }),
            case_id: runs[0].case_id,
            idle,
            parallel: ParallelRow::aggregate(&runs),
            workload: (suite == Suite::Workloads).then(|| WorkloadRow {
                stream: Latencies::from(samples().map(|s| s.stream.duration_ms)),
                tool: Latencies::from(samples().filter_map(|s| s.stream.tool_ms)),
                detection: Latencies::from(
                    runs.iter()
                        .filter_map(|t| t.fault.as_ref().map(|p| p.detection_ms)),
                ),
                recovery: Latencies::from(
                    runs.iter()
                        .filter_map(|t| t.fault.as_ref().map(|p| p.recovery_ms)),
                ),
                bytes: samples().map(|s| s.stream.bytes).sum(),
                deltas: samples().map(|s| s.stream.deltas).sum(),
                requests: runs
                    .iter()
                    .filter_map(|r| r.replay["requests"].as_u64())
                    .sum(),
            }),
            strategy,
            trials: runs.len(),
            initial_first_text: Latencies::from(
                samples().filter(|s| s.turn == 1).map(|s| s.first_text_ms),
            ),
            follow_up_first_text: Latencies::from(
                samples().filter(|s| s.turn > 1).map(|s| s.first_text_ms),
            ),
            server_start: Latencies::from(samples().filter_map(|s| s.server_start_ms)),
            new_thread: Latencies::from(
                samples()
                    .filter(|s| s.turn == 1)
                    .filter_map(|s| s.thread_open_ms),
            ),
            resume_thread: Latencies::from(
                samples()
                    .filter(|s| s.turn > 1)
                    .filter_map(|s| s.thread_open_ms),
            ),
            completed: Latencies::from(samples().map(|s| s.turn_complete_ms)),
            release: Latencies::from(samples().map(|s| s.release_ms)),
            mean_service_ms_per_turn: runs[0]
                .parallel
                .is_none()
                .then(|| service_ms / samples().count() as f64),
            starts_per_trial: runs[0].parallel.as_ref().map_or_else(
                || samples().filter(|s| s.server_start_ms.is_some()).count() / runs.len(),
                |p| p.starts,
            ),
            max_servers: samples().map(|s| s.servers).max().unwrap_or_default(),
            median_max_sampled_mib: max_memory,
            median_retained_mib: retained,
        }
    }
}

fn cell(v: Option<f64>) -> String {
    v.map_or_else(|| "-".to_owned(), |n| format!("{n:.1}"))
}

fn show(summary: &Summary) {
    let mut last_case = None;
    for row in &summary.strategies {
        if last_case != Some(row.case_id) {
            last_case = Some(row.case_id);
            if let Some(plan) = summary.plans.iter().find(|p| p.case_id == row.case_id) {
                println!("\nCase {} · {}", plan.case_id, plan.label());
            }
            if row.workload.is_some() {
                println!(
                    "{:<15} {:>8} {:>9} {:>8} {:>8} {:>8} {:>8} {:>8} {:>9} {:>8}",
                    "Strategy",
                    "First",
                    "Follow-up",
                    "Stream",
                    "Calls",
                    "Tool",
                    "Detect",
                    "Recover",
                    "Requests",
                    "Max MiB"
                );
            } else if row.parallel.is_some() {
                println!(
                    "{:<15} {:>8} {:>8} {:>8} {:>8} {:>8} {:>7} {:>8} {:>9} {:>9}",
                    "Strategy",
                    "Turns/s",
                    "Text",
                    "p95",
                    "Peers",
                    "Ahead",
                    "Peak",
                    "Cancel",
                    "Recover",
                    "Max MiB"
                );
            } else if row.idle.is_some() {
                println!(
                    "{:<21} {:>9} {:>9} {:>9} {:>10} {:>10} {:>8} {:>8} {:>8}",
                    "Strategy",
                    "First",
                    "Return",
                    "p95",
                    "Idle MiB",
                    "MiB·s",
                    "CPU %",
                    "Resumes",
                    "Evicts"
                );
            } else {
                println!(
                    "{:<15} {:>9} {:>10} {:>9} {:>11} {:>7} {:>6} {:>10} {:>10}",
                    "Strategy",
                    "First",
                    "Follow-up",
                    "p95",
                    "ms/turn",
                    "Starts",
                    "Live",
                    "Max MiB",
                    "End MiB"
                );
            }
        }
        if let Some(w) = &row.workload {
            println!(
                "{:<15} {:>8} {:>9} {:>8} {:>8} {:>8} {:>8} {:>8} {:>9} {:>8}",
                row.strategy.name(),
                cell(row.initial_first_text.median_ms),
                cell(row.follow_up_first_text.median_ms),
                cell(w.stream.median_ms),
                w.tool.n,
                cell(w.tool.median_ms),
                cell(w.detection.median_ms),
                cell(w.recovery.median_ms),
                w.requests,
                cell(row.median_max_sampled_mib)
            );
            continue;
        }
        if let Some(p) = &row.parallel {
            println!(
                "{:<15} {:>8} {:>8} {:>8} {:>8} {:>8} {:>7} {:>8} {:>9} {:>9}",
                row.strategy.name(),
                cell(p.median_turns_per_sec),
                cell(p.first_text.median_ms),
                cell(p.first_text.p95_ms),
                cell(p.peer_first_text.median_ms),
                format!(
                    "{}/{}",
                    p.peers_completed_before_target, p.peer_first_text.n
                ),
                p.peak_connections,
                cell(p.interrupt.median_ms),
                cell(p.recovery.median_ms),
                cell(row.median_max_sampled_mib)
            );
            continue;
        }
        if let Some(i) = &row.idle {
            println!(
                "{:<21} {:>9} {:>9} {:>9} {:>10} {:>10} {:>8} {:>8} {:>8}",
                row.strategy.name(),
                cell(i.first_return_ms),
                cell(i.return_first_text.median_ms),
                cell(i.return_first_text.p95_ms),
                cell(i.median_gap_end_mib),
                cell(i.median_mib_seconds),
                cell(i.median_cpu_pct),
                i.resumes,
                i.evictions
            );
            continue;
        }
        println!(
            "{:<15} {:>9} {:>10} {:>9} {:>11} {:>7} {:>6} {:>10} {:>10}",
            row.strategy.name(),
            cell(row.initial_first_text.median_ms),
            cell(row.follow_up_first_text.median_ms),
            cell(row.follow_up_first_text.p95_ms),
            cell(row.mean_service_ms_per_turn),
            row.starts_per_trial,
            row.max_servers,
            cell(row.median_max_sampled_mib),
            cell(row.median_retained_mib)
        );
    }
    if summary
        .strategies
        .first()
        .is_some_and(|s| s.workload.is_some())
    {
        println!(
            "\nTimes are median ms. Stream spans first to last delta. Tool spans tool start to finish."
        );
        println!("Detect and Recover cover the fault probe. Calls and HTTP requests are totals.");
    } else if summary
        .strategies
        .first()
        .is_some_and(|s| s.parallel.is_some())
    {
        println!(
            "\nText and Peers are median ms to first text. Ahead counts peers finishing before session 1."
        );
        println!("Peak counts overlapping replay connections. Cancel and Recover show median ms.");
    } else if summary.strategies.first().is_some_and(|s| s.idle.is_some()) {
        println!(
            "\nFirst and Return are median ms to first text for the first and all post-idle prompts."
        );
        println!("Idle MiB is sampled just before return. Resumes and LRU evictions are totals.");
    } else {
        println!(
            "\nFirst and Follow-up are median ms to first text. Follow-up p95 requires 20 samples."
        );
        println!("ms/turn includes teardown. Starts per trial. Live is the maximum server count.");
    }
    println!(
        "Memory scope is {} ({}).",
        summary.harness.memory_scope(),
        summary.memory_kind
    );
    if let Some(node) = &summary.node {
        let sdk = node
            .sdk_version
            .as_ref()
            .map(|v| format!(" · Claude Agent SDK {v}"))
            .unwrap_or_default();
        println!(
            "\nNode {} · kit {}{sdk} · median ms and separate Node memory",
            node.version, node.adapter_version
        );
        println!(
            "{:>4}  {:<21} {:>8} {:>8} {:>9} {:>9} {:>9} {:>9}",
            "Case", "Strategy", "Startup", "Ping", "Shutdown", "Text", "Complete", "Max MiB"
        );
        for row in &summary.strategies {
            if let Some(n) = &row.node {
                println!(
                    "{:>4}  {:<21} {:>8} {:>8.3} {:>9} {:>9} {:>9} {:>9}",
                    row.case_id,
                    row.strategy.name(),
                    cell(n.startup.median_ms),
                    n.ping.median_ms.unwrap_or_default(),
                    cell(n.shutdown.median_ms),
                    cell(n.adapter_first_text.median_ms),
                    cell(n.adapter_complete.median_ms),
                    cell(n.median_max_sampled_mib)
                );
            }
        }
        println!("Text and Complete start at prompt() inside Node, across all sampled turns.");
    }
}

fn load(directory: &Path) -> Result<Summary> {
    let path = directory.join("summary.json");
    let data = fs::read(&path).with_context(|| {
        format!(
            "cannot read {}. Check that the run finished",
            path.display()
        )
    })?;
    let summary: Summary = serde_json::from_slice(&data)?;
    ensure!(
        (1..=SCHEMA).contains(&summary.schema_version),
        "unsupported summary schema"
    );
    Ok(summary)
}

pub fn read(directory: &Path) -> Result<()> {
    show(&load(directory)?);
    Ok(())
}

pub struct Output {
    path: PathBuf,
    samples: BufWriter<File>,
    trials: BufWriter<File>,
    idle: Option<BufWriter<File>>,
    summary: Summary,
}

impl Output {
    pub fn new(path: PathBuf, plans: &[Plan], start: u128, version: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)
            .with_context(|| format!("creating {}. Use a new output directory", path.display()))?;
        let harness = plans[0].harness;
        let mut manifest = json!({
            "driver": plans[0].driver,
            "schema_version": SCHEMA,
            "started_unix_ms": start,
            "harness_bench": env!("CARGO_PKG_VERSION"),
            "harness_version": version,
            "transport": harness.transport(),
            "memory_scope":harness.memory_scope(),
            "replay": harness.api().engine(),
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "memory_kind": memory::KIND,
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "model": harness.api().model(),
            "harness": harness,
            "plans": plans,
            "plan": (plans.len() == 1).then(|| &plans[0]),
        });
        if harness == Harness::Codex {
            manifest["codex"] = json!(version);
            manifest["shell_snapshot"] = json!(false);
        }
        fs::write(
            path.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        Ok(Self {
            idle: if plans[0].suite == Suite::Idle {
                Some(BufWriter::new(File::create_new(path.join("idle.jsonl"))?))
            } else {
                None
            },
            summary: Summary {
                node: None,
                schema_version: SCHEMA,
                harness,
                harness_version: version.to_owned(),
                memory_kind: memory::KIND.to_owned(),
                plans: plans.to_vec(),
                strategies: Vec::new(),
            },
            samples: BufWriter::new(File::create_new(path.join("samples.jsonl"))?),
            trials: BufWriter::new(File::create_new(path.join("trials.jsonl"))?),
            path,
        })
    }

    pub fn record(&mut self, trial: &Trial) -> Result<()> {
        if let Some(stats) = &trial.node {
            if let Some(versions) = &self.summary.node {
                ensure!(
                    versions == &stats.versions,
                    "TypeScript runtime changed during run"
                );
            } else {
                self.summary.node = Some(stats.versions.clone());
                let path = self.path.join("manifest.json");
                let mut manifest: serde_json::Value = serde_json::from_slice(&fs::read(&path)?)?;
                manifest["node"] = json!(stats.versions);
                fs::write(path, serde_json::to_vec_pretty(&manifest)?)?;
            }
        }
        if let (Some(writer), Some(gap)) = (&mut self.idle, &trial.idle) {
            for point in &gap.points {
                serde_json::to_writer(
                    &mut *writer,
                    &json!({
                        "case_id":trial.case_id,"repeat":trial.repeat,"strategy":trial.strategy,"point": point
                    }),
                )?;
                writeln!(writer)?;
            }
            writer.flush()?;
        }
        for sample in &trial.samples {
            serde_json::to_writer(&mut self.samples, sample)?;
            writeln!(self.samples)?;
        }
        self.samples.flush()?;
        serde_json::to_writer(&mut self.trials, trial)?;
        writeln!(self.trials)?;
        self.trials.flush()?;
        Ok(())
    }

    pub fn summarize(&mut self, plan: &Plan, trials: &[Trial]) {
        self.summary.strategies.extend(
            plan.strategies
                .iter()
                .map(|&s| Row::aggregate(plan.suite, s, trials)),
        );
    }

    pub fn finish(self) -> Result<()> {
        let summary = self.summary;
        let temp = self.path.join("summary.tmp");
        fs::write(&temp, serde_json::to_vec_pretty(&summary)?)?;
        fs::rename(&temp, self.path.join("summary.json"))?;
        show(&summary);
        eprintln!("Saved {}", self.path.display());
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn median_and_nearest_rank() {
        let none = Latencies::from(std::iter::empty());
        assert!(none.median_ms.is_none());
        let few = Latencies::from([11., 3., 8., 1.].into_iter());
        assert_eq!(few.median_ms, Some(5.5));
        assert!(few.p95_ms.is_none());
        let full = Latencies::from((1..=20).rev().map(f64::from));
        assert_eq!(full.median_ms, Some(10.5));
        assert_eq!(full.p95_ms, Some(19.));
    }
}
