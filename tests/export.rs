//! The site accepts a projection of a finished run, never the raw directory.
use std::fs;
use std::path::Path;
use std::process::Command;

use serde_json::{Value, json};

#[path = "../src/scratch.rs"]
mod scratch;
use scratch::Scratch;

fn bench() -> Command {
    let mut cmd = Command::new(env!("CARGO_BIN_EXE_harness-bench"));
    cmd.env_clear();
    cmd
}

fn write(dir: &Path, name: &str, data: &Value) {
    fs::write(dir.join(name), serde_json::to_vec(data).unwrap()).unwrap();
}

fn fixture(dir: &Path) {
    let resolved = bench()
        .args([
            "run",
            "--dry-run",
            "--strategy",
            "shared",
            "--sessions",
            "1",
            "--turns",
            "2",
            "--repeats",
            "1",
        ])
        .output()
        .unwrap();
    let plans = serde_json::from_slice::<Value>(&resolved.stdout).unwrap()["plans"].clone();
    let mut meta = json!({
        "schema_version":2,"started_unix_ms":1797467393000_u64,"harness_bench":"0.5.0",
        "harness":"codex","harness_version":"codex-cli 0.178.0 /private/secret",
        "arch":"aarch64","os":"macos","memory_kind":"macos_phys_footprint","build":"release",
        "replay":harness_bench_replay::ENGINE,"plans":plans,"unknown_field":"secret"
    });
    write(dir, "manifest.json", &meta);
    let latency = json!({"n":1,"median_ms":10,"p95_ms":null});
    meta["strategies"] = json!([{
        "case_id":1,"strategy":"shared","trials":1,
        "initial_first_text":latency,"follow_up_first_text":latency,
        "server_start":latency,"new_thread":latency,"resume_thread":latency,
        "completed":{"n":2,"median_ms":11,"p95_ms":null},"release":latency,
        "starts_per_trial":1,"max_servers":1,"mean_service_ms_per_turn":12,
        "median_max_sampled_mib":38,"median_retained_mib":35,"raw":"secret"
    }]);
    write(dir, "summary.json", &meta);
    write(
        dir,
        "trials.jsonl",
        &json!({
            "case_id":1,"repeat":1,"strategy":"shared","pid":1234567,
            "replay":{"requests":2,"probes":0,"tool_calls":0,"unknown":0,"rewrite_misses":0,"other":"secret"}
        }),
    );
    fs::write(dir.join("samples.jsonl"), "secret").unwrap();
}

#[test]
fn export_projects_typed_fields_and_preserves_previous_file_on_failure() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path();
    fixture(dir);
    let out = dir.join("results.json");
    let export = || {
        bench()
            .arg("export")
            .arg("--output")
            .arg(&out)
            .arg(dir)
            .output()
            .unwrap()
    };
    let result = export();
    assert!(
        result.status.success(),
        "{}",
        String::from_utf8_lossy(&result.stderr)
    );
    let contents = fs::read_to_string(&out).unwrap();
    assert!(!contents.contains("secret"));
    assert!(!contents.contains("1234567"));
    assert!(!contents.contains(&dir.display().to_string()));
    let doc: Value = serde_json::from_str(&contents).unwrap();
    assert_eq!(doc["format"], 1);
    assert_eq!(doc["runs"][0]["summary"]["harness_version"], "0.178.0");
    assert_eq!(
        doc["runs"][0]["summary"]["strategies"][0]["completed"]["n"],
        2
    );
    assert_eq!(
        bench().arg("export").arg(dir).output().unwrap().stdout,
        contents.as_bytes()
    );
    assert!(
        !bench()
            .arg("export")
            .arg(dir)
            .arg(dir)
            .output()
            .unwrap()
            .status
            .success()
    );
    let record = fs::read_to_string(dir.join("trials.jsonl")).unwrap();
    for invalid in [
        "".to_owned(),
        format!("{record}\n{record}"),
        record.replace("\"requests\":2", "\"requests\":3"),
    ] {
        fs::write(dir.join("trials.jsonl"), invalid).unwrap();
        assert!(!export().status.success());
        assert_eq!(fs::read_to_string(&out).unwrap(), contents);
    }
    fs::remove_file(dir.join("summary.json")).unwrap();
    assert!(!export().status.success());
    assert_eq!(fs::read_to_string(&out).unwrap(), contents);
}

#[test]
fn export_rejects_inconsistent_manifests() {
    let tmp = Scratch::new().unwrap();
    let dir = tmp.path();
    fixture(dir);
    let file = dir.join("manifest.json");
    let mut manifest: Value = serde_json::from_slice(&fs::read(&file).unwrap()).unwrap();
    manifest["plans"][0]["history"] = json!("long");
    write(dir, "manifest.json", &manifest);
    let result = bench().arg("export").arg(dir).output().unwrap();
    assert!(!result.status.success());
    assert!(String::from_utf8_lossy(&result.stderr).contains("manifest and summary"));
    assert!(result.stdout.is_empty());
}
