//! One driver per turn. The reader and writer keep pumping while a host is
//! considering a tool request or a second session is still starting.
use std::collections::VecDeque;

use serde_json::{Value, json};
use tokio::{
    sync::oneshot,
    time::{Instant, sleep_until, timeout},
};

use super::{
    Worker, acp, claude, codex,
    requests::{self, Requests},
};
use crate::{
    Error, Prompt, Protocol, Result, Status,
    error::{identifier, protocol},
    events::Handler,
    transport::{Frame, Inbox, Pending, Route, result},
    turn::{Running, Steer},
};

struct Steering {
    rpc: Pending,
    reply: oneshot::Sender<Result<()>>,
}

#[derive(Default)]
struct Exchange {
    main: Option<Pending>,
    // Only Codex assigns a native turn ID. It can arrive *after* the first events.
    native: Option<String>,
    early: VecDeque<Frame>,
    steering: Option<Steering>,
    interrupt: Option<Pending>,
    interrupted: bool,
    requests: Requests,
    acp: acp::State,
    claude: claude::State,
    codex: codex::State,
}

impl Worker {
    pub async fn run(&self, route: &Route, run: &mut Running, prompt: Prompt) -> Result<Status> {
        let mut inbox = route.listen()?;
        if *run.cancelled.borrow() {
            return Ok(Status::Cancelled);
        }
        let mut exchange = Exchange::default();
        let session = &route.id;
        let proto = self.protocol();
        exchange.main = match proto {
            Protocol::Codex => Some(self.wire.stream(
                "turn/start",
                json!({
                    "threadId":session,"input":[{"type":"text","text":prompt.text}],
                }),
                &inbox,
            )?),
            Protocol::Acp => Some(self.wire.stream(
                "session/prompt",
                json!({
                    "sessionId":session,"prompt":[{"type":"text","text":prompt.text}],
                }),
                &inbox,
            )?),
            Protocol::ClaudeCode => {
                self.wire.send(
                    &json!({"type":"user","session_id":session,"parent_tool_use_id":null,
                    "message":{"role":"user","content":prompt.text}}),
                )?;
                None
            }
        };
        run.submitted = true;
        let result = self
            .drive(
                &mut exchange,
                session,
                run,
                prompt.handler.as_ref(),
                &mut inbox,
            )
            .await;
        if matches!(
            result,
            Err(Error::Timeout("turn") | Error::Limit("turn output"))
        ) {
            // Preserve unrelated sessions if the agent acknowledges the boundary.
            run.drained = matches!(
                timeout(
                    self.config.limits.cancel,
                    exchange.drain(self, session, &mut inbox)
                )
                .await,
                Ok(Ok(()))
            );
        }
        result
    }

    async fn drive(
        &self,
        exchange: &mut Exchange,
        session: &str,
        run: &mut Running,
        handler: Option<&Handler>,
        inbox: &mut Inbox,
    ) -> Result<Status> {
        let proto = self.protocol();
        let limits = &self.config.limits;
        let now = Instant::now();
        let deadline = now + limits.turn;
        let start_by = now + limits.startup;
        let mut cancel_by = None;
        loop {
            let starting = proto == Protocol::Codex && exchange.native.is_none();
            if *run.cancelled.borrow() && cancel_by.is_none() {
                cancel_by = Some(Instant::now() + limits.cancel);
                exchange.requests.deny_all(self)?;
            }
            if cancel_by.is_some() && !starting && !exchange.interrupted {
                exchange.cancel(self, session, inbox)?;
            }
            let (until, stage) = match cancel_by {
                Some(limit) if limit < deadline => (limit, "cancellation"),
                _ if starting && start_by < deadline => (start_by, "turn/start"),
                _ => (deadline, "turn"),
            };
            if Instant::now() >= until {
                return Err(Error::Timeout(stage));
            }
            let frame = if !starting && let Some(frame) = exchange.early.pop_front() {
                frame
            } else {
                tokio::select! {
                    biased;
                    _ = sleep_until(until) => return Err(Error::Timeout(stage)),
                    _ = run.cancelled.changed(), if cancel_by.is_none() => continue,
                    // Give queued withdrawals and terminal messages priority
                    // over callbacks that have just returned an approval.
                    frame = inbox.recv() => frame?,
                    done = exchange.requests.next(self), if exchange.requests.active() => {
                        done?;
                        continue;
                    }
                    Some(steer) = run.steer.recv(), if proto == Protocol::Codex && !starting &&
                        cancel_by.is_none() && exchange.steering.is_none() => {
                        exchange.steer(self, session, steer, inbox)?;
                        continue;
                    }
                }
            };
            if starting && frame.value["method"] == "thread/closed" {
                return Err(Error::Transport(
                    "Codex closed the thread during startup".into(),
                ));
            }
            if frame.reply.is_none() && starting {
                if exchange.early.len() >= 256 {
                    return Err(Error::Limit("unbound Codex events"));
                }
                exchange.early.push_back(frame);
                continue;
            }
            let handler = handler.filter(|_| cancel_by.is_none());
            let terminal = if let Some(id) = frame.reply {
                exchange.reply(proto, run, id, frame.value)?
            } else {
                exchange.message(self, run, session, &frame.value, handler)?
            };
            if let Some(status) = terminal {
                exchange.requests.deny_all(self)?;
                return Ok(status);
            }
        }
    }
}

impl Exchange {
    fn steer(&mut self, worker: &Worker, session: &str, steer: Steer, inbox: &Inbox) -> Result<()> {
        let rpc = worker.wire.stream(
            "turn/steer",
            json!({
                "threadId": session,
                "expectedTurnId": self.native,
                "input": [{"type": "text", "text": steer.text}]
            }),
            inbox,
        );
        match rpc {
            Ok(rpc) => {
                self.steering = Some(Steering {
                    rpc,
                    reply: steer.reply,
                })
            }
            Err(err) => {
                let _ = steer.reply.send(Err(err.clone()));
                if !matches!(err, Error::Limit(_)) {
                    return Err(err);
                }
            }
        }
        Ok(())
    }

    fn cancel(&mut self, worker: &Worker, session: &str, inbox: &Inbox) -> Result<()> {
        self.interrupted = true;
        self.interrupt = match worker.protocol() {
            Protocol::Codex => Some(worker.wire.stream(
                "turn/interrupt",
                json!({"threadId":session,"turnId":self.native}),
                inbox,
            )?),
            Protocol::Acp => {
                worker.wire.send(&json!({
                    "jsonrpc": "2.0", "method": "session/cancel", "params": {"sessionId": session}
                }))?;
                None
            }
            Protocol::ClaudeCode => Some(worker.wire.stream(
                "interrupt",
                json!({"subtype":"interrupt"}),
                inbox,
            )?),
        };
        Ok(())
    }

    // On a local budget failure, discard output and deny further requests
    // until the interrupted turn settles. An interrupt RPC alone is not proof.
    async fn drain(&mut self, worker: &Worker, session: &str, inbox: &mut Inbox) -> Result<()> {
        let proto = worker.protocol();
        if proto == Protocol::Codex && self.native.is_none() {
            return Err(Error::Closed);
        }
        if proto == Protocol::Acp && self.main.is_none() {
            return Ok(());
        }
        self.requests.deny_all(worker)?;
        if !self.interrupted {
            self.cancel(worker, session, inbox)?;
        }
        loop {
            let frame = if let Some(early) = self.early.pop_front() {
                early
            } else {
                inbox.recv().await?
            };
            let v = &frame.value;
            let done = match proto {
                Protocol::Codex => {
                    v["method"] == "turn/completed"
                        && v["params"]["turn"]["id"].as_str() == self.native.as_deref()
                }
                Protocol::Acp => self
                    .main
                    .as_ref()
                    .is_some_and(|p| frame.reply == Some(p.id)),
                Protocol::ClaudeCode => v["type"] == "result" && v["session_id"] == session,
            };
            if done {
                return Ok(());
            }
            if let Some(reply) = requests::reject(proto, v) {
                worker.wire.send(&reply)?;
            }
        }
    }

    fn reply(
        &mut self,
        proto: Protocol,
        run: &mut Running,
        id: u64,
        v: Value,
    ) -> Result<Option<Status>> {
        if self.main.as_ref().is_some_and(|rpc| rpc.id == id) {
            self.main = None;
            let body = result(proto, v)?;
            if proto == Protocol::Acp {
                return acp::done(run, &body).map(Some);
            }
            self.native = Some(identifier(&body["turn"]["id"], "turn ID")?.into());
        } else if self.interrupt.as_ref().is_some_and(|rpc| rpc.id == id) {
            self.interrupt = None;
            // An unsuccessful interrupt can race a successful result. Neither
            // a successful nor a failed control reply ends the turn.
            match result(proto, v) {
                Ok(_) | Err(Error::Agent(_)) => {}
                Err(e) => return Err(e),
            }
        } else if let Some(steer) = self.steering.take().filter(|s| s.rpc.id == id) {
            let outcome = result(proto, v).and_then(|body| {
                if body["turnId"].as_str() != self.native.as_deref() {
                    return Err(protocol("wrong steering target"));
                }
                Ok(())
            });
            let _ = steer.reply.send(outcome.clone());
            if let Err(e @ Error::Protocol(_)) = outcome {
                return Err(e);
            }
        } else {
            return Err(protocol("unexpected turn response"));
        }
        Ok(None)
    }

    fn message(
        &mut self,
        worker: &Worker,
        run: &mut Running,
        session: &str,
        v: &Value,
        handler: Option<&Handler>,
    ) -> Result<Option<Status>> {
        let proto = worker.protocol();
        let p = &v["params"];
        let method = v["method"].as_str().unwrap_or_default();
        match proto {
            Protocol::Codex => {
                match method {
                    "thread/closed" => {
                        return Err(Error::Transport("Codex closed the thread".into()));
                    }
                    "serverRequest/resolved" => {
                        self.requests.withdraw(proto, &p["requestId"]);
                        return Ok(None);
                    }
                    _ => {}
                }
                let target = if method == "turn/completed" {
                    Some(identifier(&p["turn"]["id"], "completed turn ID")?)
                } else {
                    p["turnId"].as_str()
                };
                if target != self.native.as_deref() {
                    if let Some(reply) = requests::reject(proto, v) {
                        worker.wire.send(&reply)?
                    }
                    return Ok(None);
                }
            }
            Protocol::ClaudeCode => {
                if v["type"] == "control_cancel_request" {
                    self.requests.withdraw(proto, &v["request_id"]);
                    return Ok(None);
                }
                if (matches!(
                    v["type"].as_str(),
                    Some("user" | "assistant" | "result" | "stream_event")
                ) || v.get("session_id").is_some())
                    && v["session_id"] != session
                {
                    return Err(protocol("Claude Code switched sessions"));
                }
            }
            Protocol::Acp => {}
        }
        if self.requests.handle(worker, v, &run.id, session, handler)? {
            return Ok(None);
        }
        match proto {
            Protocol::Codex => self.codex.update(run, method, p),
            Protocol::ClaudeCode => self.claude.update(run, v),
            Protocol::Acp => {
                if method == "session/update" {
                    self.acp.update(run, &p["update"])?;
                }
                Ok(None)
            }
        }
    }
}
