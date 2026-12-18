use std::{
    collections::{BTreeMap, HashSet},
    ffi::OsString,
    path::{Path, PathBuf},
    time::Duration,
};

use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::process::Command;

use crate::{Result, error::invalid};

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "kebab-case")]
pub enum Protocol {
    Codex,
    ClaudeCode,
    Acp,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Placement {
    /// Multiplex sessions within a single trusted account.
    Shared,
    PerWorkspace,
    PerSession,
    /// Prefer an unused slot, then a least-loaded worker.
    Pool(usize),
}

#[derive(Clone, Debug)]
pub struct Policy {
    pub placement: Placement,
    /// Zero releases every chat after its turn.
    pub max_idle: usize,
    pub idle_timeout: Option<Duration>,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            placement: Placement::PerSession,
            max_idle: 4,
            idle_timeout: Some(Duration::from_secs(60)),
        }
    }
}

/// Resource budgets for one registration. Timeouts are wall-clock deadlines.
#[derive(Clone, Debug)]
pub struct Limits {
    /// Includes dormant application handles. Close retired sessions to free space.
    pub sessions: usize,
    pub workers: usize,
    pub event_capacity: usize,
    pub frame_bytes: usize,
    pub output_bytes: usize,
    pub startup: Duration,
    pub turn: Duration,
    pub request: Duration,
    pub cancel: Duration,
    pub shutdown: Duration,
}

impl Default for Limits {
    fn default() -> Self {
        Self {
            sessions: 1024,
            workers: 32,
            event_capacity: 512,
            frame_bytes: 8 << 20,
            output_bytes: 16 << 20,
            startup: Duration::from_secs(45),
            turn: Duration::from_secs(30 * 60),
            request: Duration::from_secs(120),
            cancel: Duration::from_secs(5),
            shutdown: Duration::from_secs(3),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum Sandbox {
    #[default]
    ReadOnly,
    WorkspaceWrite,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize)]
#[serde(rename_all = "kebab-case")]
pub enum ApprovalPolicy {
    #[default]
    OnRequest,
    Untrusted,
    Never,
}

/// A trusted CLI launch configuration. Never construct executable paths, environment
/// variables, CLI arguments or MCP server configurations from an untrusted request.
#[derive(Clone)]
#[non_exhaustive]
pub struct Agent {
    pub(crate) protocol: Protocol,
    pub(crate) name: String,
    /// Stable server-side account or tenant identifier used to scope references.
    pub scope: String,
    pub executable: PathBuf,
    /// Additional flags. Native Codex and Claude transport flags are appended by Kit.
    pub args: Vec<OsString>,
    /// Complete environment. The default is a snapshot taken at construction.
    pub environment: BTreeMap<OsString, OsString>,
    /// Forward CLI diagnostics to the host's stderr. Off by default because
    /// agent diagnostics can contain local paths, prompts and secrets.
    pub inherit_stderr: bool,
    pub policy: Policy,
    pub limits: Limits,
    pub model: Option<String>,
    /// Codex only.
    pub model_provider: Option<String>,
    pub sandbox: Sandbox,
    pub approval_policy: ApprovalPolicy,
    /// Optional advertised ACP authentication method.
    pub auth_method: Option<String>,
    /// ACP MCP server descriptors, as passed to session/new and session/load.
    pub mcp_servers: Vec<Value>,
    /// Codex dynamic tool definitions. Incoming tool calls require an explicit reply.
    pub dynamic_tools: Vec<Value>,
    /// Also wait for thread/closed on Codex release. Enable only when the
    /// configured native unload delay is below the shutdown deadline.
    pub wait_for_thread_closed: bool,
}

impl Agent {
    fn new(protocol: Protocol, name: &str, executable: impl Into<PathBuf>) -> Self {
        Self {
            protocol,
            name: name.to_owned(),
            scope: String::new(),
            executable: executable.into(),
            args: vec![],
            environment: std::env::vars_os().collect(),
            inherit_stderr: false,
            policy: Policy::default(),
            limits: Limits::default(),
            model: None,
            model_provider: None,
            sandbox: Sandbox::default(),
            approval_policy: ApprovalPolicy::default(),
            auth_method: None,
            mcp_servers: vec![],
            dynamic_tools: vec![],
            wait_for_thread_closed: false,
        }
    }

    pub fn codex() -> Self {
        Self {
            policy: Policy {
                placement: Placement::Shared,
                max_idle: 32,
                idle_timeout: None,
            },
            ..Self::new(Protocol::Codex, "codex", "codex")
        }
    }

    pub fn claude_code() -> Self {
        Self::new(Protocol::ClaudeCode, "claude-code", "claude")
    }

    pub fn acp(executable: impl Into<PathBuf>) -> Self {
        let executable = executable.into();
        let name = executable
            .file_name()
            .and_then(|v| v.to_str())
            .unwrap_or("acp");
        Self::new(Protocol::Acp, name, executable.clone())
    }

    pub fn opencode() -> Self {
        Self::acp("opencode").arg("acp")
    }

    pub fn gemini() -> Self {
        Self::acp("gemini").arg("--acp")
    }

    pub fn antigravity() -> Self {
        Self::new(Protocol::Acp, "antigravity", "agy").arg("acp")
    }

    pub fn protocol(&self) -> Protocol {
        self.protocol
    }

    pub fn executable(mut self, path: impl Into<PathBuf>) -> Self {
        self.executable = path.into();
        self
    }

    pub fn arg(mut self, arg: impl Into<OsString>) -> Self {
        self.args.push(arg.into());
        self
    }

    pub fn env_clear(mut self) -> Self {
        self.environment.clear();
        self
    }

    pub fn env(mut self, key: impl Into<OsString>, value: impl Into<OsString>) -> Self {
        self.environment.insert(key.into(), value.into());
        self
    }

    pub fn scope(mut self, scope: impl Into<String>) -> Self {
        self.scope = scope.into();
        self
    }

    pub fn model(mut self, model: impl Into<String>) -> Self {
        self.model = Some(model.into());
        self
    }

    pub fn policy(mut self, policy: Policy) -> Self {
        self.policy = policy;
        self
    }

    pub(crate) fn check(&self) -> Result<()> {
        let l = &self.limits;
        if self.name.trim().is_empty() || self.executable.as_os_str().is_empty() {
            return Err(invalid("empty agent name or executable"));
        }
        if !self.executable.is_absolute() && self.executable.components().count() > 1 {
            return Err(invalid("use an absolute executable path or a name on PATH"));
        }
        if self.protocol == Protocol::ClaudeCode && self.policy.placement != Placement::PerSession {
            return Err(invalid("Claude Code needs one worker per session"));
        }
        if self.protocol != Protocol::Acp
            && (self.auth_method.is_some() || !self.mcp_servers.is_empty())
        {
            return Err(invalid(
                "authentication methods and mcp_servers require ACP",
            ));
        }
        if self.protocol != Protocol::Codex
            && (self.model_provider.is_some()
                || !self.dynamic_tools.is_empty()
                || self.wait_for_thread_closed
                || self.sandbox != Sandbox::default()
                || self.approval_policy != ApprovalPolicy::default())
        {
            return Err(invalid("Codex options require a Codex agent"));
        }
        for value in [&self.model, &self.model_provider, &self.auth_method]
            .into_iter()
            .flatten()
        {
            if value.trim().is_empty() {
                return Err(invalid("empty model, provider or authentication method"));
            }
        }
        self.check_tools()?;
        if let Placement::Pool(n) = self.policy.placement
            && (n == 0 || n > l.workers)
        {
            return Err(invalid("worker pool size is outside the worker limit"));
        }
        if l.sessions == 0
            || l.workers == 0
            || l.workers > 65536
            || !(1..=65536).contains(&l.event_capacity)
            || !(1..=(64 << 20)).contains(&l.frame_bytes)
            || !(1..=(256 << 20)).contains(&l.output_bytes)
        {
            return Err(invalid("invalid resource limit"));
        }
        if self
            .policy
            .idle_timeout
            .is_some_and(|d| d > Duration::from_secs(86400 * 30))
        {
            return Err(invalid("idle timeout exceeds 30 days"));
        }
        if [l.startup, l.turn, l.request, l.cancel, l.shutdown]
            .into_iter()
            .any(|d| d.is_zero() || d > Duration::from_secs(86400 * 30))
        {
            return Err(invalid("timeouts must be positive and at most 30 days"));
        }
        Ok(())
    }

    fn check_tools(&self) -> Result<()> {
        fn field<'a>(v: &'a Value, key: &str) -> Option<&'a str> {
            v[key].as_str().filter(|s| !s.trim().is_empty())
        }

        let mut servers = HashSet::new();
        for server in &self.mcp_servers {
            let name = field(server, "name").ok_or_else(|| invalid("missing MCP server name"))?;
            if !servers.insert(name) {
                return Err(invalid("duplicate MCP server"));
            }
            match server.get("type").map(Value::as_str) {
                None | Some(Some("stdio")) if field(server, "command").is_some() => {}
                Some(Some("http" | "sse")) if field(server, "url").is_some() => {}
                _ => return Err(invalid("invalid MCP server transport, command or URL")),
            }
        }
        let mut tools = HashSet::new();
        for tool in &self.dynamic_tools {
            let name = field(tool, "name").ok_or_else(|| invalid("missing dynamic tool name"))?;
            let namespace = field(tool, "namespace");
            if (!tool["namespace"].is_null() && namespace.is_none())
                || !tool["inputSchema"].is_object()
                || !tool["description"].is_string()
            {
                return Err(invalid("invalid Codex dynamic tool definition"));
            }
            if !tools.insert((namespace, name)) {
                return Err(invalid("duplicate Codex dynamic tool"));
            }
        }
        Ok(())
    }

    pub(crate) fn command(&self, cwd: &Path) -> Command {
        let mut command = Command::new(&self.executable);
        if !self.inherit_stderr {
            command.stderr(std::process::Stdio::null());
        }
        command
            .env_clear()
            .envs(&self.environment)
            .args(&self.args)
            .current_dir(cwd);
        command
    }
}
