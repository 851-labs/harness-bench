//! All synchronous transitions happen under one short per-client lock. There
//! are no callbacks, file operations or awaits under that lock.
mod lifecycle;
mod operation;

use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex, MutexGuard},
};

use tokio::{runtime::Handle, sync::watch, task::AbortHandle};

use crate::{
    Agent, Error, Prompt, Result, SessionRef, Turn,
    error::{invalid, uid},
    pool::{Binding, Pool},
    turn::Live,
};
use lifecycle::Resource;

/// A single named adapter, account and worker pool. Clones share the pool.
#[derive(Clone)]
pub struct Client(Arc<Core>);

struct Core {
    config: Arc<Agent>,
    pool: Arc<Pool>,
    registry: Mutex<Registry>,
}

#[derive(Default)]
struct Registry {
    closed: bool,
    entries: HashMap<String, Entry>,
    sequence: u64,
}

struct Key {
    id: String,
    cwd: PathBuf,
    closed: watch::Sender<Option<Result<()>>>,
}

struct Entry {
    key: Arc<Key>,
    closing: bool,
    activity: Option<Activity>,
    resource: Resource,
    touched: Option<u64>,
    expiry: Option<AbortHandle>,
    native: Native,
}

struct Activity {
    live: Live,
    preparing: bool,
}

#[derive(Default)]
struct Native {
    id: Option<String>,
    durable: bool,
    submitted: bool,
    ephemeral: bool,
    selected_model: Option<String>,
}

impl Native {
    fn reference(&self, config: &Agent, cwd: &Path) -> Option<SessionRef> {
        if !self.durable || self.ephemeral {
            return None;
        }
        Some(SessionRef {
            agent: config.name.clone(),
            protocol: config.protocol,
            scope: config.scope.clone(),
            cwd: cwd.to_owned(),
            id: self.id.clone()?,
        })
    }
}

impl Core {
    fn lock(&self) -> MutexGuard<'_, Registry> {
        self.registry.lock().expect("session registry")
    }
}

/// Counts within one registration. Workers include processes starting and stopping.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Stats {
    pub sessions: usize,
    pub active: usize,
    pub idle: usize,
    pub workers: usize,
}

/// A stable, cloneable application handle. Its identity survives native worker eviction.
#[derive(Clone)]
pub struct Session {
    client: Client,
    key: Arc<Key>,
}

fn runtime() -> Result<Handle> {
    Handle::try_current().map_err(|_| invalid("use a Tokio runtime with I/O and time enabled"))
}

impl Client {
    pub fn new(agent: Agent) -> Result<Self> {
        agent.check()?;
        let config = Arc::new(agent);
        Ok(Self(Arc::new(Core {
            pool: Pool::new(config.clone()),
            config,
            registry: Mutex::default(),
        })))
    }

    /// Snapshot for diagnostics. These PIDs can be recycled as soon as a worker exits.
    pub fn worker_pids(&self) -> Vec<u32> {
        self.0.pool.pids()
    }

    pub fn stats(&self) -> Stats {
        let registry = self.0.lock();
        let mut stats = Stats {
            sessions: registry.entries.len(),
            workers: self.0.pool.workers(),
            ..Stats::default()
        };
        for entry in registry.entries.values() {
            if entry.activity.is_some() {
                stats.active += 1;
            } else if matches!(&entry.resource,Resource::Ready(binding) if binding.alive()) {
                stats.idle += 1;
            }
        }
        stats
    }

    /// Get or create a lazy session by application key. A key cannot silently
    /// switch workspaces. The directory must already exist.
    pub fn session(&self, key: impl Into<String>, cwd: impl AsRef<Path>) -> Result<Session> {
        self.lookup(key.into(), cwd.as_ref(), None)
    }

    /// Bind a previously persisted reference to an application key. No worker
    /// starts until the first prompt. Treat references as trusted server data.
    pub fn restore(
        &self,
        key: impl Into<String>,
        cwd: impl AsRef<Path>,
        saved: &SessionRef,
    ) -> Result<Session> {
        self.lookup(key.into(), cwd.as_ref(), Some(saved))
    }

    fn lookup(&self, id: String, cwd: &Path, saved: Option<&SessionRef>) -> Result<Session> {
        if id.trim().is_empty() || id.len() > 1024 {
            return Err(invalid("invalid application session ID"));
        }
        let cwd = cwd
            .canonicalize()
            .map_err(|_| invalid("cannot resolve workspace"))?;
        if !cwd.is_dir() || cwd.to_str().is_none() {
            return Err(invalid("expected a UTF-8 directory"));
        }
        let config = &self.0.config;
        if let Some(saved) = saved
            && (saved.agent != config.name
                || saved.protocol != config.protocol
                || saved.scope != config.scope
                || saved.cwd != cwd
                || saved.id.trim().is_empty()
                || saved.id.len() > 4096)
        {
            return Err(invalid(
                "invalid session reference or mismatched workspace, agent or account",
            ));
        }
        let mut registry = self.0.lock();
        if registry.closed {
            return Err(Error::Closed);
        }
        if let Some(entry) = registry.entries.get(&id) {
            if entry.closing {
                return Err(Error::Closed);
            }
            if entry.key.cwd != cwd
                || saved.is_some_and(|r| entry.native.reference(config, &cwd).as_ref() != Some(r))
            {
                return Err(invalid("conflicting session key"));
            }
            return Ok(Session {
                client: self.clone(),
                key: entry.key.clone(),
            });
        }
        if registry.entries.len() >= config.limits.sessions {
            return Err(Error::Limit("sessions"));
        }
        if let Some(saved) = saved
            && registry.owns_native(&saved.id, &id)
        {
            return Err(Error::Busy);
        }
        let key = Arc::new(Key {
            id,
            cwd,
            closed: watch::channel(None).0,
        });
        registry.entries.insert(
            key.id.clone(),
            Entry {
                key: key.clone(),
                closing: false,
                activity: None,
                resource: Resource::Empty,
                touched: None,
                expiry: None,
                native: Native {
                    id: saved.map(|r| r.id.clone()),
                    durable: saved.is_some(),
                    ..Native::default()
                },
            },
        );
        Ok(Session {
            client: self.clone(),
            key,
        })
    }

    /// Start a fresh native session immediately. Close it when done.
    pub async fn start(&self, cwd: impl AsRef<Path>) -> Result<Session> {
        self.session(uid()?, cwd)?.prepare().await
    }

    /// Eagerly restore a trusted reference, using its stored workspace.
    pub async fn resume(&self, saved: &SessionRef) -> Result<Session> {
        self.restore(uid()?, &saved.cwd, saved)?.prepare().await
    }
}

impl Registry {
    fn owns_native(&self, id: &str, except: &str) -> bool {
        self.entries
            .iter()
            .any(|(key, e)| key != except && e.native.id.as_deref() == Some(id))
    }

    fn entry(&mut self, key: &Arc<Key>) -> Result<&mut Entry> {
        self.entries
            .get_mut(&key.id)
            .filter(|e| Arc::ptr_eq(&e.key, key))
            .ok_or(Error::Closed)
    }
}

impl Session {
    /// The application's key, independent of the native transcript ID.
    pub fn id(&self) -> &str {
        &self.key.id
    }
    pub fn cwd(&self) -> &Path {
        &self.key.cwd
    }

    /// Save this after a successful turn. None means there is no confirmed
    /// resumable transcript, for example with an ACP agent without load/resume.
    pub fn reference(&self) -> Option<SessionRef> {
        let mut registry = self.client.0.lock();
        let entry = &registry.entry(&self.key).ok()?.native;
        entry.reference(&self.client.0.config, self.cwd())
    }

    /// Current ACP model and choices while the session is loaded and idle.
    pub fn models(&self) -> Option<crate::SessionModels> {
        let mut registry = self.client.0.lock();
        let entry = registry.entry(&self.key).ok()?;
        match &entry.resource {
            Resource::Ready(binding) if !entry.closing && binding.alive() => binding.models.clone(),
            _ => None,
        }
    }

    /// Subscribe to future events of an active turn. Its result includes the
    /// entire reply even if this subscriber joined after the first delta.
    pub fn active_turn(&self) -> Option<Turn> {
        let mut registry = self.client.0.lock();
        let active = registry.entry(&self.key).ok()?.activity.as_ref()?;
        (!active.preparing).then(|| active.live.subscribe())
    }

    /// Reserve the session synchronously, then start work on the current Tokio
    /// runtime. A second prompt on the same busy session returns [Error::Busy].
    pub fn prompt(&self, prompt: impl Into<Prompt>) -> Result<Turn> {
        let prompt = prompt.into();
        if prompt.text.trim().is_empty() {
            return Err(invalid("empty prompt"));
        }
        if prompt.text.len() >= self.client.0.config.limits.frame_bytes {
            return Err(Error::Limit("prompt"));
        }
        self.begin(operation::Job::Prompt(prompt))
    }
}

/// Convenience registry for applications that use more than one agent.
/// Construct one per trust boundary and reuse it across requests.
#[derive(Clone)]
pub struct SessionManager {
    clients: Arc<HashMap<String, Client>>,
}

#[derive(Default)]
pub struct ManagerBuilder(Vec<(String, Agent)>);

impl ManagerBuilder {
    pub fn register(mut self, name: impl Into<String>, agent: Agent) -> Self {
        self.0.push((name.into(), agent));
        self
    }

    pub fn build(self) -> Result<SessionManager> {
        let mut clients = HashMap::new();
        for (name, mut agent) in self.0 {
            agent.name = name.clone();
            if clients.insert(name, Client::new(agent)?).is_some() {
                return Err(invalid("duplicate agent"));
            }
        }
        if clients.is_empty() {
            return Err(invalid("register at least one agent"));
        }
        Ok(SessionManager {
            clients: Arc::new(clients),
        })
    }
}

impl SessionManager {
    pub fn builder() -> ManagerBuilder {
        ManagerBuilder::default()
    }

    pub fn client(&self, name: &str) -> Result<&Client> {
        self.clients
            .get(name)
            .ok_or_else(|| invalid("unregistered agent"))
    }

    pub fn session(
        &self,
        agent: &str,
        key: impl Into<String>,
        cwd: impl AsRef<Path>,
    ) -> Result<Session> {
        self.client(agent)?.session(key, cwd)
    }

    pub fn restore(
        &self,
        agent: &str,
        key: impl Into<String>,
        cwd: impl AsRef<Path>,
        saved: &SessionRef,
    ) -> Result<Session> {
        self.client(agent)?.restore(key, cwd, saved)
    }
}
