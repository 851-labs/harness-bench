//! Driver negotiation is Rust-only. The ignored tests run real Node hosts
//! against the same loopback replay and validation as the native clients.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::Value;

#[path = "../src/scratch.rs"]
mod scratch;
use scratch::Scratch;

fn bench() -> Command {
    Command::new(env!("CARGO_BIN_EXE_harness-bench"))
}

fn read(path: &Path) -> Value {
    serde_json::from_slice(&fs::read(path).unwrap()).unwrap()
}

fn lines(path: &Path) -> Vec<Value> {
    fs::read_to_string(path)
        .unwrap()
        .lines()
        .map(|s| serde_json::from_str(s).unwrap())
        .collect()
}

#[test]
fn dry_run_resolves_driver_capabilities_without_node() {
    for (args, driver, scenarios) in [
        ("", "rust", vec!["steady"]),
        (
            "--driver typescript --harness opencode",
            "typescript",
            vec!["steady"],
        ),
        (
            "--harness gemini --suite workloads",
            "rust",
            vec!["text", "stream", "long-context"],
        ),
        (
            "--harness antigravity --suite concurrency",
            "rust",
            vec!["steady", "head-of-line", "cancel"],
        ),
        (
            "--driver typescript-manager --harness opencode",
            "typescript-manager",
            vec!["steady"],
        ),
        (
            "--driver typescript-manager --harness gemini",
            "typescript-manager",
            vec!["steady"],
        ),
        (
            "--driver typescript-manager --harness antigravity",
            "typescript-manager",
            vec!["steady"],
        ),
        (
            "--driver typescript --suite concurrency",
            "typescript",
            vec!["steady", "head-of-line", "cancel"],
        ),
        (
            "--driver typescript --suite workloads",
            "typescript",
            vec!["text", "stream", "long-context", "mcp"],
        ),
        (
            "--driver typescript-cli --harness claude",
            "typescript-cli",
            vec!["steady"],
        ),
        (
            "--driver typescript-manager",
            "typescript-manager",
            vec!["steady"],
        ),
        (
            "--driver typescript-primitives --harness claude",
            "typescript-primitives",
            vec!["steady"],
        ),
    ] {
        let out = bench()
            .env_clear()
            .args(["run", "--dry-run"])
            .args(args.split_whitespace())
            .output()
            .unwrap();
        assert!(
            out.status.success(),
            "{}",
            String::from_utf8_lossy(&out.stderr)
        );
        let doc: Value = serde_json::from_slice(&out.stdout).unwrap();
        assert_eq!(doc["driver"], driver);
        match driver {
            "typescript-manager" => {
                assert_eq!(
                    doc["plans"][0]["lru_size"],
                    if args.contains("--harness") { 4 } else { 32 }
                );
                assert_eq!(
                    doc["plans"][0]["strategies"],
                    serde_json::json!(["shared", "per-workspace", "per-session", "per-turn"])
                );
            }
            "typescript-primitives" => {
                assert_eq!(doc["plans"][0]["lru_size"], 4);
                assert_eq!(
                    doc["plans"][0]["strategies"],
                    serde_json::json!(["per-session", "per-turn"])
                );
            }
            _ => {}
        }
        let actual: Vec<_> = doc["plans"]
            .as_array()
            .unwrap()
            .iter()
            .map(|p| p["scenario"].as_str().unwrap())
            .collect();
        assert_eq!(actual, scenarios);
    }
    for args in [
        "--driver typescript-cli",
        "--driver rust --harness gemini --suite concurrency --scenario crash",
        "--driver rust --harness antigravity --suite workloads --scenario tool",
        "--driver typescript-cli --harness gemini",
        "--driver typescript --harness antigravity --suite workloads --scenario mcp",
        "--driver typescript --suite concurrency --scenario crash",
        "--driver typescript --suite workloads --scenario tool",
        "--driver typescript --suite workloads --scenario disconnect",
        "--driver typescript-manager --strategy shared-evict",
        "--driver typescript-primitives --harness claude --strategy shared",
        "--driver typescript-primitives --suite idle",
        "--driver typescript-manager --suite concurrency --scenario crash",
        "--driver unknown",
    ] {
        let out = bench()
            .env_clear()
            .args(["run", "--dry-run"])
            .args(args.split_whitespace())
            .output()
            .unwrap();
        assert!(!out.status.success(), "{args}");
        assert!(
            String::from_utf8_lossy(&out.stderr)
                .to_ascii_lowercase()
                .contains("driver")
        );
    }
}

#[cfg(unix)]
fn assert_stopped(pid: u64) {
    assert!(pid > 1);
    for _ in 0..50 {
        if !Command::new("kill")
            .args(["-0", &pid.to_string()])
            .output()
            .unwrap()
            .status
            .success()
        {
            return;
        }
        std::thread::sleep(std::time::Duration::from_millis(20));
    }
    panic!("process {pid} survived the trial");
}

#[test]
#[ignore = "requires bun install --frozen-lockfile && bun run build, Codex and Claude Code"]
fn real_adapters_replay_all_supported_suites() {
    exercise_adapters(&[
        ("codex", "typescript"),
        ("claude", "typescript"),
        ("claude", "typescript-cli"),
        ("codex", "typescript-manager"),
        ("claude", "typescript-manager"),
        ("codex", "typescript-primitives"),
        ("claude", "typescript-primitives"),
    ])
}

#[test]
#[ignore = "requires bun run build, opencode, gemini and agy on PATH"]
fn real_acp_adapters() {
    for agent in ["opencode", "gemini", "antigravity"] {
        exercise_adapters(&[
            (agent, "typescript"),
            (agent, "typescript-primitives"),
            (agent, "typescript-manager"),
        ]);
    }
}

fn exercise_adapters(drivers: &[(&str, &str)]) {
    for &(agent, driver) in drivers {
        let application = matches!(driver, "typescript-manager" | "typescript-primitives");
        for (suite, extra) in [
            ("lifecycle", if application { "--lru-size 1" } else { "" }),
            (
                "idle",
                "--idle-ms 120 --idle-after-ms 40 --sample-ms 20 --lru-size 1",
            ),
            ("concurrency", "--concurrency 2 --straggler-ms 120"),
            ("workloads", "--chunk-ms 2"),
        ] {
            if application && suite == "idle" {
                continue;
            }
            let tmp = Scratch::new().unwrap();
            let dir = tmp.path().join("kit results");
            let mut command = bench();
            command.arg("run");
            if application && matches!(agent, "opencode" | "gemini" | "antigravity") {
                let strategies = if suite == "concurrency" {
                    "shared,per-session"
                } else {
                    "shared"
                };
                command.args(["--strategy", strategies]);
            }
            let out = command
                .args([
                    "--harness",
                    agent,
                    "--driver",
                    driver,
                    "--suite",
                    suite,
                    "--sessions",
                    "2",
                    "--turns",
                    "2",
                    "--repeats",
                    "1",
                    "--timeout-secs",
                    "15",
                ])
                .args(extra.split_whitespace())
                .arg("--out")
                .arg(&dir)
                .output()
                .unwrap();
            assert!(
                out.status.success(),
                "{agent} {driver} {suite}: {}",
                String::from_utf8_lossy(&out.stderr)
            );
            let manifest = read(&dir.join("manifest.json"));
            let summary = read(&dir.join("summary.json"));
            assert_eq!(manifest["driver"], driver);
            if matches!(agent, "gemini" | "antigravity" | "opencode") {
                assert_eq!(manifest["transport"], "acp");
                assert_eq!(manifest["harness"], agent);
            }
            assert_eq!(manifest["node"], summary["node"]);
            assert_eq!(
                summary["node"]["adapter_version"],
                env!("CARGO_PKG_VERSION")
            );
            assert_eq!(
                summary["node"]["sdk_version"].is_string(),
                agent == "claude" && driver != "typescript-cli"
            );
            let trials = lines(&dir.join("trials.jsonl"));
            let samples = lines(&dir.join("samples.jsonl"));
            assert!(!trials.is_empty());
            let mut pids = std::collections::BTreeSet::new();
            let mut cancelled = 0;
            for trial in &trials {
                let node = &trial["node"];
                assert_eq!(node["version"], manifest["node"]["version"]);
                for key in ["startup_ms", "ping_ms", "shutdown_ms"] {
                    assert!(node[key].as_f64().unwrap() >= 0.);
                }
                pids.insert(node["pid"].as_u64().unwrap());
                assert_eq!(trial["replay"]["unknown"], 0);
                assert_eq!(trial["replay"]["rewrite_misses"], 0);
                if matches!(agent, "gemini" | "antigravity") {
                    assert_eq!(trial["replay"]["requests"], 4);
                    assert_eq!(
                        trial["replay"]["title_requests"],
                        if agent == "antigravity" { 2 } else { 0 }
                    );
                }
                if trial["parallel"]["cancellation"].is_object() {
                    cancelled += 1;
                }
            }
            assert_eq!(cancelled > 0, suite == "concurrency");
            assert_eq!(samples.len() + cancelled, 4 * trials.len());
            for s in &samples {
                let pid = s["pid"].as_u64().unwrap();
                assert!(!trials.iter().any(|t| t["node"]["pid"] == pid));
                pids.insert(pid);
                let stream = &s["stream"];
                assert!(stream["deltas"].as_u64().unwrap() > 0);
                assert!(
                    stream["adapter_first_text_ms"].as_f64().unwrap()
                        <= stream["adapter_complete_ms"].as_f64().unwrap()
                );
                if s["server_bytes"].is_number() {
                    assert!(s["node_bytes"].as_u64().unwrap() > 0);
                }
                if application && suite == "lifecycle" {
                    assert!(s["thread_open_ms"].is_number());
                    let released = s["strategy"] == "per-turn";
                    assert_eq!(s["loaded_threads"], usize::from(!released));
                    let first = s["turn"] == 1 && s["session"] == 1;
                    assert_eq!(s["evicted_session"].is_number(), !first && !released);
                    if released {
                        assert_eq!(s["retained_bytes"], 0);
                        assert_eq!(s["server_bytes"], Value::Null);
                    }
                }
            }
            let rows = summary["strategies"].as_array().unwrap();
            assert_eq!(rows.len(), trials.len());
            for row in rows {
                assert_eq!(row["node"]["adapter_complete"]["n"], row["completed"]["n"]);
                assert_eq!(row["node"]["startup"]["n"], 1);
            }
            if suite == "workloads" && !matches!(agent, "gemini" | "antigravity") {
                assert!(rows.iter().any(|r| r["workload"]["tool"]["n"] == 4));
            }
            let report = bench().arg("report").arg(&dir).output().unwrap();
            assert!(report.status.success());
            assert!(String::from_utf8_lossy(&report.stdout).contains("separate Node memory"));
            let export = bench().arg("export").arg(&dir).output().unwrap();
            assert!(!export.status.success());
            assert!(String::from_utf8_lossy(&export.stderr).contains("Rust driver"));
            #[cfg(unix)]
            for pid in pids {
                assert_stopped(pid);
            }
        }
    }
}

#[cfg(unix)]
#[test]
#[ignore = "requires bun install --frozen-lockfile && bun run build"]
fn rejects_valid_frames_with_wrong_text() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("negative");
    let out = bench()
        .args([
            "run",
            "--driver",
            "typescript",
            "--codex",
            "tests/adapters/fake-codex.mjs",
            "--strategy",
            "shared",
            "--out",
        ])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    let error = String::from_utf8_lossy(&out.stderr);
    assert!(
        error.contains("unexpected reply for session 1, turn 1"),
        "{error}"
    );
    assert!(!dir.join("summary.json").exists());
}

#[cfg(unix)]
#[test]
#[ignore = "requires bun install --frozen-lockfile && bun run build"]
fn timeout_cleans_up_node_and_its_child() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("timeout");
    let stub = tmp.path().join("codex");
    fs::write(
        &stub,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'fake CLI'; exit 0; fi
echo "$PPID $$" > "$0.pids"
exec /bin/sleep 15
"#,
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let out = bench()
        .args([
            "run",
            "--driver",
            "typescript",
            "--timeout-secs",
            "1",
            "--codex",
        ])
        .arg(&stub)
        .arg("--out")
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!out.status.success());
    assert!(String::from_utf8_lossy(&out.stderr).contains("timed out"));
    assert!(!dir.join("summary.json").exists());
    let pids = fs::read_to_string(stub.with_extension("pids")).unwrap();
    for pid in pids.split_whitespace() {
        assert_stopped(pid.parse().unwrap());
    }
}
