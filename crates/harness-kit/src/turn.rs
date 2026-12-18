use std::sync::Arc;
use tokio::sync::{broadcast, mpsc, oneshot, watch};

use crate::{
    Error, Event, Limits, Outcome, Protocol, Result, Usage,
    error::{invalid, uid},
};

type Terminal = Result<Arc<Outcome>>;

/// A bounded, independent reader. Dropping the reader does not cancel the turn.
pub struct Turn {
    control: TurnControl,
    events: broadcast::Receiver<Arc<Event>>,
}

/// Safe to pass between tasks. Always targets this exact turn, never the next one.
#[derive(Clone)]
pub struct TurnControl {
    id: Arc<str>,
    cancel: watch::Sender<bool>,
    steering: Option<mpsc::Sender<Steer>>,
    result: watch::Receiver<Option<Terminal>>,
    frame_bytes: usize,
}

impl Turn {
    pub fn control(&self) -> TurnControl {
        self.control.clone()
    }
    pub fn id(&self) -> &str {
        self.control.id()
    }
    pub fn cancel(&self) {
        self.control.cancel()
    }

    /// A lagged reader can continue from the oldest retained event or await the result.
    pub async fn next_event(&mut self) -> Result<Option<Arc<Event>>> {
        match self.events.recv().await {
            Ok(e) => Ok(Some(e)),
            Err(broadcast::error::RecvError::Closed) => Ok(None),
            Err(broadcast::error::RecvError::Lagged(n)) => Err(Error::Lagged(n)),
        }
    }

    pub async fn result(&self) -> Result<Arc<Outcome>> {
        self.control.result().await
    }
}

impl TurnControl {
    pub fn id(&self) -> &str {
        &self.id
    }

    /// Signal cancellation. A completion already in flight can still win.
    pub fn cancel(&self) {
        self.cancel.send_replace(true);
    }

    pub async fn result(&self) -> Result<Arc<Outcome>> {
        let mut rx = self.result.clone();
        let result = rx
            .wait_for(Option::is_some)
            .await
            .map_err(|_| Error::Closed)?;
        result.clone().ok_or(Error::Closed)?
    }

    /// Supply additional input to the current Codex turn only.
    pub async fn steer(&self, text: impl Into<String>) -> Result<()> {
        let tx = self
            .steering
            .as_ref()
            .ok_or(Error::Unsupported("steering"))?;
        if *self.cancel.borrow() || self.result.borrow().is_some() {
            return Err(Error::Closed);
        }
        let text = text.into();
        if text.len() >= self.frame_bytes {
            return Err(Error::Limit("steering input"));
        }
        if text.trim().is_empty() {
            return Err(invalid("empty steering input"));
        }
        let (reply, rx) = oneshot::channel();
        tx.try_send(Steer { text, reply }).map_err(|e| match e {
            mpsc::error::TrySendError::Full(_) => Error::Limit("pending steering requests"),
            mpsc::error::TrySendError::Closed(_) => Error::Closed,
        })?;
        rx.await.map_err(|_| Error::Closed)?
    }
}

pub(crate) struct Steer {
    pub text: String,
    pub reply: oneshot::Sender<Result<()>>,
}

pub(crate) struct Live {
    control: TurnControl,
    events: broadcast::Sender<Arc<Event>>,
}

impl Live {
    pub fn new(protocol: Protocol, limits: &Limits) -> Result<(Self, Turn, Running)> {
        let (done, result) = watch::channel(None);
        let (cancel, cancelled) = watch::channel(false);
        let (steering, steer) = mpsc::channel(8);
        let control = TurnControl {
            id: Arc::from(uid()?),
            cancel,
            result,
            frame_bytes: limits.frame_bytes,
            steering: (protocol == Protocol::Codex).then_some(steering),
        };
        let (events, rx) = broadcast::channel(limits.event_capacity);
        let turn = Turn {
            control: control.clone(),
            events: rx,
        };
        let run = Running {
            id: control.id.clone(),
            cancelled,
            steer,
            events: events.clone(),
            done,
            text: String::new(),
            usage: None,
            models: None,
            remaining: limits.output_bytes,
            submitted: false,
            drained: false,
        };
        Ok((Self { control, events }, turn, run))
    }

    pub fn subscribe(&self) -> Turn {
        Turn {
            control: self.control.clone(),
            events: self.events.subscribe(),
        }
    }

    pub fn cancel(&self) {
        self.control.cancel()
    }
}

pub(crate) struct Running {
    pub id: Arc<str>,
    pub cancelled: watch::Receiver<bool>,
    pub steer: mpsc::Receiver<Steer>,
    events: broadcast::Sender<Arc<Event>>,
    done: watch::Sender<Option<Terminal>>,
    pub text: String,
    pub usage: Option<Usage>,
    pub models: Option<crate::SessionModels>,
    remaining: usize,
    // A failed turn is ambiguous between enqueue and its native terminal frame.
    pub submitted: bool,
    pub drained: bool,
}

impl Running {
    pub fn emit(&mut self, event: Event) -> Result<()> {
        // Charge even empty tool updates. An unread broadcast ring is bounded by
        // both its event count and this total byte budget.
        let size = match &event {
            Event::TextDelta { text } | Event::ReasoningDelta { text } => text.len(),
            Event::Usage(_) => 16,
            _ => serde_json::to_vec(&event)?.len(),
        };
        self.remaining = self
            .remaining
            .checked_sub(size.saturating_add(32))
            .ok_or(Error::Limit("turn output"))?;
        match &event {
            Event::TextDelta { text } => self.text.push_str(text),
            Event::Usage(usage) => self.usage = Some(*usage),
            _ => {}
        }
        let _ = self.events.send(Arc::new(event));
        Ok(())
    }

    pub fn delta(&mut self, text: &str, reasoning: bool) -> Result<()> {
        if text.is_empty() {
            return Ok(());
        }
        self.emit(if reasoning {
            Event::ReasoningDelta { text: text.into() }
        } else {
            Event::TextDelta { text: text.into() }
        })
    }

    pub fn tokens(&mut self, input: &serde_json::Value, output: &serde_json::Value) -> Result<()> {
        if let (Some(input_tokens), Some(output_tokens)) = (input.as_u64(), output.as_u64()) {
            self.emit(Event::Usage(Usage {
                input_tokens,
                output_tokens,
            }))?;
        }
        Ok(())
    }

    pub fn finish(self, result: Result<Outcome>) {
        self.done.send_replace(Some(result.map(Arc::new)));
    }
}
