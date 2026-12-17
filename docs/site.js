const byId = id => document.getElementById(id);
const suites = { lifecycle: "Lifecycle", idle: "Idle", concurrency: "Concurrency", workloads: "Workloads" };
const harnesses = { codex: "Codex", claude: "Claude Code", opencode: "OpenCode" };
const scenarios = {
  steady: "Steady", "head-of-line": "Slow peer", cancel: "Cancellation", crash: "Crash recovery",
  text: "Short text", stream: "Paced stream", "long-context": "Long context", tool: "Dynamic tool",
  mcp: "MCP tool", "provider-error": "Provider error", disconnect: "Disconnect",
};
const strategies = {
  "per-turn": "Per turn", "per-session": "Per session", "per-workspace": "Per workspace",
  shared: "Shared", "shared-evict": "Shared + evict", "keep-alive": "Keep alive",
  "unload-after-idle": "Unload after idle", "shutdown-after-idle": "Stop after idle",
  lru: "LRU", "bounded-pool": "Bounded pool",
};

// The same definitions drive the chart, numeric columns and caption.
const metrics = {
  service: ["Time per turn", "Turn", "ms", r => r.mean_service_ms_per_turn,
    "Mean time per turn, including startup, thread setup, release and final shutdown."],
  first: ["First prompt", "First", "ms", r => r.initial_first_text.median_ms,
    "Median time to the first text of each conversation, including any process launch."],
  follow: ["Follow-up latency", "Follow-up", "ms", r => r.follow_up_first_text.median_ms,
    "Median time to first text on follow-up prompts, including any restart or resume."],
  p95: ["Follow-up p95", "P95", "ms", r => r.follow_up_first_text.p95_ms,
    "95th percentile of follow-up latency. At least 20 observations are required."],
  peak: ["Peak memory", "Peak", "MiB", r => r.median_max_sampled_mib,
    "Median of the highest sampled memory footprint in each trial. Short peaks can be missed."],
  end: ["Retained memory", "End", "MiB", r => r.median_retained_mib,
    "Median memory retained after the last turn, before final teardown."],
  wake: ["Wake latency", "Wake", "ms", r => r.idle.first_return_ms,
    "Median time to first text on the first prompt after the idle gap, including any maintenance overrun."],
  idle: ["Idle memory", "Idle", "MiB", r => r.idle.median_gap_end_mib,
    "Median memory still held just before the first prompt after the idle gap."],
  cpu: ["Idle CPU", "CPU", "%", r => r.idle.median_cpu_pct,
    "Median CPU use during the idle gap, excluding release work. One busy core is 100%."],
  rate: ["Throughput", "Turns/s", "", r => r.parallel.median_turns_per_sec,
    "Median successful turns per second across trials. Setup and teardown are excluded."],
  parallel: ["First text", "Text", "ms", r => r.parallel.first_text.median_ms,
    "Median time from concurrent submission to the first text of a completed prompt."],
  peer: ["Peer latency", "Peers", "ms", r => r.parallel.peer_first_text.median_ms,
    "Median time to first text for the other sessions in the targeted wave."],
  interrupt: ["Interrupt latency", "Cancel", "ms", r => r.parallel.interrupt.median_ms,
    "Median time from the interrupt request to confirmed cancellation."],
  recovery: ["Crash recovery", "Recover", "ms", r => r.parallel.recovery.median_ms,
    "Median time from killing the worker to the first text from its replacement."],
  stream: ["Stream duration", "Stream", "ms", r => r.workload.stream.median_ms,
    "Median time between the first and last text chunks visible to the client. CLIs can combine chunks."],
  tool: ["Tool duration", "Tool", "ms", r => r.workload.tool.median_ms,
    "Median tool time from each CLI’s events. The timing boundaries differ across harnesses."],
  detect: ["Error detection", "Detect", "ms", r => r.workload.detection.median_ms,
    "Median time to the expected error on a separate probe session."],
  recover: ["Error recovery", "Recover", "ms", r => r.workload.recovery.median_ms,
    "Median time from the failed probe to a successful first text on the same worker."],
};

function metricKeys(plan) {
  const shared = ["service", "first", "follow", "peak", "p95", "end"];
  switch (plan.suite) {
    case "idle": return ["wake", "idle", "cpu", "peak"];
    case "concurrency": {
      const extra = { cancel: "interrupt", crash: "recovery", "head-of-line": "peer" }[plan.scenario];
      return [...new Set([extra, "rate", "parallel", "peer", "peak"].filter(Boolean))];
    }
    case "workloads": {
      const extra = {
        stream: ["stream"], tool: ["tool"], mcp: ["tool"],
        "provider-error": ["recover", "detect"], disconnect: ["recover", "detect"],
      }[plan.scenario];
      return [...(extra || []), ...shared];
    }
    default: return shared;
  }
}

function element(tag, text) {
  const node = document.createElement(tag);
  if (text !== undefined) node.textContent = text;
  return node;
}

function select(id, items, preferred) {
  const control = byId(id);
  control.replaceChildren(...items.map(([value, label]) => new Option(label, value)));
  if (items.some(([value]) => value === preferred)) control.value = preferred;
  control.parentElement.hidden = items.length < 2;
  return control.value;
}

function groupRuns(runs) {
  // Only compare matching plans. Repeated measurements remain distinct.
  const groups = [];
  for (const run of runs) {
    const { os, arch, build, harness_bench, summary } = run;
    for (const plan of summary.plans) {
      const { case_id, harness, strategies: _policies, ...workload } = plan;
      const key = JSON.stringify([os, arch, build, harness_bench, summary.memory_kind, workload]);
      let group = groups.find(g => g.key === key && !g.entries.some(e => e.plan.harness === harness));
      if (!group) {
        group = { key, plan, entries: [] };
        groups.push(group);
      }
      const rows = summary.strategies.filter(r => r.case_id === case_id);
      group.entries.push({ run, plan, rows });
    }
  }
  return groups;
}

const plural = (n, word) => n + " " + word + (n === 1 ? "" : "s");
function caseName({ plan: p }) {
  if (p.suite === "idle") return p.idle_ms + " ms idle";
  if (p.suite === "lifecycle") return plural(p.sessions, "session");
  return scenarios[p.scenario];
}

function command(plan) {
  const options = ["harness-bench run", "--harness", plan.harness, "--suite", plan.suite,
    "--strategy", plan.strategies.join(","), "--sessions", plan.sessions, "--workspaces", plan.workspaces,
    "--turns", plan.turns, "--repeats", plan.repeats];
  if (["workloads", "concurrency"].includes(plan.suite)) options.push("--scenario", plan.scenario);
  if (plan.history !== "short") options.push("--history", plan.history);
  if (plan.suite === "idle") options.push("--idle-ms", plan.idle_ms, "--idle-after-ms", plan.idle_after_ms,
    "--sample-ms", plan.sample_ms, "--lru-size", plan.lru_size);
  if (plan.suite === "concurrency") options.push("--concurrency", plan.concurrency, "--straggler-ms", plan.straggler_ms);
  if (["concurrency", "idle"].includes(plan.suite)) options.push("--pool-size", plan.pool_size);
  options.push("--first-token-ms", plan.first_token_ms, "--chunk-ms", plan.chunk_ms);
  if (plan.chunk_bytes) options.push("--chunk-bytes", plan.chunk_bytes);
  if (plan.reply_bytes) options.push("--reply-bytes", plan.reply_bytes);
  if (plan.timeout_secs !== 30) options.push("--timeout-secs", plan.timeout_secs);
  return options.join(" ");
}

function instructions({ run, plan }) {
  const box = element("div");
  const { harness, harness_version } = run.summary;
  const text = command(plan);
  const button = element("button", "Copy");
  button.setAttribute("aria-label", "Copy " + harnesses[harness] + " command");
  const code = element("code", text);
  button.onclick = async () => {
    try {
      await navigator.clipboard.writeText(text);
      button.textContent = "Copied";
    } catch {
      const range = document.createRange();
      range.selectNodeContents(code);
      window.getSelection().removeAllRanges();
      window.getSelection().addRange(range);
      button.textContent = "Selected";
    }
    setTimeout(() => { button.textContent = "Copy"; }, 1800);
  };
  const row = element("div");
  row.className = "command";
  row.append(code, button);
  box.append(element("strong", harnesses[harness] + " " + harness_version + " · " + run.transport),
    row, element("p", "Memory includes " + run.memory_scope + ". Replay engine " + run.replay + "."));
  return box;
}

const number = value => !Number.isFinite(value) ? "—" : value > 0 && value < .1 ? "<0.1" : value.toFixed(1);
const day = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "UTC" });
const heading = id => [metrics[id][1], metrics[id][2]].filter(Boolean).join(" · ");

function table(group, metric, strategy) {
  const options = metricKeys(group.plan);
  const others = options.filter(key => key !== metric).slice(0, 3);
  const [, , , get, definition] = metrics[metric];
  const descending = metric === "rate";
  const rows = group.entries.flatMap(({ run, rows }) => rows
    .filter(r => !strategy || r.strategy === strategy)
    .map(row => ({ row, harness: run.summary.harness, version: run.summary.harness_version, value: get(row) })));
  rows.sort((a, b) => {
    if (a.value == null || b.value == null) return Number(a.value == null) - Number(b.value == null);
    return descending ? b.value - a.value : a.value - b.value;
  });
  const max = Math.max(0, ...rows.map(r => r.value ?? 0));
  const labels = ["Harness", "Strategy", heading(metric) + (descending ? " ↓" : " ↑"), ...others.map(heading)];
  byId("columns").replaceChildren(...labels.map((name, index) => {
    const th = element("th", name);
    th.scope = "col";
    if (index === 2) th.setAttribute("aria-sort", descending ? "descending" : "ascending");
    if (index >= 2) th.title = metrics[[metric, ...others][index - 2]][4];
    if (index > 2) {
      const key = others[index - 3];
      const button = element("button", name);
      button.setAttribute("aria-label", "Compare " + metrics[key][0]);
      button.onclick = () => {
        byId("metric").value = key;
        byId("metric").dispatchEvent(new Event("change"));
        byId("metric").focus({ preventScroll: true });
      };
      th.replaceChildren(button);
    }
    return th;
  }));
  byId("rows").replaceChildren(...rows.map(({ row, value, harness, version }) => {
    const tr = element("tr");
    tr.dataset.harness = harness;
    const name = element("th", harnesses[harness]);
    name.scope = "row";
    name.append(element("small", version));
    const cell = element("td");
    const chart = element("div");
    chart.className = "metric";
    const track = element("div");
    track.className = "track";
    track.setAttribute("aria-hidden", "true");
    const bar = element("div");
    bar.style.width = (max && value ? (value / max) * 100 : 0) + "%";
    if (value > 0) bar.style.minWidth = "1px";
    track.append(bar);
    chart.append(track, element("span", number(value)));
    cell.append(chart);
    tr.append(name, element("td", strategies[row.strategy]), cell, ...others.map(key => element("td", number(metrics[key][3](row)))));
    return tr;
  }));
  const total = rows.reduce((n, r) => n + r.row.completed.n, 0);
  byId("caption").textContent = suites[group.plan.suite] + " results by " + metrics[metric][0];
  byId("note").textContent = definition + " " + total.toLocaleString("en-US") + " completed turns across " +
    plural(rows.length, "configuration") + ". " + (descending ? "Higher is better." : "Lower is better.");
}

function start(data) {
  if (data.format !== 1 || !data.runs?.length) throw new Error("No compatible runs");
  const groups = groupRuns(data.runs);
  const available = Object.keys(suites).filter(key => groups.some(g => g.plan.suite === key));
  const initial = new URLSearchParams(location.hash.slice(1));
  let suite = available.includes(initial.get("suite")) ? initial.get("suite") : available[0];
  let group;
  const tabs = available.map(key => {
    const button = element("button", suites[key]);
    button.onclick = () => {
      if (suite !== key) {
        suite = key;
        chooseSuite(new URLSearchParams({ harness: byId("harness").value }));
      }
    };
    return button;
  });
  byId("suites").replaceChildren(...tabs);

  function render() {
    const metric = byId("metric").value;
    const strategy = byId("strategies").value;
    const harness = byId("harness").value;
    const entries = group.entries.filter(e => (!harness || e.plan.harness === harness) &&
      (!strategy || e.plan.strategies.includes(strategy)));
    table({ plan: group.plan, entries }, metric, strategy);
    byId("commands").replaceChildren(...entries.map(instructions));
    if (suite === "idle" && entries.some(e => e.plan.harness === "claude")) {
      byId("note").append(" Claude Code keeps one worker per session. Codex and OpenCode share a worker for keep-alive and shutdown.");
    }
    const state = new URLSearchParams({ suite, case: byId("cases").value, metric });
    if (strategy) state.set("strategy", strategy);
    if (harness) state.set("harness", harness);
    history.replaceState(null, "", "#" + state);
  }
  function chooseGroup(preferences = new URLSearchParams()) {
    const plan = group.plan;
    const names = group.entries.map(e => e.plan.harness);
    select("harness", [["", "All harnesses"], ...names.map(key => [key, harnesses[key]])], preferences.get("harness"));
    byId("harness").parentElement.hidden = names.length < 2;
    function policies(preferred) {
      const harness = byId("harness").value;
      const entries = group.entries.filter(e => !harness || e.plan.harness === harness);
      const keys = [...new Set(entries.flatMap(e => e.plan.strategies))];
      select("strategies", [["", "All strategies"], ...keys.map(key => [key, strategies[key]])], preferred);
      byId("strategies").parentElement.hidden = keys.length < 2;
    }
    policies(preferences.get("strategy"));
    byId("harness").onchange = () => {
      policies(byId("strategies").value);
      render();
    };
    select("metric", metricKeys(plan).map(key => [key, metrics[key][0]]), preferences.get("metric"));
    const first = group.entries[0].run;
    const dates = [...new Set(group.entries.map(e => day.format(e.run.started_unix_ms)))];
    const os = first.os === "macos" ? "macOS" : first.os;
    const arch = first.arch === "aarch64" ? "arm64" : first.arch;
    byId("meta").textContent = dates.join(" – ") + " · " + os + " " + arch;
    byId("build").textContent = "harness-bench v" + first.harness_bench + " · " + first.build;
    const config = [plural(plan.sessions, "session"), plural(plan.turns, "turn"), plural(plan.repeats, "repeat")];
    if (suite === "concurrency") config.push(plan.concurrency + " concurrent");
    if (suite === "idle") config.push(plan.idle_ms + " ms idle");
    if (plan.history !== "short") config.push(plan.history === "long" ? "128 KiB" : "16 KiB");
    byId("config").textContent = config.join(" · ");
    byId("method").href = "https://github.com/851-labs/harness-bench/blob/main/docs/" + (suite === "lifecycle" ? "methodology" : suite) + ".md";
    render();
  }
  function chooseSuite(preferences = new URLSearchParams()) {
    tabs.forEach((tab, i) => tab.setAttribute("aria-pressed", String(available[i] === suite)));
    const cases = groups.filter(g => g.plan.suite === suite);
    const labels = cases.map(caseName);
    const items = cases.map((g, i) => labels.filter(l => l === labels[i]).length === 1
      ? [g.plan.scenario, labels[i]] : [g.plan.scenario + "-" + i, labels[i] + " · " + g.plan.history + " · #" + (i + 1)]);
    if (suite === "idle" || suite === "lifecycle") items.forEach((pair, i) => { pair[0] = String(i); });
    select("cases", items, preferences.get("case"));
    group = cases[byId("cases").selectedIndex];
    byId("cases").onchange = event => {
      group = cases[event.target.selectedIndex];
      chooseGroup(new URLSearchParams({ harness: byId("harness").value, strategy: byId("strategies").value }));
    };
    chooseGroup(preferences);
  }
  byId("strategies").onchange = render;
  byId("metric").onchange = render;
  chooseSuite(initial);
  byId("status").hidden = true;
  byId("results").hidden = false;
}

fetch("./benchmarks.json")
  .then(response => {
    if (!response.ok) throw new Error("Benchmarks unavailable");
    return response.json();
  })
  .then(start)
  .catch(() => {
    byId("status").textContent = "Couldn’t load the published benchmarks. Try reloading or download the JSON below.";
  });
