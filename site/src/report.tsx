import { anchor, groups, href, measure, strategies, strategyKeys, suites } from "./benchmarks";
import type { Group, Measurement } from "./benchmarks";
import { OverviewChart, Scenarios, overviewCharts } from "./charts";
import { Agent, Caveat, MetricName, Reading } from "./comparison";
import { Header, Sections, machine, settings } from "./navigation";

function MetricLink({ group, data }: { group: Group; data: Measurement }) {
  return (
    <a href={href(group, data.metric)} title={data.definition}>
      <MetricName data={data} />
    </a>
  );
}

type TableProps = { group: Group; columns: Measurement[]; keys: string[]; label: string };

function WideTable({ group, columns, keys, label }: TableProps) {
  return (
    <div className="grid wide">
      <table aria-label={label}>
        <thead>
          <tr>
            <th scope="col">Agent</th>
            {keys.length > 1 && (
              <th scope="col" className="strategy">
                Strategy
              </th>
            )}
            {columns.map((data) => (
              <th scope="col" key={data.metric}>
                <MetricLink group={group} data={data} />
              </th>
            ))}
          </tr>
        </thead>
        {group.entries.map((entry, i) => {
          const rows = keys.filter((key) => entry.plan.strategies.includes(key));
          return (
            <tbody key={entry.plan.harness}>
              {rows.map((key, index) => (
                <tr key={key}>
                  {index === 0 && (
                    <th scope="rowgroup" rowSpan={rows.length}>
                      <Agent entry={entry} />
                    </th>
                  )}
                  {keys.length > 1 && (
                    <th scope="row" className="strategy">
                      {strategies[key]}
                    </th>
                  )}
                  {columns.map((data) => (
                    <Reading key={data.metric} data={data} index={i} strategy={key} />
                  ))}
                </tr>
              ))}
            </tbody>
          );
        })}
      </table>
    </div>
  );
}

// On a phone, put the three agents across the top so every value is visible
// without swiping a table sideways or hiding columns behind a selector.
function NarrowTable({ group, columns, keys, label }: TableProps) {
  const { entries } = group;
  return (
    <div className="grid narrow">
      <table aria-label={label}>
        <thead>
          <tr>
            <th scope="col">Metric</th>
            {entries.map((entry) => (
              <th scope="col" key={entry.plan.harness}>
                <Agent entry={entry} />
              </th>
            ))}
          </tr>
        </thead>
        {keys.map((key) => (
          <tbody key={key}>
            {keys.length > 1 && (
              <tr>
                <th scope="rowgroup" colSpan={entries.length + 1}>
                  {strategies[key]}
                </th>
              </tr>
            )}
            {columns.map((data) => (
              <tr key={data.metric}>
                <th scope="row">
                  <MetricLink group={group} data={data} />
                </th>
                {entries.map((entry, i) => (
                  <Reading key={entry.plan.harness} data={data} index={i} strategy={key} />
                ))}
              </tr>
            ))}
          </tbody>
        ))}
      </table>
    </div>
  );
}

const introductions: Record<string, string> = {
  lifecycle: "How process lifetime affects startup, follow-ups and memory.",
  idle: "What stays in memory during a pause and how quickly the next reply starts.",
  concurrency: "How simultaneous requests, cancellations and crashes affect other sessions.",
  workloads: "How streaming, longer prompts, tools and provider failures affect a turn.",
};

function Plan({
  group,
  separate,
  showMachine,
}: {
  group: Group;
  separate: boolean;
  showMachine: boolean;
}) {
  const keys = strategyKeys(group);
  const columns = group.metrics.map((metric) => measure(group, metric));
  const label = suites[group.plan.suite] + " · " + group.label;
  const props = { group, columns, keys, label };
  return (
    <article id={anchor(group) !== group.plan.suite ? anchor(group) : undefined} aria-label={label}>
      {separate && (
        <div className="group-heading">
          <h3>
            <a href={"#" + anchor(group)}>{group.label}</a>
          </h3>
          <span className="meta">{settings(group)}</span>
        </div>
      )}
      <WideTable {...props} />
      <NarrowTable {...props} />
      <Caveat group={group} />
      {showMachine && <p className="meta">{machine(group.entries)}</p>}
    </article>
  );
}

function Suite({
  suite,
  cases,
  showMachine,
}: {
  suite: string;
  cases: Group[];
  showMachine: boolean;
}) {
  const separate = cases.length > 1 || cases[0].slug !== suite;
  return (
    <section id={suite} className="suite" aria-label={suites[suite]}>
      <div className="group-heading">
        <h2>
          <a href={"#" + suite}>{suites[suite]}</a>
        </h2>
        {!separate && <span className="meta">{settings(cases[0])}</span>}
      </div>
      <p>{introductions[suite]}</p>
      {cases.length > 1 && <Scenarios cases={cases} />}
      {cases.map((group) => (
        <Plan key={group.slug} group={group} separate={separate} showMachine={showMachine} />
      ))}
    </section>
  );
}

function Report() {
  const charts = overviewCharts();
  const platforms = new Set(groups.map((g) => machine(g.entries)));
  const platform = platforms.size === 1 ? machine(groups[0].entries) : "";
  return (
    <main className="report" id={charts.length ? "overview" : undefined}>
      <title>harness-bench · Coding agent benchmarks</title>
      <Header />
      <h1 className="lede">Coding agent benchmarks with deterministic local replay.</h1>
      <Sections overview={charts.length > 0} />
      {charts.length > 0 && (
        <section className="overview" aria-label="Overview">
          <div className="group-heading">
            <h2>One worker per session</h2>
            {platform && <span className="meta">{platform}</span>}
          </div>
          <div className="charts">
            {charts.map((chart) => (
              <OverviewChart key={chart.metric} {...chart} />
            ))}
          </div>
        </section>
      )}
      {Object.keys(suites).map((suite) => {
        const cases = groups.filter((g) => g.plan.suite === suite);
        return (
          cases.length > 0 && (
            <Suite
              key={suite}
              suite={suite}
              cases={cases}
              showMachine={!charts.length || !platform}
            />
          )
        );
      })}
      <footer>
        <a href="#">Back to top ↑</a>
      </footer>
    </main>
  );
}

export { Report };
