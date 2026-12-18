use std::{mem, path::Path, sync::Arc};

use tokio::{
    sync::watch,
    time::{Instant, timeout_at},
};

use super::{
    Activity, Binding, Core, Error, Key, Live, Prompt, Resource, Result, Session, Turn,
    lifecycle::wait, runtime,
};
use crate::{Outcome, Status, turn::Running};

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
        let turn = self.begin(None)?;
        let mut guard = Starting(Some(self));
        if turn.result().await?.status == Status::Cancelled {
            return Err(Error::Closed);
        }
        Ok(guard.0.take().expect("startup guard"))
    }

    pub(super) fn begin(&self, prompt: Option<Prompt>) -> Result<Turn> {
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
            preparing: prompt.is_none(),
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
                prompt,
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
    prompt: Option<Prompt>,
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
    let binding = if let Some(binding) = binding {
        binding
    } else {
        match acquire(core, key, &mut run.cancelled).await {
            Ok(Some(binding)) => binding,
            Ok(None) => return (None, Ok(Status::Cancelled)),
            Err(e) => return (None, Err(e)),
        }
    };
    if *run.cancelled.borrow() {
        return (Some(binding), Ok(Status::Cancelled));
    }
    let Some(prompt) = prompt else {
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
        // Never reuse a worker that can still emit events for an unknown turn.
        if run.submitted && !run.drained {
            worker.wire.abort(e.clone());
        }
        let _ = binding.close(false).await;
        return (None, status);
    }
    (Some(binding), status)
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
                    _=cancelled.changed()=>return Ok(None),
                    result=timeout_at(deadline,wait(ticket))=>result.map_err(|_|Error::Timeout("waiting for a worker"))??,
                }
            }
            Err(e) => return Err(e),
        }
    }
}
