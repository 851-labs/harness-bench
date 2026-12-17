import {
  anchor,
  format,
  groups,
  harnesses,
  measure,
  metrics,
  strategies,
  strategyKeys,
  suites,
} from "./benchmarks";
import type { Group, Metric } from "./benchmarks";
import { MetricName, ValueCell } from "./comparison";
import { Arrow } from "./navigation";

type Chart = { group: Group; metric: Metric };

function overviewCharts() {
  const charts: Chart[] = [];
  for (const [suite, metric] of [
    ["lifecycle", "follow"],
    ["concurrency", "rate"],
    ["lifecycle", "peak"],
  ] as const) {
    const group = groups.find(
      (g) =>
        g.plan.suite === suite &&
        g.plan.scenario === "steady" &&
        g.entries.some((e) =>
          e.rows.some((r) => r.strategy === "per-session" && metrics[metric][2](r) != null),
        ),
    );
    if (group) charts.push({ group, metric });
  }
  return charts;
}

function OverviewChart({ group, metric }: Chart) {
  const { title, series, higher, unit } = measure(group, metric);
  const max = Math.max(...series.map((s) => s.values.get("per-session") ?? 0));
  const source = group.plan.suite === "concurrency" ? group.label : suites[group.plan.suite];
  return (
    <a className="chart" href={"#" + anchor(group)}>
      <h3>
        {title}
        <Arrow />
      </h3>
      <p>
        {source} · {unit} · {higher ? "Higher" : "Lower"} is better
      </p>
      <div className="plot">
        {series.map(({ harness, values }) => {
          const value = values.get("per-session");
          const text = value == null ? "—" : format(value);
          const fraction = max > 0 && value != null ? value / max : 0;
          const top = 100 - fraction * 80;
          return (
            <div className={"sample " + harness} key={harness}>
              <span className="sample-label">
                {harnesses[harness]}{" "}
                <span className="sr">{value == null ? "Not measured" : text}</span>
              </span>
              <svg className="column" width="100%" height="100%" aria-hidden="true">
                <rect x="20%" y={top + "%"} width="60%" height={fraction * 80 + "%"} />
                <text x="50%" y={top + "%"} dy="-7" textAnchor="middle">
                  {text}
                </text>
              </svg>
              <svg className="horizontal" width="100%" height="10" aria-hidden="true">
                <rect width={fraction * 100 + "%"} height="100%" />
              </svg>
              <span className="sample-value" aria-hidden="true">
                {text}
              </span>
            </div>
          );
        })}
      </div>
    </a>
  );
}

function Scenarios({ cases }: { cases: Group[] }) {
  const agents = Object.keys(harnesses).filter((h) =>
    cases.some((g) => g.entries.some((e) => e.plan.harness === h)),
  );
  const suite = suites[cases[0].plan.suite];
  // Only draw a scenario summary when the same process strategy is available.
  const strategy = ["per-session", ...strategyKeys(cases[0])].find((key) =>
    cases.every((g) => g.entries.every((e) => e.plan.strategies.includes(key))),
  );
  if (!strategy)
    return (
      <nav className="scenarios" aria-label={suite + " scenarios"}>
        {cases.map((g) => (
          <a key={g.slug} href={"#" + anchor(g)}>
            {g.label}
          </a>
        ))}
      </nav>
    );
  return (
    <div className="grid scenarios">
      <table aria-label={suite + " by scenario · " + strategies[strategy]}>
        <thead>
          <tr>
            <th scope="col">
              Scenario<span className="version">{strategies[strategy]}</span>
            </th>
            {agents.map((h) => (
              <th scope="col" key={h}>
                <span className={"agent " + h}>{harnesses[h]}</span>
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {cases.map((g) => {
            const data = measure(g, g.metrics[0]);
            const values = agents.map((h) =>
              data.series.find((s) => s.harness === h)?.values.get(strategy),
            );
            const max = Math.max(0, ...values.map((v) => v ?? 0));
            return (
              <tr key={g.slug}>
                <th scope="row">
                  <a href={"#" + anchor(g)}>
                    <span>{g.label}</span>
                    <span>
                      <MetricName data={data} />
                    </span>
                  </a>
                </th>
                {agents.map((harness, i) => (
                  <ValueCell
                    key={harness}
                    data={data}
                    harness={harness}
                    value={values[i]}
                    max={max}
                  />
                ))}
              </tr>
            );
          })}
        </tbody>
      </table>
    </div>
  );
}

export { OverviewChart, Scenarios, overviewCharts };
