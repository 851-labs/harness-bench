import assert from "node:assert/strict"
import test from "node:test"
import { compare, measure, summarize } from "../../scripts/compare-sdk.mjs"

function fixture(concurrency) {
  const plan = { sessions: 4, turns: 6, concurrency, strategy: "shared" }
  const trial = {
    replay: { requests: 24, unknown: 0, rewrite_misses: 0 },
    workers: 1,
    cli_bytes: 2 ** 20,
    waves: Array.from({ length: 24 / concurrency }, (_, i) => {
      const turn = 1 + Math.floor((i * concurrency) / 4)
      const samples = Array.from({ length: concurrency }, (_, j) => {
        const n = i * concurrency + j
        const first_ms = turn === 1 ? 100 + n : n - 3
        return { session: 1 + (n % 4), first_ms, complete_ms: first_ms + 1 }
      })
      return { turn, elapsed_ms: turn === 1 ? 200 : 25, samples }
    }),
  }
  return { plan, trial }
}

test("SDK comparison separates the first prompt, later new chats and warm turns", () => {
  const { plan, trial } = fixture(1)
  assert.deepEqual(measure(trial, plan), {
    cold_ms: 100,
    next_chat_ms: 102,
    first_ms: 10.5,
    p95_ms: 19,
    complete_ms: 11.5,
    turns_s: 40,
    cli_mib: 1,
  })
})

test("parallel rate uses whole warm wave duration and rejects mismatched trials", () => {
  const { plan, trial } = fixture(4)
  const result = measure(trial, plan)
  assert.equal(result.cold_ms, null)
  assert.equal(result.next_chat_ms, null)
  assert.equal(result.turns_s, 160)
  assert.throws(() => measure({ ...trial, workers: 4 }, plan))
  assert.throws(() => measure({ ...trial, replay: { ...trial.replay, requests: 23 } }, plan))
  trial.waves[2].samples[0].session = 3
  assert.throws(() => measure(trial, plan))
})

test("paired deltas preserve matching even when subtracting medians differs", () => {
  const pairs = [
    [2, 1],
    [4, 100],
    [6, 5],
    [101, 4],
  ].map(([r, ts]) => ({
    rust: { first_ms: r, cli_mib: null },
    typescript: { first_ms: ts, cli_mib: 3 },
  }))
  const metrics = compare(pairs)
  assert.deepEqual(metrics.first_ms, { rust: 5, typescript: 4.5, paired_delta: 1, paired_mad: 48 })
  assert.equal(metrics.cli_mib.paired_delta, null)
  assert.equal(metrics.cli_mib.paired_mad, null)
})

test("SDK reports require complete, balanced pairs and exclude warm-ups", () => {
  const records = []
  for (const agent of ["codex", "claude", "opencode", "gemini", "antigravity"]) {
    for (const scenario of ["serial", "parallel"]) {
      const { plan, trial } = fixture(scenario === "serial" ? 1 : 4)
      if (agent === "claude") {
        plan.strategy = "per-session"
        trial.workers = 4
      }
      const rust = { ...trial, sdk: "rust", node: null }
      const ts = { ...trial, sdk: "typescript", node: { version: "v24", adapter_version: "0.8" } }
      for (const pair of [0, 1, 2]) {
        const trials = pair === 1 ? [rust, ts] : [ts, rust]
        records.push({ ...plan, agent, case: scenario, pair, trials })
      }
    }
  }
  const rows = summarize(records, 2)
  assert.equal(rows.length, 10)
  assert.deepEqual(
    rows[0].pairs.map((p) => p.first),
    ["rust", "typescript"],
  )
  assert.throws(() => summarize(records.slice(0, -1), 2))
  assert.throws(() => summarize([records[0], ...records], 2))
  records[1].trials.reverse()
  assert.throws(() => summarize(records, 2))
})
