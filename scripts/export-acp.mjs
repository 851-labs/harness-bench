// Publish only numeric aggregates and known labels. CLI version banners, local
// paths, PIDs and the individual trial records stay in the results directory.
import assert from "node:assert/strict"
import { readFileSync, writeFileSync } from "node:fs"
import { join } from "node:path"

const root = process.argv[2]
if (!root || process.argv.length !== 3) {
  console.error("Usage: bun scripts/export-acp.mjs results/<completed-acp-run>")
  process.exit(2)
}

const read = (...path) => JSON.parse(readFileSync(join(root, ...path), "utf8"))
const comparison = read("comparison.json")
const first = read("opencode-1-typescript-manager", "manifest.json")
const rounds = 8
const strategies = ["per-turn", "per-session", "per-workspace", "shared"]
const drivers = ["rust", "typescript", "typescript-primitives", "typescript-manager"]
const agents = ["opencode", "gemini", "antigravity"]
assert.equal(comparison.length, agents.length * drivers.length * strategies.length)

function version(banner) {
  const match = banner.match(/(?:^|\s)v?(\d+\.\d+\.\d+)(?:$|\s)/)
  assert(match, "Expected a numeric CLI version")
  return match[1]
}

function middle(values, n) {
  assert.equal(values.length, n)
  assert(
    values.every((v) => Number.isFinite(v) && v >= 0),
    "Invalid metric",
  )
  values.sort((a, b) => a - b)
  return (values[n / 2 - 1] + values[n / 2]) / 2
}

function median(row, key) {
  const value = middle(
    row.trials.map((trial) => trial[key]),
    rounds,
  )
  assert.equal(value, row.median[key], "Inconsistent " + key)
  return value
}

function verifyRun(dir, control, driver) {
  const run = read(dir, "manifest.json")
  const summary = read(dir, "summary.json")
  for (const field of ["harness", "harness_version", "replay", "model"])
    assert.equal(run[field], control[field])
  for (const field of ["harness_bench", "os", "arch", "memory_kind"])
    assert.equal(run[field], first[field])
  assert.deepEqual(run.plans, [run.plan])
  assert.deepEqual(summary.plans, run.plans)
  assert.equal(summary.harness, run.harness)
  assert.equal(summary.harness_version, run.harness_version)
  assert.equal(run.build, "release")
  assert.equal(run.transport, "acp")
  assert.equal(run.driver, driver)
  if (driver !== "rust") assert.deepEqual(run.node, first.node)
  const plan = run.plan
  assert.equal(plan.history, "short")
  assert.deepEqual([plan.sessions, plan.workspaces, plan.chunk_ms, plan.reply_bytes], [4, 2, 0, 0])
  return { plan, summary }
}

function parallelResults(control) {
  const dir = join("parallel", control.harness)
  const { plan, summary } = verifyRun(dir, control, "typescript-manager")
  assert.equal(plan.suite, "concurrency")
  assert.equal(plan.scenario, "steady")
  assert.deepEqual([plan.concurrency, plan.turns, plan.repeats, plan.first_token_ms], [4, 6, 6, 50])
  assert.deepEqual(plan.strategies, ["shared", "per-session"])
  const lines = (file) =>
    readFileSync(join(root, dir, file), "utf8")
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line))
  const trials = lines("trials.jsonl")
  const samples = lines("samples.jsonl")
  assert.equal(trials.length, 12)
  assert.equal(samples.length, 288)
  return ["per-session", "shared"].map((strategy) => {
    const s = summary.strategies.find((row) => row.strategy === strategy)
    assert(s && s.trials === 6 && s.parallel.successes === 144)
    const rates = [],
      latencies = [],
      retained = [],
      all = []
    for (let repeat = 1; repeat <= plan.repeats; repeat++) {
      const match = (v) => v.strategy === strategy && v.repeat === repeat
      const { parallel, replay } = trials.find(match)
      const samplesForTrial = samples.filter(match)
      assert.equal(samplesForTrial.length, 24)
      const workers = strategy === "shared" ? 1 : 4
      assert.equal(parallel.starts, workers)
      assert.equal(new Set(samplesForTrial.map((t) => t.pid)).size, workers)
      assert.equal(replay.requests, 24)
      assert.deepEqual(Object.values(replay.by_session), [6, 6, 6, 6])
      assert.equal(replay.title_requests, control.harness === "antigravity" ? 4 : 0)
      assert.equal(replay.unknown + replay.rewrite_misses + replay.probes, 0)
      const { waves } = parallel
      assert.deepEqual(
        waves.map((w) => w.turn),
        [1, 2, 3, 4, 5, 6],
      )
      assert(waves.every((w) => w.completed === 4 && w.elapsed_ms > 0))
      const duration = (rows) => rows.reduce((total, w) => total + w.elapsed_ms, 0)
      all.push(24000 / duration(waves))
      rates.push(20000 / duration(waves.slice(1)))
      latencies.push(
        middle(
          samplesForTrial.filter((t) => t.turn > 1).map((t) => t.first_text_ms),
          20,
        ),
      )
      const bytes = samplesForTrial.at(-1).retained_bytes
      assert(Number.isSafeInteger(bytes) && bytes > 0)
      retained.push(bytes / 2 ** 20)
    }
    const rate = middle(all, 6)
    assert(Math.abs(rate - s.parallel.median_turns_per_sec) < 1e-9)
    assert.equal(middle(retained, 6), s.median_retained_mib)
    return {
      strategy,
      rate,
      warm: middle(rates, 6),
      latency: middle(latencies, 6),
      retained: s.median_retained_mib,
    }
  })
}

function agentResults(harness) {
  const control = read(harness + "-1-rust", "manifest.json")
  assert.equal(control.harness, harness)
  const cli = control.harness_version
  for (let i = 1; i <= rounds; i++) {
    for (const driver of drivers) {
      const dir = [harness, i, driver].join("-")
      const { plan, summary } = verifyRun(dir, control, driver)
      assert.equal(summary.strategies.length, strategies.length)
      assert.equal(plan.suite, "lifecycle")
      assert.deepEqual([plan.turns, plan.repeats, plan.first_token_ms], [3, 1, 0])
      assert.deepEqual(plan.strategies.toSorted(), strategies.toSorted())
      for (const strategy of strategies) {
        const s = summary.strategies.find((v) => v.strategy === strategy)
        const trial = comparison.find(
          (r) => r.agent === harness && r.driver === driver && r.strategy === strategy,
        )?.trials[i - 1]
        assert(s && trial && s.trials === 1 && s.follow_up_first_text.n === 8)
        assert.equal(trial.follow_ms, s.follow_up_first_text.median_ms)
        assert.equal(trial.retained_mib, s.median_retained_mib)
      }
    }
  }
  const rows = strategies.map((strategy) => {
    const [rust, adapter, manual, manager] = drivers.map((driver) => {
      const row = comparison.find(
        (r) => r.agent === harness && r.driver === driver && r.strategy === strategy,
      )
      assert(row && row.cli === cli)
      if (driver !== "rust") assert.deepEqual(row.node, first.node)
      return row
    })
    return {
      strategy,
      rust: median(rust, "follow_ms"),
      adapter: median(adapter, "follow_ms"),
      manual: median(manual, "follow_ms"),
      manager: median(manager, "follow_ms"),
      retained: median(manager, "retained_mib"),
    }
  })
  return { harness, version: version(cli), rows, parallel: parallelResults(control) }
}

assert(Number.isSafeInteger(first.started_unix_ms))
assert(["macos", "linux"].includes(first.os))
assert(["aarch64", "x86_64"].includes(first.arch))
assert.equal(first.harness_bench, first.node.adapter_version)
const report = {
  format: 1,
  kit: version(first.harness_bench),
  node: version(first.node.version),
  os: first.os,
  arch: first.arch,
  started_unix_ms: first.started_unix_ms,
  rounds,
  sessions: first.plan.sessions,
  workspaces: first.plan.workspaces,
  turns: first.plan.turns,
  agents: agents.map(agentResults),
}

writeFileSync(join(root, "acp.json"), JSON.stringify(report, null, 2) + "\n")
console.log("Wrote", join(root, "acp.json"))
