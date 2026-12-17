//! CLI contract tests and opt-in integration tests with real local processes.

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

fn json(path: &Path) -> Value {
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
fn help_and_version_are_standalone() {
    for (args, expected) in [
        (&["--version"][..], env!("CARGO_PKG_VERSION")),
        (&["-h"], "harness-bench run"),
        (&["run", "--help"], "--codex"),
        (&["help", "run"], "--strategy"),
        (&["report", "-h"], "harness-bench report"),
    ] {
        let result = bench().args(args).env_clear().output().unwrap();
        assert!(result.status.success());
        let output = String::from_utf8(result.stdout).unwrap();
        assert!(output.contains(expected));
        assert!(!output.contains("--bun"));
    }
}

#[test]
fn rejects_bad_plan_before_starting_processes() {
    let result = bench()
        .args([
            "run",
            "--sessions",
            "1",
            "--workspaces",
            "2",
            "--codex",
            "missing-codex",
        ])
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("--workspaces cannot exceed"));
}

#[test]
fn missing_codex_is_actionable() {
    let dir = Scratch::new().unwrap();
    let result = bench()
        .args(["run", "--codex"])
        .arg(dir.path().join("missing"))
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("install Codex"));
}

#[test]
fn refuses_partial_result_directory() {
    let dir = Scratch::new().unwrap();
    fs::write(dir.path().join("trials.jsonl"), "").unwrap();
    let result = bench().arg("report").arg(dir.path()).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("summary.json"));
}

#[test]
#[ignore = "requires Codex CLI on PATH"]
fn real_codex_policies_round_trip() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("run with spaces");
    let result = bench()
        .args([
            "run",
            "--sessions",
            "3",
            "--turns",
            "2",
            "--repeats",
            "2",
            "--output",
        ])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let manifest = json(&dir.join("manifest.json"));
    assert_eq!(manifest["replay"], harness_bench_replay::ENGINE);
    assert!(manifest.get("bun").is_none());
    let trials = lines(&dir.join("trials.jsonl"));
    let samples = lines(&dir.join("samples.jsonl"));
    assert_eq!(trials.len(), 10);
    assert_eq!(samples.len(), 60);
    assert_eq!(trials[0]["strategy"], "per-turn");
    assert_eq!(trials[5]["strategy"], "per-session");
    for trial in &trials {
        assert_eq!(trial["replay"]["requests"], 6);
        assert_eq!(trial["replay"]["unknown"], 0);
        for session in 1..=3 {
            let prompt = format!("replay:harness-bench-{session:04}");
            assert_eq!(trial["replay"]["by_session"][prompt], 2);
        }
        let rows: Vec<_> = samples
            .iter()
            .filter(|row| row["repeat"] == trial["repeat"] && row["strategy"] == trial["strategy"])
            .collect();
        assert_eq!(rows.len(), 6);
        let (starts, loaded, reopens) = match trial["strategy"].as_str().unwrap() {
            "per-turn" => (6, 1, true),
            "per-session" => (3, 3, false),
            "per-workspace" => (2, 2, false),
            "shared" => (1, 1, false),
            "shared-evict" => (1, 1, true),
            other => panic!("unexpected strategy {other}"),
        };
        assert_eq!(
            rows.iter()
                .filter(|s| s["server_start_ms"].is_number())
                .count(),
            starts
        );
        assert_eq!(
            rows.iter().filter_map(|s| s["servers"].as_u64()).max(),
            Some(loaded)
        );
        for (i, sample) in rows.iter().enumerate() {
            assert_eq!(sample["turn"], i / 3 + 1);
            assert_eq!(sample["session"], i % 3 + 1);
            assert_eq!(sample["workspace"], (i % 3) % 2 + 1);
            assert_eq!(sample["thread_open_ms"].is_number(), i < 3 || reopens);
            assert!(
                sample["first_text_ms"].as_f64().unwrap()
                    <= sample["turn_complete_ms"].as_f64().unwrap()
            );
            if trial["strategy"] == "per-turn" {
                assert_eq!(sample["retained_bytes"], 0);
            }
        }
    }
    let summary = json(&dir.join("summary.json"));
    let strategies = summary["strategies"].as_array().unwrap();
    assert_eq!(strategies.len(), 5);
    for row in strategies {
        assert_eq!(row["follow_up_first_text"]["n"], 6);
        assert!(row["follow_up_first_text"]["p95_ms"].is_null());
    }
    let report = bench()
        .arg("report")
        .arg(&dir)
        .env_clear()
        .output()
        .unwrap();
    assert!(report.status.success());
    assert_eq!(result.stdout, report.stdout);
    let duplicate = bench()
        .args(["run", "--output"])
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!duplicate.status.success());
    assert_eq!(summary, json(&dir.join("summary.json")));
}

#[cfg(unix)]
#[test]
fn a_stalled_worker_cannot_publish_a_summary() {
    use std::os::unix::fs::PermissionsExt;
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("incomplete");
    let homes = tmp.path().join("homes");
    fs::create_dir(&homes).unwrap();
    let stub = tmp.path().join("codex");
    fs::write(
        &stub,
        r#"#!/bin/sh
if [ "$1" = --version ]; then echo 'fake CLI'; exit 0; fi
exec /bin/sleep 10
"#,
    )
    .unwrap();
    fs::set_permissions(&stub, fs::Permissions::from_mode(0o755)).unwrap();
    let result = bench()
        .env("TMPDIR", &homes)
        .args(["run", "--timeout-secs", "1", "--codex"])
        .arg(&stub)
        .arg("--output")
        .arg(&dir)
        .output()
        .unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("timed out"));
    assert!(dir.join("manifest.json").is_file());
    assert!(!dir.join("summary.json").exists());
    assert!(lines(&dir.join("samples.jsonl")).is_empty());
    assert_eq!(fs::read_dir(homes).unwrap().count(), 0);
}

#[test]
fn dry_run_is_side_effect_free() {
    let tmp = Scratch::new().unwrap();
    let result = bench()
        .env_clear()
        .current_dir(tmp.path())
        .args([
            "run",
            "--suite",
            "idle",
            "--sweep",
            "--dry-run",
            "--codex",
            "unavailable",
        ])
        .output()
        .unwrap();
    assert!(result.status.success());
    let resolved: Value = serde_json::from_slice(&result.stdout).unwrap();
    assert_eq!(resolved["trials"], 300);
    assert_eq!(resolved["scheduled_idle_ms"], 23_700_000);
    assert_eq!(fs::read_dir(tmp.path()).unwrap().count(), 0);
}

fn live(dir: &Path, args: &[&str]) -> Value {
    let result = bench()
        .arg("run")
        .args(args)
        .arg("--out")
        .arg(dir)
        .output()
        .unwrap();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let report = bench().arg("report").arg(dir).env_clear().output().unwrap();
    assert!(report.status.success());
    assert_eq!(result.stdout, report.stdout);
    json(&dir.join("summary.json"))
}

#[test]
#[ignore = "requires Codex CLI on PATH"]
fn idle_policies_preserve_history_and_obey_capacity_and_threshold() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("idle");
    let summary = live(
        &dir,
        &[
            "--suite",
            "idle",
            "--sessions",
            "3",
            "--turns",
            "2",
            "--idle-ms",
            "0,100",
            "--idle-after-ms",
            "35",
            "--sample-ms",
            "25",
            "--history",
            "medium",
            "--pool-size",
            "2",
            "--lru-size",
            "2",
        ],
    );
    let points = lines(&dir.join("idle.jsonl"));
    let samples = lines(&dir.join("samples.jsonl"));
    let trials = lines(&dir.join("trials.jsonl"));
    assert_eq!(trials.len(), 10);
    assert_eq!(samples.len(), 60);
    assert_eq!(summary["strategies"].as_array().unwrap().len(), 10);
    for trial in trials {
        let matches =
            |s: &&Value| s["strategy"] == trial["strategy"] && s["case_id"] == trial["case_id"];
        let trace: Vec<_> = points.iter().filter(matches).map(|p| &p["point"]).collect();
        let rows: Vec<_> = samples.iter().filter(matches).collect();
        assert_eq!(rows.len(), 6);
        assert_eq!(rows[3]["session"], 3);
        assert!(rows[3]["after_idle"].as_bool().unwrap());
        assert_eq!(trial["replay"]["requests"], 6);
        let active = trial["case_id"] == 2;
        let policy = trial["strategy"].as_str().unwrap();
        let released = active && matches!(policy, "unload-after-idle" | "shutdown-after-idle");
        let shutdown = active && policy == "shutdown-after-idle";
        assert_eq!(trial["idle"]["triggered"], released);
        assert_eq!(trace.first().unwrap()["phase"], "start");
        assert_eq!(trace.last().unwrap()["phase"], "end");
        assert_eq!(
            trace.last().unwrap()["servers"],
            if shutdown {
                0
            } else if policy == "bounded-pool" {
                2
            } else {
                1
            }
        );
        if !active {
            assert!(trial["idle"]["cpu_pct"].is_null());
        }
        let expected_resumes = if released {
            3
        } else if policy == "lru" {
            1
        } else {
            0
        };
        assert_eq!(
            rows[3..]
                .iter()
                .filter(|r| !r["thread_open_ms"].is_null())
                .count(),
            expected_resumes
        );
        assert_eq!(rows[3]["server_start_ms"].is_number(), shutdown);
        if policy == "lru" {
            assert!(
                rows.iter()
                    .all(|r| r["loaded_threads"].as_u64().unwrap() <= 2)
            );
            assert_eq!(rows[2]["evicted_session"], 1);
            assert_eq!(rows[5]["evicted_session"], 3);
        }
    }
}

#[test]
#[ignore = "requires Codex CLI on PATH"]
fn concurrent_waves_route_text_and_recover_only_the_failed_server() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("concurrency");
    let summary = live(
        &dir,
        &[
            "--suite",
            "concurrency",
            "--sessions",
            "3",
            "--turns",
            "2",
            "--concurrency",
            "2",
            "--strategy",
            "shared,bounded-pool",
            "--first-token-ms",
            "50",
            "--straggler-ms",
            "150",
        ],
    );
    let trials = lines(&dir.join("trials.jsonl"));
    let samples = lines(&dir.join("samples.jsonl"));
    assert_eq!(trials.len(), 8);
    assert_eq!(samples.len(), 46);
    let mut overlapped = false;
    for (trial, row) in trials.iter().zip(summary["strategies"].as_array().unwrap()) {
        let case_id = trial["case_id"].as_u64().unwrap() as usize;
        let mode = summary["plans"][case_id - 1]["scenario"].as_str().unwrap();
        let pooled = trial["strategy"] == "bounded-pool";
        let p = &trial["parallel"];
        let rows: Vec<_> = samples
            .iter()
            .filter(|s| s["case_id"] == trial["case_id"] && s["strategy"] == trial["strategy"])
            .collect();
        assert_eq!(p["waves"].as_array().unwrap().len(), 4);
        assert_eq!(p["waves"][3]["sessions"], serde_json::json!([3]));
        assert_eq!(rows.len(), if mode == "cancel" { 5 } else { 6 });
        assert_eq!(
            trial["replay"]["requests"],
            if mode == "crash" { 7 } else { 6 }
        );
        assert!(row["mean_service_ms_per_turn"].is_null());
        assert_eq!(row["parallel"]["successes"], rows.len());
        assert_eq!(row["parallel"]["peer_first_text"]["n"], 1);
        overlapped |= trial["replay"]["max_connections"].as_u64().unwrap() > 1;
        for session in 1..=3 {
            let before = rows
                .iter()
                .find(|s| s["turn"] == 1 && s["session"] == session)
                .unwrap();
            let after = rows
                .iter()
                .find(|s| s["turn"] == 2 && s["session"] == session);
            if mode == "cancel" && session == 1 {
                assert!(after.is_none());
                assert!(p["cancellation"]["interrupt_ms"].is_number());
                continue;
            }
            let moved = mode == "crash" && (!pooled || session != 2);
            assert_eq!(before["pid"] != after.unwrap()["pid"], moved);
        }
        if mode == "crash" {
            assert_eq!(
                p["recovery"]["unaffected_sessions"],
                if pooled { 1 } else { 0 }
            );
            assert_eq!(
                p["recovery"]["restored_sessions"].as_array().unwrap().len(),
                if pooled { 2 } else { 3 }
            );
            assert!(p["recovery"]["first_text_ms"].as_f64().unwrap() > 0.);
        }
        if mode == "head-of-line" {
            let slow = rows
                .iter()
                .find(|s| s["turn"] == 2 && s["session"] == 1)
                .unwrap();
            assert!(slow["first_text_ms"].as_f64().unwrap() >= 200.);
        }
    }
    assert!(overlapped);
}

#[test]
#[ignore = "requires Codex CLI on PATH"]
fn workloads_validate_paced_text_tools_and_expected_failures() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path().join("workloads");
    let summary = live(
        &dir,
        &[
            "--suite",
            "workloads",
            "--sessions",
            "1",
            "--turns",
            "2",
            "--strategy",
            "shared,per-turn",
        ],
    );
    let samples = lines(&dir.join("samples.jsonl"));
    let trials = lines(&dir.join("trials.jsonl"));
    assert_eq!(trials.len(), 14);
    assert_eq!(samples.len(), 28);
    for (trial, row) in trials.iter().zip(summary["strategies"].as_array().unwrap()) {
        let n = trial["case_id"].as_u64().unwrap() as usize;
        let plan = &summary["plans"][n - 1];
        let case = plan["scenario"].as_str().unwrap();
        let rows: Vec<_> = samples
            .iter()
            .filter(|s| s["case_id"] == trial["case_id"] && s["strategy"] == trial["strategy"])
            .collect();
        assert_eq!(rows.len(), 2);
        let w = &row["workload"];
        assert_eq!(w["requests"], trial["replay"]["requests"]);
        match case {
            "text" => assert_eq!(w["requests"], 2),
            "long-context" => assert_eq!(plan["history"], "long"),
            "stream" => {
                assert_eq!(w["bytes"], 1024);
                for sample in rows {
                    assert!(sample["first_text_ms"].as_f64().unwrap() >= 75.);
                    assert_eq!(sample["stream"]["bytes"], 512);
                    assert!(sample["stream"]["deltas"].as_u64().unwrap() >= 2);
                    assert!(sample["turn_complete_ms"].as_f64().unwrap() >= 225.);
                }
            }
            "mcp" | "tool" => {
                assert_eq!(trial["replay"]["tool_calls"], 2);
                assert_eq!(w["tool"]["n"], 2);
                assert_eq!(w["requests"], 4);
                assert!(rows.iter().all(|s| s["stream"]["tool_ms"].is_number()));
            }
            "provider-error" | "disconnect" => {
                assert_eq!(trial["replay"]["probes"], 1);
                assert_eq!(trial["fault"]["pid"], rows[0]["pid"]);
                assert_eq!(w["requests"], 3);
                assert_eq!(w["recovery"]["n"], 1);
                assert!(
                    trial["fault"]["failure_ms"].as_f64().unwrap()
                        >= trial["fault"]["detection_ms"].as_f64().unwrap()
                );
            }
            _ => panic!("unexpected case {case}"),
        }
    }
}

#[test]
fn adapter_selection_is_explicit_and_resolved_before_launch() {
    for (harness, lifecycle, workloads) in [
        ("codex", 5, 7),
        ("claude", 2, 4),
        ("claude-code", 2, 4),
        ("opencode", 5, 5),
        ("gemini", 5, 3),
        ("antigravity", 5, 3),
    ] {
        for (suite, plans, strategies) in [("lifecycle", 1, lifecycle), ("workloads", workloads, 1)]
        {
            let result = bench()
                .env_clear()
                .args(["run", "--harness", harness, "--suite", suite, "--dry-run"])
                .output()
                .unwrap();
            assert!(result.status.success());
            let data: Value = serde_json::from_slice(&result.stdout).unwrap();
            let expected = if harness == "claude-code" {
                "claude"
            } else {
                harness
            };
            assert_eq!(data["harness"], expected);
            let cases = data["plans"].as_array().unwrap();
            assert_eq!(cases.len(), plans);
            for case in cases {
                assert_eq!(case["harness"], expected);
                assert_eq!(case["strategies"].as_array().unwrap().len(), strategies);
            }
        }
    }
    for flags in [
        "--harness claude --strategy shared",
        "--harness claude --suite concurrency --scenario crash",
        "--harness claude --suite workloads --scenario provider-error",
        "--harness opencode --suite workloads --scenario disconnect",
        "--harness opencode --suite workloads --scenario tool",
        "--harness opencode --claude invalid",
        "--harness claude --codex invalid",
        "--opencode invalid",
    ] {
        let result = bench()
            .env_clear()
            .args(["run", "--dry-run"])
            .args(flags.split_whitespace())
            .output()
            .unwrap();
        assert_eq!(result.status.code(), Some(2), "{flags}");
    }
}

fn adapter_contract(harness: &str) {
    let tmp = Scratch::new().unwrap();
    let generate = matches!(harness, "gemini" | "antigravity");
    let verify = |suite: &str, extra: &[&str]| {
        let dir = tmp.path().join(suite);
        let mut args = vec![
            "--harness",
            harness,
            "--suite",
            suite,
            "--sessions",
            "2",
            "--turns",
            "2",
            "--repeats",
            "1",
        ];
        args.extend(extra);
        let summary = live(&dir, &args);
        let manifest = json(&dir.join("manifest.json"));
        assert_eq!(summary["harness"], harness);
        assert_eq!(manifest["harness"], harness);
        assert_eq!(manifest["harness_version"], summary["harness_version"]);
        assert!(manifest.get("codex").is_none());
        assert_eq!(
            manifest["replay"],
            if generate {
                harness_bench_replay::GENERATE_ENGINE
            } else {
                harness_bench_replay::MESSAGES_ENGINE
            }
        );
        let samples = lines(&dir.join("samples.jsonl"));
        let trials = lines(&dir.join("trials.jsonl"));
        for t in &trials {
            assert_eq!(t["replay"]["unknown"], 0);
            assert_eq!(t["replay"]["rewrite_misses"], 0);
        }
        for row in &samples {
            assert!(row["first_text_ms"].as_f64().unwrap() > 0.);
            assert!(row["stream"]["deltas"].as_u64().unwrap() > 0);
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            assert!(row["server_bytes"].as_u64().unwrap() > 0);
        }
        (samples, trials)
    };
    let (samples, _) = verify("lifecycle", &[]);
    let rows = |s: &str| {
        samples
            .iter()
            .filter(|row| row["strategy"] == s)
            .map(|x| x["pid"].as_u64().unwrap())
            .collect::<Vec<_>>()
    };
    let persistent = rows("per-session");
    assert_eq!(persistent.len(), 4);
    assert_ne!(persistent[0], persistent[1]);
    assert_eq!(&persistent[..2], &persistent[2..]);
    let cold = rows("per-turn");
    assert_ne!(cold[0], cold[2]);
    if harness != "claude" {
        let shared = rows("shared-evict");
        assert_eq!(shared.len(), 4);
        assert!(shared.iter().all(|n| *n == shared[0]));
    } else {
        assert_eq!(samples.len(), 8);
    }
    let (_, idle) = verify(
        "idle",
        &[
            "--strategy",
            "shutdown-after-idle",
            "--idle-ms",
            "60",
            "--idle-after-ms",
            "10",
        ],
    );
    assert_eq!(idle[0]["idle"]["retained_bytes"], 0);
    let (samples, concurrent) = verify(
        "concurrency",
        &[
            "--strategy",
            if harness != "claude" {
                "shared"
            } else {
                "per-session"
            },
        ],
    );
    assert!(
        concurrent
            .iter()
            .any(|t| t["parallel"]["cancellation"].is_object())
    );
    assert_eq!(samples.len(), concurrent.len() * 4 - 1);
    if harness == "opencode" {
        assert!(
            concurrent
                .iter()
                .any(|t| t["parallel"]["recovery"].is_object())
        );
    }
    let (samples, workloads) = verify("workloads", &[]);
    if generate {
        assert_eq!(workloads.len(), 3);
        assert_eq!(samples.len(), 12);
        for trial in workloads {
            assert_eq!(trial["replay"]["requests"], 4);
            assert_eq!(
                trial["replay"]["title_requests"],
                if harness == "antigravity" { 2 } else { 0 }
            );
        }
        return;
    }
    assert_eq!(
        samples
            .iter()
            .filter(|r| r["stream"]["tool_ms"].is_number())
            .count(),
        4
    );
    assert!(
        workloads
            .iter()
            .any(|t| t["replay"]["tool_calls"] == 4 && t["replay"]["requests"] == 8)
    );
    assert_eq!(
        workloads.iter().any(|t| t["fault"].is_object()),
        harness == "opencode"
    );
}

#[test]
#[ignore = "requires native Claude Code on PATH"]
fn live_claude_code() {
    adapter_contract("claude");
}

#[test]
#[ignore = "requires native OpenCode v2 on PATH"]
fn live_opencode_acp() {
    adapter_contract("opencode");
}

#[test]
#[ignore = "requires Gemini CLI on PATH"]
fn live_gemini_acp() {
    adapter_contract("gemini");
}

#[test]
#[ignore = "requires Antigravity CLI (agy) on PATH"]
fn live_antigravity_acp() {
    adapter_contract("antigravity");
}
