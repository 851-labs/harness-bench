//! A loopback-only Responses API server. Each trial owns one listener and
//! one worker thread. There is no subprocess or fixture directory.

mod http;
mod protocol;

use std::collections::BTreeMap;
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub use protocol::{answer, input, prompt};
use serde_json::{Value, json};

pub const ENGINE: &str = "rust-responses-v1";

struct Script {
    sessions: usize,
    turns: usize,
    history_bytes: usize,
    counts: BTreeMap<String, usize>,
}

impl Script {
    fn respond(&mut self, body: &Value) -> Option<String> {
        let model = body["model"].as_str()?;
        let (session, turn) = protocol::identify(body, self.history_bytes)?;
        if session > self.sessions || turn > self.turns {
            return None;
        }
        let count = self.counts.entry(prompt(session)).or_default();
        if turn != *count + 1 {
            return None;
        }
        *count = turn;
        Some(protocol::stream(model, session, turn))
    }

    fn verify(self) -> io::Result<Value> {
        if self.counts.len() != self.sessions || self.counts.values().any(|&n| n != self.turns) {
            return Err(io::Error::other(format!(
                "incomplete replay: expected {} sessions × {} turns, got {:?}",
                self.sessions, self.turns, self.counts
            )));
        }
        // Preserve the original trial record. Unknowns abort the trial, and
        // the text-only workload never needs a fixture path rewritten.
        Ok(json!({
            "requests": self.counts.values().sum::<usize>(),
            "by_session": self.counts,
            "unknown": 0,
            "rewrite_misses": 0
        }))
    }
}

pub struct Replay {
    address: SocketAddr,
    stopping: Arc<AtomicBool>,
    worker: Option<JoinHandle<io::Result<Script>>>,
}

impl Replay {
    pub fn start(sessions: usize, turns: usize) -> io::Result<Self> {
        Self::with_history(sessions, turns, 0)
    }

    pub fn with_history(sessions: usize, turns: usize, history_bytes: usize) -> io::Result<Self> {
        if sessions == 0 || turns == 0 {
            return Err(io::Error::new(
                io::ErrorKind::InvalidInput,
                "empty replay workload",
            ));
        }
        let listener = TcpListener::bind((Ipv4Addr::LOCALHOST, 0))?;
        let address = listener.local_addr()?;
        let stopping = Arc::new(AtomicBool::new(false));
        let stop = stopping.clone();
        let worker = thread::Builder::new()
            .name("replay".to_owned())
            .spawn(move || {
                let mut script = Script {
                    sessions,
                    turns,
                    history_bytes,
                    counts: BTreeMap::new(),
                };
                for incoming in listener.incoming() {
                    let socket = incoming?;
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    http::serve(socket, |body| script.respond(body))?;
                }
                Ok(script)
            })?;
        Ok(Self {
            address,
            stopping,
            worker: Some(worker),
        })
    }

    pub fn base_url(&self) -> String {
        format!("http://{}/v1", self.address)
    }

    fn shutdown(&mut self) -> io::Result<Script> {
        let worker = self.worker.take().expect("worker is joined only once");
        self.stopping.store(true, Ordering::Release);
        // Wake the blocking accept. An already failed worker has closed its socket.
        if !worker.is_finished() {
            let _ = TcpStream::connect_timeout(&self.address, Duration::from_secs(1));
        }
        worker
            .join()
            .map_err(|_| io::Error::other("replay worker panicked"))?
    }

    /// Only complete, exactly matched trials get an exportable receipt.
    pub fn finish(mut self) -> io::Result<Value> {
        self.shutdown()?.verify()
    }
}

impl Drop for Replay {
    fn drop(&mut self) {
        if self.worker.is_some() {
            let _ = self.shutdown();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::io::{Read, Write};

    #[test]
    fn missing_sessions_and_duplicate_turns_are_rejected() {
        let mut script = Script {
            sessions: 2,
            turns: 1,
            history_bytes: 0,
            counts: BTreeMap::new(),
        };
        let data = json!({"model":"test","stream":true,"input":[
            {"role":"user","content":[{"text":prompt(1)}]}
        ]});
        assert!(script.respond(&data).is_some());
        assert!(script.respond(&data).is_none());
        assert!(script.verify().is_err());
    }

    fn post(replay: &Replay, session: usize) -> String {
        let mut conn = TcpStream::connect(replay.address).unwrap();
        conn.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
        let body = json!({"stream":true,"model":"test","input":[
            {"role":"user","content":[{"text":prompt(session)}]}
        ]})
        .to_string();
        write!(
            conn,
            "POST /v1/responses HTTP/1.1\r\nContent-Length: {}\r\n\r\n{body}",
            body.len()
        )
        .unwrap();
        let mut data = String::new();
        conn.read_to_string(&mut data).unwrap();
        data
    }

    #[test]
    fn loopback_server_verifies_the_request_and_stops() {
        let replay = Replay::start(1, 1).unwrap();
        let addr = replay.address;
        assert!(addr.ip().is_loopback());
        let data = post(&replay, 1);
        assert!(data.starts_with("HTTP/1.1 200"));
        assert!(data.contains("event: response.completed"));
        let stats = replay.finish().unwrap();
        assert_eq!(stats["requests"], 1);
        assert_eq!(stats["by_session"][prompt(1)], 1);
        assert!(TcpStream::connect(addr).is_err());
    }

    #[test]
    fn bad_request_invalidates_even_an_otherwise_complete_trial() {
        let replay = Replay::start(1, 1).unwrap();
        assert!(post(&replay, 1).starts_with("HTTP/1.1 200"));
        assert!(post(&replay, 2).starts_with("HTTP/1.1 400"));
        assert!(replay.finish().is_err());
    }

    #[test]
    fn cancellation_closes_the_listener() {
        let replay = Replay::start(1, 1).unwrap();
        let addr = replay.address;
        drop(replay);
        assert!(TcpStream::connect(addr).is_err());
    }
}
