//! The only callable in the workload is a pure echo with two integer fields.
//! Both the app-server dynamic tool and the local MCP server use this contract.

use serde_json::{Value, json};

pub const NAME: &str = "bench_echo";
pub const SERVER: &str = "bench";
pub const DESCRIPTION: &str = "Return a deterministic receipt for this session and turn.";

pub fn schema() -> Value {
    json!({
        "type":"object","properties":{"session":{"type":"integer"},"turn":{"type":"integer"}},
        "required":["session","turn"],"additionalProperties":false
    })
}

pub fn call_id(session: usize, turn: usize) -> String {
    format!("call_{session}_{turn}")
}

pub fn arguments(session: usize, turn: usize) -> Value {
    json!({"session":session,"turn":turn})
}

pub fn result(session: usize, turn: usize) -> String {
    format!("bench-receipt-{session:04}-{turn:04}")
}

pub fn execute(args: &Value) -> Option<String> {
    if args.as_object()?.len() != 2 {
        return None;
    }
    let read = |key: &str| {
        let n = u16::try_from(args[key].as_u64()?).ok()?;
        (n > 0).then_some(usize::from(n))
    };
    Some(result(read("session")?, read("turn")?))
}

pub const NAMESPACE: &str = "mcp__bench";

pub fn advertised(body: &Value, mcp: bool) -> bool {
    let named = |t: &Value| t["type"] == "function" && t["name"] == NAME;
    body["tools"].as_array().is_some_and(|tools| {
        tools.iter().any(|t| {
            if mcp {
                t["type"] == "namespace"
                    && t["name"] == NAMESPACE
                    && t["tools"]
                        .as_array()
                        .is_some_and(|entries| entries.iter().any(named))
            } else {
                named(t)
            }
        })
    })
}

pub fn valid_call(item: &Value, session: usize, turn: usize, mcp: bool) -> bool {
    let args = item["arguments"]
        .as_str()
        .and_then(|s| serde_json::from_str::<Value>(s).ok());
    item["name"] == NAME
        && item["call_id"] == call_id(session, turn)
        && args.as_ref() == Some(&arguments(session, turn))
        && if mcp {
            item["namespace"] == NAMESPACE
        } else {
            item["namespace"].is_null()
        }
}

pub fn valid_result(item: &Value, session: usize, turn: usize) -> bool {
    let expected = result(session, turn);
    let output = &item["output"];
    item["call_id"] == call_id(session, turn)
        && (output == &expected
            || output
                .as_array()
                .and_then(|parts| parts.last())
                .is_some_and(|part| part["type"] == "input_text" && part["text"] == expected))
}
