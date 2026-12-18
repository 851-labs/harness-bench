use std::{mem, sync::Arc};
use tokio::{sync::watch, time::sleep};

use super::{
    Binding, Client, Core, Entry, Error, Key, Registry, Result, Session, SessionManager, runtime,
};

type Ticket = watch::Receiver<Option<Result<()>>>;

#[derive(Default)]
pub(super) enum Resource {
    #[default]
    Empty,
    Ready(Binding),
    Releasing(Ticket),
}

pub(super) async fn wait(mut ticket: Ticket) -> Result<()> {
    let result = ticket
        .wait_for(Option::is_some)
        .await
        .map_err(|_| Error::Closed)?;
    result.clone().ok_or(Error::Closed)?
}

impl Resource {
    pub async fn take(self) -> Result<Option<Binding>> {
        match self {
            Self::Empty => Ok(None),
            Self::Ready(binding) => Ok(Some(binding)),
            Self::Releasing(ticket) => {
                wait(ticket).await?;
                Ok(None)
            }
        }
    }
}

impl Entry {
    pub fn untouch(&mut self) {
        self.touched = None;
        if let Some(timer) = self.expiry.take() {
            timer.abort()
        }
    }

    /// The release owns the lease independently of the caller. A new prompt
    /// sees the ticket and waits for shutdown before resuming the same ID.
    fn retire(&mut self, shutdown: bool) -> Option<Ticket> {
        self.untouch();
        match mem::take(&mut self.resource) {
            Resource::Ready(binding) => {
                let (done, ticket) = watch::channel(None);
                tokio::spawn(async move {
                    done.send_replace(Some(binding.close(shutdown).await));
                });
                self.resource = Resource::Releasing(ticket.clone());
                Some(ticket)
            }
            Resource::Releasing(ticket) => {
                self.resource = Resource::Releasing(ticket.clone());
                Some(ticket)
            }
            Resource::Empty => None,
        }
    }
}

impl Registry {
    fn oldest(&mut self) -> Option<&mut Entry> {
        self.entries
            .values_mut()
            .filter(|e| e.touched.is_some() && !e.closing)
            .min_by_key(|e| e.touched)
    }

    pub fn make_room(&mut self) -> Option<Ticket> {
        if let Some(oldest) = self.oldest() {
            return oldest.retire(false);
        }
        self.entries
            .values()
            .find_map(|entry| match &entry.resource {
                Resource::Releasing(ticket) if ticket.borrow().is_none() => Some(ticket.clone()),
                _ => None,
            })
    }

    /// Linearize admission, LRU order and starting eviction in one lock. No
    /// prompt can borrow the binding once release has started.
    pub fn idle(&mut self, core: &Arc<Core>, key: &Arc<Key>) {
        let order = self.sequence;
        self.sequence += 1;
        let policy = &core.config.policy;
        let Ok(entry) = self.entry(key) else { return };
        if entry.closing || !matches!(entry.resource, Resource::Ready(_)) {
            return;
        }
        entry.touched = Some(order);
        if policy.max_idle == 0 || policy.idle_timeout.is_some_and(|d| d.is_zero()) {
            entry.retire(false);
            return;
        }
        if let Some(limit) = policy.idle_timeout {
            let weak = Arc::downgrade(core);
            let id = key.id.clone();
            entry.expiry = Some(
                tokio::spawn(async move {
                    sleep(limit).await;
                    if let Some(core) = weak.upgrade() {
                        let mut registry = core.lock();
                        if let Some(entry) = registry.entries.get_mut(&id)
                            && entry.touched == Some(order)
                        {
                            entry.expiry = None;
                            entry.retire(false);
                        }
                    }
                })
                .abort_handle(),
            );
        }
        if self
            .entries
            .values()
            .filter(|e| e.touched.is_some())
            .count()
            > policy.max_idle
            && let Some(oldest) = self.oldest()
        {
            oldest.retire(false);
        }
    }
}

impl Session {
    /// Evict native resources without forgetting a saved transcript. An
    /// application handle can still be used after a successful release.
    pub async fn release(&self) -> Result<()> {
        runtime()?;
        let ticket = {
            let mut registry = self.client.0.lock();
            let entry = registry.entry(&self.key)?;
            if entry.closing {
                return Err(Error::Closed);
            }
            if entry.activity.is_some() {
                return Err(Error::Busy);
            }
            entry.retire(false)
        };
        if let Some(ticket) = ticket {
            wait(ticket).await?
        }
        Ok(())
    }

    /// Cancel active work and retire this exact handle and its clones.
    pub async fn close(&self) -> Result<()> {
        runtime()?;
        wait(self.begin_close()).await
    }

    pub(super) fn begin_close(&self) -> Ticket {
        let ticket = self.key.closed.subscribe();
        let current = {
            let mut registry = self.client.0.lock();
            let Ok(entry) = registry.entry(&self.key) else {
                return ticket;
            };
            if entry.closing {
                return ticket;
            }
            entry.closing = true;
            entry.untouch();
            entry.activity.as_ref().map(|a| {
                a.live.cancel();
                a.live.subscribe().control()
            })
        };
        let session = self.clone();
        tokio::spawn(async move {
            if let Some(current) = current {
                let _ = current.result().await;
            }
            let core = &session.client.0;
            let retire = {
                let mut registry = core.lock();
                let shutdown = registry.closed;
                registry
                    .entry(&session.key)
                    .ok()
                    .and_then(|entry| entry.retire(shutdown))
            };
            let result = if let Some(ticket) = retire {
                wait(ticket).await
            } else {
                Ok(())
            };
            let mut registry = core.lock();
            if registry.entry(&session.key).is_ok() {
                registry.entries.remove(session.id());
            }
            session.key.closed.send_replace(Some(result));
        });
        ticket
    }
}

impl Client {
    fn shutdown(&self) -> Vec<Ticket> {
        let sessions = {
            let mut registry = self.0.lock();
            registry.closed = true;
            registry
                .entries
                .values()
                .map(|e| Session {
                    client: self.clone(),
                    key: e.key.clone(),
                })
                .collect::<Vec<_>>()
        };
        sessions.iter().map(Session::begin_close).collect()
    }

    async fn drain(&self, tickets: Vec<Ticket>) -> Result<()> {
        let mut result = Ok(());
        for ticket in tickets {
            result = result.and(wait(ticket).await)
        }
        self.0.pool.drain().await;
        result
    }

    /// Stop admission, cancel all turns and wait for child cleanup. Idempotent.
    pub async fn close(&self) -> Result<()> {
        runtime()?;
        self.drain(self.shutdown()).await
    }
}

impl SessionManager {
    /// Initiate shutdown on every registration before waiting for any of them.
    pub async fn close(&self) -> Result<()> {
        runtime()?;
        let pending = self
            .clients
            .values()
            .map(|c| (c, c.shutdown()))
            .collect::<Vec<_>>();
        let mut result = Ok(());
        for (client, tickets) in pending {
            result = result.and(client.drain(tickets).await)
        }
        result
    }
}
