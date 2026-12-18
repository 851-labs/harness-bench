// Keep timing inside each SDK application. Summarize matched trials, never
// treating the individual turns on the same worker as independent trials.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { dirname, join, resolve } from "node:path"

function median(values) {
  if (values.some((value) => value == null)) return null
  assert(values.length && values.every(Number.isFinite))
  const sorted = [...values].sort((a, b) => a - b)
  return (sorted[Math.floor((sorted.length - 1) / 2)] + sorted[Math.floor(sorted.length / 2)]) / 2
}

function measure(trial, plan) {
  const { sessions, turns, concurrency, strategy } = plan
  const { replay, workers, waves } = trial
  assert.equal(replay.requests, sessions * turns)
  assert.equal(replay.unknown, 0)
  assert.equal(replay.rewrite_misses, 0)
  assert.equal(workers, strategy === "shared" ? 1 : sessions)
  assert.equal(waves.length, (turns * sessions) / concurrency)
  for (const [i, wave] of waves.entries()) {
    assert.equal(wave.turn, 1 + Math.floor((i * concurrency) / sessions))
    assert.equal(wave.samples.length, concurrency)
    assert(Number.isFinite(wave.elapsed_ms) && wave.elapsed_ms > 0)
    for (const [j, { session, first_ms, complete_ms }] of wave.samples.entries()) {
      assert.equal(session, 1 + ((i * concurrency + j) % sessions))
      assert(Number.isFinite(first_ms) && Number.isFinite(complete_ms))
      assert(first_ms >= 0 && first_ms <= complete_ms && complete_ms <= wave.elapsed_ms)
    }
  }
  const warm = waves.filter((wave) => wave.turn > 1)
  const samples = warm.flatMap((wave) => wave.samples)
  const first = samples.map((s) => s.first_ms).sort((a, b) => a - b)
  assert(first.length >= 20)
  return {
    cold_ms: concurrency === 1 ? waves[0].samples[0].first_ms : null,
    next_chat_ms:
      concurrency === 1
        ? median(waves.slice(1, sessions).map((wave) => wave.samples[0].first_ms))
        : null,
    first_ms: median(first),
    p95_ms: first[Math.ceil(0.95 * first.length) - 1],
    complete_ms: median(samples.map((s) => s.complete_ms)),
    turns_s: (samples.length * 1000) / warm.reduce((sum, wave) => sum + wave.elapsed_ms, 0),
    cli_mib: trial.cli_bytes == null ? null : trial.cli_bytes / 2 ** 20,
  }
}

function compare(pairs) {
  const metrics = {}
  for (const key of Object.keys(pairs[0].rust)) {
    const rust = pairs.map((p) => p.rust[key])
    const ts = pairs.map((p) => p.typescript[key])
    const changes = rust.map((v, i) => (v == null || ts[i] == null ? null : v - ts[i]))
    const delta = median(changes)
    metrics[key] = {
      rust: median(rust),
      typescript: median(ts),
      paired_delta: delta,
      paired_mad: delta == null ? null : median(changes.map((v) => Math.abs(v - delta))),
    }
  }
  return metrics
}

function summarize(records, count) {
  assert(Number.isSafeInteger(count) && count >= 2 && count % 2 === 0)
  const rows = new Map()
  for (const { trials, pair, ...plan } of records) {
    const key = plan.agent + "/" + plan.case
    const order = pair % 2 ? ["rust", "typescript"] : ["typescript", "rust"]
    assert.deepEqual(
      trials.map((t) => t.sdk),
      order,
    )
    const node = trials.find((trial) => trial.sdk === "typescript").node
    assert(node?.version && node.adapter_version)
    if (pair === 0) {
      assert(!rows.has(key), "Duplicate warm-up")
      rows.set(key, { plan, node, pairs: [] })
    }
    const row = rows.get(key)
    assert(row, "Missing warm-up")
    assert.deepEqual(row.plan, plan)
    assert.deepEqual(row.node, node)
    const results = { first: order[0] }
    for (const trial of trials) results[trial.sdk] = measure(trial, plan)
    if (pair === 0) continue
    assert.equal(pair, row.pairs.length + 1)
    row.pairs.push(results)
  }
  const expected = ["codex", "claude", "opencode", "gemini", "antigravity"].flatMap((agent) => [
    agent + "/serial",
    agent + "/parallel",
  ])
  assert.deepEqual([...rows.keys()], expected)
  return Array.from(rows.values(), ({ plan, node, pairs }) => {
    assert.equal(pairs.length, count)
    return { ...plan, node, metrics: compare(pairs), pairs }
  })
}

function main() {
  const [, , path, count = "12"] = process.argv
  const rounds = Number(count)
  if (
    !path ||
    process.argv.length > 4 ||
    !Number.isSafeInteger(rounds) ||
    rounds < 2 ||
    rounds % 2
  ) {
    console.error("Usage: bun run bench:sdk results/<new-directory> [even number of pairs]")
    process.exit(2)
  }
  const root = resolve(path)
  mkdirSync(dirname(root), { recursive: true })
  mkdirSync(root)
  const file = join(root, "trials.jsonl")
  const rustc = execFileSync("rustc", ["--version"], { encoding: "utf8" }).trim()
  execFileSync(
    "cargo",
    [
      "test",
      "--locked",
      "--release",
      "--bin",
      "harness-bench",
      "sdk_bench::compare_managers",
      "--",
      "--exact",
      "--ignored",
      "--nocapture",
    ],
    {
      stdio: "inherit",
      env: { ...process.env, HARNESS_SDK_TRIALS: file, HARNESS_SDK_PAIRS: count },
    },
  )
  const records = readFileSync(file, "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line))
  const rows = summarize(records, rounds)
  const report = { rounds, rustc, os: process.platform, arch: process.arch, rows }
  const output = join(root, "comparison.json")
  writeFileSync(output, JSON.stringify(report, null, 2) + "\n", { flag: "wx" })
  const fmt = (n) => (n == null ? "-" : Number(n.toFixed(3)))
  console.log("Warm follow-ups. Change and MAD use paired Rust minus TypeScript first-text times.")
  console.table(
    rows.map(({ agent, case: scenario, metrics: m }) => ({
      agent,
      scenario,
      "Rust ms": fmt(m.first_ms.rust),
      "TS ms": fmt(m.first_ms.typescript),
      "change ms": fmt(m.first_ms.paired_delta),
      "MAD ms": fmt(m.first_ms.paired_mad),
      "Rust turns/s": fmt(m.turns_s.rust),
      "TS turns/s": fmt(m.turns_s.typescript),
    })),
  )
  console.log("Saved", output)
}

if (import.meta.main) main()

export { compare, measure, summarize }
