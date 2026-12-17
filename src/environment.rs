//! Each trial gets a new home and empty working directories. All servers in a
//! trial share CODEX_HOME so a persisted thread can outlive its process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::process::Command;
use tokio::time::timeout;

use crate::scratch::Scratch;

pub const PROVIDER: &str = "harness_bench";
pub const MODEL: &str = "gpt-5.4";

pub struct TrialEnv {
    home: Scratch,
    pub workspaces: Vec<PathBuf>,
}

impl TrialEnv {
    pub fn new(base_url: &str, workspaces: usize) -> Result<Self> {
        let home = Scratch::new().context("creating temporary trial home")?;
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
shell_snapshot = false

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

    pub fn enable_mock_mcp(&self) -> Result<()> {
        use std::io::Write;
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(self.home.path().join(".codex/config.toml"))?;
        let executable = serde_json::to_string(&std::env::current_exe()?)?;
        writeln!(
            config,
            "\n[mcp_servers.{}]\ncommand = {executable}\nargs = [\"{}\"]\nrequired = true",
            harness_bench_replay::tool::SERVER,
            crate::mock_mcp::ARG
        )?;
        Ok(())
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
    let home = Scratch::new().context("creating temporary home for version check")?;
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn trial_homes_are_private_and_cleaned_up_independently() {
        let url = "http://127.0.0.1:1/v1";
        let a = TrialEnv::new(url, 2).unwrap();
        let b = TrialEnv::new(url, 1).unwrap();
        let first = a.home.path().to_owned();
        assert!(first.is_absolute());
        assert_ne!(first, b.home.path());
        assert_ne!(a.workspaces[0], a.workspaces[1]);
        assert!(first.join(".codex/config.toml").is_file());
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            assert_eq!(first.metadata().unwrap().permissions().mode() & 0o077, 0);
        }
        drop(a);
        assert!(!first.exists());
        assert!(b.home.path().join(".codex/config.toml").is_file());
    }
}
