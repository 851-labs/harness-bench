import acp from "../acp.json";
import {
  anchor,
  column,
  groups,
  href,
  measure,
  strategies,
  strategyKeys,
  suites,
} from "./benchmarks";
import type { Group, Measurement } from "./benchmarks";
import { OverviewChart, Scenarios, overviewCharts } from "./charts";
import { Agent, Caveat, MetricName, Reading } from "./comparison";
import { Arrow, Header, Sections, machine, platform, repo, settings } from "./navigation";

type Column = Measurement & { link?: string };
type TableProps = {
  entries: { harness: string; version: string; strategies: string[] }[];
  columns: Column[];
  keys: string[];
  label: string;
};

function MetricHeading({ data }: { data: Column }) {
  return data.link ? (
    <a href={data.link} title={data.definition}>
      <MetricName data={data} />
    </a>
  ) : (
    <span title={data.definition}>
      <MetricName data={data} />
    </span>
  );
}

function WideTable({ entries, columns, keys, label }: TableProps) {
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
              <th scope="col" key={data.title}>
                <MetricHeading data={data} />
              </th>
            ))}
          </tr>
        </thead>
        {entries.map((entry, i) => {
          const rows = keys.filter((key) => entry.strategies.includes(key));
          return (
            <tbody key={entry.harness}>
              {rows.map((key, index) => (
                <tr key={key}>
                  {index === 0 && (
                    <th scope="rowgroup" rowSpan={rows.length}>
                      <Agent harness={entry.harness} version={entry.version} />
                    </th>
                  )}
                  {keys.length > 1 && (
                    <th scope="row" className="strategy">
                      {strategies[key]}
                    </th>
                  )}
                  {columns.map((data) => (
                    <Reading key={data.title} data={data} index={i} strategy={key} />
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
function NarrowTable({ entries, columns, keys, label }: TableProps) {
  return (
    <div className="grid narrow">
      <table aria-label={label}>
        <thead>
          <tr>
            <th scope="col">Metric</th>
            {entries.map((entry) => (
              <th scope="col" key={entry.harness}>
                <Agent harness={entry.harness} version={entry.version} />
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
              <tr key={data.title}>
                <th scope="row">
                  <MetricHeading data={data} />
                </th>
                {entries.map((entry, i) => (
                  <Reading key={entry.harness} data={data} index={i} strategy={key} />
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
  const columns = group.metrics.map((metric) => ({
    ...measure(group, metric),
    link: href(group, metric),
  }));
  const label = suites[group.plan.suite] + " · " + group.label;
  const entries = group.entries.map(({ plan, run }) => ({
    harness: plan.harness,
    version: run.summary.harness_version,
    strategies: plan.strategies,
  }));
  const props = { entries, columns, keys, label };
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

// The SDK and native comparisons have different timing boundaries. Keep the
// ACP matrix separate while sharing the report's table layout and cell scales.
function AcpTable<K extends string>({
  label,
  read,
  fields,
}: {
  label: string;
  read: (agent: (typeof acp.agents)[number]) => ({ strategy: string } & Record<K, number>)[];
  fields: [key: K, title: string, unit: string, definition: string][];
}) {
  const entries = acp.agents.map((agent) => ({
    harness: agent.harness,
    version: agent.version,
    strategies: read(agent).map((row) => row.strategy),
  }));
  const columns = fields.map(([key, title, unit, definition]) =>
    column(
      title,
      unit,
      definition,
      acp.agents.map((agent) => ({
        harness: agent.harness,
        values: new Map(read(agent).map((row) => [row.strategy, row[key]])),
      })),
      unit === "turns/s",
    ),
  );
  const props = { entries, keys: entries[0].strategies, columns, label };
  return (
    <>
      <WideTable {...props} />
      <NarrowTable {...props} />
    </>
  );
}

function Acp() {
  return (
    <section id="acp" className="suite" aria-label="ACP adapter">
      <div className="group-heading">
        <h2>
          <a href="#acp">ACP adapter</a>
        </h2>
        <span className="meta">
          v{acp.kit} · {acp.sessions} sessions × {acp.turns} turns · {acp.rounds} repeats
        </span>
      </div>
      <p>
        Follow-up latency includes any restart or resume. Retained memory covers the CLI processes
        the manager kept after the final turn.
      </p>
      <AcpTable
        label="ACP follow-up latency and retained CLI memory"
        read={(agent) => agent.rows}
        fields={[
          ["rust", "Direct Rust", "ms", "Direct ACP calls with worker placement in Rust."],
          ["adapter", "TS adapter", "ms", "TypeScript ACP adapter with worker placement in Rust."],
          ["manual", "TS manual", "ms", "A TypeScript app managing ACP sessions with a map."],
          ["manager", "TS manager", "ms", "The same app using createSessionManager."],
          [
            "retained",
            "Retained by manager",
            "MiB",
            "CLI footprint after the last prompt, excluding the TypeScript host.",
          ],
        ]}
      />
      <div className="group-heading" id="acp-parallel">
        <h3>
          <a href="#acp-parallel">Parallel sessions</a>
        </h3>
        <span className="meta">4 simultaneous chats × 6 turns · 6 repeats</span>
      </div>
      <p>
        The manager sends four prompts at once with a 50 ms replay delay. Warm measurements exclude
        the first turn in each chat.
      </p>
      <AcpTable
        label="ACP session manager with four concurrent prompts"
        read={(agent) => agent.parallel}
        fields={[
          ["rate", "Throughput", "turns/s", "All six rounds of prompts, including CLI startup."],
          [
            "warm",
            "Warm throughput",
            "turns/s",
            "Successful turns per second in rounds two through six.",
          ],
          ["latency", "Warm latency", "ms", "Time to first text after the initial round."],
          [
            "retained",
            "Retained memory",
            "MiB",
            "CLI footprint after the final round, excluding the TypeScript host.",
          ],
        ]}
      />
      <div className="notes">
        <a className="back" href={repo + "/blob/main/docs/acp-benchmark.md"}>
          How we measured ACP <Arrow />
        </a>
        <span className="machine">
          Node {acp.node} · {platform(acp)}
        </span>
      </div>
    </section>
  );
}

function Report() {
  const charts = overviewCharts();
  const platforms = new Set(groups.map((g) => machine(g.entries)));
  const commonPlatform = platforms.size === 1 ? machine(groups[0].entries) : "";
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
            {commonPlatform && <span className="meta">{commonPlatform}</span>}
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
              showMachine={!charts.length || !commonPlatform}
            />
          )
        );
      })}
      <Acp />
      <footer>
        <a href="#">Back to top ↑</a>
      </footer>
    </main>
  );
}

export { Report };
