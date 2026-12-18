//! A scripted stdio peer. Run this very test executable as the child, with
//! libtest's stdout discarded and only the peer's stderr on the protocol pipe.
//! No external interpreter, installed agent, network or live account is required.
use std::{env, io, process, time::Duration};

use harness_kit::{Agent, Protocol};
use serde_json::{Value, json};

pub fn agent(proto: Protocol) -> Agent {
    let mut config = match proto {
        Protocol::Codex => Agent::codex(),
        Protocol::ClaudeCode => Agent::claude_code(),
        Protocol::Acp => Agent::acp("custom-acp"),
    }
    .executable("/bin/sh")
    .arg("-c")
    .arg(r#"export ARGS="$*"; exec "$PEER" --exact scripted_peer --nocapture 2>&1 >/dev/null"#)
    .arg("peer")
    .env_clear()
    .env("PEER", env::current_exe().unwrap())
    .env("BACKEND", format!("{proto:?}"));
    config.limits.startup = Duration::from_secs(4);
    config.limits.turn = Duration::from_secs(4);
    config.limits.cancel = Duration::from_millis(500);
    config.limits.shutdown = Duration::from_millis(500);
    config
}

fn send(v: Value) {
    eprintln!("{v}")
}

fn reply(id: &Value, body: Value) {
    send(json!({"jsonrpc":"2.0","id":id,"result":body}));
}

fn delta(thread: &Value, turn: &Value, text: &str) {
    send(json!({"method":"item/agentMessage/delta","params":{
        "threadId":thread,"turnId":turn,"itemId":"assistant","delta":text
    }}));
}

fn done(thread: &Value, turn: &Value, status: &str) {
    send(
        json!({"method":"turn/completed","params":{"threadId":thread,
        "turn":{"id":turn,"status":status}}}),
    );
}

fn new_id(id: &Value) -> String {
    format!("{}-{id}", process::id())
}

#[derive(Default)]
struct Codex {
    pending: Option<(Value, Value)>,
    ignore: bool,
}

impl Codex {
    fn handle(&mut self, v: &Value, mode: &str) {
        let p = &v["params"];
        let thread = &p["threadId"];
        let id = &v["id"];
        match v["method"].as_str() {
            Some("initialize") => {
                if mode == "stall" {
                    return;
                }
                reply(id, json!({"userAgent":"test"}));
            }
            Some("initialized") => {}
            Some("thread/start") => {
                assert_eq!(p["sandbox"], "read-only");
                assert_eq!(p["approvalPolicy"], "on-request");
                reply(id, json!({"thread":{"id":new_id(id)}}))
            }
            Some("thread/resume") => match mode {
                "reject" => {
                    send(json!({"id":id,"error":{"code":-32602,"message":"unknown session"}}))
                }
                "switch" => reply(id, json!({"thread":{"id":"other"}})),
                _ => reply(id, json!({"thread":{"id":thread}})),
            },
            Some("thread/unsubscribe") => {
                reply(id, json!({"status":"unsubscribed"}));
                if mode != "no-close" {
                    send(json!({"method":"thread/closed","params":{"threadId":thread}}));
                }
            }
            Some("turn/start") => {
                let text = p["input"][0]["text"].as_str().unwrap();
                let t = &json!(new_id(id));
                if text == "closed-before-start" {
                    send(json!({"method":"thread/closed","params":{"threadId":thread}}));
                    return;
                }
                if text == "early" {
                    delta(thread, &json!("stale"), "wrong");
                    delta(thread, t, "ear");
                }
                reply(id, json!({"turn":{"id":t}}));
                match text {
                    "early" => send(json!({"method":"item/completed","params":{
                        "turnId":t,"threadId":thread,"item":{"id":"assistant","type":"agentMessage","text":"early"}
                    }})),
                    "hold" | "unresponsive" => {
                        self.ignore = text == "unresponsive";
                        delta(thread, t, "partial");
                        return;
                    }
                    "closed-late" => {
                        send(json!({"method":"thread/closed","params":{"threadId":thread}}));
                        return;
                    }
                    "bad" => {
                        eprintln!("{{broken");
                        return;
                    }
                    "oversize" => {
                        eprintln!("{}", "x".repeat(10_000));
                        return;
                    }
                    "flood" => {
                        for _ in 0..64 {
                            delta(thread, t, "a")
                        }
                    }
                    "crash" | "descendant" => {
                        if text == "descendant" {
                            // This process group must be killed even when the leader
                            // is gone. The descendant deliberately inherits the pipe.
                            #[allow(
                                clippy::zombie_processes,
                                reason = "the test covers reaping after abrupt parent exit"
                            )]
                            let _orphan = process::Command::new("/bin/sleep")
                                .arg("8")
                                .spawn()
                                .unwrap();
                        }
                        delta(thread, t, "partial");
                        process::exit(11)
                    }
                    "fail" => {
                        done(thread, t, "failed");
                        return;
                    }
                    "permission" | "stale" | "duplicate" | "question" | "withdraw" => {
                        self.pending = Some((thread.clone(), t.clone()));
                        let method = if text == "question" {
                            "item/tool/requestUserInput"
                        } else {
                            "item/commandExecution/requestApproval"
                        };
                        let target = if text == "stale" {
                            json!("old")
                        } else {
                            t.clone()
                        };
                        let req = json!({"method":method,"id":234,"params":{"threadId":thread,"turnId":target,
                            "command":"echo test","availableDecisions":["accept","decline"]}});
                        send(req.clone());
                        if text == "duplicate" {
                            send(req)
                        }
                        return;
                    }
                    _ => delta(thread, t, text),
                }
                done(thread, t, "completed");
            }
            Some("turn/interrupt") => {
                reply(id, json!({}));
                if !self.ignore {
                    done(thread, &p["turnId"], "interrupted")
                }
            }
            Some("turn/steer") => {
                let t = &p["expectedTurnId"];
                reply(id, json!({"turnId":t}));
                if p["input"][0]["text"] == "withdraw now" {
                    assert_eq!(self.pending.take(), Some((thread.clone(), t.clone())));
                    send(
                        json!({"method":"serverRequest/resolved","params":{"threadId":thread,"requestId":234}}),
                    );
                    delta(thread, t, "withdrawn");
                    return;
                }
                delta(thread, t, p["input"][0]["text"].as_str().unwrap());
                done(thread, t, "completed");
            }
            None => {
                let (thread, t) = self.pending.take().unwrap();
                let result = &v["result"];
                delta(
                    &thread,
                    &t,
                    result["decision"]
                        .as_str()
                        .unwrap_or(&result["answers"].to_string()),
                );
                done(&thread, &t, "completed");
            }
            _ => panic!("unexpected Codex method"),
        }
    }
}

pub fn serve() {
    let Ok(backend) = env::var("BACKEND") else {
        return;
    };
    let mode = env::var("MODE").unwrap_or_default();
    let mut codex = Codex::default();
    let mut peer = Interactive::default();
    for line in io::stdin().lines() {
        let v: Value = serde_json::from_str(&line.unwrap()).unwrap();
        match backend.as_str() {
            "Codex" => codex.handle(&v, &mode),
            "Acp" => peer.acp(&v, &mode),
            "ClaudeCode" => peer.claude(&v),
            _ => unreachable!(),
        }
    }
}

#[derive(Default)]
struct Interactive {
    session: Value,
    request: Value,
    model: String,
}

impl Interactive {
    fn update(&self, change: Value) {
        send(
            json!({"jsonrpc":"2.0","method":"session/update","params":{"sessionId":self.session,"update":change}}),
        )
    }

    fn acp_end(&self, text: &str) {
        self.update(
            json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":text}}),
        );
        reply(
            &self.request,
            json!({"stopReason":"end_turn","usage":{"inputTokens":10,"outputTokens":20}}),
        );
    }

    fn acp_models(&self, mode: &str) -> Value {
        if mode == "legacy" {
            return json!({"models":{"currentModelId":self.model,
                "availableModels":[{"modelId":"one"},{"modelId":"two","name":"Second"}]}});
        }
        json!({"configOptions":[{
            "id":"agent-model","category":"model","type":"select","currentValue":self.model,
            "options":[{"group":"models","options":[{"value":"one"},{"value":"two","name":"Second"}]}]
        }]})
    }

    fn acp(&mut self, v: &Value, mode: &str) {
        let p = &v["params"];
        let id = &v["id"];
        match v["method"].as_str() {
            Some("initialize") => reply(
                id,
                json!({"protocolVersion":1,"agentCapabilities":{
                    "loadSession":mode!="ephemeral","sessionCapabilities":{"close":{}}},
                    "authMethods":[{"id":"test"}]}),
            ),
            Some("authenticate") => {
                assert_eq!(p["methodId"], "test");
                reply(id, json!({}));
            }
            Some("session/new" | "session/load") => {
                self.model = "one".into();
                let mut body = self.acp_models(mode);
                if v["method"] == "session/new" {
                    self.session = json!(new_id(id));
                    body["sessionId"] = self.session.clone();
                } else {
                    self.session = p["sessionId"].clone();
                    self.update(json!({"sessionUpdate":"agent_message_chunk","content":{"type":"text","text":"history"}}));
                }
                reply(id, body)
            }
            Some("session/set_config_option") => {
                assert_ne!(mode, "legacy");
                assert_eq!(p["configId"], "agent-model");
                assert_eq!(p["sessionId"], self.session);
                if mode != "mismatch" {
                    self.model = p["value"].as_str().unwrap().into();
                }
                reply(id, self.acp_models(mode))
            }
            Some("session/set_model") => {
                assert_eq!(mode, "legacy");
                self.model = p["modelId"].as_str().unwrap().into();
                reply(id, json!({}))
            }
            Some("session/close") => reply(id, json!({})),
            Some("session/prompt") => {
                self.request = id.clone();
                let text = p["prompt"][0]["text"].as_str().unwrap();
                match text {
                    "model" => self.acp_end(&self.model),
                    "change_model" => {
                        self.model = "one".into();
                        let mut update = self.acp_models(mode);
                        update["sessionUpdate"] = json!("config_option_update");
                        self.update(update);
                        self.acp_end(&self.model)
                    }
                    "permission" | "always" | "duplicate" => {
                        let mut options = json!([{"optionId":"forever","kind":"allow_always"},
                            {"optionId":"once","kind":"allow_once"},{"optionId":"no","kind":"reject_once"}]);
                        if text == "always" {
                            options[1]["kind"] = json!("allow_always")
                        }
                        if text == "duplicate" {
                            options[0]["optionId"] = json!("once")
                        }
                        send(
                            json!({"jsonrpc":"2.0","id":33,"method":"session/request_permission","params":{
                            "sessionId":self.session,"toolCall":{"kind":"edit","title":"Write"},"options":options}}),
                        )
                    }
                    "form" => send(
                        json!({"jsonrpc":"2.0","id":"form","method":"elicitation/create","params":{
                            "sessionId":self.session,"mode":"form","message":"Color?","requestedSchema":{"type":"object"}
                        }}),
                    ),
                    "tool" => {
                        self.update(json!({"sessionUpdate":"tool_call","toolCallId":"t","title":"Edit","status":"pending"}));
                        self.update(json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"in_progress","rawInput":{"path":"file"}}));
                        let change = json!({"sessionUpdate":"tool_call_update","toolCallId":"t","status":"completed",
                            "content":[{"type":"diff","path":"file","newText":"new","oldText":"old"}],"rawOutput":true});
                        self.update(change.clone());
                        self.update(change);
                        self.acp_end("done")
                    }
                    _ => self.acp_end(text),
                }
            }
            None if id == "form" => self.acp_end(
                v["result"]["content"]["color"]
                    .as_str()
                    .unwrap_or_else(|| v["result"]["action"].as_str().unwrap()),
            ),
            None => self.acp_end(
                v["result"]["outcome"]["optionId"]
                    .as_str()
                    .unwrap_or("cancelled"),
            ),
            _ => panic!("unexpected ACP method"),
        }
    }

    fn claude_end(&self, text: &str) {
        send(
            json!({"type":"result","session_id":self.session,"subtype":"success","is_error":false,"result":text}),
        );
    }

    fn claude(&mut self, v: &Value) {
        match v["type"].as_str() {
            Some("control_request") => {
                self.session = json!(env::var("ARGS").unwrap().split_whitespace().last().unwrap());
                send(
                    json!({"type":"control_response","response":{"request_id":v["request_id"],"subtype":"success","response":{}}}),
                )
            }
            Some("user") => {
                assert_eq!(v["session_id"], self.session);
                match v["message"]["content"].as_str().unwrap() {
                    "permission" => send(
                        json!({"type":"control_request","request_id":"req","request":{
                        "subtype":"can_use_tool","tool_name":"Bash","input":{"command":"whoami"}}}),
                    ),
                    "question" => send(
                        json!({"type":"control_request","request_id":"ask","request":{
                        "subtype":"can_use_tool","tool_name":"AskUserQuestion","input":{"questions":[{"question":"Color?"}]}}}),
                    ),
                    "wrong" => {
                        self.session = json!("other");
                        self.claude_end("bad")
                    }
                    _ => {
                        send(
                            json!({"type":"stream_event","session_id":self.session,"event":{
                            "type":"content_block_delta","delta":{"type":"text_delta","text":"part"}}}),
                        );
                        send(json!({"type":"assistant","session_id":self.session,
                            "message":{"content":[{"type":"text","text":"partial"}]}}));
                        self.claude_end("partial");
                    }
                }
            }
            Some("control_response") => {
                let response = &v["response"]["response"];
                if v["response"]["request_id"] == "ask" && response["behavior"] == "allow" {
                    assert_eq!(
                        response["updatedInput"]["questions"][0]["question"],
                        "Color?"
                    );
                    self.claude_end(
                        response["updatedInput"]["answers"]["Color?"]
                            .as_str()
                            .unwrap(),
                    );
                    return;
                }
                if response["behavior"] == "allow" {
                    assert_eq!(response["updatedInput"]["command"], "whoami");
                }
                self.claude_end(response["behavior"].as_str().unwrap());
            }
            _ => panic!("unexpected Claude request"),
        }
    }
}
