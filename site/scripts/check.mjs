import assert from "node:assert/strict";
import { copyFileSync, existsSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";

const output = "dist/client";
const files = readdirSync(output, { recursive: true });
const pages = files.filter((path) => path.endsWith("index.html"));
assert(pages.includes("index.html"), "Missing benchmark homepage");

// All results are in the HTML. No hydration or client data fetch is needed.
copyFileSync("benchmarks.json", join(output, "benchmarks.json"));
copyFileSync("acp.json", join(output, "acp.json"));
copyFileSync("node_modules/@fontsource-variable/inter/LICENSE", join(output, "inter-license.txt"));
for (const path of files) {
  if (path.startsWith("assets/") && path.endsWith(".js")) rmSync(join(output, path));
}

const report = readFileSync(join(output, "index.html"), "utf8");
const ids = [...report.matchAll(/ id="([^"]+)"/g)].map((match) => match[1]);
assert.equal(ids.length, new Set(ids).size, "Duplicate report anchor");
assert(report.includes('aria-label="Report sections"'), "Missing section links");
const values = (html) =>
  [
    ...html.matchAll(
      /<td class="([^"]+)">.*?<span class="reading">([^<]+)<span class="unit"> ([^<]+)<\/span>/g,
    ),
  ].map(([, agent, value, unit]) => [agent, value, unit].join(" "));
const links = (html) => new Set([...html.matchAll(/<a href="(\/[^"#]+\/)"/g)].map((m) => m[1]));
const comparisons = new Set();

// The SDK snapshot has a separate protocol, release and comparison design.
// Verify every visible cell against its exported agent, strategy and driver.
const acp = JSON.parse(readFileSync("acp.json", "utf8"));
assert.equal(acp.format, 1);
assert.deepEqual(
  acp.agents.map((agent) => agent.harness),
  ["opencode", "gemini", "antigravity"],
);
const section = report.match(/<section id="acp"[^>]*>([\s\S]*?)<\/section>/)?.[1];
assert(section && report.includes('href="#acp"'), "Missing ACP report section");
const tables = [...section.matchAll(/<table [^>]*>([\s\S]*?)<\/table>/g)].map((m) =>
  values(m[1]).map((v) => v.replace(" best ", " ")),
);
assert.equal(tables.length, 4);
function checkAcp(key, strategies, fields) {
  const expected = (agent, strategy, field) => {
    const value = agent[key].find((row) => row.strategy === strategy)[field];
    assert(Number.isFinite(value) && value >= 0);
    const unit = { retained: "MiB", rate: "turns/s", warm: "turns/s" }[field] ?? "ms";
    return [agent.harness, value > 0 && value < 0.1 ? "&lt;0.1" : value.toFixed(1), unit].join(" ");
  };
  assert.deepEqual(
    tables.shift(),
    acp.agents.flatMap((a) => strategies.flatMap((s) => fields.map((f) => expected(a, s, f)))),
    "Wrong ACP desktop reading",
  );
  assert.deepEqual(
    tables.shift(),
    strategies.flatMap((s) => fields.flatMap((f) => acp.agents.map((a) => expected(a, s, f)))),
    "Wrong ACP mobile reading",
  );
}
checkAcp(
  "rows",
  ["per-turn", "per-session", "per-workspace", "shared"],
  ["rust", "adapter", "manual", "manager", "retained"],
);
checkAcp("parallel", ["per-session", "shared"], ["rate", "warm", "latency", "retained"]);

for (const [, article] of report.matchAll(/<article [^>]*>([\s\S]*?)<\/article>/g)) {
  const [wide, narrow] = [...article.matchAll(/<table [^>]*>([\s\S]*?)<\/table>/g)].map(
    (m) => m[1],
  );
  assert(wide && narrow, "Missing responsive table");
  const routes = links(wide);
  assert(routes.size > 0, "Missing comparison links");
  assert.deepEqual(routes, links(narrow), "Mobile metrics differ from desktop");
  const readings = [];
  for (const url of routes) {
    assert(!comparisons.has(url), "Duplicate comparison " + url);
    comparisons.add(url);
    const detail = readFileSync(join(output, url, "index.html"), "utf8");
    readings.push(...values(detail));
  }
  assert.deepEqual(
    values(wide).sort(),
    readings.sort(),
    "Desktop measurements differ from individual pages",
  );
  assert.deepEqual(
    values(narrow).sort(),
    readings,
    "Mobile measurements differ from individual pages",
  );
}
assert.equal(comparisons.size, pages.length - 1, "Every comparison must appear on the report");
for (const path of pages) {
  const html = readFileSync(join(output, path), "utf8");
  const canonical = "https://harness-kit.lil.tech/" + path.replace(/index\.html$/, "");
  assert(html.includes(`rel="canonical" href="${canonical}"`), "Wrong canonical URL in " + path);
  assert(
    html.includes('name="color-scheme" content="light dark"'),
    "Missing color schemes in " + path,
  );
  for (const scheme of ["light", "dark"]) {
    assert(
      html.includes(`name="theme-color" media="(prefers-color-scheme: ${scheme})"`),
      "Missing " + scheme + " theme in " + path,
    );
  }
  assert(html.includes("<tbody><tr>"), "No results in " + path);
  const measured = [...html.matchAll(/<td\b(?! class="missing")/g)].length;
  assert.equal(
    (html.match(/<td [^>]*><svg class="bar"/g) || []).length,
    measured,
    "Missing cell fill in " + path,
  );
  assert.equal(values(html).length, measured, "Missing value or inline unit in " + path);
  assert.equal(
    (html.match(/class="unit"/g) || []).length,
    measured,
    "Extra unit outside measurements in " + path,
  );
  const header = html.match(/<header>.*?<\/header>/s)?.[0] || "";
  assert(
    header.includes('/docs/publishing.md#reproduce-the-baseline">Reproduce results'),
    "Missing reproduction guide in " + path,
  );
  assert.equal(
    (html.match(/Reproduce results/g) || []).length,
    1,
    "Duplicate reproduction guide in " + path,
  );
  assert(
    !/Memory includes |Run this benchmark|Reproduce all results/.test(html),
    "Unexpected disclosure in " + path,
  );
  if (path === "index.html") {
    assert(!html.includes("<code>harness-bench run "), "Keep commands on individual comparisons");
  } else {
    assert(
      html.includes('/docs/benchmarks.md#quick-start">harness-bench</a>'),
      "Missing CLI setup link in " + path,
    );
    const agents = [...html.matchAll(/class="agent ([^"]+)"/g)].map((m) => m[1]);
    const commands = [...html.matchAll(/<code>harness-bench run --harness (\S+) /g)].map(
      (m) => m[1],
    );
    assert(agents.length > 0, "No agents in " + path);
    assert.deepEqual(commands, agents, "Expected one reproduction command per agent in " + path);
  }
  assert(
    !/<script>|NaN|undefined|Infinity|<a [^>]*href="\/benchmarks\.json"/.test(html),
    "Unexpected output in " + path,
  );
  assert(
    !html.includes("<strong>Bold</strong>") && !html.includes('class="picker"'),
    "Unexpected legend or menu in " + path,
  );
  for (const [, href] of html.matchAll(/(?:href|src)="([/#][^"]*)"/g)) {
    const [url, id] = href.split("#");
    if (id) assert(ids.includes(id), "Broken report anchor on " + path + " to " + href);
    if (url) {
      const file = url.endsWith("/") ? url + "index.html" : url;
      assert(existsSync(join(output, file)), "Broken link on " + path + " to " + href);
    }
  }
}
console.log("Checked the report and", comparisons.size, "individual comparisons.");
