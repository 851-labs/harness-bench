# Workload suite

```sh
harness-bench run --suite workloads
harness-bench run --suite workloads --scenario stream --first-token-ms 100 \
  --chunk-ms 20 --chunk-bytes 32 --reply-bytes 1024
harness-bench run --suite workloads --scenario tool,mcp --strategy shared,shared-evict
harness-bench run --suite workloads --scenario provider-error,disconnect
```

Codex supports all seven scenarios. Gemini CLI and Antigravity support text, stream and long-context. Claude Code and OpenCode also support MCP. OpenCode supports provider-error with the Rust driver. The default strategy is per-session for Claude Code and shared for the other agents. Use `--strategy per-session` for the common policy used in the published workload results. Serial turn timings include process and thread setup as in the [lifecycle suite](methodology.md#execution). See [harnesses](methodology.md#harnesses) for the transport, replay engine and processes measured for each agent.

| Scenario | Behavior |
| --- | --- |
| text | Short text with two immediate deltas by default |
| stream | A 512-byte reply, with the first delta after 75 ms and subsequent 32-byte chunks every 10 ms |
| long-context | Add 128 KiB of generated source text to each initial prompt and validate the restored history on follow-up |
| tool | Register the dynamic function `bench_echo` on thread creation and answer one `item/tool/call` per turn |
| mcp | Have the agent start this binary as a local stdio MCP server and invoke the same echo operation |
| provider-error | Inject a marked HTTP 400 on a disposable thread and verify a subsequent successful turn |
| disconnect | Close a response after a single partial delta and require Codex to report the stream failure |

## Controls

The flags `--first-token-ms`, `--chunk-ms`, `--chunk-bytes` and `--reply-bytes` override defaults in any suite. Text is ASCII. The byte count is the entire reply including the session and turn marker. Requested lengths range from 48 to 65,535 bytes. Without a chunk size, the ordinary reply splits after 16 bytes. The stream scenario defaults to 32-byte chunks. Server-side deadlines use one monotonic clock. Measured client deltas may arrive late or be combined. Choose a timeout longer than the expected stream.

`--history short,medium,long` varies initial user payloads by 0, 16 KiB and 128 KiB of padding respectively. Only the first prompt contains the padding. Later requests must include the original text and the correct sequence of earlier replies. The long-context scenario always uses long history. Synthetic usage counters are placeholders. Treat these values as byte counts.

## Tool contract

Codex’s dynamic tool and the MCP tool accept exactly two positive integers, session and turn, and return a deterministic receipt. Neither reads a project, executes a shell command or calls a network service. The MCP server runs from the current executable with a private stdio connection. A tool turn requires two HTTP requests. The first advertises the tool and receives a function call. The second carries the matching call and result before replay sends the assistant text. The client checks routing, arguments and the completed tool item. Claude Code allows only the named MCP tool. OpenCode exposes it directly with Code Mode disabled for the fixture. The server checks each receipt, including prior receipts replayed after a resume.

## Fault contract

A fault trial requires a disposable session on the same worker. Claude Code has no second session on the same process. OpenCode retries truncated streams automatically, so it cannot satisfy the disconnect contract.

Each fault trial injects one additional request before the first measured prompt. A dedicated thread runs on the same worker. The runner verifies the expected error notification, absence of retries, correct partial text or provider marker, and a terminal failed turn. It then unloads the probe thread and requires a valid response on the measured thread. A timeout, unrelated failure, wrong PID or additional probe fails the trial.

The `fault` record gives detection time from probe submission, time to failed completion, time from failed completion to the next valid text, and the probe interval excluded from normal prompt latency. Recovery includes probe cleanup. The expected failure contributes no successful text sample.

## Reading the results

**Stream** is median time between the first and last nonempty assistant deltas. **Calls** counts verified tools. **Tool** uses the median duration reported by Codex in whole milliseconds, which can be zero. Claude Code and OpenCode measure elapsed time between a client-visible tool call and its receipt. These boundaries differ by transport. **Detect** and **Recover** are median times for the fault contract above. **Requests** includes the second request of each tool turn and any fault probe. `samples.jsonl` stores bytes, delta counts, streaming duration and tool time under `stream`. The report aggregates them under `workload` in `summary.json`.
