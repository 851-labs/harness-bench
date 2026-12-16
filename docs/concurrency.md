# Concurrency suite

```sh
harness-bench run --suite concurrency --sessions 8 --concurrency 1,2,4,8 \
  --strategy shared,bounded-pool --pool-size 2 --scenario steady
harness-bench run --suite concurrency --sessions 8 --concurrency 8 \
  --scenario head-of-line,cancel,crash --first-token-ms 50 --straggler-ms 250
```

Each trial creates the real servers and threads before starting the first wave. Setup time is saved separately. Each round visits the sessions in ascending order, splitting them into waves of up to the requested width. All prompts in a wave share a start timestamp. Each server has an async driver that pipelines starts over stdio, accepts out-of-order acknowledgements and validates events by thread ID and turn ID. Replay paces the connections independently. The next wave starts only after all members of the current wave finish.

The policies are `shared`, `bounded-pool` (session number striped across slots), `per-workspace` and `per-session`. All retain threads. With two workspaces and two pool slots the two assignments are equivalent.

## Scenarios

The default is all four at widths above one. Width one defaults to steady for a serial control. The targeted wave is always the one containing session 1 in the final round.

- **steady** uses the same first-text delay for every request. The default is 50 ms.
- **head-of-line** adds a delay to session 1. Compare its peers with steady at the same width. At least two concurrent turns are required.
- **cancel** holds session 1 after the first partial text. The client sends `turn/interrupt`, verifies an interrupted completion and checks every other reply. The partial turn contributes to elapsed time. Successful latency and throughput counts exclude it.
- **crash** uses a disposable thread on the server that hosts session 1. Once its probe starts streaming, the driver kills and reaps that child, starts a replacement and resumes all measured conversations assigned to the failed server. Other servers keep running. The trial checks history on every returning thread. This tests recovery of committed turns. It leaves reconstruction of partially generated answers outside the measurement.

## Report

- **Turns/s** is the median trial rate. Divide successful turns by the sum of the wave durations through the last completion, including targeted interventions. Setup, snapshots and final shutdown are excluded.
- **Text** and **p95** pool successful first-text times from the start of each wave. p95 needs 20 samples.
- **Peers** reports the median first-text time for the other sessions in the targeted wave. **Ahead** counts how many of them completed before session 1. A high count is useful evidence in the delayed scenario. The wave barrier itself still delays the next wave.
- **Peak** counts overlapping replay connections. Cancellation and crash can briefly keep a connection open during teardown.
- **Cancel** measures milliseconds from interrupt submission to interrupted completion. **Recover** measures milliseconds from the kill request until first text from the replacement server. Both are medians across trials.
- **Max MiB** uses samples taken at the end of each wave, including the same Codex PIDs as the lifecycle suite. The recorded loaded thread count refers to measured conversations.

The `parallel` object in `trials.jsonl` records setup, wave membership, elapsed times, interruptions and replacement PIDs. Join successful turns in `samples.jsonl` using case, repetition, strategy and wave. The extra crash probe appears in replay counters only. Starting with v0.3, shell snapshots are disabled on every benchmark server to prevent asynchronous shell setup in the temporary workspaces.
