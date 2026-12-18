# Session manager vs low-level primitives

Run the same conversations using two TypeScript applications. One calls `createSessionManager`. The other manages the same public harness factories directly, with maps of workers, sessions and saved references. Both use the same adapters, CLIs, event reader and Rust loopback replay.

See the [December 2026 rerun](lifetime-results.md) for updated results across Codex, Claude Code and three ACP clients.

## v0.7 results

Use the manager by default for interactive apps. In these trials the decision to keep a chat warm had a much larger effect on follow-up latency than the choice of API.

The table shows **milliseconds to first text on a follow-up**. Each row contains 12 pairs of release trials from commit `5dc35f3`. That covers 192 measured trials and 3,456 validated turns, excluding 16 warm-ups. The last two columns summarize the differences within individual pairs. Positive change means the manager took longer.

| Agent | Case | Primitives | Manager | Paired change | MAD |
| --- | --- | ---: | ---: | ---: | ---: |
| Codex | Warm | 5.54 | 5.71 | +0.19 | 0.07 |
| Codex | Evict | 11.46 | 11.42 | +0.06 | 0.25 |
| Codex | Parallel | 61.89 | 62.17 | +0.18 | 0.67 |
| Codex | Stream | 6.05 | 6.08 | +0.05 | 0.07 |
| Claude Code | Warm | 2.65 | 2.69 | -0.01 | 0.06 |
| Claude Code | Evict | 64.51 | 64.79 | -0.26 | 1.18 |
| Claude Code | Parallel | 57.91 | 57.83 | -0.03 | 0.37 |
| Claude Code | Stream | 3.70 | 3.62 | -0.12 | 0.22 |

**Process lifetime.** With a two-session budget and four chats in rotation, every follow-up missed the cache. Both APIs performed eight resumes on one Codex app-server. Claude Code launched 12 processes across 12 turns, compared with four processes when warm. The manager's median maximum sampled Claude CLI footprint fell from 149.9 to 75.3 MiB. Follow-ups rose from 2.69 to 64.79 ms.

**Concurrency.** With four parallel chats and a 50 ms replay delay, warm Codex throughput was 56.52 turns/s with primitives and 56.32 with the manager. Claude Code measured 65.11 and 65.20 turns/s respectively. Across all eight cases the median paired increase in the maximum sampled Node footprint ranged from 0.06 to 0.24 MiB. These are post-turn samples of macOS physical footprint. They can miss temporary peaks.

**In-process control.** With two text chunks, a completed turn cost 0.92 µs using primitives and 2.58 µs using the manager. The median paired increase was 1.13 µs. With 64 chunks those times were 8.64 and 16.36 µs, with a paired increase of 7.57 µs. Real CLI timings include native work, scheduling and IPC. Their differences cannot be attributed entirely to the manager.

Measured on one Apple M4 Max running macOS 27.2.1 arm64, Node 26.15.0, Codex CLI 0.178.0, Claude Code 2.1.348 and Claude Agent SDK 0.3.348. The replay uses no live model. Results describe these local traces, including the cost of the in-memory reference store. Production storage latency, longer idle gaps and different CLI versions can change the trade-off.

### Additional checks

The short warm Codex test showed a 0.19 ms paired increase. To check whether it persisted, a separate run used 20 prompts per chat across 20 measured pairs. Median follow-ups took 5.62 ms with primitives and 5.65 ms with the manager. The median paired change was −0.015 ms with a MAD of 0.073 ms. The manager took longer in nine of the 20 pairs. The short-run gap did not persist consistently.

One extra pair per agent exercised the default idle limit plus one chat in strict rotation. With 33 Codex chats and two turns each, both APIs kept a single server and evicted 34 threads. With five Claude chats and two turns each, both launched ten processes and evicted six. This is a worst case for least-recently-used eviction. If five Claude chats rotate frequently, consider raising the idle limit from four to five when memory allows.

## Reproduce

Install Bun 1.4.5, Node.js 22.14+, Rust 1.88+ and the native Codex and Claude Code executables. Run on an idle machine and choose a new output directory.

```sh
bun install --frozen-lockfile
bun run bench:manager results/manager
```

The [script](../scripts/compare-manager.mjs) builds the release runner and writes the raw runs and `comparison.json` locally. The default is 12 measured pairs per case. Supply an even number of pairs as a second argument for a shorter check, for example `bun run bench:manager results/smoke 2`.

For the longer Codex check, alternate the two drivers with `--harness codex --strategy shared --sessions 4 --workspaces 2 --turns 20 --repeats 1` and discard one warm-up pair. For the capacity checks, use `--turns 2 --repeats 1` with `--harness codex --strategy shared --sessions 33` or `--harness claude --strategy per-session --sessions 5`. Leave `--lru-size` unset.

## What the comparison measures

The [application drivers](../bench/src/application.ts) receive logical chat IDs from Rust. TypeScript owns all opening, reuse, eviction, resume and shutdown decisions. This avoids giving one path extra IPC round trips or using Rust to preselect the manager's workers. Both applications share one Codex process or use a Claude Code process per chat. Each trial has four chats in two workspaces. The agent uses its own history store inside a temporary home. The application reference store is in memory.

| Case | Prompts per chat | Work per trial |
| --- | ---: | --- |
| Warm | 6 | Retain all four sessions and revisit each five times |
| Evict | 3 | Retain two idle sessions, cycling through four. All eight follow-ups resume |
| Stream | 3 | Return 4 KiB in 64-byte replay chunks with no added delay. The CLI may coalesce deltas |
| Parallel | 6 | Submit four chats together with 50 ms to first replay text. Keep all four warm |

Every trial starts a fresh Node host. Each agent and case gets a discarded warm-up pair. The measured pairs alternate execution order. The script rejects different settings, versions, worker placement, native resume counts and eviction traces. The runner validates replies and conversation history. A missing memory sample stays unavailable.

Latency is time to first text, measured in Rust from dispatch through the first text frame. It includes bridge traffic and any native opening or resume. Completion includes automatic eviction and reference writes. Node startup is recorded separately. The script takes each trial's median follow-up latency, then the median across trials. Paired change is the median of manager minus primitives within each pair. MAD is the median absolute deviation of those differences. The difference between two column medians can therefore differ from paired change.

Parallel throughput uses only the waves after the first round and divides successful turns by total wave time. The runner's ordinary concurrency summary includes all waves. Application drivers open on demand, so the first wave includes native setup. The [in-process control](../scripts/manager-overhead.mjs) uses the real low-level turn and event queue with a synchronous echo transport. It times two already-open handles in alternating batches of 2,000 completed turns. This isolates the cost of wrapping a turn and forwarding events.

## Individual runs

```sh
cargo run --locked --release -- run --harness codex --driver typescript-manager --strategy shared --lru-size 2
cargo run --locked --release -- run --harness codex --driver typescript-primitives --strategy shared --lru-size 2
```

The application drivers support lifecycle, workloads and concurrency. The standard `typescript` driver runs the separate idle suite under Rust's timing controls. For serial application runs, `thread_open_ms` includes any process launch. `server_start_ms` measures factory creation through the spawn callback and can overlap the open. The manager and manual app settle after eviction, so `release_ms` is zero. Memory is sampled at settlement. The per-turn policy has no live CLI left to sample and records zero retained bytes.
