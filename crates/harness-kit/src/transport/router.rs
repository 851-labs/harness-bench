use std::{
    collections::HashMap,
    sync::{
        Arc, Mutex, MutexGuard,
        atomic::{AtomicBool, Ordering},
    },
};

use serde_json::Value;
use tokio::sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot};

use crate::{
    Error, Protocol, Result,
    error::{identifier, protocol},
    protocol::requests,
};

pub(crate) struct Frame {
    pub value: Value,
    pub reply: Option<u64>,
    _bytes: OwnedSemaphorePermit,
}

pub(super) struct Outgoing {
    pub bytes: Vec<u8>,
    pub _budget: OwnedSemaphorePermit,
}

pub(super) enum Destination {
    Reply(oneshot::Sender<Frame>),
    Stream(mpsc::Sender<Frame>),
}

#[derive(Default)]
pub(super) struct Tables {
    failure: Option<Error>,
    pending: HashMap<u64, Destination>,
    sessions: HashMap<String, Listener>,
    counter: u64,
}

struct Listener {
    closed: Arc<AtomicBool>,
    active: Option<mpsc::Sender<Frame>>,
}

pub(super) struct Router {
    pub proto: Protocol,
    pub max_frame: usize,
    pub tables: Mutex<Tables>,
    pub write: mpsc::Sender<Outgoing>,
    pub outbound: Arc<Semaphore>,
    pub inbound: Arc<Semaphore>,
}

/// Deregistration on drop makes abandoning an RPC cancellation-safe.
pub(crate) struct Pending {
    router: Arc<Router>,
    pub id: u64,
}

impl Drop for Pending {
    fn drop(&mut self) {
        self.router.lock().pending.remove(&self.id);
    }
}

pub(crate) struct Route {
    router: Arc<Router>,
    pub id: String,
    closed: Arc<AtomicBool>,
}

impl Drop for Route {
    fn drop(&mut self) {
        self.router.lock().sessions.remove(&self.id);
    }
}

impl Route {
    pub fn closed(&self) -> bool {
        self.closed.load(Ordering::Acquire)
    }

    pub fn listen(&self) -> Result<Inbox> {
        let mut state = self.router.lock();
        let listener = state.session(&self.id)?;
        if listener.active.is_some() {
            return Err(Error::Busy);
        }
        let (tx, rx) = mpsc::channel(512);
        listener.active = Some(tx);
        Ok(Inbox {
            router: self.router.clone(),
            id: self.id.clone(),
            rx,
        })
    }
}

pub(crate) struct Inbox {
    router: Arc<Router>,
    id: String,
    rx: mpsc::Receiver<Frame>,
}

impl Inbox {
    pub fn sender(&self) -> Result<mpsc::Sender<Frame>> {
        self.router
            .lock()
            .session(&self.id)?
            .active
            .clone()
            .ok_or(Error::Closed)
    }

    pub async fn recv(&mut self) -> Result<Frame> {
        self.rx
            .recv()
            .await
            .ok_or_else(|| self.router.failure().unwrap_or(Error::Closed))
    }
}

impl Drop for Inbox {
    fn drop(&mut self) {
        if let Some(listener) = self.router.lock().sessions.get_mut(&self.id) {
            listener.active = None;
        }
    }
}

impl Tables {
    fn check(&self) -> Result<()> {
        if let Some(err) = &self.failure {
            return Err(err.clone());
        }
        Ok(())
    }

    fn session(&mut self, id: &str) -> Result<&mut Listener> {
        self.check()?;
        self.sessions.get_mut(id).ok_or(Error::Closed)
    }
}

impl Router {
    fn lock(&self) -> MutexGuard<'_, Tables> {
        self.tables.lock().expect("router lock")
    }

    pub fn fail(&self, err: Error) {
        let mut t = self.lock();
        if t.failure.is_none() {
            t.failure = Some(err);
            t.pending.clear();
            t.sessions.clear();
        }
    }

    pub fn failure(&self) -> Option<Error> {
        self.lock().failure.clone()
    }

    pub fn route(self: &Arc<Self>, id: &str) -> Result<Route> {
        let mut t = self.lock();
        t.check()?;
        if t.sessions.contains_key(id) {
            return Err(Error::Busy);
        }
        let closed = Arc::new(AtomicBool::new(false));
        t.sessions.insert(
            id.to_owned(),
            Listener {
                closed: closed.clone(),
                active: None,
            },
        );
        Ok(Route {
            router: self.clone(),
            id: id.to_owned(),
            closed,
        })
    }

    pub fn reserve(self: &Arc<Self>, target: Destination) -> Result<Pending> {
        let mut t = self.lock();
        t.check()?;
        if t.pending.len() >= 1024 {
            return Err(Error::Limit("pending RPCs"));
        }
        t.counter += 1;
        let id = t.counter;
        t.pending.insert(id, target);
        Ok(Pending {
            router: self.clone(),
            id,
        })
    }

    pub fn send(&self, body: &Value) -> Result<()> {
        self.lock().check()?;
        let mut bytes = serde_json::to_vec(body)?;
        bytes.push(b'\n');
        if bytes.len() > self.max_frame {
            return Err(Error::Limit("outgoing frame"));
        }
        let budget = self
            .outbound
            .clone()
            .try_acquire_many_owned(bytes.len() as u32)
            .map_err(|_| Error::Limit("outgoing bytes"))?;
        self.write
            .try_send(Outgoing {
                bytes,
                _budget: budget,
            })
            .map_err(|e| match e {
                mpsc::error::TrySendError::Full(_) => Error::Limit("outgoing frames"),
                mpsc::error::TrySendError::Closed(_) => self.failure().unwrap_or(Error::Closed),
            })
    }

    fn reply_id(&self, v: &Value) -> Result<Option<u64>> {
        if !v.is_object() {
            return Err(protocol("expected a JSON object"));
        }
        if self.proto == Protocol::ClaudeCode {
            if v["type"] == "control_response" {
                return v["response"]["request_id"]
                    .as_str()
                    .and_then(|s| s.parse().ok())
                    .map(Some)
                    .ok_or_else(|| protocol("malformed Claude Code control ID"));
            }
            let kind = identifier(&v["type"], "Claude Code message type")?;
            if matches!(kind, "control_request" | "control_cancel_request") {
                identifier(&v["request_id"], "control request ID")?;
                if kind == "control_request" {
                    identifier(&v["request"]["subtype"], "control request type")?;
                }
            }
            return Ok(None);
        }
        if self.proto == Protocol::Acp && v["jsonrpc"] != "2.0" {
            return Err(protocol("invalid ACP version"));
        }
        if v.get("method").is_some() {
            identifier(&v["method"], "RPC method")?;
            if v.get("result").is_some() || v.get("error").is_some() {
                return Err(protocol("ambiguous RPC message"));
            }
            if let Some(id) = v.get("id")
                && !id.is_i64()
                && !id.is_u64()
            {
                identifier(id, "server request ID")?;
            }
            return Ok(None);
        }
        v["id"]
            .as_u64()
            .map(Some)
            .ok_or_else(|| protocol("invalid RPC response ID"))
    }

    pub fn deliver(&self, mut value: Value, size: usize) -> Result<()> {
        let reply = self.reply_id(&value)?;
        let destination = {
            let mut t = self.lock();
            if let Some(id) = reply {
                if id == 0 || id > t.counter {
                    return Err(protocol("unsolicited RPC response"));
                }
                // A late reply to a cancelled call has no owner.
                t.pending.remove(&id)
            } else {
                let session = match self.proto {
                    Protocol::Codex => value["params"]["threadId"].as_str(),
                    Protocol::Acp => value["params"]["sessionId"].as_str(),
                    // Control requests do not carry a session ID. The process is dedicated.
                    Protocol::ClaudeCode => t.sessions.keys().next().map(String::as_str),
                };
                let listener = session.and_then(|s| t.sessions.get(s));
                if let Some(listener) = listener
                    && value["method"] == "thread/closed"
                {
                    listener.closed.store(true, Ordering::Release);
                }
                listener
                    .and_then(|l| l.active.clone())
                    .map(Destination::Stream)
            }
        };
        let Some(dest) = destination else {
            // Never strand a permission request during load, between turns, or after cancellation.
            if reply.is_none()
                && let Some(response) = requests::reject(self.proto, &value)
            {
                self.send(&response)?;
            }
            return Ok(());
        };
        let bytes = self
            .inbound
            .clone()
            .try_acquire_many_owned(size as u32)
            .map_err(|_| Error::Limit("incoming bytes"))?;
        let frame = Frame {
            value: value.take(),
            reply,
            _bytes: bytes,
        };
        match dest {
            Destination::Reply(tx) => {
                let _ = tx.send(frame);
            }
            Destination::Stream(tx) => {
                if let Err(err) = tx.try_send(frame) {
                    match err {
                        mpsc::error::TrySendError::Full(_) => {
                            return Err(Error::Limit("incoming frames"));
                        }
                        mpsc::error::TrySendError::Closed(frame) => {
                            if let Some(response) = requests::reject(self.proto, &frame.value) {
                                self.send(&response)?
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
}
