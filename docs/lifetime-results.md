# Session lifetime measurements · December 17, 2026

**Keeping a worker warm had a much larger effect than the choice of TypeScript API.** With a warm shared Codex worker, the manager reached first text in 6.39 ms. Evicting and restoring the conversation took 12.19 ms. For Claude Code, keeping the query alive took 3.13 ms and restoring it in a fresh process took 70.02 ms.

This run tests the built-in session manager and low-level adapters at commit `075112b`. It checks the common worker and eviction code also used by [managed providers](managed-providers.md). An app with its own provider also needs to measure its driver, persistence and event delivery.

The Rust columns below measure the benchmark’s native clients. See the [paired SDK benchmark](sdk-benchmark.md) for results from the public Rust `SessionManager` and TypeScript `createSessionManager`.

## Manager vs manual session handling

Each row contains 12 pairs of trials. The paired change is the median of the differences within each pair, in milliseconds. MAD is the median absolute deviation of those differences. The timer includes any CLI startup or resume needed for the turn. Starting the Node host happens before timing. A loopback replay server supplies the replies. The parallel case includes a 50 ms delay before each reply. See the [workload definitions](manager-benchmark.md#what-the-comparison-measures).

| Agent | Case | Manual (ms) | Manager (ms) | Paired change (ms) | MAD (ms) |
| --- | --- | ---: | ---: | ---: | ---: |
| Codex | Warm | 6.44 | 6.39 | -0.03 | 0.11 |
| Codex | Evict | 12.26 | 12.19 | -0.09 | 0.16 |
| Codex | Parallel | 61.97 | 62.13 | +0.39 | 0.58 |
| Codex | Stream | 6.70 | 6.74 | +0.08 | 0.12 |
| Claude Code | Warm | 3.07 | 3.13 | +0.09 | 0.10 |
| Claude Code | Evict | 70.08 | 70.02 | +0.02 | 0.27 |
| Claude Code | Parallel | 57.71 | 57.51 | -0.27 | 0.47 |
| Claude Code | Stream | 3.46 | 3.48 | +0.01 | 0.09 |

## ACP

All three clients ran over ACP in this test. Each cell shows the median follow-up time to first text over eight trials. Manual and manager runs use the same worker layout. The TypeScript adapter column measures the lower-level protocol driver. Shared mode requires an agent that can safely multiplex conversations under the same credentials and trust boundary.

| Agent | Lifetime | Rust (ms) | TS adapter (ms) | Manual (ms) | Manager (ms) | Manager retained (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| OpenCode | Shared | 14.13 | 14.45 | 14.64 | 14.46 | 409.06 |
| OpenCode | Per workspace | 15.49 | 15.94 | 15.92 | 15.82 | 629.19 |
| OpenCode | Per session | 18.73 | 19.88 | 18.61 | 18.88 | 1211.67 |
| OpenCode | Per turn | 445.64 | 443.98 | 445.17 | 444.54 | 0.00 |
| Gemini CLI | Shared | 1.87 | 1.86 | 1.94 | 1.88 | 267.20 |
| Gemini CLI | Per workspace | 2.43 | 2.41 | 2.39 | 2.47 | 487.86 |
| Gemini CLI | Per session | 3.15 | 3.14 | 3.07 | 3.19 | 953.93 |
| Gemini CLI | Per turn | 496.90 | 493.65 | 492.84 | 493.35 | 0.00 |
| Antigravity | Shared | 13.77 | 13.95 | 14.12 | 13.97 | 150.95 |
| Antigravity | Per workspace | 14.04 | 14.18 | 14.25 | 14.28 | 292.49 |
| Antigravity | Per session | 14.43 | 14.80 | 14.82 | 14.81 | 543.64 |
| Antigravity | Per turn | 117.86 | 117.71 | 117.76 | 117.84 | 0.00 |

### Four simultaneous chats

The parallel test used the session manager, six trials per strategy and a 50 ms delay to first text. The memory sample covers the CLI processes. Sharing saved memory in all three cases. A worker failure can interrupt every chat on that worker.

| Agent | Lifetime | Turns/s | Median peak (MiB) |
| --- | --- | ---: | ---: |
| OpenCode | Shared | 17.44 | 406.18 |
| OpenCode | Per session | 18.51 | 1372.15 |
| Gemini CLI | Shared | 14.54 | 270.69 |
| Gemini CLI | Per session | 14.30 | 971.28 |
| Antigravity | Shared | 40.38 | 174.85 |
| Antigravity | Per session | 36.65 | 582.69 |

## Native adapter controls

Each entry shows median follow-up time over six trials. Codex uses app-server. Claude Code uses the official Agent SDK in the adapter and stream-json for the direct CLI comparison.

| Agent | Lifetime | Rust (ms) | TS adapter (ms) | TS direct CLI (ms) |
| --- | --- | ---: | ---: | ---: |
| Codex | Shared | 6.18 | 6.39 | — |
| Codex | Per session | 7.05 | 7.28 | — |
| Codex | Per turn | 43.12 | 43.47 | — |
| Claude Code | Per session | 3.48 | 3.88 | 3.78 |
| Claude Code | Per turn | 68.53 | 67.26 | 67.45 |

## Reproduce

Apple M4 Max, 36 GiB, macOS 27.2.1 arm64. The TypeScript hosts reported Node 26.15.1. The tests used Codex 0.178.0, Claude Code 2.1.351 with Agent SDK 0.3.348, OpenCode 2.6.1, Gemini CLI 0.74.0 and Antigravity 1.5.32. Use the native executables on PATH and a new output directory for each command.

```sh
bun install --frozen-lockfile
bun run bench:manager results/manager
bun run bench:adapters results/adapters
bun run bench:acp results/acp
```

The comparison files cover 192 manager trials, 72 native adapter trials and 384 ACP trials. The ACP parallel summaries add 36 trials. That makes 684 measured trials and 9,792 validated turns. The in-process microbenchmark and warm-up runs are excluded. These numbers describe CLI overhead under [local replay](methodology.md). They do not measure coding quality or real model generation.
