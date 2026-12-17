// Six blocks balance both two-way and three-way comparisons. Rust still
// controls every trial, including the Node host, replay checks and clocks.
import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdirSync, readFileSync, writeFileSync } from "node:fs"
import { dirname, join, resolve } from "node:path"

const root = process.argv[2]
if (!root || process.argv.length !== 3) {
  console.error("Usage: npm run bench:adapters -- results/<new-directory>")
  process.exit(2)
}
const bin = resolve(process.env.CARGO_TARGET_DIR ?? "target", "release", "harness-bench")
const designs = [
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
const rounds = 6
mkdirSync(dirname(root), { recursive: true })
mkdirSync(root)
for (const { agent, drivers, strategies } of designs) {
  const versions = new Map()
  for (let round = 0; round < rounds; round++) {
    const selected = rotate(strategies, round)
    for (const driver of rotate(drivers, round)) {
      const dir = join(root, [agent, round + 1, driver].join("-"))
      console.error(agent, round + 1, "of", rounds, driver)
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
        ...manifest.node,
      })) {
        if (value == null) continue
        if (versions.has(name)) assert.equal(versions.get(name), value, name + " version changed")
        versions.set(name, value)
      }
      assert.equal(summary.strategies.length, strategies.length)
      for (const s of summary.strategies) {
        assert.equal(s.initial_first_text.n, 4)
        assert.equal(s.follow_up_first_text.n, 8)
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
          first_ms: s.initial_first_text.median_ms,
          follow_ms: s.follow_up_first_text.median_ms,
          service_ms: s.mean_service_ms_per_turn,
          cli_mib: s.median_max_sampled_mib,
          node_mib: s.node?.median_max_sampled_mib,
          boot_ms: s.node?.startup.median_ms,
          ping_ms: s.node?.ping.median_ms,
        })
        rows.set(key, row)
      }
    }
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
        if (values.every(Number.isFinite)) median[key] = (values[2] + values[3]) / 2
      }
      results.push({ ...row, median })
    }
}
writeFileSync(join(root, "comparison.json"), JSON.stringify(results, null, 2) + "\n")
console.log("Medians across six trials. Boot and ping are separate from prompt times.")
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
