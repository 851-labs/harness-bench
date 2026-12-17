# Session manager vs low-level primitives

Run the same conversations using two TypeScript applications. One calls `createSessionManager`. The other manages the same public harness factories directly, with maps of workers, sessions and saved references. Both use the same adapters, CLIs, event reader and Rust loopback replay.

## Reproduce

Install Node.js 22.14+, Rust 1.88+ and the native Codex and Claude Code executables. Run on an idle machine and choose a new output directory.

```sh
npm ci
npm run bench:manager -- results/manager
```

The [script](../scripts/compare-manager.mjs) builds the release runner and writes the raw runs and `comparison.json` locally. The default is 12 measured pairs per case. Supply an even number of pairs as a second argument for a shorter check, for example `npm run bench:manager -- results/smoke 2`.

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
