# Benchmark methodology

Each harness uses its native session protocol with a common fixture generator and clock. See the [benchmark guide](benchmarks.md#quick-start) for installation and examples. Run on an otherwise idle machine. Use the release build and keep the binary versions and workload fixed when comparing results.

## Harnesses

All four suites use the same transports and local replay engines. Each worker includes the processes listed for its agent.

| Agent | Transport | Replay engine | Processes included in memory and CPU |
| --- | --- | --- | --- |
| Codex | `app-server` over stdio | `rust-responses-v3` | Codex app-server |
| Claude Code | Bidirectional `stream-json` | `rust-messages-v1` | Claude Code CLI |
| OpenCode v2 | `acp` over stdio | `rust-messages-v1` | ACP client and private server |
| Gemini CLI | `--acp` over stdio | `rust-generate-content-v1` | Gemini CLI process, including its own Node runtime |
| Antigravity | `acp` over stdio | `rust-generate-content-v1` | Antigravity CLI |

The runner excludes itself, the replay thread and MCP helpers. If it cannot identify the OpenCode client's private server unambiguously, it reports a missing measurement. Use native binaries to avoid measuring launcher scripts.

## TypeScript drivers

The default `--driver rust` talks directly to each CLI. The optional [TypeScript adapters](adapters.md) use the same Rust plans, temporary homes, loopback server, expected transcripts, timers and result checks. Build the package and Node host with `bun install --frozen-lockfile && bun run build` in the checkout used to build the Rust binary.

| Driver | Codex | Claude Code | OpenCode, Gemini CLI and Antigravity |
| --- | --- | --- | --- |
| `rust` | Native app-server client | Native stream-json client | Direct ACP v1 client |
| `typescript` | `@lil-tech/harness-kit/codex` | `@lil-tech/harness-kit/claude-code` using the Agent SDK | `@lil-tech/harness-kit/acp` |
| `typescript-cli` | Unavailable | Benchmark-only stream-json control in Node | Unavailable |
| `typescript-primitives` | Manual native session map | Manual native session map with the Agent SDK | Manual native session map using `acp` |
| `typescript-manager` | `createSessionManager` | `createSessionManager` with the Agent SDK | `createSessionManager` with `acp` |

The `typescript` and `typescript-cli` drivers support the agent's lifecycle and idle strategies, steady load, head-of-line blocking, cancellation, text, streaming, long context and MCP. The crash, dynamic tool, provider-error and disconnect probes use native clients. The GenerateContent fixture supports text, streaming and long context. Only Codex, Claude Code and OpenCode have MCP fixtures. Check the resolved plan with `--dry-run`. Site exports keep the native baseline separate.

The two [application drivers](manager-benchmark.md) move session ownership into TypeScript. They support lifecycle, concurrency and workloads. Rust sends logical chat IDs and checks the observed native session lifetimes. The Node clock includes session lookup, any native setup and automatic eviction. The standard `typescript` driver retains Rust-controlled placement and separate open commands.

Rust launches one [Node host](../bench/src/host.ts) per trial. It stays up through CLI restarts. A worker in the host owns one adapter instance. Codex and the three tested ACP agents can multiplex sessions within that instance. Each Claude conversation uses a separate process. The [bridge](../src/node.rs) routes simultaneous commands by ID, checks the worker, session and turn, and passes streamed text and tool receipts back through Rust validation. The direct Claude control uses the same fixture and host as the SDK adapter.

| Measurement | Boundary |
| --- | --- |
| `first_text_ms`, `turn_complete_ms` | Rust prompt or wave start until Rust receives the first text or terminal frame. Includes bridge traffic and any setup inside that interval |
| `stream.adapter_first_text_ms`, `stream.adapter_complete_ms` | Inside Node, from the prompt request until the host observes text or completes event and result handling. Includes opening the session only for the two application drivers |
| `trials.jsonl` → `node.startup_ms`, `node.shutdown_ms` | Host spawn through module imports and handshake, and final host exit after all CLI workers close. Both are outside prompt and service times |
| `node.ping_ms` | Median of five empty request round trips before the trial. This is a control for IPC overhead, with a much smaller payload than a real prompt |
| `node_bytes` | Host memory sampled once per completed turn or concurrent wave. CLI measurements keep their original scope |

`harness-bench report DIRECTORY` shows a second table for Node. Its memory column summarizes each trial's largest sampled host footprint. The Node table pools initial and follow-up turns for the adapter's internal text and completion metrics. Compare like-for-like measurements. Differences between drivers can include scheduling, buffering, wire protocols, SDK options and process setup. Subtracting a ping from the end-to-end time would not isolate the cost of an SDK.

### Matched lifecycle runs

Run `bun run bench:adapters results/comparison` in a clean checkout after `bun install --frozen-lockfile`. Choose a new directory. The [script](../scripts/compare.mjs) uses the release binary and rotates both driver order and strategy order across six rounds. Each trial has four sessions in two workspaces, three turns per session and no replay delay. The script checks versions, retains each individual run and writes `comparison.json` once all 72 trials succeed.

The table reports the median across six trial values. A trial contributes the median initial time from four turns, the median follow-up from eight turns, the mean service time per turn and each process group's maximum sampled footprint. Boot and ping measure the separate Node host. Small differences on a single host can reflect ordinary run-to-run variation.

Run `bun run bench:acp results/acp` for [the ACP comparison](acp-benchmark.md). It exercises four drivers and four launch strategies on the same three agents. A warm-up block precedes eight measured blocks per agent. Each driver and each strategy occupies every position twice. For each trial the script checks the exact sequence of workspaces, native process reuse, opens, streamed bytes and replay counts. `cold_ms` takes the first prompt in a fresh process. `first_ms` includes all four initial prompts, some of which reuse a running process.

The script then runs the manager with four simultaneous chats on a shared worker and on four separate workers. Each trial uses a fresh home. The first handshake on a factory completes before other workers launch, so an agent can initialize its shared state. The overall throughput includes this cost. Warm throughput uses only the five subsequent waves. The [exporter](../scripts/export-acp.mjs) checks process counts, replay receipts, wave membership counts and the CLI summary.

## Execution

The lifecycle suite measures how process placement and thread retention affect a sequence of short conversations. See [idle](idle.md), [concurrency](concurrency.md) and [workloads](workloads.md) for the other suites.

A **trial** is one strategy running the whole workload once. Each repetition visits all selected strategies. The first strategy moves to the end on each repetition. Use a repeat count divisible by the number of strategies for a balanced ordering. The runner does not flush filesystem caches. The first launch is a new process, and can have warm files in the OS cache.

Each trial creates its own temporary home, harness configuration and empty directories. All processes within that trial share the same isolated state. Session 1 uses workspace 1, session 2 uses workspace 2, and assignments wrap around. The runner sends turn 1 to each session, then turn 2 to each, and so on. At most one prompt is outstanding at a time. Open conversations can still retain multiple processes.

The runner starts a worker only when the next prompt needs it. The session boundaries depend on the CLI.

- **Codex** uses `codex app-server` over stdio. The client initializes the server, starts or resumes a thread by ID and sends `turn/start`. It waits for `thread/closed` after unsubscribing.
- **Claude Code** uses `claude --bare --print` with streaming JSON in both directions, partial messages and an initialization handshake. It assigns a UUID within the trial and passes `--resume` on restart. A stream owns one conversation, so sharing strategies are unavailable. Launch includes the session flags. Opening the handle is bookkeeping and should not be compared to an RPC. A turn requires matching session IDs, streamed text and a successful final result.
- **OpenCode v2** uses `opencode acp` with a private local server. The driver checks the selected model on `session/new` or `session/resume`, sends `session/prompt` and checks the terminal stop reason. `session/close` detaches the handle. A later resume uses the same saved ID. A detached session can remain cached in the underlying server.
- **Gemini CLI** uses `gemini --acp`. With the tested version, `session/load` replays past messages before the response. Both drivers keep this transcript out of the measured answer. The CLI reads an isolated settings file and the runner disables its extra relaunch.
- **Antigravity** uses `agy acp --disable-telemetry`. Both drivers select `gemini-api-key` with a dummy key. The ACP model ID `gemini-3.1-pro` maps to `gemini-3.1-pro-preview` on the replay endpoint. The agent restores via `session/resume`.

| Strategy | Servers launched per trial | When resources are released |
| --- | ---: | --- |
| per-turn | sessions × turns | Close stdin and wait for process exit after every turn |
| per-session | sessions | Stop all servers at the end of the trial |
| per-workspace | workspaces | Stop all servers at the end of the trial |
| shared | 1 | Stop the shared server at the end of the trial |
| shared-evict | 1 | Detach after each turn using Codex unsubscribe or ACP `session/close`. Stop the server at trial end |

The Codex unload delay is set to zero for all strategies. Only `shared-evict` explicitly unsubscribes. It measures immediate eviction, the most aggressive endpoint of a possible idle policy. It does not simulate a specific user think time.

## Local replay

Each trial starts a Rust worker thread on a fresh `127.0.0.1` port before timing begins. Each lifecycle turn sends one conversation POST. Codex uses `/v1/responses`. Claude Code and OpenCode use `/v1/messages`. Gemini CLI and Antigravity use `/v1beta/models/{model}:streamGenerateContent?alt=sse`. The server accepts length-delimited JSON, emits a server-sent event stream and closes the connection. The default lifecycle response has two text deltas with no artificial delay. The token counts are placeholders. The [workloads suite](workloads.md) adds paced text, tools and provider failures. The server has no live model fallback.

In the default case each session repeats a single prompt such as `replay:harness-bench-0003`. The prompt omits the turn number. The server reconstructs it from the transcript, checks each earlier answer against the session and its position, and checks that the next turn matches its own request count. For example, the second request must carry the first reply, `harness-bench session=0003 turn=0001`. A fresh thread with a missing history cannot pass as a resume.

The [GenerateContent fixture](../crates/replay/src/generate.rs) checks alternating user and model content, including Gemini's initial session context and Antigravity's request wrapper and process restart notice. Antigravity also sends a title request on the first prompt of each chat. Replay validates that request separately. It counts under `title_requests` and cannot satisfy a turn or inflate measured prompt concurrency. The CLI's time spent generating a title still affects wall-clock results.

The manifest identifies the replay engine as `rust-responses-v3`, `rust-messages-v1` or `rust-generate-content-v1`. All three return the same text with the same programmed delays. Client setup, system prompts, provider request sizes, event batching, serialization and loopback HTTP overhead vary by CLI. Compare process policies within a harness first. Cross-harness results describe these specific integrations.

## Timing and memory

The Rust runner uses a monotonic clock. The start of a sample is immediately before the process lookup for a prompt. A timestamp is taken as each complete JSON line arrives at the client, including notifications sent before the RPC reply.

| Field in `samples.jsonl` | Definition |
| --- | --- |
| `repeat`, `session`, `workspace`, `turn` | One-based positions. Turn numbers are local to a session |
| `strategy`, `pid` | Policy and launched server process ID |
| `server_start_ms` | Process lookup, spawn and initialization when needed, otherwise null |
| `thread_open_ms` | Time in thread start or resume when needed, otherwise null |
| `first_text_ms` | Time from sample start to the first nonempty text delta exposed by the harness |
| `turn_complete_ms` | Time from sample start to the successful terminal event or RPC response |
| `release_ms` | Time to unload or stop after completion. Zero when keeping the thread |
| `servers` | Number of live server handles just after completion |
| `server_bytes`, `retained_bytes` | Sum over server PIDs before and after the release action. A kept thread uses the same sample for both |

The first two timing fields are already part of first-text and completion times. Adding them again would double-count setup. The per-turn mean in the terminal sums completion and release times for all samples and adds the final process shutdown times from `trials.jsonl` before dividing by the total number of prompts. It excludes replay startup, creating temporary files, checks between turns, memory sampling and writing results. This is service time, distinct from total elapsed wall time.

For latency, the runner pools samples across trials of a given strategy. It uses the arithmetic midpoint of the two central values for an even-sized median and nearest rank for p95. With fewer than 20 samples it omits p95. Sample counts include repeated observations within a trial, so they are not independent statistical replicates.

For memory, the runner takes the maximum observed before or after release in each trial and reports the median of those maxima. The end column uses the last post-release sample of each trial, before final process teardown. Snapshots can miss transient peaks. A process can hold on to allocated memory after an unload.

- macOS uses the per-process `ri_phys_footprint` from `proc_pid_rusage`.
- Linux sums `VmRSS` from `/proc/<pid>/status`. This can count shared pages multiple times.
- Missing readings appear as null in JSON and a dash in the table. An empty set of processes contributes zero.

The `servers` count is the number of [workers](#harnesses). The OpenCode client and its direct server child count as one worker.

## Validation and isolation

The runner clears the inherited environment, sets a private `HOME` and working directories and points the provider at loopback. Codex uses a temporary `CODEX_HOME` with plugins, apps and shell snapshots disabled. Claude Code uses an isolated `CLAUDE_CONFIG_DIR`, no built-in tools, a fixed system prompt and explicit MCP configuration. OpenCode uses isolated XDG paths, a custom provider, disabled title generation and a local database. Both Messages clients use dummy credentials. Gemini CLI and Antigravity receive `GOOGLE_GEMINI_BASE_URL` pointing at the private loopback server and a dummy `GEMINI_API_KEY`. Unexpected permission requests fail the trial. These controls do not enforce an OS network sandbox. Use trusted executables.

Every prompt must return the correct text for its thread and turn. Unexpected server requests, protocol errors, timeouts, failed turns, mismatched IDs and incorrect replay counts fail the run. The runner stops the replay worker and checks every session's request count before appending a trial to the JSONL outputs. The summary appears atomically after all trials succeed.

If a run fails, inspect the error and the last completed trial. Use a new output directory for the retry. To reproduce one failure, pass only its strategy, set `--repeats 1`, and keep the settings shown for the failed case in the manifest, including suite, scenario, history and replay delays.

## Interpretation

The lifecycle suite isolates serial prompts. Use the [idle](idle.md), [concurrency](concurrency.md) and [workloads](workloads.md) suites to vary these conditions. None of the suites measure model inference or a desktop UI. To evaluate an idle policy for a particular application, measure that application's background tools and the distribution of time between prompts as well.
