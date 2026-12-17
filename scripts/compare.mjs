// Rust controls every trial, including the Node host, replay checks and clocks.
// Balance driver order and strategy order independently within each agent.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { dirname, join, resolve } from "node:path"

const acp = process.argv[2] === "--acp"
const root = process.argv[acp ? 3 : 2]
if (!root || process.argv.length !== (acp ? 4 : 3)) {
  console.error("Usage: bun run bench:" + (acp ? "acp" : "adapters") + " results/<new-directory>")
  process.exit(2)
}
const bin = resolve(process.env.CARGO_TARGET_DIR ?? "target", "release", "harness-bench")
const designs = acp
  ? ["opencode", "gemini", "antigravity"].map((agent) => ({
      agent,
      drivers: ["rust", "typescript", "typescript-primitives", "typescript-manager"],
      strategies: ["shared", "per-workspace", "per-session", "per-turn"],
    }))
  : [
      {
        agent: "codex",
        drivers: ["rust", "typescript"],
        strategies: ["per-session", "shared", "per-turn"],
      },
      {
        agent: "claude",
        drivers: ["rust", "typescript", "typescript-cli"],
        strategies: ["per-session", "per-turn"],
      },
    ]
const rows = new Map()
const read = (path) => JSON.parse(readFileSync(path, "utf8"))
const rotate = (items, n) => [...items.slice(n % items.length), ...items.slice(0, n % items.length)]
const rounds = acp ? 8 : 6
const lines = (path) =>
  readFileSync(path, "utf8")
    .trim()
    .split("\n")
    .map((line) => JSON.parse(line))

function order(items, block) {
  const rotated = rotate(items, block)
  if (!acp) return rotated
  // Four treatments. Each ordered pair is adjacent once in four blocks.
  return [rotated[0], rotated[1], rotated[3], rotated[2]]
}

// Make process placement observable independently of each driver's counters.
// Normalize PIDs by first appearance so a changed trace fails the comparison.
function checkTrace(s, samples, trials, agent) {
  const { strategy } = s
  const trial = trials.find((t) => t.strategy === strategy)
  assert(trial)
  const { replay } = trial
  assert.equal(replay.requests, 12)
  assert.equal(replay.unknown, 0)
  assert.equal(replay.probes, 0)
  assert.equal(replay.rewrite_misses, 0)
  assert.deepEqual(Object.values(replay.by_session), [3, 3, 3, 3])
  if (acp) assert.equal(replay.title_requests, agent === "antigravity" ? 4 : 0)
  const starts = { shared: 1, "per-workspace": 2, "per-session": 4, "per-turn": 12 }[strategy]
  const turns = samples.filter((t) => t.strategy === strategy)
  assert.equal(turns.length, 12)
  const pids = new Map()
  for (const [i, t] of turns.entries()) {
    assert.equal(t.turn, 1 + Math.floor(i / 4))
    assert.equal(t.session, 1 + (i % 4))
    assert.equal(t.workspace, 1 + (i % 2))
    assert(t.pid > 1 && t.pid !== trial.node?.pid)
    if (!pids.has(t.pid)) pids.set(t.pid, pids.size)
    assert.equal(pids.get(t.pid), i % starts)
    assert(t.stream.bytes > 0 && t.stream.deltas > 0)
    assert.equal(t.thread_open_ms != null, i < 4 || strategy === "per-turn")
  }
  assert.equal(pids.size, starts)
  assert.equal(s.starts_per_trial, starts)
  return turns[0].first_text_ms
}
mkdirSync(dirname(root), { recursive: true })
mkdirSync(root)
for (const { agent, drivers, strategies } of designs) {
  const versions = new Map()
  for (let round = acp ? -1 : 0; round < rounds; round++) {
    const selected = order(strategies, acp ? Math.floor(Math.max(round, 0) / 2) : round)
    for (const driver of order(drivers, round + rounds)) {
      const dir = join(root, [agent, round < 0 ? "warmup" : round + 1, driver].join("-"))
      console.error(agent, round < 0 ? "warmup" : round + 1 + " of " + rounds, driver)
      execFileSync(
        bin,
        [
          "run",
          "--suite",
          "lifecycle",
          "--harness",
          agent,
          "--driver",
          driver,
          "--sessions",
          "4",
          "--workspaces",
          "2",
          "--turns",
          "3",
          "--repeats",
          "1",
          "--strategy",
          selected.join(","),
          "--output",
          dir,
        ],
        { stdio: ["ignore", "ignore", "pipe"] },
      )
      const manifest = read(join(dir, "manifest.json"))
      const summary = read(join(dir, "summary.json"))
      assert.equal(manifest.build, "release")
      assert.equal(manifest.driver, driver)
      assert.equal(manifest.harness, agent)
      assert.deepEqual(summary.plans, manifest.plans)
      for (const [name, value] of Object.entries({
        cli: manifest.harness_version,
        bench: manifest.harness_bench,
        replay: manifest.replay,
        model: manifest.model,
        ...manifest.node,
      })) {
        if (value == null) continue
        if (versions.has(name)) assert.equal(versions.get(name), value, name + " version changed")
        versions.set(name, value)
      }
      assert.equal(summary.strategies.length, strategies.length)
      const trials = lines(join(dir, "trials.jsonl"))
      const samples = lines(join(dir, "samples.jsonl"))
      assert.deepEqual(
        trials.map((t) => t.strategy),
        selected,
      )
      assert.equal(samples.length, strategies.length * 12)
      for (const s of summary.strategies) {
        const cold = checkTrace(s, samples, trials, agent)
        assert.equal(s.initial_first_text.n, 4)
        assert.equal(s.follow_up_first_text.n, 8)
        if (round < 0) continue
        const key = [agent, s.strategy, driver].join("/")
        const row = rows.get(key) ?? {
          agent,
          strategy: s.strategy,
          driver,
          cli: manifest.harness_version,
          node: manifest.node,
          trials: [],
        }
        row.trials.push({
          cold_ms: cold,
          first_ms: s.initial_first_text.median_ms,
          follow_ms: s.follow_up_first_text.median_ms,
          service_ms: s.mean_service_ms_per_turn,
          cli_mib: s.median_max_sampled_mib,
          retained_mib: s.median_retained_mib,
          node_mib: s.node?.median_max_sampled_mib,
          boot_ms: s.node?.startup.median_ms,
          ping_ms: s.node?.ping.median_ms,
        })
        rows.set(key, row)
      }
    }
  }
}

if (acp) {
  // Measure the memory / throughput trade-off after the lifecycle comparison.
  // All four chats issue a prompt at once, with a fresh home for each trial.
  for (const { agent } of designs) {
    console.error(agent, "parallel session manager")
    execFileSync(
      bin,
      [
        "run",
        "--harness",
        agent,
        "--driver",
        "typescript-manager",
        "--suite",
        "concurrency",
        "--scenario",
        "steady",
        "--concurrency",
        "4",
        "--sessions",
        "4",
        "--workspaces",
        "2",
        "--turns",
        "6",
        "--repeats",
        "6",
        "--strategy",
        "shared,per-session",
        "--first-token-ms",
        "50",
        "--output",
        join(root, "parallel", agent),
      ],
      { stdio: ["ignore", "ignore", "inherit"] },
    )
  }
}

const results = []
for (const { agent, drivers, strategies } of designs) {
  for (const strategy of strategies)
    for (const driver of drivers) {
      const row = rows.get([agent, strategy, driver].join("/"))
      assert.equal(row.trials.length, rounds)
      const median = {}
      for (const key of Object.keys(row.trials[0])) {
        const values = row.trials.map((t) => t[key]).sort((a, b) => a - b)
        if (values.every(Number.isFinite))
          median[key] = (values[rounds / 2 - 1] + values[rounds / 2]) / 2
      }
      results.push({ ...row, median })
    }
}
writeFileSync(join(root, "comparison.json"), JSON.stringify(results, null, 2) + "\n")
console.log("Medians across", rounds, "trials. Boot and ping are separate from prompt times.")
console.table(
  results.map(({ agent, strategy, driver, median }) => ({
    agent,
    strategy,
    driver,
    ...Object.fromEntries(
      Object.entries(median).map(([key, n]) => [key, Number(n.toFixed(key === "ping_ms" ? 3 : 2))]),
    ),
  })),
)
