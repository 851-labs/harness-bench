# Idle suite

Codex, OpenCode, Gemini CLI and Antigravity run all five policies. Claude Code supports `keep-alive` and `shutdown-after-idle` with one worker per session. The ACP drivers use session close for eviction, then resume or load the same session ID. A closed handle does not guarantee that the server freed the underlying memory.

A case warms each conversation with `turns - 1` real prompts, pauses the whole workload once, then revisits every session in reverse order. The final round starts with the two hottest threads when the LRU size is two. The clock for idle expiry starts at the end of the complete warm-up. This is a shared idle interval across the application.

```sh
harness-bench run --suite idle --sessions 8 --idle-ms 0,500,2000 \
  --idle-after-ms 500 --sample-ms 100 --lru-size 2 --pool-size 2
harness-bench run --suite idle --sweep --dry-run
```

The full sweep spans 1, 8, 32 and 64 sessions, gaps of 0, 5, 30, 60 and 300 seconds, and three history sizes. With all five policies and one repetition this means 300 trials and 6 hours 35 minutes of scheduled waits. You can override any axis. For example, add `--idle-ms 0,200 --idle-after-ms 100` to run a faster sweep. Each gap uses real elapsed time.

| Strategy | Behavior |
| --- | --- |
| keep-alive | Retain all conversations on their existing workers |
| unload-after-idle | At the threshold unsubscribe or close each loaded thread and wait for acknowledgement |
| shutdown-after-idle | At the threshold stop all workers and restart on demand |
| lru | Before opening a thread at capacity, evict the least recently used thread |
| bounded-pool | Assign sessions to at most `--pool-size` servers in round-robin order and keep their threads |

The threshold applies when the planned gap is at least the threshold. The time needed for maintenance beyond the scheduled return is charged to the first returning prompt. A gap of zero and a threshold of zero exercise immediate release. The runner always verifies the persisted thread ID, history and reply before accepting a restored thread.

## Measurements

`idle.jsonl` records memory, loaded threads, server count and cumulative process CPU milliseconds at the endpoints, on the configured sampling interval and around a release. See [which processes count toward memory and CPU](methodology.md#harnesses). Use `case_id`, `strategy` and `repeat` to join to `trials.jsonl` and `samples.jsonl`.

- **First** measures time to the first text of the first returning prompt. **Return** pools all returning prompts. Both show medians in milliseconds. The p95 column needs 20 returning prompts.
- **Idle MiB** is the median footprint at the end of the idle window before waking. **MiB·s** integrates the last observed memory until each next sample, including any maintenance overrun.
- **CPU %** is aggregate worker CPU time divided by measured idle time. Release intervals are excluded from both values. One fully occupied core is 100%. macOS uses user and system Mach ticks scaled by the host timebase. Linux uses user and system ticks from `/proc/<pid>/stat`. Short gaps may be below the OS counter resolution. Gaps of zero and measured idle times below 1 ms have no CPU percentage.
- **Resumes** counts reopened threads in the returning round. **Evicts** counts LRU removals over all rounds. Both are totals across repetitions.
