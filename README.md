# harness-bench

Compare how a coding agent uses time and memory when you change the lifetime of its processes and conversations.

Version 0.3 runs the **real Codex CLI** against a local Responses API server built into the benchmark. Each trial gets empty workspaces and a temporary Codex home. The server checks the conversation history and streams a predictable reply. You can measure launch, resume and teardown without a model API key, a ChatGPT login or a live model.

## Quick start

Build with Rust 1.88+ and Cargo. The only external executable needed to run trials is a native [Codex CLI](https://github.com/openai/codex). Tested on Apple Silicon macOS with Codex 0.178.0.

```sh
cargo run --locked --release -- run
```

The default lifecycle suite compares five policies. Each trial sends three prompts to each of four conversations distributed across two empty workspaces. Five repetitions give each policy one turn at the front of the run order. The CLI prints a comparison and writes a new directory under `results/`.

To compare just the cost of unloading a conversation, run the following from the repo root.

```sh
cargo build --release --locked
./target/release/harness-bench run \
  --strategy shared,shared-evict \
  --sessions 8 --workspaces 2 --turns 4 --repeats 6 \
  --output results/eviction
./target/release/harness-bench report results/eviction
```

Use a new output path for each run. Run `harness-bench run --help` for all options, including `--codex /path/to/codex` if Codex is outside your PATH. You can also install the binary with `cargo install --locked --path .`.

## Idle and history tests

```sh
harness-bench run --suite idle --sessions 8 --idle-ms 0,1000 --idle-after-ms 500
harness-bench run --suite idle --sweep --dry-run
```

The [idle suite](docs/idle.md) measures CPU, MiB-seconds and restoration after a pause. The full sweep schedules over six hours of idle time. Use `--dry-run` to inspect it first. The `--history` option sets the initial context for each session. Short adds no padding, medium adds 16 KiB of generated source text and long adds 128 KiB. The replay server checks that the original context survives every resume.

## Concurrent sessions

```sh
harness-bench run --suite concurrency --sessions 8 --concurrency 4,8 --strategy shared,bounded-pool
```

The [concurrency suite](docs/concurrency.md) runs simultaneous turns, checks whether a slow turn delays its peers, interrupts a stream and recovers from a deliberately terminated benchmark-owned child. Select `--scenario steady` for a throughput-only run.

## What changes between lifecycle trials?

| Strategy | App-server lifetime | What happens on the next prompt |
| --- | --- | --- |
| `per-turn` | One process per prompt | Launch a new server and resume by saved thread ID |
| `per-session` | One process per conversation | Use the same loaded thread |
| `per-workspace` | One process per workspace | Route the prompt to that workspace's server |
| `shared` | One process for the trial | Use the loaded thread on the shared server |
| `shared-evict` | One process for the trial | Resume the thread after an explicit unload |

All lifecycle policies send prompts sequentially in the same round-robin order. The runner waits for the current turn to finish before submitting the next prompt. This isolates lifecycle overhead. Use a separate suite for idle time.

## Read the table

| Column | Interpretation |
| --- | --- |
| First / Follow-up | Median milliseconds from the start of handling a prompt to its first nonempty assistant text, including any launch, initialization and thread setup |
| p95 | Follow-up latency at the 95th percentile. Shown with at least 20 follow-up samples per strategy |
| ms/turn | Mean time through turn completion and release, including a share of final shutdown time |
| Starts / Live | Server launches per trial and the maximum number of live servers |
| Max MiB / End MiB | Median of each trial's largest sampled footprint and its final footprint before shutdown |

Memory covers the launched Codex PIDs only. Use the native binary for this measurement. A wrapper that spawns another process can cause the runner to measure the wrapper. The macOS metric is physical footprint. The Linux implementation reads RSS. Compare results on the same host with the same binary versions and machine load.

## Run artifacts

- `manifest.json` records the plan, OS, architecture, build profile, executable versions, replay engine and accounting method.
- `samples.jsonl` has one line per turn, including timings, server PID, workspace and memory.
- `trials.jsonl` records completed trials, replay counters and teardown timings.
- `summary.json` contains the comparison. It appears only after the entire run succeeds.

You can use `harness-bench report <directory>` with just the benchmark binary, including for older summaries. Compare timings only across runs using the same replay engine. See [Methodology](docs/methodology.md) for timing boundaries, validation and limitations.

## Development

The workspace uses `serde` and `serde_json` for records and protocol messages, `tokio` for child processes, timeouts and cancellation, and `anyhow` for error context. On macOS and Linux, `libc` provides platform resource measurements. Replay uses only `serde_json` and the Rust standard library. No JavaScript runtime, fixture download or separate server is needed.

```sh
cargo tree --locked --workspace --depth 1
cargo fmt --all --check
cargo clippy --locked --workspace --all-targets -- -D warnings
cargo test --locked --workspace
# Include the end-to-end test with Codex on PATH.
cargo test --locked --workspace -- --include-ignored
```

- [Codex client](crates/codex/src/lib.rs) handles the stdio protocol, thread IDs and streaming.
- [Replay](crates/replay/src/lib.rs) runs on loopback in a worker thread. The [protocol](crates/replay/src/protocol.rs) checks prior turns and generates text events.
- [Policies](src/policy.rs) decide where a thread runs and when to release it.
- [Trials](src/trial.rs) apply each policy to the workload. [Reporting](src/report.rs) aggregates samples.

The [ADEMark replay server](https://github.com/zqkra/ademark/tree/eb03592b4bd622a1a50d0f75c0cb9a7fd17ea2e6/bench/replay) inspired the local replay approach. This independent Rust implementation covers the text-only workload above. ADEMark desktop scores use a different methodology.
