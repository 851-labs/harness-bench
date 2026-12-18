//! Each lease reserves a logical worker slot *before* any await. A separate
//! semaphore is held by the process supervisor until reaping, including when
//! the future that launched it has already been dropped.
use std::{
    collections::HashMap,
    path::{Path, PathBuf},
    sync::{Arc, Mutex},
};

use tokio::{
    sync::{OnceCell, Semaphore, watch},
    time::{Instant, timeout_at},
};

use crate::{Agent, Error, Placement, Protocol, Result, protocol::Worker, transport::Route};

#[derive(Clone, Debug, Eq, PartialEq, Hash)]
enum Slot {
    Dedicated(String),
    Workspace(PathBuf),
    Number(usize),
}

struct Entry {
    owners: usize,
    cell: Arc<OnceCell<Worker>>,
}

pub(crate) struct Pool {
    config: Arc<Agent>,
    slots: Mutex<HashMap<Slot, Entry>>,
    processes: Arc<Semaphore>,
    // Some ACP agents migrate a shared database at first launch.
    bootstrapped: OnceCell<()>,
}

impl Pool {
    pub fn new(config: Arc<Agent>) -> Arc<Self> {
        Arc::new(Self {
            processes: Arc::new(Semaphore::new(config.limits.workers)),
            config,
            slots: Mutex::default(),
            bootstrapped: OnceCell::new(),
        })
    }

    pub async fn drain(&self) {
        let _permits = self
            .processes
            .acquire_many(self.config.limits.workers as u32)
            .await;
    }

    pub fn pids(&self) -> Vec<u32> {
        self.slots
            .lock()
            .expect("worker slots")
            .values()
            .filter_map(|s| s.cell.get())
            .filter(|w| w.wire.alive())
            .map(|w| w.wire.pid)
            .collect()
    }

    pub fn workers(&self) -> usize {
        self.config.limits.workers - self.processes.available_permits()
    }

    pub fn reserve(self: &Arc<Self>, key: &str, cwd: &Path) -> Result<Lease> {
        let mut slots = self.slots.lock().expect("worker slots");
        slots.retain(|_, e| e.cell.get().is_none_or(|w| w.wire.alive()));
        let slot = match self.config.policy.placement {
            Placement::PerSession => Slot::Dedicated(key.to_owned()),
            Placement::PerWorkspace => Slot::Workspace(cwd.into()),
            Placement::Shared => Slot::Number(0),
            Placement::Pool(count) => Slot::Number(
                (0..count)
                    .min_by_key(|n| slots.get(&Slot::Number(*n)).map_or(0, |entry| entry.owners))
                    .expect("validated pool size"),
            ),
        };
        if !slots.contains_key(&slot) && slots.len() >= self.config.limits.workers {
            return Err(Error::Limit("workers"));
        }
        let entry = slots.entry(slot.clone()).or_insert_with(|| Entry {
            owners: 0,
            cell: Arc::default(),
        });
        entry.owners += 1;
        Ok(Lease {
            pool: self.clone(),
            cell: entry.cell.clone(),
            slot,
            returned: false,
        })
    }

    async fn launch(&self, cwd: &Path, existing: Option<&str>) -> Result<Worker> {
        let permit = self
            .processes
            .clone()
            .acquire_owned()
            .await
            .map_err(|_| Error::Closed)?;
        Worker::launch(self.config.clone(), cwd, existing, permit).await
    }

    async fn start(&self, cwd: &Path, existing: Option<&str>) -> Result<Worker> {
        if self.config.protocol == Protocol::Acp && self.bootstrapped.get().is_none() {
            let mut first = None;
            self.bootstrapped
                .get_or_try_init(|| async {
                    first = Some(self.launch(cwd, existing).await?);
                    Ok::<_, Error>(())
                })
                .await?;
            if let Some(worker) = first {
                return Ok(worker);
            }
        }
        self.launch(cwd, existing).await
    }
}

pub(crate) struct Lease {
    pool: Arc<Pool>,
    slot: Slot,
    cell: Arc<OnceCell<Worker>>,
    returned: bool,
}

impl Lease {
    pub async fn bind(
        self,
        cwd: &Path,
        existing: Option<&str>,
        cancelled: &mut watch::Receiver<bool>,
        deadline: Instant,
    ) -> Result<Option<Binding>> {
        let start = self.cell.get_or_try_init(|| self.pool.start(cwd, existing));
        let worker = tokio::select! {
            biased;
            _ = cancelled.changed() => return Ok(None),
            result = timeout_at(deadline, start) => result.map_err(|_| Error::Timeout("startup"))??,
        };
        if *cancelled.borrow() {
            return Ok(None);
        }
        // Once a session/new or thread/start has been sent, dropping its reply
        // would strand a native session on a shared worker. Finish binding under
        // the shorter cancellation deadline. The caller will not send a prompt.
        let opened = {
            let mut opening = std::pin::pin!(worker.open(cwd, existing));
            tokio::select! {
                result = timeout_at(deadline, &mut opening) => result,
                _ = cancelled.changed() => {
                    let cancel_by = Instant::now() + self.pool.config.limits.cancel;
                    timeout_at(deadline.min(cancel_by), &mut opening).await
                }
            }
            .unwrap_or(Err(Error::Timeout("opening a session")))
        };
        let (route, models) = match opened {
            Ok(route) => route,
            Err(e) => {
                if matches!(e, Error::Timeout(_) | Error::Protocol(_)) {
                    worker.wire.abort(e.clone());
                }
                return Err(e);
            }
        };
        Ok(Some(Binding {
            lease: self,
            route,
            models,
        }))
    }

    // Never let a late release from an old, crashed generation remove its replacement.
    // With only_last=true retain a shared reservation during native unsubscribe.
    fn detach(&mut self, only_last: bool) -> bool {
        if self.returned {
            return false;
        }
        let mut slots = self.pool.slots.lock().expect("worker slots");
        if let Some(entry) = slots.get_mut(&self.slot)
            && Arc::ptr_eq(&entry.cell, &self.cell)
        {
            if entry.owners > 1 {
                if !only_last {
                    entry.owners -= 1;
                    self.returned = true;
                }
                return false;
            }
            slots.remove(&self.slot);
        }
        self.returned = true;
        true
    }
}

impl Drop for Lease {
    fn drop(&mut self) {
        self.detach(false);
    }
}

pub(crate) struct Binding {
    lease: Lease,
    pub route: Route,
    pub models: Option<crate::SessionModels>,
}

impl Binding {
    pub fn worker(&self) -> &Worker {
        self.lease.cell.get().expect("bound worker")
    }

    pub async fn select_model(&mut self, model: &str) -> Result<()> {
        let worker = self.lease.cell.get().expect("bound worker");
        self.models
            .as_mut()
            .ok_or(Error::Unsupported("ACP model selection"))?
            .select(worker, &self.route.id, model)
            .await
    }

    pub fn alive(&self) -> bool {
        self.worker().wire.alive() && !self.route.closed()
    }

    pub async fn close(mut self, shutdown: bool) -> Result<()> {
        let mut result = Ok(());
        if !self.lease.detach(true) {
            if !shutdown {
                result = self.worker().unload(&self.route).await;
            }
            if !self.lease.detach(false) {
                return result;
            }
        }
        self.worker().wire.close().await;
        result
    }
}
