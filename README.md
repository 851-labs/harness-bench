# harness-bench

Measure how **real Codex app-server processes** behave when you share a server, unload threads, issue concurrent turns or recover from a crash. A Rust Responses API server on loopback supplies predictable replies. Each trial uses a fresh Codex home and empty workspaces. No model account, API key, external replay server or JavaScript runtime is required.

## Quick start

Build v0.4 with Rust 1.88+ and Cargo. To run trials, install the native [Codex CLI](https://github.com/openai/codex). Tested on Apple Silicon macOS with Codex 0.178.0.

```sh
cargo install --locked --path .
harness-bench run --suite lifecycle --sessions 4 --turns 3 --output results/baseline
harness-bench report results/baseline
```

To run directly from the checkout, use `cargo run --locked --release -- run`. The default suite is lifecycle. Use `--codex /path/to/codex` if Codex is outside PATH. The `--harness codex` selector is optional. Codex is the only supported harness in v0.4.

## Choose a suite

| Suite | Question | What to look at |
| --- | --- | --- |
| [lifecycle](docs/methodology.md) | What does each prompt pay for process and thread setup? | First text, follow-up p95, starts, service time, footprint |
| [idle](docs/idle.md) | When is releasing a thread or process worth the cost of restoring it? | First prompt after a pause, CPU, retained MiB, MiB-seconds |
| [concurrency](docs/concurrency.md) | Can one slow, cancelled or crashed session delay other sessions? | Throughput, peer latency, interrupt time, recovery, peak overlap |
| [workloads](docs/workloads.md) | What changes with paced output, large histories, tools and failed requests? | Stream duration, tool calls, error detection and recovery |

```sh
# Compare leaving sessions warm with releasing resources after 500 ms.
harness-bench run --suite idle --sessions 8 --idle-ms 0,1000 --idle-after-ms 500

# Compare one shared server with a two-process pool.
harness-bench run --suite concurrency --sessions 8 --concurrency 2,4,8 \
  --strategy shared,bounded-pool --pool-size 2

# Compare the same echo tool through two different protocols.
harness-bench run --suite workloads --scenario tool,mcp --strategy shared,per-turn

# Inspect the full idle matrix without starting Codex or writing files.
harness-bench run --suite idle --sweep --dry-run
```

Use `harness-bench run --help` for all options. Comma-separated lists expand into separate cases. Each strategy runs the same cases. For example, `--sessions 4,8 --history short,long` creates four cases. The full idle sweep schedules **6 hours 35 minutes** of waiting with the default policies and one repetition. The other examples above take much less time.

## Compare process lifetimes

| Strategy | App-server lifetime | What happens on the next prompt |
| --- | --- | --- |
| `per-turn` | One process per prompt | Launch a new server and resume by saved thread ID |
| `per-session` | One process per conversation | Use the same loaded thread |
| `per-workspace` | One process per workspace | Route to that workspace's server |
| `shared` | One process per trial | Use the loaded thread on the shared server |
| `shared-evict` | One process per trial | Resume after an explicit unload |

The lifecycle suite sends prompts sequentially in round-robin order. Defaults are four sessions, two workspaces, three prompts per conversation and five repetitions. The starting strategy rotates on each repetition. Use a repeat count divisible by the number of strategies for balanced ordering.

**First** and **Follow-up** show median milliseconds to first text, including setup. **p95** appears after 20 follow-up samples. **ms/turn** includes release and final shutdown. **Starts** counts launches per trial and **Live** shows the maximum number of servers. **Max MiB** and **End MiB** show medians of the largest and final sampled footprints across trials. See the [timing definitions](docs/methodology.md) for details.

## Results

Use a new output directory for each run. The default is `results/<timestamp>-<pid>`. Results stay local and are ignored by Git.

| File | Contents |
| --- | --- |
| `manifest.json` | Resolved plans, versions, OS, architecture, model, replay engine, build and memory method |
| `samples.jsonl` | Successful turns with timestamps relative to the prompt or wave, server PIDs, stream counters and memory |
| `trials.jsonl` | Validated trials with replay counters, shutdown time and suite-specific measurements |
| `idle.jsonl` | Time series for the idle suite |
| `summary.json` | Comparison grouped by case and strategy, published only after the run succeeds |

Join records by `case_id`, `strategy` and `repeat`. The report command reads the saved summary without launching Codex and supports old v0.1 summaries. Pressing Ctrl-C ends a run and leaves the previously recorded trials available for inspection. A failed or interrupted run has no final summary.

Compare runs on the same host with matching versions, replay settings and machine load. Memory includes launched Codex PIDs only. macOS reports physical footprint and Linux reports RSS. A wrapper that spawns Codex can cause the benchmark to measure the wrapper. The runner and any MCP subprocesses are outside those measurements. Trials use isolated configuration and a local provider, but do not enforce an OS network sandbox. Use a trusted native executable.

## Development

```sh
cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
# Include live tests with Codex on PATH. The crash scenario kills a benchmark-owned child.
cargo test --workspace --locked -- --include-ignored
cargo tree --workspace --locked --depth 1
```

- [Codex client](crates/codex/src/lib.rs) handles stdio, streaming, tool requests and [concurrent turns](crates/codex/src/batch.rs).
- [Replay](crates/replay/src/lib.rs) checks the [transcript](crates/replay/src/protocol.rs) and streams Responses API events. The [MCP fixture](src/mock_mcp.rs) is a mode of this binary.
- [Plans](src/plan.rs), [policies](src/policy.rs), [serial trials](src/trial.rs) and [concurrent trials](src/concurrency.rs) define the workload. [Reporting](src/report.rs) aggregates the results.

The workspace uses `serde` and `serde_json` for records and messages, `tokio` for child processes, timeouts and cancellation, `anyhow` for error context and `libc` for resource measurements on macOS and Linux. Replay uses the standard library and `serde_json`.

The [ADEMark replay server](https://github.com/zqkra/ademark/tree/eb03592b4bd622a1a50d0f75c0cb9a7fd17ea2e6/bench/replay) inspired this approach. This project implements its own workload and measures the harness independently of any desktop application.

## License

[MIT](LICENSE) © 2026 851 Labs.
