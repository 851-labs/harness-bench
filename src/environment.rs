//! Each trial gets a new home and empty working directories. All servers in a
//! trial share CODEX_HOME so a persisted thread can outlive its process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tempfile::TempDir;
use tokio::process::Command;
use tokio::time::timeout;

pub const PROVIDER: &str = "harness_bench";
pub const MODEL: &str = "gpt-5.4";

pub struct TrialEnv {
    home: TempDir,
    pub workspaces: Vec<PathBuf>,
}

impl TrialEnv {
    pub fn new(base_url: &str, workspaces: usize) -> Result<Self> {
        let home = tempfile::Builder::new()
            .prefix("harness-bench-")
            .tempdir()?;
        let state = home.path().join(".codex");
        fs::create_dir(&state)?;
        fs::write(
            state.join("config.toml"),
            format!(
                r#"
model_provider = "{PROVIDER}"
model = "{MODEL}"
thread_unload_delay_secs = 0

[model_providers.{PROVIDER}]
name = "Harness Bench Replay"
base_url = "{base_url}"
wire_api = "responses"
supports_websockets = false
request_max_retries = 0
stream_max_retries = 0

[features]
plugins = false
apps = false
remote_plugin = false

[analytics]
enabled = false
"#
            ),
        )?;
        let workspaces = (1..=workspaces)
            .map(|i| {
                let path = home.path().join(format!("workspace-{i:04}"));
                fs::create_dir(&path)?;
                path.canonicalize()
            })
            .collect::<std::io::Result<_>>()?;
        Ok(Self { home, workspaces })
    }

    pub fn command(&self, executable: &Path) -> Command {
        isolated(executable, self.home.path())
    }
}

fn isolated(executable: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.current_dir(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("CODEX_HOME", home.join(".codex"))
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    cmd
}

pub async fn codex_version(executable: &Path) -> Result<String> {
    let home = tempfile::tempdir()?;
    let output = timeout(
        Duration::from_secs(10),
        isolated(executable, home.path()).arg("--version").output(),
    )
    .await
    .context("codex --version timed out")?
    .with_context(|| {
        format!(
            "cannot run {} (install Codex or supply --codex)",
            executable.display()
        )
    })?;
    ensure!(
        output.status.success(),
        "codex --version failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    Ok(String::from_utf8(output.stdout)?.trim().to_owned())
}
