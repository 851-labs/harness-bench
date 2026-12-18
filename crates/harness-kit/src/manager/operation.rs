use std::{mem, path::Path, sync::Arc};

use tokio::{
    sync::watch,
    time::{Instant, timeout_at},
};

use super::{
    Activity, Binding, Core, Error, Key, Live, Prompt, Resource, Result, Session, Turn,
    lifecycle::wait, runtime,
};
use crate::{Outcome, Protocol, Status, error::invalid, turn::Running};

pub(super) enum Job {
    Prepare,
    Select(String),
    Prompt(Prompt),
}

/// If an eager start is abandoned, do not leave a hidden application key behind.
struct Starting(Option<Session>);

impl Drop for Starting {
    fn drop(&mut self) {
        if let Some(session) = &self.0
            && runtime().is_ok()
        {
            session.begin_close();
        }
    }
}

impl Session {
    pub(super) async fn prepare(self) -> Result<Session> {
        runtime()?;
        let turn = self.begin(Job::Prepare)?;
        let mut guard = Starting(Some(self));
        if turn.result().await?.status == Status::Cancelled {
            return Err(Error::Closed);
        }
        Ok(guard.0.take().expect("startup guard"))
    }

    /// Select an advertised ACP model between turns, opening the session if
    /// needed. Selection survives eviction for the lifetime of this application
    /// key. The host can set the default on Agent when restoring after restart.
    pub async fn select_model(&self, model: impl Into<String>) -> Result<()> {
        if self.client.0.config.protocol != Protocol::Acp {
            return Err(Error::Unsupported("ACP model selection"));
        }
        let model = model.into();
        if model.trim().is_empty() || model.len() > 4096 {
            return Err(invalid("invalid model ID"));
        }
        let turn = self.begin(Job::Select(model))?;
        match turn.result().await?.status {
            Status::Completed => Ok(()),
            Status::Cancelled => Err(Error::Closed),
        }
    }

    pub(super) fn begin(&self, job: Job) -> Result<Turn> {
        let handle = runtime()?;
        let core = &self.client.0;
        let mut registry = core.lock();
        if registry.closed {
            return Err(Error::Closed);
        }
        let entry = registry.entry(&self.key)?;
        if entry.closing {
            return Err(Error::Closed);
        }
        if entry.activity.is_some() {
            return Err(Error::Busy);
        }
        let (live, turn, running) = Live::new(core.config.protocol, &core.config.limits)?;
        entry.untouch();
        entry.activity = Some(Activity {
            live,
            preparing: !matches!(job, Job::Prompt(_)),
        });
        let prior = mem::take(&mut entry.resource);
        drop(registry);
        let mut op = Operation {
            session: self.clone(),
            running: Some(running),
        };
        handle.spawn(async move {
            let (binding, status) = execute(
                &op.session,
                prior,
                op.running.as_mut().expect("live operation"),
                job,
            )
            .await;
            op.finish(binding, status);
        });
        Ok(turn)
    }
}

struct Operation {
    session: Session,
    running: Option<Running>,
}

impl Operation {
    fn finish(&mut self, binding: Option<Binding>, status: Result<Status>) {
        let Some(mut run) = self.running.take() else {
            return;
        };
        let core = &self.session.client.0;
        let key = &self.session.key;
        let mut registry = core.lock();
        let Ok(entry) = registry.entry(key) else {
            run.finish(Err(Error::Closed));
            return;
        };
        if let Some(binding) = binding {
            entry.resource = Resource::Ready(binding);
        }
        entry.native.submitted |= run.submitted;
        let preparing = entry.activity.take().is_some_and(|a| a.preparing);
        if !preparing && status == Ok(Status::Completed) && !entry.native.ephemeral {
            entry.native.durable = true;
        }
        let result = status.map(|status| Outcome {
            status,
            text: mem::take(&mut run.text),
            usage: run.usage,
            reference: entry.native.reference(&core.config, &key.cwd),
        });
        registry.idle(core, key);
        drop(registry);
        run.finish(result);
    }
}

impl Drop for Operation {
    fn drop(&mut self) {
        // Also unblock close and result waiters on an unexpected task abort.
        if self.running.is_some() {
            self.finish(None, Err(Error::Closed))
        }
    }
}

async fn execute(
    session: &Session,
    prior: Resource,
    run: &mut Running,
    job: Job,
) -> (Option<Binding>, Result<Status>) {
    let core = &session.client.0;
    let key = &session.key;
    let mut binding = match prior.take().await {
        Ok(prior) => prior,
        Err(e) => return (None, Err(e)),
    };
    if binding.as_ref().is_some_and(|b| !b.alive())
        && let Some(stale) = binding.take()
    {
        let _ = stale.close(false).await;
    }
    if *run.cancelled.borrow() {
        return (binding, Ok(Status::Cancelled));
    }
    let opening = binding.is_none();
    let mut binding = if let Some(binding) = binding {
        binding
    } else {
        match acquire(core, key, &mut run.cancelled).await {
            Ok(Some(binding)) => binding,
            Ok(None) => return (None, Ok(Status::Cancelled)),
            Err(e) => return (None, Err(e)),
        }
    };
    if core.config.protocol == Protocol::Acp && (opening || matches!(job, Job::Select(_))) {
        match configure_model(session, &job, &mut binding, &mut run.cancelled).await {
            Ok(Status::Completed) => {}
            // No RPC was sent for an unavailable choice. Keep the existing chat.
            Err(e @ Error::Unsupported(_)) if !opening => return (Some(binding), Err(e)),
            other => {
                // A cancelled or unconfirmed selection must not leave a warm
                // worker that could accept a prompt with the wrong model.
                let _ = binding.close(false).await;
                return (None, other);
            }
        }
    }
    if *run.cancelled.borrow() {
        return (Some(binding), Ok(Status::Cancelled));
    }
    let Job::Prompt(prompt) = job else {
        return (Some(binding), Ok(Status::Completed));
    };
    {
        let mut registry = core.lock();
        let Ok(entry) = registry.entry(key) else {
            return (Some(binding), Err(Error::Closed));
        };
        if entry.closing || *run.cancelled.borrow() {
            return (Some(binding), Ok(Status::Cancelled));
        }
    }
    let worker = binding.worker();
    let status = worker.run(&binding.route, run, prompt).await;
    if let Err(e) = &status
        && !matches!(e, Error::Agent(_))
    {
        // A rejected frame never reached the pipe. In particular, don't
        // throw away an ephemeral ACP conversation on a local input error.
        if !run.submitted && matches!(e, Error::Limit(_)) && binding.alive() {
            return (Some(binding), status);
        }
        // A native close notification is a boundary for just this thread.
        // Otherwise an ambiguous turn can still emit messages on the worker.
        if run.submitted && !run.drained && !binding.route.closed() {
            worker.wire.abort(e.clone());
        }
        let _ = binding.close(false).await;
        return (None, status);
    }
    if let Some(models) = run.models.take() {
        binding.models = Some(models);
    }
    (Some(binding), status)
}

// Serialized with prompts. On a new binding, apply the last confirmed
// selection in preference to the agent's default before submitting text.
async fn configure_model(
    session: &Session,
    job: &Job,
    binding: &mut Binding,
    cancelled: &mut watch::Receiver<bool>,
) -> Result<Status> {
    if *cancelled.borrow() {
        return Ok(Status::Cancelled);
    }
    let core = &session.client.0;
    let model = match job {
        Job::Select(model) => Some(model.clone()),
        _ => core
            .lock()
            .entry(&session.key)?
            .native
            .selected_model
            .clone()
            .or_else(|| core.config.model.clone()),
    };
    if let Some(model) = model {
        tokio::select! {
            biased;
            _ = cancelled.changed() => return Ok(Status::Cancelled),
            result = binding.select_model(&model) => result?,
        }
        if matches!(job, Job::Select(_)) {
            core.lock().entry(&session.key)?.native.selected_model = Some(model);
        }
    }
    Ok(Status::Completed)
}

async fn acquire(
    core: &Arc<Core>,
    key: &Arc<Key>,
    cancelled: &mut watch::Receiver<bool>,
) -> Result<Option<Binding>> {
    let existing = {
        let mut registry = core.lock();
        let entry = registry.entry(key)?;
        if entry.closing {
            return Err(Error::Closed);
        }
        if entry.native.submitted && !entry.native.durable {
            return Err(Error::ResumeFailed(
                "no confirmed resumable transcript".into(),
            ));
        }
        if entry.native.durable {
            entry.native.id.clone()
        } else {
            None
        }
    };
    let Some(binding) = open(core, &key.id, &key.cwd, existing.as_deref(), cancelled)
        .await
        .map_err(|e| match e {
            Error::Agent(message) if existing.is_some() => Error::ResumeFailed(message),
            other => other,
        })?
    else {
        return Ok(None);
    };
    let id = &binding.route.id;
    if id.len() > 4096 {
        return Err(Error::Limit("session ID"));
    }
    let mut registry = core.lock();
    if registry.owns_native(id, &key.id) {
        return Err(Error::Busy);
    }
    let entry = registry.entry(key)?;
    entry.native.id = Some(id.clone());
    entry.native.ephemeral = !binding.worker().resumable();
    Ok(Some(binding))
}

async fn open(
    core: &Core,
    id: &str,
    cwd: &Path,
    existing: Option<&str>,
    cancelled: &mut watch::Receiver<bool>,
) -> Result<Option<Binding>> {
    let deadline = Instant::now() + core.config.limits.startup;
    loop {
        match core.pool.reserve(id, cwd) {
            Ok(lease) => return lease.bind(cwd, existing, cancelled, deadline).await,
            Err(e @ Error::Limit("workers")) => {
                let ticket = core.lock().make_room().ok_or(e)?;
                tokio::select! {
                    _ = cancelled.changed() => return Ok(None),
                    result = timeout_at(deadline, wait(ticket)) => {
                        result.map_err(|_| Error::Timeout("waiting for a worker"))??;
                    }
                }
            }
            Err(e) => return Err(e),
        }
    }
}
