#!/bin/sh
# Run from the repository root. Keep the measured host idle during collection.
set -eu
if [ "$#" -ne 1 ] || [ -e "$1" ]; then
    echo 'Usage: sh scripts/measure.sh results/<new-directory>' >&2
    exit 2
fi
root=$1
for harness in codex claude opencode; do
    command -v "$harness" >/dev/null || { echo "Missing $harness" >&2; exit 1; }
done
cargo build --locked --release
mkdir -p "$root"
for suite in lifecycle idle concurrency workloads; do
    case "$suite" in
        lifecycle) set -- --repeats 10 ;;
        idle) set -- --repeats 3 --idle-ms 2000 --idle-after-ms 500 ;;
        concurrency) set -- --repeats 3 --concurrency 4 ;;
        workloads) set -- --repeats 3 --strategy per-session ;;
    esac
    for harness in codex claude opencode; do
        target/release/harness-bench run --harness "$harness" --suite "$suite" \
            --sessions 4 --workspaces 2 --turns 3 "$@" --output "$root/$suite-$harness"
    done
done
