//! Dedicated duplex pump per process. Streamed RPC replies share a FIFO with
//! notifications so the final reply cannot overtake the last text chunk.
mod process;
mod router;

use serde_json::{Value, json};
use std::{
    sync::{Arc, Mutex},
    time::Duration,
};
use tokio::{
    process::Command,
    sync::{OwnedSemaphorePermit, Semaphore, mpsc, oneshot, watch},
    time::timeout,
};

use crate::{Error, Limits, Protocol, Result, error::protocol};
use router::{Destination, Router};
pub(crate) use router::{Frame, Inbox, Pending, Route};

pub(crate) struct Wire {
    router: Arc<Router>,
    stop: watch::Sender<bool>,
    stopped: watch::Receiver<bool>,
    pub pid: u32,
}

impl Wire {
    pub fn spawn(
        cmd: &mut Command,
        proto: Protocol,
        limits: &Limits,
        permit: OwnedSemaphorePermit,
    ) -> Result<Self> {
        let (write, rx) = mpsc::channel(64);
        let (stop, closing) = watch::channel(false);
        let (finished, stopped) = watch::channel(false);
        let router = Arc::new(Router {
            proto,
            write,
            tables: Mutex::default(),
            max_frame: limits.frame_bytes,
            outbound: Arc::new(Semaphore::new(4 * limits.frame_bytes)),
            inbound: Arc::new(Semaphore::new(4 * limits.frame_bytes)),
        });
        let pid = process::launch(
            cmd,
            router.clone(),
            rx,
            closing,
            finished,
            limits.shutdown,
            permit,
        )?;
        Ok(Self {
            router,
            stop,
            stopped,
            pid,
        })
    }

    pub fn alive(&self) -> bool {
        self.router.failure().is_none()
    }

    pub fn send(&self, body: &Value) -> Result<()> {
        self.router.send(body)
    }

    pub fn route(&self, id: &str) -> Result<Route> {
        self.router.route(id)
    }

    fn request(&self, method: &str, params: Value, target: Destination) -> Result<Pending> {
        let pending = self.router.reserve(target)?;
        let id = pending.id;
        let value = match self.router.proto {
            Protocol::Codex => json!({"id":id,"method":method,"params":params}),
            Protocol::Acp => json!({"jsonrpc":"2.0","id":id,"method":method,"params":params}),
            Protocol::ClaudeCode => {
                json!({"type":"control_request","request_id":id.to_string(),"request":params})
            }
        };
        self.send(&value)?;
        Ok(pending)
    }

    pub fn stream(&self, method: &str, params: Value, inbox: &Inbox) -> Result<Pending> {
        self.request(method, params, Destination::Stream(inbox.sender()?))
    }

    pub async fn call(
        &self,
        method: &'static str,
        params: Value,
        limit: Duration,
    ) -> Result<Value> {
        let (reply, rx) = oneshot::channel();
        let _pending = self.request(method, params, Destination::Reply(reply))?;
        let frame = timeout(limit, rx)
            .await
            .map_err(|_| Error::Timeout(method))?
            .map_err(|_| self.router.failure().unwrap_or(Error::Closed))?;
        result(self.router.proto, frame.value)
    }

    pub fn abort(&self, error: Error) {
        self.router.fail(error);
        self.stop.send_replace(true);
    }

    pub async fn close(&self) {
        self.abort(Error::Closed);
        let mut rx = self.stopped.clone();
        let _ = rx.wait_for(|x| *x).await;
    }
}

impl Drop for Wire {
    fn drop(&mut self) {
        self.abort(Error::Closed)
    }
}

pub(crate) fn result(proto: Protocol, mut body: Value) -> Result<Value> {
    let message = |v: &Value| {
        v.as_str()
            .unwrap_or("unspecified agent error")
            .chars()
            .take(1024)
            .collect::<String>()
    };
    if proto == Protocol::ClaudeCode {
        let response = &mut body["response"];
        return match response["subtype"].as_str() {
            Some("success") => Ok(response
                .get_mut("response")
                .map_or(Value::Null, Value::take)),
            Some("error") => Err(Error::Agent(message(&response["error"]))),
            _ => Err(protocol("malformed Claude Code control response")),
        };
    }
    match (body.get("result"), body.get("error")) {
        (Some(_), None) => Ok(body["result"].take()),
        (None, Some(error)) => Err(Error::Agent(message(&error["message"]))),
        _ => Err(protocol("expected exactly one RPC result or error")),
    }
}
