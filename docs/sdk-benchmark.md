# Rust and TypeScript session managers

For a Rust server, the [Tokio SDK](../crates/harness-kit/README.md) can talk to the agent CLIs directly. In this run its median time to first text on a warm chat was within 0.40 ms of the [TypeScript manager](session-manager.md) for every CLI. Keeping the right worker warm mattered more. For example, the first Rust request to OpenCode took 683 ms. A follow-up took 15 ms.

This comparison calls the public Rust `SessionManager` and TypeScript `createSessionManager`. The [older Rust measurements](lifetime-results.md) use the benchmark’s own clients. All tests below used the installed CLIs with [deterministic local replay](methodology.md). A live model and the application’s network, storage and UI would add their own latency.

## Warm follow-ups

Time to first nonempty text in milliseconds, with no artificial delay. Each trial had 20 follow-ups. The p95 columns show the median of the 12 trial p95s, so use them as a rough check on slower turns.

| Agent | Rust median | TS median | Rust p95 | TS p95 | Paired change | MAD |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Codex | 6.53 | 6.93 | 7.20 | 7.84 | −0.28 | 0.18 |
| Claude Code | 3.23 | 3.43 | 5.47 | 5.54 | −0.23 | 0.06 |
| OpenCode | 15.41 | 15.35 | 20.46 | 21.03 | +0.27 | 0.31 |
| Gemini CLI | 1.80 | 1.97 | 3.16 | 3.13 | −0.19 | 0.10 |
| Antigravity | 17.00 | 16.98 | 21.33 | 21.58 | −0.33 | 0.49 |

Paired change is the median of Rust minus TypeScript within each pair. It can differ from subtracting the two column medians. MAD is the median absolute deviation of those changes. Rust had a lower warm median in 12 of 12 Codex pairs, 10 of 12 Claude Code pairs and 11 of 12 Gemini CLI pairs. OpenCode and Antigravity showed more variation relative to the size of the difference.

## Starting a chat

The first two columns include launching the first CLI worker. The next two measure opening chats two through four in the same application. Claude Code starts a new CLI for each chat. The other four agents share one worker across chats.

| Agent | Rust first (ms) | TS first (ms) | Rust next chat (ms) | TS next chat (ms) |
| --- | ---: | ---: | ---: | ---: |
| Codex | 76.13 | 79.36 | 11.29 | 11.71 |
| Claude Code | 76.75 | 119.72 | 72.25 | 73.08 |
| OpenCode | 682.68 | 689.93 | 23.15 | 22.97 |
| Gemini CLI | 599.66 | 596.72 | 24.87 | 24.97 |
| Antigravity | 148.71 | 135.66 | 18.88 | 19.11 |

The [TypeScript Claude adapter](../packages/harness-kit/src/claude-code/index.ts) imports Anthropic’s Agent SDK on first use. Rust speaks the CLI’s stream-json protocol directly. The paired difference for the very first request was 43.37 ms in Rust’s favor. On the next three chats it fell to 0.58 ms.

A separate check started fresh Node hosts with and without `--import` pointing to the resolved `@anthropic-ai/claude-agent-sdk` entry point. Both ran `harness-bench run --driver typescript-manager --harness claude --strategy per-session --sessions 1 --turns 1 --repeats 1`. Across 36 alternating pairs, preloading reduced the median paired time to first text by 43.99 ms (MAD 9.15 ms) and increased host startup by 47.37 ms (MAD 6.89 ms). A background build affected some samples. All measured pairs were retained. A long-lived server can pay this cost at startup if it expects to use Claude Code.

## Four concurrent chats

Each reply included a 50 ms delay to first text. Throughput is the 20 successful follow-ups divided by the total duration of the five warm waves. For each wave, the clock runs from dispatch until all four turns finish. The first wave opens sessions and is excluded from both metrics.

| Agent | Rust turns/s | TS turns/s | Rust first text (ms) | TS first text (ms) |
| --- | ---: | ---: | ---: | ---: |
| Codex | 59.61 | 59.70 | 59.03 | 59.36 |
| Claude Code | 71.24 | 71.54 | 53.88 | 53.99 |
| OpenCode | 43.22 | 43.44 | 79.46 | 79.51 |
| Gemini CLI | 68.53 | 67.30 | 56.54 | 56.92 |
| Antigravity | 51.26 | 51.64 | 71.68 | 71.04 |

The two median rates differed by less than 2% for every agent. This measures four active chats at the specified replay delay. It does not establish maximum server capacity.

## Reproduce

From a checkout with Rust, Bun, Node and all five CLIs on `PATH`, run the following on an otherwise idle machine. Choose a fresh directory.

```sh
bun install --frozen-lockfile
bun run bench:sdk results/sdk 12
```

The [runner](../src/sdk_bench.rs) runs one warm-up pair per case, then alternates which SDK goes first for an even number of measured pairs. Each trial creates a new manager, isolated home, two empty workspaces and four chats with six turns each. Both applications time requests from session lookup to the first streamed text inside the host. Starting the host and sending measurements to the recorder are outside the timer. Worker startup and any lazy imports count. The Rust runner stays alive across trials on a single-threaded Tokio runtime. Each TypeScript trial uses a fresh Node process, so its module cache starts empty.

The runner checks replies, native session identity, history, worker retention and replay request counts. `trials.jsonl` includes every pair, with warm-ups marked as pair zero. The [summary](../scripts/compare-sdk.mjs) writes `comparison.json` with per-pair metrics, medians, differences and MAD. Its memory samples cover the retained agent processes, including OpenCode’s private server. They exclude the host, so they cannot establish the memory cost of either SDK.

Measured December 17, 2026 on an Apple M4 Max with 36 GiB RAM running macOS 27.2.1 arm64. The SDKs came from commit `97c1a58` with Rust 1.100.1 in release mode, Node 24.21.0, Harness Kit for Rust 0.1.0, Harness Kit for TypeScript 0.8.0 and Claude Agent SDK 0.3.348. CLI versions were Codex 0.178.0, Claude Code 2.1.351, OpenCode 2.6.1, Gemini CLI 0.74.0 and Antigravity 1.5.32. Across five agents and two workloads, 12 pairs of trials per case produced 240 measured trials and 5,760 validated turns. The totals exclude warm-ups and the separate preloading check. The machine was also used for development, so these results describe one run and small differences may vary.
