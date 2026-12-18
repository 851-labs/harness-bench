use std::{error, fmt, io};

pub type Result<T> = std::result::Result<T, Error>;

/// Match on the variant. Agent-originated messages may contain private information.
#[derive(Clone, Debug, PartialEq, Eq)]
#[non_exhaustive]
pub enum Error {
    Invalid(String),
    Busy,
    Closed,
    Limit(&'static str),
    Timeout(&'static str),
    Transport(String),
    Protocol(String),
    Agent(String),
    ResumeFailed(String),
    Unsupported(&'static str),
    /// Only this reader lost events. The turn and its result are still available.
    Lagged(u64),
}

impl fmt::Display for Error {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match self {
            Self::Invalid(s) => write!(f, "invalid configuration or input: {s}"),
            Self::Busy => f.write_str("session is busy"),
            Self::Closed => f.write_str("session or client is closed"),
            Self::Limit(s) => write!(f, "limit exceeded: {s}"),
            Self::Timeout(s) => write!(f, "timed out during {s}"),
            Self::Transport(s) => write!(f, "agent transport failed: {s}"),
            Self::Protocol(s) => write!(f, "invalid agent message: {s}"),
            Self::Agent(s) => write!(f, "agent failed: {s}"),
            Self::ResumeFailed(s) => write!(f, "could not restore session: {s}"),
            Self::Unsupported(s) => write!(f, "unsupported operation: {s}"),
            Self::Lagged(n) => write!(f, "missed {n} turn events"),
        }
    }
}

impl error::Error for Error {}

impl From<io::Error> for Error {
    fn from(err: io::Error) -> Self {
        Self::Transport(err.to_string())
    }
}

impl From<serde_json::Error> for Error {
    fn from(err: serde_json::Error) -> Self {
        Self::Protocol(format!(
            "invalid JSON at line {}, column {}",
            err.line(),
            err.column()
        ))
    }
}

pub(crate) fn invalid(s: &str) -> Error {
    Error::Invalid(s.to_owned())
}

pub(crate) fn protocol(s: &str) -> Error {
    Error::Protocol(s.to_owned())
}

pub(crate) fn identifier<'a>(value: &'a serde_json::Value, field: &str) -> Result<&'a str> {
    value
        .as_str()
        .filter(|s| s.len() <= 4096 && !s.trim().is_empty())
        .ok_or_else(|| protocol(&format!("missing, oversized or empty {field}")))
}

pub(crate) fn uid() -> Result<String> {
    let mut b = [0; 16];
    getrandom::fill(&mut b).map_err(|e| Error::Transport(e.to_string()))?;
    b[6] = (b[6] & 0x0f) | 0x40;
    b[8] = (b[8] & 0x3f) | 0x80;
    let h = format!("{:032x}", u128::from_be_bytes(b));
    Ok(format!(
        "{}-{}-{}-{}-{}",
        &h[..8],
        &h[8..12],
        &h[12..16],
        &h[16..20],
        &h[20..]
    ))
}
