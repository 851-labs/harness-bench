import { groups, href, metrics, suites } from "./benchmarks";
import type { Group, Metric } from "./benchmarks";

type Selection = { group: Group; metric: Metric };
type Choice = { to: string; label: string; unit?: string };

function Chevron() {
  return (
    <svg className="chevron" width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
      <path d="m4 6 4 4 4-4" />
    </svg>
  );
}

// These are regular links so each comparison works without JavaScript and
// can be opened in another tab, bookmarked or shared independently.
function Picker({ label, choices, current }: { label: string; choices: Choice[]; current: Choice }) {
  return (
    <details className="picker" name="comparison">
      <summary>
        <span className="field">{label}</span>
        <span>{current.label}{current.unit && <span className="mobile-unit"> ({current.unit})</span>}</span>
        <Chevron />
      </summary>
      <nav aria-label={label}>
        {choices.map(choice => (
          <a key={choice.to} href={choice.to} aria-current={choice === current ? "page" : undefined}>
            {choice.label}
            {choice.unit && <span>{choice.unit}</span>}
            {choice === current && (
              <svg width="16" height="16" viewBox="0 0 16 16" aria-hidden="true">
                <path d="m3 8 3.25 3.25L13 4.5" />
              </svg>
            )}
          </a>
        ))}
      </nav>
    </details>
  );
}

function Navigation({ group, metric, settings }: Selection & { settings: string }) {
  const suite = group.plan.suite;
  const cases = groups.filter(g => g.plan.suite === suite);
  // Stay on a chosen measurement when possible. When browsing defaults,
  // show the new scenario's primary metric (e.g. cancellation latency).
  function target(g: Group) {
    if (g === group) return href(g, metric);
    return href(g, metric !== group.metrics[0] && g.metrics.includes(metric) ? metric : undefined);
  }

  const scenarios = cases.map(g => ({ to: target(g), label: g.label }));
  const measurements = group.metrics.map(key => ({
    to: href(group, key), label: metrics[key][0], unit: metrics[key][1],
  }));
  const hasScenario = suite === "concurrency" || suite === "workloads";

  return (
    <>
      <nav className="suites" aria-label="Benchmark suite">
        {Object.entries(suites).map(([key, label]) => {
          const active = key === suite;
          const destination = active ? group : groups.find(g => g.plan.suite === key);
          return destination && (
            <a key={key} href={target(destination)} aria-current={active ? "page" : undefined}>
              {label}
            </a>
          );
        })}
      </nav>
      <div className="controls">
        {cases.length > 1 ? (
          <Picker label={hasScenario ? "Scenario" : "Setup"} choices={scenarios} current={scenarios[cases.indexOf(group)]} />
        ) : hasScenario && <strong>{group.label}</strong>}
        <Picker label="Metric" choices={measurements} current={measurements[group.metrics.indexOf(metric)]} />
        <span className="settings">{settings}</span>
      </div>
    </>
  );
}

export { Chevron, Navigation };
export type { Selection };
