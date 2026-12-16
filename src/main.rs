mod cli;
mod environment;
mod memory;
mod policy;
mod report;
mod scratch;
mod trial;

use std::path::PathBuf;
use std::time::SystemTime;

use anyhow::{Context, Result, bail, ensure};
use cli::{Action, Run};

#[tokio::main(flavor = "current_thread")]
async fn main() -> Result<()> {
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
    }
}

async fn run(args: Run) -> Result<()> {
    let plan = args.plan;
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
    let mut binary = args.codex;
    if binary.components().count() > 1 {
        binary = std::path::absolute(binary)?;
    }
    let version = environment::codex_version(&binary).await?;
    let mut output = report::Output::new(output, &plan, started, &version)?;
    eprintln!(
        "{version} · local Rust replay · sessions={} turns={} workspaces={}",
        plan.sessions, plan.turns, plan.workspaces
    );
    let mut trials = Vec::new();
    for repeat in 1..=plan.repeats {
        for strategy in plan.order(repeat) {
            eprintln!(
                "[{}/{}] {} (repeat {repeat})",
                trials.len() + 1,
                plan.repeats * plan.strategies.len(),
                strategy.name()
            );
            let trial = trial::run(&plan, repeat, strategy, &binary)
                .await
                .with_context(|| format!("{} trial {repeat} failed", strategy.name()))?;
            output.record(&trial)?;
            trials.push(trial);
        }
    }
    output.finish(&plan, &trials)
}
