//! Each trial gets a new home and empty working directories. All servers in a
//! trial share isolated state so a persisted session can outlive its process.

use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::{Context, Result, ensure};
use tokio::process::Command;
use tokio::time::timeout;

use crate::harness::{Client, Harness};
use crate::plan::{Plan, Scenario};
use crate::scratch::Scratch;
use crate::{memory, node};
use serde_json::json;

pub const PROVIDER: &str = "harness_bench";
pub const OPEN_CODE_MODEL: &str = "harness-bench/bench";
const REPLAY_KEY: &str = "replay-only";

pub struct TrialEnv {
    host: Option<node::Host>,
    home: Scratch,
    harness: Harness,
    url: String,
    mcp: Option<PathBuf>,
    pub workspaces: Vec<PathBuf>,
}

impl TrialEnv {
    pub async fn for_plan(base_url: &str, plan: &Plan, binary: &Path) -> Result<Self> {
        let mut env = Self::new(
            base_url,
            plan.workspaces,
            plan.harness,
            plan.scenario == Scenario::Mcp,
        )?;
        if !plan.driver.is_rust() {
            env.host = Some(
                timeout(plan.timeout(), node::Host::start(plan, env.command(binary)))
                    .await
                    .context("TypeScript driver startup timed out")??,
            );
        }
        Ok(env)
    }

    pub async fn launch(
        &self,
        binary: &Path,
        cwd: &Path,
        session: usize,
        existing: Option<&str>,
    ) -> Result<Client> {
        if let Some(host) = &self.host {
            return Ok(Client::Node(host.launch(cwd, existing).await?));
        }
        Client::launch(self.harness, self.command(binary), cwd, session, existing).await
    }

    pub fn host(&self) -> Result<&node::Host> {
        self.host.as_ref().context("missing application host")
    }

    pub fn node_bytes(&self) -> Option<u64> {
        self.host.as_ref().and_then(|h| memory::bytes(h.stats.pid))
    }

    pub async fn stop_host(&mut self, plan: &Plan) -> Result<Option<node::Stats>> {
        match self.host.take() {
            Some(host) => Ok(Some(
                timeout(plan.timeout(), host.stop())
                    .await
                    .context("TypeScript driver shutdown timed out")??,
            )),
            None => Ok(None),
        }
    }

    pub fn new(base_url: &str, workspaces: usize, harness: Harness, mcp: bool) -> Result<Self> {
        Self::with_fixture(
            base_url,
            workspaces,
            harness,
            mcp.then(std::env::current_exe).transpose()?,
        )
    }

    pub(crate) fn with_fixture(
        base_url: &str,
        workspaces: usize,
        harness: Harness,
        mcp: Option<PathBuf>,
    ) -> Result<Self> {
        let home = Scratch::new().context("creating temporary trial home")?;
        if harness == Harness::Codex {
            let model = harness.api().model();
            let state = home.path().join(".codex");
            fs::create_dir(&state)?;
            fs::write(
                state.join("config.toml"),
                format!(
                    r#"
model_provider = "{PROVIDER}"
model = "{model}"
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
        }
        if harness == Harness::Gemini {
            let state = home.path().join(".gemini");
            fs::create_dir(&state)?;
            fs::write(state.join("settings.json"), json!({
                "security":{"auth":{"selectedType":"gemini-api-key"},"folderTrust":{"enabled":false}},
                "general":{"enableAutoUpdate":false,"enableAutoUpdateNotification":false},
                "telemetry":{"enabled":false},
                "privacy":{"usageStatisticsEnabled":false},
                "model":{"name":harness.api().model()}
            }).to_string())?;
        }
        let workspaces = (1..=workspaces)
            .map(|i| {
                let path = home.path().join(format!("workspace-{i:04}"));
                fs::create_dir(&path)?;
                path.canonicalize()
            })
            .collect::<std::io::Result<_>>()?;
        let env = Self {
            host: None,
            home,
            workspaces,
            harness,
            url: base_url.to_owned(),
            mcp,
        };
        if env.mcp.is_some() && harness == Harness::Codex {
            env.enable_mock_mcp()?;
        }
        Ok(env)
    }

    pub fn command(&self, executable: &Path) -> Command {
        let mut cmd = isolated(self.harness, executable, self.home.path());
        let api = self.harness.api();
        match self.harness {
            Harness::Codex => {}
            Harness::Claude => {
                cmd.env(
                    "ANTHROPIC_BASE_URL",
                    self.url.strip_suffix("/v1").expect("loopback replay URL"),
                )
                .env("ANTHROPIC_API_KEY", REPLAY_KEY)
                .args(["--model", api.model()]);
                if let Some(exe) = &self.mcp {
                    let cfg = json!({"mcpServers":{"bench":{"command":exe,"args":[crate::mock_mcp::ARG]}}});
                    cmd.env("ENABLE_TOOL_SEARCH", "false")
                        .arg("--mcp-config")
                        .arg(cfg.to_string())
                        .args(["--allowedTools", api.mcp_name()]);
                }
            }
            Harness::Gemini | Harness::Antigravity => {
                cmd.env(
                    "GOOGLE_GEMINI_BASE_URL",
                    self.url.strip_suffix("/v1").expect("loopback replay URL"),
                )
                .env("GEMINI_API_KEY", REPLAY_KEY);
                if self.harness == Harness::Gemini {
                    cmd.arg("--acp");
                } else {
                    cmd.args(["acp", "--disable-telemetry"]);
                }
            }
            Harness::OpenCode => {
                let mut cfg = json!({
                    "model":OPEN_CODE_MODEL,
                    "agents":{"title":{"disabled":true}},
                    "snapshots":false,
                    "providers":{"harness-bench":{
                        "name":"Harness Bench","env":["BENCH_KEY"],"package":"@ai-sdk/anthropic",
                        "settings":{"apiKey":REPLAY_KEY,"baseURL":self.url,"encoding":"none"},
                        "models":{(api.model()):{"name":"Bench","limit":{"context":200000,"output":8192}}}
                    }}
                });
                if let Some(exe) = &self.mcp {
                    cfg["mcp"] = json!({"servers":{"bench":{"type":"local","command":[exe,crate::mock_mcp::ARG],"protocol":"legacy","codemode":false}}});
                }
                cmd.arg("acp")
                    .env("OPENCODE_CONFIG_CONTENT", cfg.to_string())
                    .env("BENCH_KEY", REPLAY_KEY);
            }
        }
        cmd
    }

    fn enable_mock_mcp(&self) -> Result<()> {
        use std::io::Write;
        let mut config = fs::OpenOptions::new()
            .append(true)
            .open(self.home.path().join(".codex/config.toml"))?;
        let executable = serde_json::to_string(self.mcp.as_ref().context("missing fixture")?)?;
        writeln!(
            config,
            "\n[mcp_servers.{}]\ncommand = {executable}\nargs = [\"{}\"]\nrequired = true",
            harness_bench_replay::tool::SERVER,
            crate::mock_mcp::ARG
        )?;
        Ok(())
    }
}

fn isolated(harness: Harness, executable: &Path, home: &Path) -> Command {
    let mut cmd = Command::new(executable);
    cmd.current_dir(home)
        .env_clear()
        .env("PATH", std::env::var_os("PATH").unwrap_or_default())
        .env("HOME", home)
        .env("TMPDIR", home)
        .env("GIT_ALLOW_PROTOCOL", "file")
        .env("GIT_CONFIG_NOSYSTEM", "1")
        .env("HTTP_PROXY", "http://127.0.0.1:1")
        .env("HTTPS_PROXY", "http://127.0.0.1:1")
        .env("NO_PROXY", "127.0.0.1,localhost")
        .stdin(Stdio::null())
        .kill_on_drop(true);
    match harness {
        Harness::Codex => {
            cmd.env("CODEX_HOME", home.join(".codex"));
        }
        Harness::Claude => {
            cmd.env("CLAUDE_CONFIG_DIR", home.join(".claude"))
                .env("CLAUDE_CODE_DISABLE_NONESSENTIAL_TRAFFIC", "1")
                .env("DISABLE_AUTOUPDATER", "1")
                .env("DISABLE_TELEMETRY", "1")
                .env("CLAUDE_CODE_DISABLE_AUTO_MEMORY", "1");
        }
        Harness::Gemini | Harness::Antigravity => {
            cmd.env("GEMINI_CLI_HOME", home)
                .env("GEMINI_CLI_NO_RELAUNCH", "true")
                .env("GEMINI_CLI_DISABLE_AUTO_UPDATE", "true")
                .env("GEMINI_TELEMETRY_ENABLED", "false");
        }
        Harness::OpenCode => {
            cmd.env("XDG_CONFIG_HOME", home.join(".config"))
                .env("XDG_DATA_HOME", home.join(".local/share"))
                .env("XDG_CACHE_HOME", home.join(".cache"))
                .env("XDG_STATE_HOME", home.join(".local/state"))
                .env("OPENCODE_DISABLE_MODELS_FETCH", "1")
                .env("OPENCODE_DISABLE_AUTOUPDATE", "1")
                .env("OPENCODE_DISABLE_DEFAULT_PLUGINS", "1");
        }
    }
    cmd
}

pub async fn version(harness: Harness, executable: &Path) -> Result<String> {
    let home = Scratch::new().context("creating temporary home for version check")?;
    let output = timeout(
        Duration::from_secs(10),
        isolated(harness, executable, home.path())
            .arg("--version")
            .output(),
    )
    .await
    .with_context(|| format!("{} --version timed out", harness.binary()))?
    .with_context(|| {
        format!(
            "cannot run {} (install {} or supply --{})",
            executable.display(),
            harness.name(),
            harness.binary()
        )
    })?;
    ensure!(
        output.status.success(),
        "{} --version failed: {}",
        harness.binary(),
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
        let a = TrialEnv::new(url, 2, Harness::Codex, false).unwrap();
        let b = TrialEnv::new(url, 1, Harness::Codex, false).unwrap();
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
