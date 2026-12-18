#![doc = include_str!("../README.md")]
#![deny(unsafe_op_in_unsafe_fn)]

mod config;
mod error;
mod events;
mod manager;
mod pool;
mod protocol;
mod transport;
mod turn;

pub use config::{Agent, ApprovalPolicy, Limits, Placement, Policy, Protocol, Sandbox};
pub use error::{Error, Result};
pub use events::{
    Action, Decision, Event, Outcome, Prompt, Request, SessionRef, Status, ToolStatus, Usage,
};
pub use manager::{Client, ManagerBuilder, Session, SessionManager, Stats};
pub use protocol::{Model, SessionModels};
pub use turn::{Turn, TurnControl};
