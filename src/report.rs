use std::fs::{self, File};
use std::io::{BufWriter, Write};
use std::path::{Path, PathBuf};

use anyhow::{Context, Result, ensure};
use serde::{Deserialize, Serialize};
use serde_json::json;

use crate::cli::Plan;
use crate::memory;
use crate::policy::Strategy;
use crate::trial::Trial;

const SCHEMA: u32 = 1;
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
    memory_kind: String,
    strategies: Vec<Row>,
}

#[derive(Debug, Serialize, Deserialize)]
struct Row {
    strategy: Strategy,
    trials: usize,
    initial_first_text: Latencies,
    follow_up_first_text: Latencies,
    server_start: Latencies,
    new_thread: Latencies,
    resume_thread: Latencies,
    completed: Latencies,
    release: Latencies,
    mean_service_ms_per_turn: f64,
    starts_per_trial: usize,
    max_servers: usize,
    median_max_sampled_mib: Option<f64>,
    median_retained_mib: Option<f64>,
}

impl Row {
    fn aggregate(strategy: Strategy, trials: &[Trial]) -> Self {
        let runs: Vec<_> = trials
            .iter()
            .filter(|trial| trial.strategy == strategy)
            .collect();
        let samples = || runs.iter().flat_map(|r| r.samples.iter());
        let memory = |read: fn(&Trial) -> Option<u64>| {
            let mut values: Vec<_> = runs
                .iter()
                .map(|r| read(r).map(|v| v as f64 / MIB))
                .collect::<Option<_>>()?;
            values.sort_by(f64::total_cmp);
            median(&values)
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
        Self {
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
            mean_service_ms_per_turn: service_ms / samples().count() as f64,
            starts_per_trial: samples().filter(|s| s.server_start_ms.is_some()).count()
                / runs.len(),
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
    println!(
        "{:<15} {:>9} {:>10} {:>9} {:>11} {:>7} {:>6} {:>10} {:>10}",
        "Strategy", "First", "Follow-up", "p95", "ms/turn", "Starts", "Live", "Max MiB", "End MiB"
    );
    for row in &summary.strategies {
        println!(
            "{:<15} {:>9} {:>10} {:>9} {:>11.1} {:>7} {:>6} {:>10} {:>10}",
            row.strategy.name(),
            cell(row.initial_first_text.median_ms),
            cell(row.follow_up_first_text.median_ms),
            cell(row.follow_up_first_text.p95_ms),
            row.mean_service_ms_per_turn,
            row.starts_per_trial,
            row.max_servers,
            cell(row.median_max_sampled_mib),
            cell(row.median_retained_mib)
        );
    }
    println!(
        "\nFirst and Follow-up are median ms to first text. Follow-up p95 requires 20 samples."
    );
    println!("ms/turn includes teardown. Starts per trial. Live is the maximum server count.");
    println!(
        "Memory uses sampled Codex processes only ({}).",
        summary.memory_kind
    );
}

pub fn read(directory: &Path) -> Result<()> {
    let path = directory.join("summary.json");
    let data = fs::read(&path).with_context(|| {
        format!(
            "cannot read {}. Check that the run finished",
            path.display()
        )
    })?;
    let summary: Summary = serde_json::from_slice(&data)?;
    ensure!(
        summary.schema_version == SCHEMA,
        "unsupported summary schema"
    );
    show(&summary);
    Ok(())
}

pub struct Output {
    path: PathBuf,
    samples: BufWriter<File>,
    trials: BufWriter<File>,
}

impl Output {
    pub fn new(path: PathBuf, plan: &Plan, start: u128, codex: &str, bun: &str) -> Result<Self> {
        if let Some(parent) = path.parent() {
            fs::create_dir_all(parent)?;
        }
        fs::create_dir(&path)
            .with_context(|| format!("creating {}. Use a new output directory", path.display()))?;
        let manifest = json!({
            "schema_version": SCHEMA,
            "started_unix_ms": start,
            "harness_bench": env!("CARGO_PKG_VERSION"),
            "codex": codex,
            "bun": bun,
            "ademark_revision": harness_bench_replay::ADEMARK_REVISION,
            "os": std::env::consts::OS,
            "arch": std::env::consts::ARCH,
            "memory_kind": memory::KIND,
            "build": if cfg!(debug_assertions) { "debug" } else { "release" },
            "model": crate::environment::MODEL,
            "plan": plan
        });
        fs::write(
            path.join("manifest.json"),
            serde_json::to_vec_pretty(&manifest)?,
        )?;
        Ok(Self {
            samples: BufWriter::new(File::create_new(path.join("samples.jsonl"))?),
            trials: BufWriter::new(File::create_new(path.join("trials.jsonl"))?),
            path,
        })
    }

    pub fn record(&mut self, trial: &Trial) -> Result<()> {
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

    pub fn finish(self, plan: &Plan, trials: &[Trial]) -> Result<()> {
        let summary = Summary {
            schema_version: SCHEMA,
            memory_kind: memory::KIND.to_owned(),
            strategies: plan
                .strategies
                .iter()
                .map(|&s| Row::aggregate(s, trials))
                .collect(),
        };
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
