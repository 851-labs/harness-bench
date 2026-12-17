# Publish a benchmark

The [benchmark site](https://harness-kit.lil.tech/) uses TanStack Start to render a [native baseline](../site/benchmarks.json) and a separate [ACP adapter comparison](../site/acp.json) in a single scrollable report. Select a suite or a scenario to jump to its results. Each native metric name also links to a standalone comparison with the definition and reproduction commands. Cloudflare Workers serves the static pages, the Inter font and both exports. JavaScript highlights the current section and adds a copy button to each command.

The opening charts use one worker per session. In each scenario summary, compare the bars across a row. In the detailed tables, each metric has its own scale across the strategies and agents in that test. Bold values mark the best strategy for each agent, including ties at the displayed precision. A dash means the measurement is unavailable. On narrow screens the agents appear across the top, with the metrics grouped by strategy.

## Reproduce the baseline

To reproduce one comparison, select a metric name in the [report](https://harness-kit.lil.tech/) and copy the command for your agent under **Run locally**. Match the CLI version in the table and run one command at a time on an idle machine.

For the full baseline, install [Rust and Cargo](benchmarks.md#quick-start) plus Codex, Claude Code and OpenCode. From the repository root, run the [collection script](../scripts/measure.sh) with a new results directory.

```sh
sh scripts/measure.sh results/baseline
target/release/harness-bench export --output results/baseline.json results/baseline/*
```

The script runs each harness separately in release mode. The initial snapshot was measured on a single Apple M4 Max running macOS on arm64. All cases use four sessions, two workspaces and three prompts per conversation.

| Suite | Settings |
| --- | --- |
| Lifecycle | Ten repetitions. Each supported strategy leads the rotation equally often |
| Idle | Three repetitions. Two seconds idle, release at 500 ms |
| Concurrency | Three repetitions. Four simultaneous turns with a 50 ms replay delay |
| Workloads | Three repetitions. One worker per session across harnesses |

See [Methodology](methodology.md#harnesses) for each agent's transport, replay engine and measured processes. The results describe this host and the selected workload. Thread caching, workspace contents, operating systems and live provider latency can change the tradeoffs.

## Publish a smaller set

Select completed runs from one host. This example measures the two process lifetimes all three harnesses support.

```sh
for h in codex claude opencode; do
  harness-bench run --harness "$h" --strategy per-turn,per-session \
    --sessions 4 --turns 3 --repeats 4 --output "results/compare-$h"
done
harness-bench export --output site/benchmarks.json results/compare-*
```

An export replaces the whole snapshot. Pass all the runs you want displayed. The exporter checks the manifests and summaries against each other and verifies the trial count, replay requests and probes for each case. It requires v0.5 run metadata and a numeric CLI version. A failed export preserves the previous output file. Omit `--output` to print JSON to stdout.

The public file includes timestamps, platform, versions, run parameters and grouped metrics. It excludes filesystem paths, user names, raw version banners, session IDs, PIDs and transcripts. The page groups matching settings and keeps individual run statistics separate. The export cannot verify that two directories came from the same physical machine.

## Publish the ACP comparison

The [ACP section](https://harness-kit.lil.tech/#acp) compares four drivers with matched process placement. Run the [ACP benchmark](acp-benchmark.md) with `opencode`, `gemini` and `agy` on PATH, then prepare the site snapshot.

```sh
bun run bench:acp results/acp
bun scripts/export-acp.mjs results/acp
```

Review `results/acp/acp.json` and copy it to `site/acp.json`. The [exporter](../scripts/export-acp.mjs) checks the release build, versions, workload, machine metadata and trial medians. It includes follow-up latency for each driver, the manager's retained CLI footprint and the results for four simultaneous chats. The parallel table separates throughput over the entire run from throughput after the first wave. Only known labels, version numbers and aggregate measurements go to the site. Keep `comparison.json` and the raw runs local. The ordinary Rust `export` command is for the native baseline.

## Preview and publish

To preview your full baseline, copy `results/baseline.json` to `site/benchmarks.json`. Use Bun 1.4.5 from the repository root. The [site](../site/) shares the repository's dependency catalog and lockfile. The published baseline uses the native Rust driver. TypeScript driver runs remain separate and can be read with `harness-bench report`.

```sh
bun install --frozen-lockfile
bun run site:dev
```

Open the local URL printed by Vite. To preview production files, run `bun run site:build` followed by `bun run site:preview`. The build typechecks the site, compares the desktop and mobile readings with the individual pages, and checks local links, section anchors and one command per agent on each metric page.

Review and commit the updated `site/benchmarks.json` or `site/acp.json` snapshot. Push to `main` to publish it. The ignored `results/` directory stays local.

## Cloudflare deployment

[Workers Builds](https://developers.cloudflare.com/workers/ci-cd/builds/git-integration/) connects the `harness-bench` Worker to [`851-labs/lil-harness-kit`](https://github.com/851-labs/lil-harness-kit). Each push to `main` runs the `build` and `deploy` scripts in the `site/` workspace. The [Worker configuration](../site/wrangler.jsonc) serves `site/dist/client` at [harness-kit.lil.tech](https://harness-kit.lil.tech/). The `workers.dev` address and preview URLs are disabled. Deployments use the checked-in export and never launch an agent.

The connection lives in Cloudflare under **Settings → Builds**. To reproduce a deployment manually, run `bun install --frozen-lockfile`, `bun run site:build` and `bun run site:deploy` from the repository root with an authenticated Wrangler session.
