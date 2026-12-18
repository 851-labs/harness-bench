mod cli;
mod concurrency;
mod environment;
mod harness;
mod idle;
mod memory;
mod mock_mcp;
mod node;
mod plan;
mod policy;
mod report;
mod scratch;
#[cfg(test)]
mod sdk_bench;
#[cfg(test)]
mod sdk_replay;
mod trial;
mod workload;

use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use cli::{Action, Run};
use plan::Plan;

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == mock_mcp::ARG)
    {
        return Ok(mock_mcp::serve()?);
    }
    match cli::parse() {
        Action::Print(text) => {
            println!("{text}");
            Ok(())
        }
        Action::Run(args) => tokio::select! {
            result = run(args) => result,
            signal = tokio::signal::ctrl_c() => {
                signal?;
                bail!("interrupted. Only completed trials have been saved")
            }
        },
        Action::Report { directory } => report::read(&directory),
        Action::Export {
            directories,
            output,
        } => report::export::publish(&directories, output.as_deref()),
    }
}

async fn run(args: Run) -> Result<()> {
    let plans = &args.plans;
    let total: usize = plans.iter().map(Plan::trials).sum();
    if args.dry_run {
        let waits: u128 = plans
            .iter()
            .map(|p| p.idle_ms as u128 * p.trials() as u128)
            .sum();
        println!(
            "{}",
            serde_json::to_string_pretty(&serde_json::json!({
                "harness":plans[0].harness, "driver":plans[0].driver, "trials":total, "scheduled_idle_ms": waits, "plans":plans
            }))?
        );
        return Ok(());
    }
    let started = SystemTime::now()
        .duration_since(SystemTime::UNIX_EPOCH)?
        .as_millis();
    let output = args
        .output
        .unwrap_or_else(|| PathBuf::from(format!("results/{started}-{}", std::process::id())));
    ensure!(
        !output.try_exists()?,
        "{} already exists. Use a new output directory",
        output.display()
    );
    let mut binary = args.binary;
    if binary.components().count() > 1 {
        binary = std::path::absolute(binary)?;
    }
    let version = environment::version(plans[0].harness, &binary).await?;
    let mut output = report::Output::new(output, plans, started, &version)?;
    eprintln!(
        "{version} · {} driver · local Rust replay · {} case(s)",
        plans[0].driver.name(),
        plans.len()
    );
    let mut done = 0;
    for plan in plans {
        eprintln!("Case {} · {}", plan.case_id, plan.label());
        let mut trials = Vec::new();
        for repeat in 1..=plan.repeats {
            for strategy in plan.order(repeat) {
                eprintln!(
                    "[{}/{}] {} (repeat {repeat})",
                    done + 1,
                    total,
                    strategy.name()
                );
                let trial = trial::run(plan, repeat, strategy, &binary)
                    .await
                    .with_context(|| format!("{} trial {repeat} failed", strategy.name()))?;
                output.record(&trial)?;
                trials.push(trial);
                done += 1;
            }
        }
        output.summarize(plan, &trials);
    }
    output.finish()
}
