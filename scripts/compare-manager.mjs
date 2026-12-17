// Reproducible paired application benchmarks. Raw results stay in the requested directory.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { dirname, join, resolve } from "node:path"
import { fileURLToPath } from "node:url"

const [, , root, count = "12"] = process.argv
const rounds = Number(count)
if (!root || process.argv.length > 4 || !Number.isSafeInteger(rounds) || rounds < 2 || rounds % 2) {
  console.error("Usage: bun run bench:manager results/<new-directory> [even number of pairs]")
  process.exit(2)
}
const bin = resolve(process.env.CARGO_TARGET_DIR ?? "target", "release", "harness-bench")
const designs = [
  { name: "warm", turns: 6, args: [] },
  { name: "evict", turns: 3, args: ["--lru-size", "2"] },
  {
    name: "parallel",
    turns: 6,
    args: [
      "--suite",
      "concurrency",
      "--scenario",
      "steady",
      "--concurrency",
      "4",
      "--first-token-ms",
      "50",
    ],
  },
  {
    name: "stream",
    turns: 3,
    args: [
      "--suite",
      "workloads",
      "--scenario",
      "stream",
      "--first-token-ms",
      "0",
      "--chunk-ms",
      "0",
      "--chunk-bytes",
      "64",
      "--reply-bytes",
      "4096",
    ],
  },
]
const order = ["primitives", "manager"]
const read = (dir, file) => readFileSync(join(dir, file), "utf8")
const lines = (dir, file) =>
  read(dir, file)
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line))

function median(values) {
  if (!values.length || !values.every(Number.isFinite)) return null
  const sorted = [...values].sort((a, b) => a - b)
  const center = Math.floor(sorted.length / 2)
  return sorted.length % 2 ? sorted[center] : (sorted[center - 1] + sorted[center]) / 2
}

function run(agent, design, driver, round) {
  const strategy = agent === "codex" ? "shared" : "per-session"
  const dir = join(root, [agent, design.name, round || "warmup", driver].join("-"))
  const args = [
    "run",
    "--harness",
    agent,
    "--driver",
    "typescript-" + driver,
    "--strategy",
    strategy,
    "--sessions",
    "4",
    "--workspaces",
    "2",
    "--turns",
    String(design.turns),
    "--repeats",
    "1",
    ...design.args,
    "--out",
    dir,
  ]
  execFileSync(bin, args, { stdio: ["ignore", "ignore", "pipe"] })
  const manifest = JSON.parse(read(dir, "manifest.json"))
  assert.equal(manifest.build, "release")
  assert.equal(manifest.driver, "typescript-" + driver)
  assert.equal(manifest.harness, agent)
  const { driver: selected, ...plan } = manifest.plan
  assert.equal(selected, manifest.driver)
  const trials = lines(dir, "trials.jsonl")
  const samples = lines(dir, "samples.jsonl")
  assert.equal(trials.length, 1)
  const trial = trials[0]
  assert.equal(trial.replay.requests, 4 * design.turns)
  assert.equal(trial.replay.unknown, 0)
  assert.equal(trial.replay.rewrite_misses, 0)
  assert.equal(samples.length, trial.replay.requests)
  assert.equal(trial.strategy, strategy)
  const follow = samples.filter((s) => s.turn > 1)
  const resumes = follow.filter((s) => s.thread_open_ms != null).length
  assert.equal(resumes, design.name === "evict" ? follow.length : 0)
  const pids = new Map()
  const trace = samples.map((s) => {
    if (!pids.has(s.pid)) pids.set(s.pid, pids.size)
    return [
      s.session,
      s.turn,
      pids.get(s.pid),
      s.servers,
      s.loaded_threads,
      s.evicted_session,
      s.stream.bytes,
    ]
  })
  const starts = trial.parallel?.starts ?? samples.filter((s) => s.server_start_ms != null).length
  assert.equal(starts, agent === "codex" ? 1 : 4 + resumes)
  assert.equal(starts, pids.size)
  const waves = trial.parallel?.waves.filter((w) => w.turn > 1)
  if (design.name === "parallel") {
    assert.equal(waves.length, design.turns - 1)
    assert(waves.every((w) => w.completed === 4))
  }
  const memory = (key) =>
    samples.every((s) => Number.isFinite(s[key]))
      ? Math.max(...samples.map((s) => s[key])) / 2 ** 20
      : null
  return {
    environment: {
      cli: manifest.harness_version,
      node: manifest.node,
      runner: manifest.harness_bench,
      os: manifest.os,
      arch: manifest.arch,
      memory: manifest.memory_kind,
    },
    plan,
    trace,
    starts,
    resumes,
    metrics: {
      cold_ms: waves ? null : samples[0].first_text_ms,
      follow_ms: median(follow.map((s) => s.first_text_ms)),
      follow_complete_ms: median(follow.map((s) => s.turn_complete_ms)),
      adapter_follow_ms: median(follow.map((s) => s.stream.adapter_first_text_ms)),
      follow_turns_s: waves
        ? (follow.length * 1000) / waves.reduce((sum, w) => sum + w.elapsed_ms, 0)
        : null,
      service_ms: waves
        ? null
        : (samples.reduce((sum, s) => sum + s.turn_complete_ms + s.release_ms, 0) +
            trial.shutdown_ms) /
          samples.length,
      cli_mib: memory("server_bytes"),
      node_mib: memory("node_bytes"),
    },
  }
}

function summarize(pairs) {
  const metrics = {}
  for (const key of Object.keys(pairs[0].manager)) {
    const raw = pairs.map((p) => p.primitives[key])
    const managed = pairs.map((p) => p.manager[key])
    const diffs = managed.map((v, i) => (v == null || raw[i] == null ? null : v - raw[i]))
    const delta = median(diffs)
    metrics[key] = {
      primitives: median(raw),
      manager: median(managed),
      paired_delta: delta,
      paired_mad: delta == null ? null : median(diffs.map((v) => Math.abs(v - delta))),
    }
  }
  return metrics
}

mkdirSync(dirname(root), { recursive: true })
mkdirSync(root)
const rows = []
for (const agent of ["codex", "claude"]) {
  let environment
  for (const design of designs) {
    const pairs = []
    let reference
    // Exclude a full pair to warm the OS file cache. Every trial still uses
    // a fresh Node process, isolated home and real CLI.
    for (let round = 0; round <= rounds; round++) {
      console.error(agent, design.name, round ? `pair ${round}/${rounds}` : "warmup")
      const drivers = round % 2 ? order : [...order].reverse()
      const pair = { first: drivers[0] }
      for (const driver of drivers) {
        const { environment: versions, metrics, ...settings } = run(agent, design, driver, round)
        environment ??= versions
        reference ??= settings
        assert.deepEqual(versions, environment, "Versions or memory accounting changed")
        assert.deepEqual(
          settings,
          reference,
          "Unmatched plans, process placement or native session lifetimes",
        )
        pair[driver] = metrics
      }
      if (round) pairs.push(pair)
    }
    const { trace, ...settings } = reference
    rows.push({
      agent,
      case: design.name,
      environment,
      ...settings,
      turns: trace.length,
      metrics: summarize(pairs),
      pairs,
    })
  }
}
// Use the same runtime as the Node hosts timed by the Rust runner.
const control = fileURLToPath(new URL("./manager-overhead.mjs", import.meta.url))
const in_process = JSON.parse(execFileSync("node", [control, String(rounds)], { encoding: "utf8" }))
for (const result of in_process) result.metrics = summarize(result.pairs)
writeFileSync(
  join(root, "comparison.json"),
  JSON.stringify({ rounds, rows, in_process }, null, 2) + "\n",
)
const fmt = (n) => (n == null ? "-" : Number(n.toFixed(3)))
console.log(
  "Median ms to first text on follow-ups. Paired change = manager minus primitives. MAD measures pair-to-pair variation.",
)
console.table(
  rows.map(({ agent, case: scenario, starts, resumes, metrics: m }) => ({
    agent,
    scenario,
    starts,
    resumes,
    primitives: fmt(m.follow_ms.primitives),
    manager: fmt(m.follow_ms.manager),
    "change ms": fmt(m.follow_ms.paired_delta),
    "MAD ms": fmt(m.follow_ms.paired_mad),
    "raw turns/s": fmt(m.follow_turns_s.primitives),
    "mgr turns/s": fmt(m.follow_turns_s.manager),
    "Node Δ MiB": fmt(m.node_mib.paired_delta),
    "CLI Δ MiB": fmt(m.cli_mib.paired_delta),
  })),
)
console.log("In-process warm handle, microseconds per completed turn with 64-byte text deltas.")
console.table(
  in_process.map(({ chunks, metrics: { turn_us: m } }) => ({
    chunks,
    primitives: fmt(m.primitives),
    manager: fmt(m.manager),
    "change µs": fmt(m.paired_delta),
    "MAD µs": fmt(m.paired_mad),
  })),
)
console.log("Saved", join(root, "comparison.json"))
