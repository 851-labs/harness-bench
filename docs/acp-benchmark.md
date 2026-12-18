# ACP adapter benchmark · v0.8.0

[View the tables](https://harness-kit.lil.tech/#acp) · [Use the adapter](acp.md) · [Reproduce](#reproduce)

**For interactive use, start with one shared worker per agent and account.** With the session manager, all three CLIs had their lowest median follow-up latency with this policy. Use separate workers for sustained parallel work or to limit the impact of a crash. Keep workspaces with different trust requirements separate.

The SDK defaults to one process per session because some ACP agents can handle only one conversation. For the three agents tested here, set `strategy: "shared"` in the [manager policy](session-manager.md#choose-a-policy) to share a worker.

OpenCode, Gemini CLI and Antigravity all use the same TypeScript adapter. A local server returns deterministic replies so the measurements capture the cost of running the clients. Model speed and answer quality are outside the experiment.

## Follow-up latency

Here, Rust refers to the benchmark’s native ACP client. The [Rust and TypeScript SDK comparison](sdk-benchmark.md) measures both public session managers.

Each timing column reports milliseconds to the first text of a reply. The final column shows CLI memory still in use with the session manager after all four chats finished their third turn.

| Agent | Worker lifetime | Rust (ms) | Adapter (ms) | Manual (ms) | Manager (ms) | Retained (MiB) |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| OpenCode | Shared | 12.42 | 13.05 | 12.62 | 12.66 | 405.6 |
| OpenCode | Per workspace | 14.29 | 15.10 | 14.55 | 14.55 | 652.8 |
| OpenCode | Per session | 16.46 | 16.24 | 16.76 | 16.48 | 1210.6 |
| OpenCode | Per turn | 405.55 | 403.47 | 402.41 | 403.88 | 0.0 |
| Gemini CLI | Shared | 1.48 | 1.80 | 1.69 | 1.90 | 266.5 |
| Gemini CLI | Per workspace | 2.42 | 2.46 | 2.50 | 2.33 | 490.1 |
| Gemini CLI | Per session | 3.16 | 3.00 | 2.98 | 3.00 | 954.9 |
| Gemini CLI | Per turn | 498.36 | 483.20 | 491.53 | 497.22 | 0.0 |
| Antigravity | Shared | 16.51 | 17.01 | 18.30 | 18.17 | 154.3 |
| Antigravity | Per workspace | 16.93 | 16.55 | 18.10 | 19.31 | 291.9 |
| Antigravity | Per session | 18.29 | 17.16 | 17.45 | 19.53 | 541.7 |
| Antigravity | Per turn | 148.26 | 135.39 | 143.21 | 136.00 | 0.0 |

First prompts still pay the cost of launching the CLI. For a shared worker, the median first prompt on a fresh process took 630 ms for OpenCode, 572 ms for Gemini CLI and 155 ms for Antigravity. Restarting for every turn releases the CLI's memory at the cost of repeating startup and restoring the transcript.

## What does the manager add?

For each of the eight blocks with one shared worker, we subtracted the two drivers' median follow-up times. The table reports the median of those paired differences and their median absolute deviation (MAD), both in milliseconds. The differences can be negative and can differ from subtracting the medians above.

| Agent | Adapter minus Rust | MAD | Manager minus manual | MAD |
| --- | ---: | ---: | ---: | ---: |
| OpenCode | +0.73 | 0.68 | +0.12 | 0.50 |
| Gemini CLI | +0.27 | 0.14 | +0.26 | 0.21 |
| Antigravity | +0.39 | 2.78 | -0.12 | 2.43 |

The median paired change from using the session manager was within 0.26 ms of the manual implementation for each agent. Both use the same TypeScript adapter. The comparison with direct Rust also includes differences in scheduling, serialization and bridge traffic. Eight blocks give a useful check on the scale of those costs, with limited precision for small differences.

Antigravity's shared-worker adapter trial medians ranged from 13.26 to 59.47 ms. We retained all eight trials. The manager's corresponding range was 15.09 to 20.53 ms. Small gaps in the aggregate times are weak evidence for ranking implementations.

The restart case also varied. For Gemini CLI with a fresh worker every turn, the manager-minus-manual difference was +18.77 ms with a MAD of 34.00 ms. A delay of that size cannot be attributed confidently to the manager from these runs.

## Parallel sessions

The manager runs four chats in six waves, with a 50 ms first-token delay for each response. Each chat gets a separate conversation and all four prompts start together. The shared and per-session policies alternate starting positions across six repetitions. Warm measurements exclude the initial wave. The first throughput column includes opening sessions and starting the workers.

| Agent | Workers | All turns/s | Warm turns/s | Warm first text (ms) | Retained (MiB) |
| --- | --- | ---: | ---: | ---: | ---: |
| OpenCode | Per session | 19.2 | 50.2 | 71.8 | 1162.8 |
| OpenCode | Shared | 18.8 | 46.7 | 74.8 | 351.0 |
| Gemini CLI | Per session | 14.4 | 71.6 | 54.3 | 975.8 |
| Gemini CLI | Shared | 14.7 | 64.4 | 59.3 | 271.3 |
| Antigravity | Per session | 36.7 | 53.5 | 70.1 | 578.8 |
| Antigravity | Shared | 40.3 | 50.6 | 71.7 | 172.6 |

Four separate workers handled 6–11% more turns per second once warm. One shared worker retained 70–72% less CLI memory. Both policies reached four overlapping replay requests for all three CLIs. Including startup changed the picture over six waves. Sharing gave higher overall throughput for Gemini CLI and Antigravity. OpenCode was slightly faster with separate workers.

### A cold-start race in OpenCode

In a preliminary run, launching four OpenCode servers simultaneously in a new home failed before the first reply. The CLI logs showed multiple processes creating the same SQLite table. A standalone four-process check reproduced it. The [ACP factory](../packages/harness-kit/src/acp/index.ts) now waits for its first successful handshake before starting sibling workers. The remaining workers can initialize concurrently. The SDK never resubmits a prompt on its own. This coordination applies to a single factory, so separate applications must coordinate access to a new shared home themselves.

All four workers initialized successfully in ten fresh-home checks after the fix. The tables above use a complete run on the corrected implementation. The failed preliminary attempt and earlier timings are excluded.

## How to read the results

- **Rust** drives the real CLI directly over ACP. **Adapter** runs the same operations through the TypeScript adapter in a Node host. Rust controls placement in both cases.
- **Manual** moves placement into the Node app and explicitly tracks live sessions and saved references. **Manager** gives that job to `createSessionManager` with its in-memory store. Comparing these two holds the adapter and the shape of the Rust-to-Node calls fixed.
- **Follow-up** is elapsed time to the first answer text. The clock includes IPC and any CLI restart and transcript restoration. It excludes the one-time Node host boot and ping. Each trial sends three prompts to each of four chats in round-robin order across two empty workspaces. The reported value is the median of eight trial medians, each based on the eight follow-ups.
- **Retained** measures the macOS physical footprint of the manager's CLI processes after the final round, before teardown. Each lifecycle trial has 12 turns and each parallel trial has 24. It includes OpenCode's private server and Gemini CLI's own Node runtime. It excludes the separate SDK host. A zero for per-turn means every CLI had already exited. Its transient peak cannot be inferred from that sample.

For a given agent, the process strategies start 1, 2, 4 or 12 workers per trial. Each agent gets one excluded warm-up block followed by eight measured blocks. The schedule places each driver and each strategy in each position twice across the eight lifecycle blocks. The [runner](../scripts/compare.mjs) checks the mapping of chats to workspaces and process IDs, the open and restore sequence, and the replay receipts before accepting a trial.

### Environment

Measured on an Apple M4 Max with 36 GiB of memory, macOS 27.2.1 arm64, Rust 1.100.1 in release mode, Bun 1.4.5 and Node.js 26.15.0. The [measured source](https://github.com/851-labs/lil-harness-kit/tree/0602ee195dba1bef091bd4178f64ee86dcf83f7e) uses OpenCode 2.5.1, Gemini CLI 0.74.0 and Antigravity 1.5.32. All three use ACP v1 over stdio. OpenCode and Antigravity resume by ID. Gemini CLI loads a saved transcript. Replayed history does not count as new answer text.

The local model server checks each conversation against the expected history. Lifecycle replay adds no artificial delay. The lifecycle run covers 384 trials, 4,608 turns and 1,824 CLI launches. The parallel test adds 36 trials, 864 turns and 90 launches. Replay validates Antigravity's extra title requests separately, 512 for lifecycle and 48 for parallel sessions. These figures describe this workload and these CLI versions. Real model latency, user think time and tool execution can change the trade-offs.

### Reproduce

Put `opencode`, `gemini` and `agy` on `PATH` and use fresh output directories. The benchmark supplies isolated homes, loopback endpoints and dummy credentials. No live model account is needed.

```sh
bun install --frozen-lockfile
bun run bench:acp results/acp
bun scripts/export-acp.mjs results/acp
```

`results/acp/comparison.json` contains the per-trial lifecycle values and medians. `results/acp/parallel/<agent>/` contains the concurrent run for each agent. Compare the [site export](../site/acp.json) with `results/acp/acp.json`. For warm throughput, use `parallel.waves` in each concurrency run's `trials.jsonl`. Divide 20,000 by the sum of `elapsed_ms` for turns 2–6 in each trial, then take the median of the six rates. The standard CLI report includes the initial wave.

[ACP API](acp.md) · [Methodology](methodology.md) · [Benchmark guide](benchmarks.md)
