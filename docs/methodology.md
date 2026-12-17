# Lifecycle benchmark methodology

The question for the lifecycle suite is how process placement and thread retention affect a sequence of short conversations. All five strategies use the same Codex app-server client, fixture generator, and clock. Run on an otherwise idle machine. Use the release build and keep the binary versions and workload fixed when comparing results.

## Execution

A **trial** is one strategy running the whole workload once. Each repetition visits all selected strategies. The first strategy moves to the end on each repetition. Use a repeat count divisible by the number of strategies for a balanced ordering. The runner does not flush filesystem caches. The first launch is a new process, and can have warm files in the OS cache.

Each trial creates its own temporary home, Codex configuration and empty directories. All processes within that trial share the same Codex home. Session 1 uses workspace 1, session 2 uses workspace 2, and assignments wrap around. The runner sends turn 1 to each session, then turn 2 to each, and so on. At most one prompt is outstanding at a time. Open conversations can still retain multiple processes.

The runner starts a server only when the next prompt needs one. Each server receives `initialize` and `initialized` once. Each conversation starts with `thread/start`. Reopening one uses `thread/resume` with its saved ID. Loaded conversations only need `turn/start` for a follow-up.

| Strategy | Servers launched per trial | When resources are released |
| --- | ---: | --- |
| per-turn | sessions × turns | Close stdin and wait for process exit after every turn |
| per-session | sessions | Stop all servers at the end of the trial |
| per-workspace | workspaces | Stop all servers at the end of the trial |
| shared | 1 | Stop the shared server at the end of the trial |
| shared-evict | 1 | Unsubscribe after every turn and wait for `thread/closed`. Stop the server at trial end |

The Codex unload delay is set to zero for all strategies. Only `shared-evict` explicitly unsubscribes. It measures immediate eviction, the most aggressive endpoint of a possible idle policy. It does not simulate a specific user think time.

## Local replay

Each trial starts a Rust worker thread on a fresh `127.0.0.1` port before timing begins. In the lifecycle suite Codex sends one HTTP POST to `/v1/responses` per turn. The server accepts length-delimited JSON, emits a server-sent event stream and closes the connection. The default lifecycle response has two text deltas with no artificial delay. The token counts are placeholders. The [workloads suite](workloads.md) adds paced text, tools and provider failures. The server uses the Responses API over HTTP and has no live model fallback.

In the default case each session repeats a single prompt such as `replay:harness-bench-0003`. The prompt omits the turn number. The server reconstructs it from the transcript, checks each earlier answer against the session and its position, and checks that the next turn matches its own request count. For example, the second request must carry the first reply, `harness-bench session=0003 turn=0001`. A fresh thread with a missing history cannot pass as a resume.

The manifest identifies this implementation as `rust-responses-v3`. Local HTTP and stream handling are inside the timed part of a turn. Compare results within one replay version. Earlier Bun/ADEMark and Rust versions used different HTTP handling or replay features.

## Timing and memory

The Rust runner uses a monotonic clock. The start of a sample is immediately before the process lookup for a prompt. A timestamp is taken as each complete JSON line arrives at the client, including notifications sent before the RPC reply.

| Field in `samples.jsonl` | Definition |
| --- | --- |
| `repeat`, `session`, `workspace`, `turn` | One-based positions. Turn numbers are local to a session |
| `strategy`, `pid` | Policy and launched server process ID |
| `server_start_ms` | Process lookup, spawn and initialization when needed, otherwise null |
| `thread_open_ms` | Time in thread start or resume when needed, otherwise null |
| `first_text_ms` | Time from sample start to the first nonempty `item/agentMessage/delta` |
| `turn_complete_ms` | Time from sample start to the successful `turn/completed` notification |
| `release_ms` | Time to unload or stop after completion. Zero when keeping the thread |
| `servers` | Number of live server handles just after completion |
| `server_bytes`, `retained_bytes` | Sum over server PIDs before and after the release action. A kept thread uses the same sample for both |

The first two timing fields are already part of first-text and completion times. Adding them again would double-count setup. The per-turn mean in the terminal sums completion and release times for all samples and adds the final process shutdown times from `trials.jsonl` before dividing by the total number of prompts. It excludes replay startup, creating temporary files, checks between turns, memory sampling and writing results. This is service time, distinct from total elapsed wall time.

For latency, the runner pools samples across trials of a given strategy. It uses the arithmetic midpoint of the two central values for an even-sized median and nearest rank for p95. With fewer than 20 samples it omits p95. Sample counts include repeated observations within a trial, so they are not independent statistical replicates.

For memory, the runner takes the maximum observed before or after release in each trial and reports the median of those maxima. The end column uses the last post-release sample of each trial, before final process teardown. Snapshots can miss transient peaks. A process can hold on to allocated memory after an unload.

- macOS uses the per-process `ri_phys_footprint` from `proc_pid_rusage`.
- Linux sums `VmRSS` from `/proc/<pid>/status`. This can count shared pages multiple times.
- Missing readings appear as null in JSON and a dash in the table. An empty set of processes contributes zero.

The runner (including its replay thread) and descendants of each launched PID are excluded. Use a native Codex executable. A shell or Node launcher that keeps running between the benchmark and Codex changes what gets measured.

## Validation and isolation

Codex processes start with a restricted environment and temporary `HOME`, `CODEX_HOME`, and working directory. The configuration selects the replay provider, disables plugins, apps and shell snapshots, and uses read-only threads. The runner checks the selected provider before submitting text. No model login is required. These controls isolate ordinary local runs, but are not an OS network sandbox. Use trusted executables.

Every prompt must return the correct text for its thread and turn. Unexpected server requests, protocol errors, timeouts, failed turns, mismatched IDs and incorrect replay counts fail the run. The runner stops the replay worker and checks every session's request count before appending a trial to the JSONL outputs. The summary appears atomically after all trials succeed.

If a run fails, inspect the error and the last completed trial. Use a new output directory for the retry. To reproduce one failure, pass only its strategy, set `--repeats 1`, and keep the settings shown for the failed case in the manifest, including suite, scenario, history and replay delays.

## Interpretation

The lifecycle suite isolates serial prompts. Use the [idle](idle.md), [concurrency](concurrency.md) and [workloads](workloads.md) suites to vary these conditions. None of the suites measure model inference or a desktop UI. To evaluate an idle policy for a particular application, measure that application's background tools and the distribution of time between prompts as well.
