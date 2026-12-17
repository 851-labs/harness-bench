# Publish a benchmark

The [results page](https://851-labs.github.io/harness-bench/) is plain HTML, CSS and JavaScript. It reads one [JSON file](benchmarks.json). GitHub Pages serves the `docs` directory on `main`. There is no database, frontend build or analytics script.

## Reproduce the baseline

Install the native Codex, Claude Code and OpenCode v2 CLIs. From the repository root, run the [collection script](../scripts/measure.sh) on an otherwise idle machine. Choose a new directory each time.

```sh
sh scripts/measure.sh results/baseline
target/release/harness-bench export --output docs/benchmarks.json results/baseline/*
```

The script runs each harness separately in release mode. The initial snapshot was measured on a single Apple M4 Max running macOS on arm64. All cases use four sessions, two workspaces and three prompts per conversation.

| Suite | Settings |
| --- | --- |
| Lifecycle | Ten repetitions. Each supported strategy leads the rotation equally often |
| Idle | Three repetitions. Two seconds idle, release at 500 ms |
| Concurrency | Three repetitions. Four simultaneous turns with a 50 ms replay delay |
| Workloads | Three repetitions. One worker per session across harnesses |

Use the CLI version, transport, replay engine and process scope printed under **Run this benchmark** to interpret differences. The results describe this host and the selected workload. Thread caching, workspace contents, operating systems and live provider latency can change the tradeoffs. See [methodology](methodology.md).

## Publish a smaller set

Select completed runs from one host. This example measures the two process lifetimes all three harnesses support.

```sh
for h in codex claude opencode; do
  harness-bench run --harness "$h" --strategy per-turn,per-session \
    --sessions 4 --turns 3 --repeats 4 --output "results/compare-$h"
done
harness-bench export --output docs/benchmarks.json results/compare-*
```

An export replaces the whole snapshot. Pass all the runs you want displayed. The exporter checks the manifests and summaries against each other and verifies the trial count, replay requests and probes for each case. It requires v0.5 run metadata and a numeric CLI version. A failed export preserves the previous output file. Omit `--output` to print JSON to stdout.

The public file includes timestamps, platform, versions, run parameters and grouped metrics. It excludes filesystem paths, user names, raw version banners, session IDs, PIDs and transcripts. The page groups matching settings and keeps individual run statistics separate. The export cannot verify that two directories came from the same physical machine.

## Preview and update

```sh
python3 -m http.server 8000 --bind 127.0.0.1 --directory docs
```

Open [the preview](http://127.0.0.1:8000/). Review the JSON and displayed results, then commit `docs/benchmarks.json` and push to `main`. The ignored `results/` directory stays local. Only put public files in `docs/`.
