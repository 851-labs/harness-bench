import assert from "node:assert/strict";
import { copyFileSync, existsSync, readdirSync, readFileSync, rmSync } from "node:fs";
import { join } from "node:path";

const output = "dist/client";
const files = readdirSync(output, { recursive: true });
const pages = files.filter(path => path.endsWith("index.html"));
assert(pages.includes("index.html"), "Missing benchmark homepage");

// Keep the existing data URL stable. All navigation uses regular links, so
// the Vite client bundles are unnecessary.
copyFileSync("benchmarks.json", join(output, "benchmarks.json"));
copyFileSync("node_modules/@fontsource-variable/inter/LICENSE", join(output, "inter-license.txt"));
for (const path of files) {
  if (path.startsWith("assets/") && path.endsWith(".js")) rmSync(join(output, path));
}

for (const path of pages) {
  const html = readFileSync(join(output, path), "utf8");
  assert.match(html, /<tbody><tr>/, "No results in " + path);
  assert.match(html, /<code>harness-bench run /, "Missing reproduction command in " + path);
  assert.match(html, /<nav aria-label="Metric">/, "Missing metric menu in " + path);
  assert.match(html, /aria-label="Benchmark suite"/, "Missing suite navigation in " + path);
  assert.doesNotMatch(html, /<a [^>]*href="\/benchmarks\.json"/, "Unexpected download link in " + path);
  const url = "/" + path.replace(/index\.html$/, "").replaceAll("\\", "/");
  for (const [, label, options] of html.matchAll(/<nav[^>]*aria-label="([^"]+)">([\s\S]*?)<\/nav>/g)) {
    if (label === "Project") continue;
    const current = [...options.matchAll(/href="([^"]+)" aria-current="page"/g)];
    assert.deepEqual(current.map(match => match[1]), [url], "Incorrect " + label + " selection in " + path);
  }
  assert.doesNotMatch(html, /<script>|NaN|undefined|Infinity/, "Unexpected output in " + path);
  for (const [, href] of html.matchAll(/(?:href|src)="(\/[^"]*)"/g)) {
    const file = href.endsWith("/") ? href + "index.html" : href;
    assert(existsSync(join(output, file)), "Broken link on " + path + " to " + href);
  }
}
console.log("Checked", pages.length, "benchmark pages.");
