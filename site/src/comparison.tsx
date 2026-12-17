import { command, harnesses, metrics, plural, strategies, suites } from "./benchmarks";
import type { Entry } from "./benchmarks";
import { Chevron, Navigation } from "./navigation";
import type { Selection } from "./navigation";

const repo = "https://github.com/851-labs/harness-bench";
const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "UTC" });

function Reproduce({ entries }: { entries: Entry[] }) {
  return (
    <details className="reproduce">
      <summary>
        <svg width="18" height="18" viewBox="0 0 18 18" aria-hidden="true">
          <path d="m3 4 5 5-5 5m6 0h6" />
        </svg>
        Run this benchmark
        <Chevron />
      </summary>
      <p>
        Install <a href={repo + "#quick-start"}>harness-bench</a> and the CLI you want to measure.
        Run one command at a time on an idle machine.
      </p>
      {entries.map(({ run, plan }) => (
        <section key={plan.harness}>
          <h3>{harnesses[plan.harness]} {run.summary.harness_version}</h3>
          <p>{run.transport} · {run.replay}. Memory includes {run.memory_scope}.</p>
          <pre><code>{command(plan)}</code></pre>
        </section>
      ))}
    </details>
  );
}

function format(value: number) {
  return value > 0 && value < 0.1 ? "<0.1" : value.toFixed(1);
}

function Results({ group, metric }: Selection) {
  const [title, unit, read] = metrics[metric];
  const highest = metric === "rate";
  const direction = highest ? "Highest" : "Lowest";
  const rows = Object.entries(strategies).filter(([key]) =>
    group.entries.some(e => e.plan.strategies.includes(key)),
  );
  const columns = group.entries.map(({ plan, rows }) => {
    const values = new Map<string, number>();
    for (const row of rows) {
      const value = read(row);
      if (value != null) values.set(row.strategy, value);
    }
    // Highlight ties at the precision the reader sees. There is no comparison
    // when a column contains a single reading or all displayed values match.
    const readings = [...values.values()];
    const distinct = new Set(readings.map(format));
    const best = distinct.size > 1 ? format((highest ? Math.max : Math.min)(...readings)) : null;
    return { harness: plan.harness, values, best };
  });
  const hasHighlight = columns.some(column => column.best != null);
  const hasMissing = columns.some(column => column.values.size < rows.length);
  const first = group.entries[0].run;
  const dates = [...new Set(group.entries.map(e => date.format(e.run.started_unix_ms)))];
  const os = first.os === "macos" ? "macOS" : first.os;
  const arch = first.arch === "aarch64" ? "arm64" : first.arch;

  return (
    <>
      <div className="grid">
        <table aria-label={title + " in " + unit} aria-describedby="definition">
          <thead>
            <tr>
              <th scope="col">Strategy</th>
              {group.entries.map(({ plan, run }) => (
                <th scope="col" key={plan.harness}>
                  {harnesses[plan.harness]}
                  <span className="version">v{run.summary.harness_version}</span>
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map(([key, label]) => (
              <tr key={key}>
                <th scope="row">{label}</th>
                {columns.map(({ harness, values, best }) => {
                  const value = values.get(key);
                  if (value == null) return (
                    <td key={harness} className="missing" aria-label="Not measured">—</td>
                  );
                  const text = format(value);
                  return (
                    <td key={harness} className={text === best ? "best" : undefined}>
                      {text === best && <span className="sr">{direction} in this column. </span>}
                      {text}<span className="unit"> {unit}</span>
                    </td>
                  );
                })}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <div className="notes">
        {hasHighlight && <span className="key">{direction} per column</span>}
        {hasMissing && <span>— &nbsp;Not measured</span>}
        <span className="machine">{os} {arch} · {dates.join(" – ")}</span>
      </div>
    </>
  );
}

function Comparison({ group, metric }: Selection) {
  const { entries, plan } = group;
  const [title, , , description] = metrics[metric];
  const config = [plural(plan.sessions, "session") + " × " + plural(plan.turns, "turn"), plural(plan.repeats, "repeat")];
  if (plan.suite === "idle") config.push(plan.idle_ms + " ms idle");
  if (plan.suite === "concurrency") config.push(plan.concurrency + " concurrent");
  if (plan.history !== "short") config.push(plan.history === "long" ? "128 KiB history" : "16 KiB history");
  const doc = plan.suite === "lifecycle" ? "methodology" : plan.suite;

  return (
    <main>
      <title>{[title, suites[plan.suite], group.label, "harness-bench"].join(" · ")}</title>
      <header>
        <h1><a href="/">harness-bench</a></h1>
        <p>Coding agent benchmarks with deterministic local replay.</p>
      </header>
      <Navigation group={group} metric={metric} settings={config.join(" · ")} />
      <h2 className="sr">{title}</h2>
      <p id="definition">{description}</p>
      <Results group={group} metric={metric} />
      {plan.suite === "idle" && entries.some(e => e.plan.harness === "claude") && (
        <p className="caveat">For keep alive and stop after idle, Claude Code uses a process per session. Codex and OpenCode share one.</p>
      )}
      <Reproduce entries={entries} />
      <nav className="project" aria-label="Project">
        <a href={repo + "/blob/main/docs/" + doc + ".md"}>Methodology</a>
        <a href={repo}>GitHub</a>
      </nav>
    </main>
  );
}

export { Comparison };
