# lil-harness-kit

[Session manager](docs/session-manager.md) · [Low-level adapters](docs/adapters.md) · [View benchmarks](https://harness-kit.lil.tech/) · [Methodology](docs/methodology.md)

Run **Codex and Claude Code** from a TypeScript app with one session API. Use the Rust `harness-bench` CLI to measure those adapters and the native clients for Codex, Claude Code and OpenCode. Local replay checks the conversation history and streams deterministic replies without a model account or API key.

## Run a conversation

Use Node.js 22.14+ and put the CLI you want to use on PATH. The manager and Codex adapter have no external runtime dependencies. To try v0.7 from this checkout, run `npm ci && npm pack --workspace @lil-tech/harness-kit`, then install the resulting tarball in your app.

```sh
npm install /path/to/lil-tech-harness-kit-0.7.0.tgz
# Add this only for Claude Code
npm install @anthropic-ai/claude-agent-sdk@^0.3.348
```

**Application calls use the CLI's own account and can incur charges.** For local replay, skip to [benchmark the adapters](#benchmark-the-adapters).

```ts
import { createSessionManager } from "@lil-tech/harness-kit"
import { createCodex } from "@lil-tech/harness-kit/codex"

const manager = createSessionManager({ adapters: { codex: createCodex } })
try {
  const session = manager.session({ id: "chat-42", agent: "codex", cwd: process.cwd() })
  const turn = session.prompt("Explain the entry point")
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }
  const result = await turn.result
  if (result.status === "failed") console.error(result.error.message)
} finally {
  await manager.close()
}
```

Keep the manager alive across requests within one account. The same chat can run a follow-up after its worker has been released. For Claude Code, register `claude: createClaudeCode` from `@lil-tech/harness-kit/claude-code` and use `agent: "claude"`.

See [policies, storage and event subscriptions](docs/session-manager.md) for the application API. Use the [low-level adapters](docs/adapters.md) directly if your app already owns process placement and session storage.

## Benchmark the adapters

Install Rust 1.88+ and the native CLIs. Run these commands from the checkout.

```sh
npm ci
npm run build
cargo run --locked --release -- run --harness codex --driver typescript --strategy shared
cargo run --locked --release -- run --harness claude --driver typescript
cargo run --locked --release -- run --harness claude --driver typescript-cli

# Six interleaved rounds for Codex and Claude Code, including native controls.
npm run bench:adapters -- results/comparison

# Compare the session manager with manual use of the same adapters.
npm run bench:manager -- results/manager
```

`typescript-cli` is a private direct Claude CLI control for measuring the SDK. See [the manager comparison](docs/manager-benchmark.md) and [driver methodology](docs/methodology.md#typescript-drivers) for supported cases, clocks and memory accounting.

## Quick start

The default Rust driver needs Rust 1.88+, Cargo and the selected native executable. It runs independently of Node and npm. The published baseline used Apple Silicon macOS with Codex 0.178.0, Claude Code 2.1.348 and OpenCode 2.5.1.

```sh
cargo install --locked --path .
harness-bench run --harness codex --output results/codex
harness-bench run --harness claude --output results/claude
harness-bench run --harness opencode --output results/opencode
harness-bench report results/claude
```

To run from the checkout, use `cargo run --locked --release -- run`. The defaults are Codex and the lifecycle suite. Supply a binary outside PATH with `--codex PATH`, `--claude PATH` or `--opencode PATH` alongside its matching `--harness`. Use `--dry-run` to inspect the plan without launching a CLI.

## Native harness support

| CLI | Transport | Lifecycle | Idle | Concurrency | Workloads |
| --- | --- | --- | --- | --- | --- |
| [Codex](https://github.com/openai/codex) | app-server over stdio | All five | All five | All four scenarios | All seven |
| [Claude Code](https://code.claude.com/docs/en/cli-reference) | Bidirectional stream-json | Per turn or per session | Keep alive or stop after idle | Per session, excluding crash | Text, stream, long context, MCP |
| [OpenCode v2](https://opencode.ai/docs/cli/acp/) | ACP over stdio | All five | All five | All four scenarios | Text, stream, long context, MCP, provider error |

Each suite defaults to supported cases. Unsupported requests fail during planning. Claude Code uses one process per conversation for persistent strategies. OpenCode starts a private server with each ACP client. Its `session/close` detaches the conversation without guaranteeing memory reclamation. See [adapter details](docs/methodology.md#execution).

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

# Compare the same echo tool through two different protocols in Codex.
harness-bench run --suite workloads --scenario tool,mcp --strategy shared,per-turn

# Inspect the full idle matrix without starting Codex or writing files.
harness-bench run --suite idle --sweep --dry-run
```

Use `harness-bench run --help` for all options. Comma-separated lists expand into separate cases. Each strategy runs the same cases. For example, `--sessions 4,8 --history short,long` creates four cases. The five-policy idle sweep schedules **6 hours 35 minutes** of waiting with the default policies and one repetition. The other examples above take much less time.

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

Join records by `case_id`, `strategy` and `repeat`. The report command reads the saved summary without launching any harness and supports old v0.1 summaries. Pressing Ctrl-C ends a run and leaves the previously recorded trials available for inspection. A failed or interrupted run has no final summary.

Compare runs on the same host with matching versions, replay settings and machine load. Memory includes the launched CLI and, for OpenCode, its private server. macOS reports physical footprint and Linux reports RSS. The runner and MCP subprocesses are excluded. Trials isolate user configuration and use loopback replay. They do not enforce an OS network sandbox. Use trusted native executables.

## Publish results

```sh
harness-bench export --output site/benchmarks.json results/codex results/claude results/opencode
cd site
npm ci
npm run build
npm run preview
```

The [site](site/) uses TanStack Start to render static pages from one [aggregate JSON file](site/benchmarks.json). Exports currently accept native Rust runs only. Keep TypeScript comparisons local with `harness-bench report`. Push the reviewed export to `main` to publish it via Cloudflare Workers Builds. See [publishing](docs/publishing.md) for the collection script, validation checks and deployment settings.

## Development

```sh
npm ci
npm test
npm run test:package  # Install the tarball in an isolated app
npm run format:check
npm run test:live  # Node, Codex and Claude Code with loopback replay

cargo fmt --all --check
cargo clippy --workspace --locked --all-targets -- -D warnings
cargo test --workspace --locked
# All live tests need the built TS package and all three CLIs on PATH.
cargo test --workspace --locked -- --include-ignored --test-threads=1
cargo tree --workspace --locked --depth 1
```

- [Harness selection](src/harness.rs) routes to the [Codex](crates/clients/src/codex/mod.rs), [Claude Code](crates/clients/src/claude.rs) and [OpenCode](crates/clients/src/opencode.rs) clients.
- [Replay](crates/replay/src/lib.rs) checks transcripts and streams [Responses](crates/replay/src/protocol.rs) or [Messages](crates/replay/src/messages.rs) events. The [MCP fixture](src/mock_mcp.rs) is a mode of this binary.
- [Plans](src/plan.rs), [policies](src/policy.rs), [serial trials](src/trial.rs) and [concurrent trials](src/concurrency.rs) define the workload. [Reporting](src/report.rs) aggregates the results.

The workspace uses `serde` and `serde_json` for records and messages, `tokio` for child processes, timeouts and cancellation, `anyhow` for error context and `libc` for resource measurements and child cleanup on macOS and Linux. Replay uses the standard library and `serde_json`.

## License

[MIT](LICENSE) © 2026 851 Labs.
