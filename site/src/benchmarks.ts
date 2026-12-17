import snapshot from "../benchmarks.json";

type Timing = { median_ms: number | null; p95_ms: number | null };
type Row = {
  case_id: number;
  strategy: string;
  initial_first_text: Timing;
  follow_up_first_text: Timing;
  mean_service_ms_per_turn: number | null;
  median_max_sampled_mib: number | null;
  median_retained_mib: number | null;
  idle?: {
    first_return_ms: number | null;
    median_gap_end_mib: number | null;
    median_cpu_pct: number | null;
  };
  parallel?: {
    median_turns_per_sec: number | null;
    first_text: Timing;
    peer_first_text: Timing;
    interrupt: Timing;
    recovery: Timing;
  };
  workload?: {
    stream: Timing;
    tool: Timing;
    detection: Timing;
    recovery: Timing;
  };
};

type Plan = (typeof snapshot.runs)[number]["summary"]["plans"][number];
type Run = (typeof snapshot.runs)[number];
type Entry = { run: Run; plan: Plan; rows: Row[] };
type Group = {
  slug: string;
  label: string;
  key: string;
  plan: Plan;
  entries: Entry[];
  metrics: Metric[];
};

const suites: Record<string, string> = {
  lifecycle: "Lifecycle",
  idle: "Idle",
  concurrency: "Concurrency",
  workloads: "Workloads",
};
const harnesses: Record<string, string> = {
  codex: "Codex",
  claude: "Claude Code",
  opencode: "OpenCode",
  gemini: "Gemini CLI",
  antigravity: "Antigravity",
};
const scenarios: Record<string, string> = {
  steady: "Steady load",
  "head-of-line": "Slow peer",
  cancel: "Cancellation",
  crash: "Process crash",
  text: "Short text",
  stream: "Paced stream",
  "long-context": "Long context",
  tool: "Dynamic tool",
  mcp: "MCP tool",
  "provider-error": "Provider error",
  disconnect: "Disconnect",
};
const strategies: Record<string, string> = {
  "per-turn": "Per turn",
  "per-session": "Per session",
  "per-workspace": "Per workspace",
  shared: "Shared",
  "shared-evict": "Shared + evict",
  "keep-alive": "Keep alive",
  "unload-after-idle": "Unload after idle",
  "shutdown-after-idle": "Stop after idle",
  lru: "LRU",
  "bounded-pool": "Bounded pool",
};

const metrics = {
  service: [
    "Time per turn",
    "ms",
    (r) => r.mean_service_ms_per_turn,
    "Mean time per turn, including startup, thread setup, release and final shutdown.",
  ],
  first: [
    "First prompt",
    "ms",
    (r) => r.initial_first_text.median_ms,
    "Median time to the first text of each conversation, including any process launch.",
  ],
  follow: [
    "Follow-up latency",
    "ms",
    (r) => r.follow_up_first_text.median_ms,
    "Median time to first text on a follow-up prompt, including any restart or resume.",
  ],
  p95: [
    "Follow-up p95",
    "ms",
    (r) => r.follow_up_first_text.p95_ms,
    "95th percentile of follow-up latency. At least 20 observations are required.",
  ],
  peak: [
    "Peak memory",
    "MiB",
    (r) => r.median_max_sampled_mib,
    "Median of the highest sampled memory footprint in each trial. Short peaks can be missed.",
  ],
  end: [
    "Retained memory",
    "MiB",
    (r) => r.median_retained_mib,
    "Median memory retained after the last turn, before final teardown.",
  ],
  wake: [
    "Wake latency",
    "ms",
    (r) => r.idle?.first_return_ms,
    "Median time to first text after a pause, including any unfinished cleanup.",
  ],
  idle: [
    "Idle memory",
    "MiB",
    (r) => r.idle?.median_gap_end_mib,
    "Median memory still held just before the first prompt after the idle gap.",
  ],
  cpu: [
    "Idle CPU",
    "%",
    (r) => r.idle?.median_cpu_pct,
    "Median CPU use during the idle gap, excluding release work. One busy core is 100%.",
  ],
  rate: [
    "Throughput",
    "turns/s",
    (r) => r.parallel?.median_turns_per_sec,
    "Median successful turns per second across trials. Setup and teardown are excluded.",
  ],
  parallel: [
    "First text",
    "ms",
    (r) => r.parallel?.first_text.median_ms,
    "Median time from concurrent submission to the first text of a completed prompt.",
  ],
  peer: [
    "Peer latency",
    "ms",
    (r) => r.parallel?.peer_first_text.median_ms,
    "Median time to first text for the other sessions in the targeted wave.",
  ],
  interrupt: [
    "Interrupt latency",
    "ms",
    (r) => r.parallel?.interrupt.median_ms,
    "Median time from the interrupt request to confirmed cancellation.",
  ],
  recovery: [
    "Crash recovery",
    "ms",
    (r) => r.parallel?.recovery.median_ms,
    "Median time from killing the worker to the first text from its replacement.",
  ],
  stream: [
    "Stream duration",
    "ms",
    (r) => r.workload?.stream.median_ms,
    "Median time between the first and last text chunks visible to the client. CLIs can combine chunks.",
  ],
  tool: [
    "Tool duration",
    "ms",
    (r) => r.workload?.tool.median_ms,
    "Median tool time from each CLI’s events. The timing boundaries differ across harnesses.",
  ],
  detect: [
    "Error detection",
    "ms",
    (r) => r.workload?.detection.median_ms,
    "Median time to the expected error on a separate probe session.",
  ],
  recover: [
    "Error recovery",
    "ms",
    (r) => r.workload?.recovery.median_ms,
    "Median time from the failed probe to a successful first text on the same worker.",
  ],
} satisfies Record<string, [string, string, (row: Row) => number | null | undefined, string]>;
type Metric = keyof typeof metrics;

function command(plan: Plan) {
  const options = [
    "harness-bench run",
    "--harness",
    plan.harness,
    "--suite",
    plan.suite,
    "--strategy",
    plan.strategies.join(","),
    "--sessions",
    plan.sessions,
    "--workspaces",
    plan.workspaces,
    "--turns",
    plan.turns,
    "--repeats",
    plan.repeats,
  ];
  if (["workloads", "concurrency"].includes(plan.suite)) options.push("--scenario", plan.scenario);
  if (plan.history !== "short") options.push("--history", plan.history);
  if (plan.suite === "idle")
    options.push(
      "--idle-ms",
      plan.idle_ms,
      "--idle-after-ms",
      plan.idle_after_ms,
      "--sample-ms",
      plan.sample_ms,
      "--lru-size",
      plan.lru_size,
    );
  if (plan.suite === "concurrency")
    options.push("--concurrency", plan.concurrency, "--straggler-ms", plan.straggler_ms);
  if (["concurrency", "idle"].includes(plan.suite)) options.push("--pool-size", plan.pool_size);
  options.push("--first-token-ms", plan.first_token_ms, "--chunk-ms", plan.chunk_ms);
  if (plan.chunk_bytes) options.push("--chunk-bytes", plan.chunk_bytes);
  if (plan.reply_bytes) options.push("--reply-bytes", plan.reply_bytes);
  if (plan.timeout_secs !== 30) options.push("--timeout-secs", plan.timeout_secs);
  return options.join(" ");
}

function metricKeys(plan: Plan): Metric[] {
  const common: Metric[] = ["follow", "first", "service", "p95", "peak", "end"];
  switch (plan.suite) {
    case "lifecycle":
      return common;
    case "idle":
      return ["wake", "idle", "cpu", "peak"];
    case "concurrency": {
      const extra: Record<string, Metric> = {
        cancel: "interrupt",
        crash: "recovery",
        "head-of-line": "peer",
      };
      const first = extra[plan.scenario] ?? "rate";
      return [...new Set<Metric>([first, "rate", "parallel", "peer", "peak"])];
    }
    case "workloads": {
      const extra: Record<string, Metric[]> = {
        stream: ["stream"],
        tool: ["tool"],
        mcp: ["tool"],
        "provider-error": ["recover", "detect"],
        disconnect: ["recover", "detect"],
      };
      return [...(extra[plan.scenario] ?? []), ...common];
    }
    default:
      throw new Error("Unknown suite " + plan.suite);
  }
}

function plural(count: number, unit: string) {
  return count + " " + unit + (count === 1 ? "" : "s");
}

function groupRuns(runs: Run[]) {
  const groups: Group[] = [];
  for (const run of runs) {
    const { os, arch, build, harness_bench, summary } = run;
    for (const plan of summary.plans) {
      // Compare like plans. Keep reruns separate, even for the same CLI version.
      const { case_id, harness, strategies: _policies, ...workload } = plan;
      const key = JSON.stringify([os, arch, build, harness_bench, summary.memory_kind, workload]);
      let group = groups.find(
        (g) => g.key === key && !g.entries.some((e) => e.plan.harness === harness),
      );
      if (!group) {
        const { suite, scenario } = plan;
        const base = suite === "idle" || suite === "lifecycle" ? suite : suite + "/" + scenario;
        const label =
          suite === "lifecycle"
            ? plural(plan.sessions, "session")
            : suite === "idle"
              ? plan.idle_ms + " ms idle"
              : scenarios[scenario];
        const ordinal =
          groups.filter((g) => g.slug === base || g.slug.startsWith(base + "/")).length + 1;
        group = {
          slug: ordinal === 1 ? base : base + "/" + ordinal,
          label: ordinal === 1 ? label : label + " (" + ordinal + ")",
          key,
          plan,
          entries: [],
          metrics: metricKeys(plan),
        };
        groups.push(group);
      }
      const rows = summary.strategies.filter((row) => row.case_id === case_id);
      group.entries.push({ run, plan, rows });
    }
  }
  const order = Object.keys(harnesses);
  for (const group of groups) {
    group.entries.sort((a, b) => order.indexOf(a.plan.harness) - order.indexOf(b.plan.harness));
  }
  const suiteOrder = Object.keys(suites);
  return groups.sort((a, b) => suiteOrder.indexOf(a.plan.suite) - suiteOrder.indexOf(b.plan.suite));
}

if (snapshot.format !== 1 || !snapshot.runs.length)
  throw new Error("Expected a nonempty v1 benchmark export");
const groups = groupRuns(snapshot.runs);

function href(group: Group, metric: Metric) {
  return "/" + group.slug + "/" + metric + "/";
}

function anchor(group: Group) {
  // A second setup needs separate destinations for the suite and its first plan.
  if (group.slug === group.plan.suite && groups.some((g) => g.slug === group.slug + "/2")) {
    return group.slug + "-1";
  }
  return group.slug.replaceAll("/", "-");
}

function format(value: number) {
  return value > 0 && value < 0.1 ? "<0.1" : value.toFixed(1);
}

function strategyKeys(group: Group) {
  return Object.keys(strategies).filter((key) =>
    group.entries.some((e) => e.plan.strategies.includes(key)),
  );
}

// Both table orientations and the permanent metric links use the same readings.
// Scale the bars across a matched plan and compare policies within each CLI.
function column(
  title: string,
  unit: string,
  definition: string,
  data: { harness: string; values: Map<string, number> }[],
  higher = false,
) {
  const series = data.map(({ harness, values }) => {
    const readings = [...values.values()];
    // Include visible ties, and avoid marking a winner for a single distinct result.
    const best =
      new Set(readings.map(format)).size > 1
        ? format((higher ? Math.max : Math.min)(...readings))
        : null;
    return { harness, values, best };
  });
  const max = Math.max(0, ...series.flatMap((s) => [...s.values.values()]));
  return { title, unit, definition, higher, series, max };
}

function measure(group: Group, metric: Metric) {
  const [title, unit, read, definition] = metrics[metric];
  const data = group.entries.map(({ plan, rows }) => {
    const values = new Map<string, number>();
    for (const row of rows) {
      const value = read(row);
      if (value != null) values.set(row.strategy, value);
    }
    return { harness: plan.harness, values };
  });
  return column(title, unit, definition, data, metric === "rate");
}

type Measurement = ReturnType<typeof column>;

export {
  anchor,
  column,
  command,
  format,
  groups,
  harnesses,
  href,
  measure,
  metrics,
  plural,
  strategies,
  strategyKeys,
  suites,
};
export type { Entry, Group, Measurement, Metric };
