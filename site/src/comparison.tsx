import { Fragment } from "react";
import { command, groups, harnesses, href, metrics, plural, strategies, suites } from "./benchmarks";
import type { Entry, Group, Metric } from "./benchmarks";

const repo = "https://github.com/851-labs/harness-bench";
const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "UTC" });

type Link = { to: string; label: string; current?: boolean };

function Links({ items }: { items: Link[] }) {
  return items.map(({ to, label, current }, index) => (
    <Fragment key={to}>
      {index > 0 && " · "}
      {current ? <strong aria-current="page">{label}</strong> : <a href={to}>{label}</a>}
    </Fragment>
  ));
}

function Reproduce({ entries }: { entries: Entry[] }) {
  return (
    <details>
      <summary>Run this benchmark</summary>
      <p>
        Install <a href={repo + "#quick-start"}>harness-bench</a> and the CLI you want to measure.
        Run one command at a time on an idle machine.
      </p>
      {entries.map(({ run, plan }) => (
        <section key={plan.harness}>
          <h3>{harnesses[plan.harness]} {run.summary.harness_version}</h3>
          <p className="small">
            {run.transport} · {run.replay}. Memory includes {run.memory_scope}.
          </p>
          <pre><code>{command(plan)}</code></pre>
        </section>
      ))}
    </details>
  );
}

function number(value: number | null | undefined) {
  if (value == null) return "—";
  return value > 0 && value < 0.1 ? "<0.1" : value.toFixed(1);
}

function Comparison({ group, metric }: { group: Group; metric: Metric }) {
  const { entries, plan } = group;
  const [title, unit, read, description] = metrics[metric];
  const cases = groups.filter(g => g.plan.suite === plan.suite);
  const suiteLinks = Object.entries(suites).flatMap(([key, label]) => {
    const first = groups.find(g => g.plan.suite === key);
    return first ? [{ to: href(first), label, current: key === plan.suite }] : [];
  });
  const rows = Object.entries(strategies)
    .filter(([key]) => entries.some(e => e.plan.strategies.includes(key)))
    .map(([key, label]) => ({
      label,
      values: entries.map(e => {
        const row = e.rows.find(row => row.strategy === key);
        return number(row && read(row));
      }),
    }));
  const first = entries[0].run;
  const dates = [...new Set(entries.map(e => date.format(e.run.started_unix_ms)))];
  const os = first.os === "macos" ? "macOS" : first.os;
  const arch = first.arch === "aarch64" ? "arm64" : first.arch;
  const config = [plural(plan.sessions, "session"), plural(plan.turns, "turn") + " each", plural(plan.repeats, "repeat")];
  if (plan.suite === "idle") config.push(plan.idle_ms + " ms idle");
  if (plan.suite === "concurrency") config.push(plan.concurrency + " concurrent");
  if (plan.history !== "short") config.push(plan.history === "long" ? "128 KiB history" : "16 KiB history");
  const doc = plan.suite === "lifecycle" ? "methodology" : plan.suite;

  return (
    <>
      <nav aria-label="Benchmark suite"><Links items={suiteLinks} /></nav>
      {cases.length > 1 && (
        <nav aria-label="Scenario">
          <Links items={cases.map(g => ({
            label: g.label, to: href(g, g.metrics.includes(metric) ? metric : undefined), current: g === group,
          }))} />
        </nav>
      )}
      <h2>{title} <span>({unit})</span></h2>
      <p>{description}</p>
      <table aria-label={title + " in " + unit}>
        <thead>
          <tr>
            <th scope="col">Strategy</th>
            {entries.map(e => <th scope="col" key={e.plan.harness}>{harnesses[e.plan.harness]}</th>)}
          </tr>
        </thead>
        <tbody>
          {rows.map(({ label, values }) => (
            <tr key={label}>
              <th scope="row">{label}</th>
              {values.map((value, i) => <td key={entries[i].plan.harness}>{value}</td>)}
            </tr>
          ))}
        </tbody>
      </table>
      <p className="small">
        {config.join(", ")}. {os} {arch}, {dates.join(" – ")}.
        {rows.some(row => row.values.includes("—")) && " A dash means no measurement."}
      </p>
      {plan.suite === "idle" && entries.some(e => e.plan.harness === "claude") && (
        <p className="small">Claude Code keeps a process per session. Codex and OpenCode share a process for keep alive and stop after idle.</p>
      )}
      <details>
        <summary>Other metrics</summary>
        <p>
          <Links items={group.metrics.filter(key => key !== metric).map(key => ({
            to: href(group, key), label: metrics[key][0],
          }))} />
        </p>
      </details>
      <Reproduce entries={entries} />
      <p className="footer">
        <a href={repo}>GitHub</a> · <a href={repo + "/blob/main/docs/" + doc + ".md"}>Methodology</a>
        {" · "}<a href="/benchmarks.json" download>Download JSON</a>
      </p>
    </>
  );
}

export { Comparison };
