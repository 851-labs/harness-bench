import {
  anchor,
  command,
  format,
  harnesses,
  measure,
  strategies,
  strategyKeys,
  suites,
} from "./benchmarks";
import type { Entry, Group, Measurement, Metric } from "./benchmarks";
import { Header, machine, repo, settings } from "./navigation";

function Commands({ entries }: { entries: Entry[] }) {
  return (
    <section className="commands">
      <h2>Run locally</h2>
      <p>
        Install <a href={repo + "/blob/main/docs/benchmarks.md#quick-start"}>harness-bench</a> and
        the CLI you want to measure. Run one command at a time on an idle machine.
      </p>
      {entries.map(({ run, plan }) => (
        <section key={plan.harness}>
          <h3>
            {harnesses[plan.harness]} {run.summary.harness_version}
          </h3>
          <pre>
            <code>{command(plan)}</code>
          </pre>
        </section>
      ))}
    </section>
  );
}

function MetricName({ data }: { data: Measurement }) {
  return (
    <>
      {data.title}
      <span className="sr"> · {data.higher ? "Higher" : "Lower"} is better</span>
    </>
  );
}

function Agent({ harness, version }: { harness: string; version: string }) {
  return (
    <span className={"agent " + harness}>
      {harnesses[harness]}
      <span className="version">v{version}</span>
    </span>
  );
}

type ValueCellProps = {
  data: Measurement;
  harness: string;
  value: number | undefined;
  max?: number;
  best?: string | null;
};

function ValueCell({ data, harness, value, max = data.max, best }: ValueCellProps) {
  if (value == null)
    return (
      <td className="missing" aria-label="Not measured">
        —
      </td>
    );
  const text = format(value);
  const winner = text === best;
  const width = max > 0 ? (100 * value) / max : 0;
  return (
    <td className={harness + (winner ? " best" : "")}>
      <svg className="bar" aria-hidden="true" width="100%" height="100%">
        <rect width={width + "%"} height="100%" />
      </svg>
      {winner && (
        <span className="sr">
          {data.higher ? "Highest" : "Lowest"} for {harnesses[harness]}.{" "}
        </span>
      )}
      <span className="reading">
        {text}
        <span className="unit"> {data.unit}</span>
      </span>
    </td>
  );
}

type ReadingProps = { data: Measurement; index: number; strategy: string };

function Reading({ data, index, strategy }: ReadingProps) {
  const { harness, values, best } = data.series[index];
  return <ValueCell data={data} harness={harness} value={values.get(strategy)} best={best} />;
}

function Caveat({ group }: { group: Group }) {
  if (group.plan.suite !== "idle" || !group.entries.some((e) => e.plan.harness === "claude"))
    return null;
  return (
    <p className="caveat">
      For keep alive and stop after idle, Claude Code uses a process per session. The other agents
      share one process per agent.
    </p>
  );
}

// A single metric can still be shared as a standalone comparison.
function Comparison({ group, metric }: { group: Group; metric: Metric }) {
  const { entries, plan } = group;
  const data = measure(group, metric);
  const rows = strategyKeys(group);
  const hasMissing = data.series.some((s) => s.values.size < rows.length);
  const suite = suites[plan.suite];
  return (
    <main className="detail">
      <title>{[data.title, suite, group.label, "harness-bench"].join(" · ")}</title>
      <Header suite={plan.suite} />
      <a className="back" href={"/#" + anchor(group)}>
        ← All results
      </a>
      <div className="group-heading">
        <p className="context">
          {suite}
          {["concurrency", "workloads"].includes(plan.suite) && " / " + group.label}
        </p>
        <span className="meta">{settings(group)}</span>
      </div>
      <h1>{data.title}</h1>
      <p id="definition">{data.definition}</p>
      <div className="grid">
        <table aria-label={data.title + " in " + data.unit} aria-describedby="definition">
          <thead>
            <tr>
              <th scope="col">Strategy</th>
              {entries.map((entry) => (
                <th scope="col" key={entry.plan.harness}>
                  <Agent harness={entry.plan.harness} version={entry.run.summary.harness_version} />
                </th>
              ))}
            </tr>
          </thead>
          <tbody>
            {rows.map((key) => (
              <tr key={key}>
                <th scope="row">{strategies[key]}</th>
                {entries.map((entry, i) => (
                  <Reading key={entry.plan.harness} data={data} index={i} strategy={key} />
                ))}
              </tr>
            ))}
          </tbody>
        </table>
      </div>
      <div className="notes">
        {hasMissing && <span>— Not measured</span>}
        <span className="machine">{machine(entries)}</span>
      </div>
      <Caveat group={group} />
      <Commands entries={entries} />
    </main>
  );
}

export { Agent, Caveat, Comparison, MetricName, Reading, ValueCell };
