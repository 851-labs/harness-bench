import { groups, plural, strategies, strategyKeys, suites } from "./benchmarks";
import type { Entry, Group } from "./benchmarks";

const repo = "https://github.com/851-labs/lil-harness-kit";
const date = new Intl.DateTimeFormat("en-US", { dateStyle: "medium", timeZone: "UTC" });

type Machine = { os: string; arch: string; started_unix_ms: number };
function platform({ os, arch, started_unix_ms }: Machine, dates = date.format(started_unix_ms)) {
  return (
    (os === "macos" ? "macOS" : os) + " " + (arch === "aarch64" ? "arm64" : arch) + " · " + dates
  );
}
function machine(entries: Entry[]) {
  const dates = [...new Set(entries.map((e) => date.format(e.run.started_unix_ms)))];
  return platform(entries[0].run, dates.join(" – "));
}

function settings(group: Group) {
  const { plan } = group;
  const keys = strategyKeys(group);
  const config = [
    plural(plan.sessions, "session") + " × " + plural(plan.turns, "turn"),
    plural(plan.repeats, "repeat"),
  ];
  if (keys.length === 1) config.unshift(strategies[keys[0]]);
  if (plan.suite === "idle") config.push(plan.idle_ms + " ms idle");
  if (plan.suite === "concurrency") config.push(plan.concurrency + " concurrent");
  if (plan.history !== "short")
    config.push(plan.history === "long" ? "128 KiB history" : "16 KiB history");
  return config.join(" · ");
}

function Arrow() {
  return (
    <svg className="icon" width="13" height="13" viewBox="0 0 16 16" aria-hidden="true">
      <path d="M3.5 12.5 12 4M4.5 4H12v7.5" />
    </svg>
  );
}

function Header({ suite = "lifecycle" }: { suite?: string }) {
  const doc = suite === "lifecycle" ? "methodology" : suite;
  return (
    <header>
      <a className="wordmark" href="/">
        <img src="/mark.svg" width="25" height="25" alt="" />
        harness-bench
      </a>
      <nav className="project" aria-label="Project">
        <a href={repo + "/blob/main/docs/" + doc + ".md"}>
          Methodology <Arrow />
        </a>
        <a href={repo + "/blob/main/docs/publishing.md#reproduce-the-baseline"}>
          Reproduce results <Arrow />
        </a>
        <a href={repo}>
          GitHub <Arrow />
        </a>
      </nav>
    </header>
  );
}

function Sections({ overview }: { overview: boolean }) {
  const links = Object.entries(suites).filter(([key]) => groups.some((g) => g.plan.suite === key));
  return (
    <nav className="sections" aria-label="Report sections">
      {overview && <a href="#overview">Overview</a>}
      {links.map(([id, label]) => (
        <a key={id} href={"#" + id}>
          {label}
        </a>
      ))}
      <a href="#acp">ACP</a>
    </nav>
  );
}

export { Arrow, Header, Sections, machine, platform, repo, settings };
