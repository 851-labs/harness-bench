//! Local Responses, Messages and GenerateContent API replay. Counters are shared across connections. Socket
//! reads, transcript parsing, pacing and writes never hold the counter lock.

mod generate;
mod http;
mod messages;
mod protocol;
pub mod tool;

use std::collections::{BTreeMap, BTreeSet};
use std::io;
use std::net::{Ipv4Addr, SocketAddr, TcpListener, TcpStream};
use std::sync::{
    Arc, Mutex,
    atomic::{AtomicBool, AtomicUsize, Ordering},
};
use std::thread::{self, JoinHandle};
use std::time::Duration;

use http::Response;
pub use protocol::{answer, input, prompt, text};
use serde_json::{Value, json};

pub const GENERATE_ENGINE: &str = "rust-generate-content-v1";
pub const ENGINE: &str = "rust-responses-v3";
pub const MESSAGES_ENGINE: &str = "rust-messages-v1";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Api {
    #[default]
    Responses,
    Claude,
    OpenCode,
    Gemini,
    Antigravity,
}

impl Api {
    pub fn engine(self) -> &'static str {
        match self {
            Self::Responses => ENGINE,
            Self::Gemini | Self::Antigravity => GENERATE_ENGINE,
            _ => MESSAGES_ENGINE,
        }
    }
    pub fn model(self) -> &'static str {
        match self {
            Self::Responses => "gpt-5.4",
            Self::Claude => "claude-sonnet-4-6",
            Self::OpenCode => "bench",
            Self::Gemini => "gemini-2.5-flash",
            Self::Antigravity => "gemini-3.1-pro-preview",
        }
    }
    pub fn mcp_name(self) -> &'static str {
        match self {
            Self::Responses => tool::NAME,
            Self::Claude => "mcp__bench__bench_echo",
            Self::OpenCode => "bench_bench_echo",
            Self::Gemini => "mcp_bench_bench_echo",
            Self::Antigravity => "call_mcp_tool",
        }
    }
}

pub const PROVIDER_ERROR: &str = "harness-bench:scripted-provider-error";
pub const PROBE: &str = "harness-bench:isolated-probe";

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Scenario {
    #[default]
    Normal,
    Straggler(u64),
    Cancel,
    Crash,
    Tool,
    Mcp,
    ProviderError,
    Disconnect,
}

impl Scenario {
    fn uses_tool(self) -> bool {
        matches!(self, Self::Tool | Self::Mcp)
    }
    fn requires_probe(self) -> bool {
        matches!(self, Self::Crash | Self::ProviderError | Self::Disconnect)
    }
}

#[derive(Clone, Copy, Default)]
pub struct Config {
    pub api: Api,
    pub sessions: usize,
    pub turns: usize,
    pub history_bytes: usize,
    pub concurrency: usize,
    pub first_token_ms: u64,
    pub chunk_ms: u64,
    pub chunk_bytes: usize,
    pub reply_bytes: usize,
    pub scenario: Scenario,
}

#[derive(Default)]
struct Counters {
    counts: BTreeMap<String, usize>,
    titles: BTreeSet<usize>,
    probes: usize,
}

struct Script {
    config: Config,
    counters: Mutex<Counters>,
    active: AtomicUsize,
    peak: AtomicUsize,
}

impl Script {
    fn new(config: Config) -> Self {
        Self {
            config,
            counters: Mutex::default(),
            active: AtomicUsize::new(0),
            peak: AtomicUsize::new(0),
        }
    }

    fn respond(&self, body: &Value) -> Option<Response> {
        let model = body["model"].as_str()?;
        let config = self.config;
        let scenario = config.scenario;
        let messages = matches!(config.api, Api::Claude | Api::OpenCode);
        let generate = matches!(config.api, Api::Gemini | Api::Antigravity);
        if config.api == Api::Antigravity && model == generate::TITLE_MODEL {
            let session = generate::title(body, config)?;
            if !self.counters.lock().ok()?.titles.insert(session) {
                return None;
            }
            return Some(Response {
                data: generate::stream(model, session, 0, Config::default(), false),
                ..Default::default()
            });
        }
        if (messages || generate) && model != config.api.model() {
            return None;
        }
        let probe = body["stream"] == true
            && if messages {
                messages::is_probe(body)
            } else {
                body["input"].as_array()?.last()?["content"][0]["text"] == PROBE
            };
        let stream = |model: &str, session, turn, config, call| {
            if generate {
                generate::stream(model, session, turn, config, call)
            } else if messages {
                messages::stream(body, model, session, turn, config, call)
            } else {
                protocol::stream(model, session, turn, config, call)
            }
        };
        if probe {
            if !scenario.requires_probe() {
                return None;
            }
            let mut counters = self.counters.lock().ok()?;
            if counters.probes > 0 {
                return None;
            }
            counters.probes += 1;
            let mut data = stream(model, 0, 1, Config::default(), false);
            if scenario == Scenario::Disconnect {
                // Valid HTTP EOF immediately after the first partial delta.
                // The missing SSE completion is what the client must detect.
                data = data.split_inclusive("\n\n").take(3).collect();
            }
            return Some(Response {
                data,
                hold: scenario == Scenario::Crash,
                provider_error: scenario == Scenario::ProviderError,
                ..Default::default()
            });
        }
        let (session, turn, returned) = if generate {
            generate::identify(body, config)?
        } else if messages {
            messages::identify(body, config)?
        } else {
            protocol::identify(body, config)?
        };
        if session > config.sessions || turn > config.turns {
            return None;
        }
        {
            let mut counters = self.counters.lock().ok()?;
            let count = counters.counts.entry(prompt(session)).or_default();
            let expected = if scenario.uses_tool() {
                (turn - 1) * 2 + usize::from(returned)
            } else {
                turn - 1
            };
            if *count != expected {
                return None;
            }
            *count += 1;
        }
        let target = session == 1 && turn == config.turns;
        let extra = match scenario {
            Scenario::Straggler(ms) if target => ms,
            _ => 0,
        };
        Some(Response {
            data: stream(
                model,
                session,
                turn,
                config,
                scenario.uses_tool() && !returned,
            ),
            first_ms: config.first_token_ms + extra,
            chunk_ms: config.chunk_ms,
            hold: target && scenario == Scenario::Cancel,
            provider_error: false,
        })
    }

    fn serve(&self, socket: TcpStream, stop: &AtomicBool) -> io::Result<()> {
        // Overlap is a property of validated turn streams. An idle socket or
        // Antigravity's background title must not satisfy the concurrency check.
        let mut counted = false;
        let result = http::serve(socket, stop, self.config.api, |body| {
            let response = self.respond(body)?;
            if self.config.api != Api::Antigravity || body["model"] != generate::TITLE_MODEL {
                counted = true;
                let n = self.active.fetch_add(1, Ordering::AcqRel) + 1;
                self.peak.fetch_max(n, Ordering::AcqRel);
            }
            Some(response)
        });
        if counted {
            self.active.fetch_sub(1, Ordering::AcqRel);
        }
        result
    }

    fn verify(self) -> io::Result<Value> {
        let c = self
            .counters
            .into_inner()
            .map_err(|_| io::Error::other("replay worker failed"))?;
        let tools = self.config.scenario.uses_tool();
        let requests_per_session = self.config.turns * if tools { 2 } else { 1 };
        if c.counts.len() != self.config.sessions
            || c.counts.values().any(|&n| n != requests_per_session)
            || c.probes != usize::from(self.config.scenario.requires_probe())
        {
            return Err(io::Error::other(format!(
                "incomplete replay: expected {} sessions × {} turns, got {:?} and {} probe(s)",
                self.config.sessions, self.config.turns, c.counts, c.probes
            )));
        }
        Ok(json!({
            "requests": c.counts.values().sum::<usize>() + c.probes,
            "by_session": c.counts,
            "title_requests": c.titles.len(),
            "probes":c.probes,
            "tool_calls": if tools {self.config.sessions*self.config.turns} else {0},
            "max_connections":self.peak.into_inner(),
            "unknown": 0,
            "rewrite_misses": 0
        }))
    }
}

fn listen(listener: TcpListener, script: &Script, stop: &AtomicBool) -> io::Result<()> {
    thread::scope(|scope| {
        let mut workers: Vec<thread::ScopedJoinHandle<'_, io::Result<()>>> = Vec::new();
        let join = |worker: thread::ScopedJoinHandle<'_, io::Result<()>>| {
            worker
                .join()
                .map_err(|_| io::Error::other("replay connection panicked"))?
        };
        for incoming in listener.incoming() {
            let socket = incoming?;
            if stop.load(Ordering::Acquire) {
                break;
            }
            if script.config.concurrency <= 1
                && !matches!(script.config.scenario, Scenario::Cancel | Scenario::Crash)
            {
                script.serve(socket, stop)?;
                continue;
            }
            let mut i = 0;
            while i < workers.len() {
                if workers[i].is_finished() {
                    join(workers.swap_remove(i))?;
                } else {
                    i += 1;
                }
            }
            // Allow a held cancellation probe and an outgoing connection
            // finishing its last write to overlap the next wave.
            let limit = if script.config.api == Api::Antigravity {
                2 * script.config.concurrency
            } else {
                script.config.concurrency
            };
            if workers.len() >= limit + 2 {
                return Err(io::Error::other("too many simultaneous replay connections"));
            }
            workers.push(
                thread::Builder::new()
                    .name("replay-connection".into())
                    .spawn_scoped(scope, move || script.serve(socket, stop))?,
            );
        }
        for worker in workers {
            join(worker)?;
        }
        Ok(())
    })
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
        Self::configured(Config {
            sessions,
            turns,
            history_bytes,
            concurrency: 1,
            ..Default::default()
        })
    }

    pub fn configured(config: Config) -> io::Result<Self> {
        if config.sessions == 0 || config.turns == 0 || config.concurrency == 0 {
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
                let script = Script::new(config);
                listen(listener, &script, &stop)?;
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
        let script = Script::new(Config {
            sessions: 2,
            turns: 1,
            ..Default::default()
        });
        let data = json!({"model":"test","stream":true,"input":[
            {"role":"user","content":[{"text":prompt(1)}]}
        ]});
        assert!(script.respond(&data).is_some());
        assert!(script.respond(&data).is_none());
        assert!(script.verify().is_err());
    }

    fn send_prompt(replay: &Replay, session: usize) -> TcpStream {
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
        conn
    }

    fn post(replay: &Replay, session: usize) -> String {
        let mut conn = send_prompt(replay, session);
        let mut data = String::new();
        conn.read_to_string(&mut data).unwrap();
        data
    }

    #[test]
    fn held_stream_does_not_block_other_connections() {
        let replay = Replay::configured(Config {
            sessions: 2,
            turns: 1,
            concurrency: 2,
            scenario: Scenario::Cancel,
            ..Default::default()
        })
        .unwrap();
        let mut held = send_prompt(&replay, 1);
        let mut response = String::new();
        while !response.contains("response.output_text.delta") {
            let mut buf = [0; 2048];
            let n = held.read(&mut buf).unwrap();
            assert_ne!(n, 0);
            response.push_str(std::str::from_utf8(&buf[..n]).unwrap());
        }
        assert!(post(&replay, 2).contains("response.completed"));
        drop(held);
        assert_eq!(replay.finish().unwrap()["max_connections"], 2);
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
