//! The Responses API subset used by the scripted text and tool workloads.

use super::{Config, Scenario, tool};

use serde_json::{Value, json};
use std::fmt::Write;

const PREFIX: &str = "replay:harness-bench-";

pub(super) fn session_id(text: &str) -> Option<usize> {
    text.lines().next()?.strip_prefix(PREFIX)?.parse().ok()
}

pub fn prompt(session: usize) -> String {
    format!("{PREFIX}{session:04}")
}

/// Only the first user message carries the context. Subsequent requests
/// must reproduce it through the harness's persisted conversation history.
pub fn input(session: usize, turn: usize, history_bytes: usize) -> String {
    let mut text = prompt(session);
    if turn == 1 && history_bytes > 0 {
        let target = text.len() + history_bytes;
        let mut line = 0;
        while text.len() < target {
            write!(
                text,
                "\nfn entry_{session}_{line}() -> u64 {{ {} }}",
                line * 17
            )
            .unwrap();
            line += 1;
        }
        text.truncate(target);
    }
    text
}

pub fn answer(session: usize, turn: usize) -> String {
    format!("harness-bench session={session:04} turn={turn:04}")
}

pub fn text(session: usize, turn: usize, reply_bytes: usize) -> String {
    let mut value = answer(session, turn);
    if reply_bytes > value.len() {
        // A repeated filler trips the Gemini CLI loop detector. Use unique
        // deterministic blocks at the same byte length on every transport.
        let mut index = 0;
        while value.len() < reply_bytes {
            write!(value, " item-{index:08}").unwrap();
            index += 1;
        }
        value.truncate(reply_bytes);
        if value.ends_with(' ') {
            value.pop();
            value.push('.');
        }
    }
    value
}

#[derive(PartialEq, Eq)]
enum Stage {
    Empty,
    Called,
    Returned,
}

/// Reconstruct the turn from the transcript. In particular, an empty history
/// on a resumed thread must never produce the expected follow-up answer.
pub fn identify(body: &Value, config: Config) -> Option<(usize, usize, bool)> {
    let history_bytes = config.history_bytes;
    let use_tool = config.scenario.uses_tool();
    let mcp = config.scenario == Scenario::Mcp;
    let mut stage = Stage::Empty;
    if use_tool && !tool::advertised(body, mcp) {
        return None;
    }
    if body["stream"] != true {
        return None;
    }
    let mut session = None;
    let mut prompts = 0;
    let mut replies = 0;
    for item in body["input"].as_array()? {
        match item["role"].as_str() {
            Some("user") => {
                let [part] = item["content"].as_array()?.as_slice() else {
                    return None;
                };
                let text = part["text"].as_str()?;
                // Codex includes environment context as additional user messages.
                if text.starts_with("<environment_context>") {
                    continue;
                }
                let id = session_id(text)?;
                if id == 0
                    || text != input(id, prompts + 1, history_bytes)
                    || prompts != replies
                    || *session.get_or_insert(id) != id
                {
                    return None;
                }
                prompts += 1;
                stage = Stage::Empty;
            }
            Some("assistant") => {
                let parts = item["content"].as_array()?;
                let actual = parts
                    .iter()
                    .map(|p| p["text"].as_str())
                    .collect::<Option<String>>()?;
                replies += 1;
                if replies != prompts
                    || actual != text(session?, replies, config.reply_bytes)
                    || (use_tool && stage != Stage::Returned)
                {
                    return None;
                }
            }
            _ => match item["type"].as_str() {
                Some("function_call") => {
                    if !use_tool
                        || prompts != replies + 1
                        || stage != Stage::Empty
                        || !tool::valid_call(item, session?, prompts, mcp)
                    {
                        return None;
                    }
                    stage = Stage::Called;
                }
                Some("function_call_output") => {
                    if !use_tool
                        || prompts != replies + 1
                        || stage != Stage::Called
                        || !tool::valid_result(item, session?, prompts)
                    {
                        return None;
                    }
                    stage = Stage::Returned;
                }
                _ => {}
            },
        }
    }
    (prompts == replies + 1 && stage != Stage::Called).then_some((
        session?,
        prompts,
        stage == Stage::Returned,
    ))
}

/// All wire formats use the exact same ASCII chunks.
pub(super) fn chunks(text: &str, chunk_bytes: usize) -> impl Iterator<Item = &str> {
    let mut rest = text;
    std::iter::from_fn(move || {
        if rest.is_empty() {
            return None;
        }
        let n = if chunk_bytes != 0 {
            chunk_bytes
        } else if text.len() == rest.len() {
            16
        } else {
            rest.len()
        };
        let (chunk, tail) = rest.split_at(n.min(rest.len()));
        rest = tail;
        Some(chunk)
    })
}

/// Deterministic event bytes. HTTP handles pacing separately.
pub fn stream(model: &str, session: usize, turn: usize, config: Config, call: bool) -> String {
    let id = if call {
        format!("resp_tool_{session}_{turn}")
    } else {
        format!("resp_{session}_{turn}")
    };
    let item_id = if call {
        format!("fc_{session}_{turn}")
    } else {
        format!("msg_{session}_{turn}")
    };
    let text = text(session, turn, config.reply_bytes);
    let mut output = String::new();
    let mut emit = |event: Value| {
        let name = event["type"].as_str().unwrap();
        writeln!(output, "event: {name}\ndata: {event}\n").unwrap();
    };
    emit(json!({
        "type": "response.created",
        "response": {"id": id, "object": "response", "model": model, "status": "in_progress", "output": []}
    }));
    let mut item = if call {
        let mut item = json!({"type":"function_call","id":item_id,"name":tool::NAME,
            "call_id":tool::call_id(session,turn), "arguments":"", "status":"in_progress"});
        if config.scenario == Scenario::Mcp {
            item["namespace"] = json!(tool::NAMESPACE);
        }
        item
    } else {
        json!({
            "id": item_id, "type": "message", "role": "assistant", "status": "in_progress", "content": []
        })
    };
    emit(json!({"type":"response.output_item.added", "output_index":0, "item":item}));
    if call {
        let args = tool::arguments(session, turn).to_string();
        emit(
            json!({"type":"response.function_call_arguments.delta","output_index":0,"item_id":item_id,"delta":args}),
        );
        emit(
            json!({"type":"response.function_call_arguments.done","output_index":0,"item_id":item_id,"arguments":args}),
        );
        item["arguments"] = json!(args);
    } else {
        for delta in chunks(&text, config.chunk_bytes) {
            emit(json!({
                "type":"response.output_text.delta", "item_id":item_id,
                "output_index":0, "content_index":0, "delta":delta
            }));
        }
        emit(json!({
            "type":"response.output_text.done", "item_id":item_id,
            "output_index":0, "content_index":0, "text":text
        }));
        item["content"] = json!([{"type":"output_text", "text":text, "annotations":[]}]);
    }
    item["status"] = json!("completed");
    emit(json!({"type":"response.output_item.done", "output_index":0, "item":item}));
    emit(json!({
        "type":"response.completed",
        "response":{
            "id":id, "object":"response", "status":"completed", "model":model,
            "output":[item],
            "usage":{"input_tokens":12, "output_tokens":8, "total_tokens":20,
                     "input_tokens_details":{"cached_tokens":0}}
        }
    }));
    output
}

#[cfg(test)]
mod tests {
    use super::*;

    fn user(text: &str) -> Value {
        json!({"role":"user","content":[{"type":"input_text","text":text}]})
    }

    #[test]
    fn history_is_checked_even_when_the_session_marker_matches() {
        let mut body = json!({"stream":true, "input":[user(&input(3, 1, 16384)),
            {"role":"assistant","content":[{"text":answer(3,1)}]},user(&prompt(3))]});
        assert_eq!(
            identify(
                &body,
                Config {
                    history_bytes: 16384,
                    ..Default::default()
                }
            ),
            Some((3, 2, false))
        );
        body["input"][0] = user(&input(3, 1, 16383));
        assert_eq!(
            identify(
                &body,
                Config {
                    history_bytes: 16384,
                    ..Default::default()
                }
            ),
            None
        );
    }

    #[test]
    fn follow_up_requires_the_same_session_and_the_exact_history() {
        let mut body = json!({"stream":true, "input":[
            user("<environment_context>"), user(&prompt(3)),
            {"role":"assistant","content":[{"type":"output_text","text":answer(3,1)}]},
            user(&prompt(3))
        ]});
        assert_eq!(identify(&body, Config::default()), Some((3, 2, false)));
        body["input"][3] = user(&prompt(2));
        assert_eq!(identify(&body, Config::default()), None);
        body["input"][3] = user(&prompt(3));
        body["input"][2]["content"][0]["text"] = json!(answer(3, 2));
        assert_eq!(identify(&body, Config::default()), None);
        body["input"].as_array_mut().unwrap().remove(2);
        assert_eq!(identify(&body, Config::default()), None);
    }

    #[test]
    fn unrelated_text_cannot_match_a_marker_earlier_in_the_transcript() {
        let mut body = json!({"stream":true, "input":[user(&prompt(1)), user("unrelated text")]});
        assert_eq!(identify(&body, Config::default()), None);
        body["input"].as_array_mut().unwrap().pop();
        body["input"][0]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"text":"extra"}));
        assert_eq!(identify(&body, Config::default()), None);
        body["input"] = json!([user(&prompt(1))]);
        body["stream"] = json!(false);
        assert_eq!(identify(&body, Config::default()), None);
    }

    #[test]
    fn verifies_tool_routing_result_and_order() {
        for scenario in [Scenario::Tool, Scenario::Mcp] {
            let mcp = scenario == Scenario::Mcp;
            let config = Config {
                scenario,
                ..Default::default()
            };
            let echo = json!({"name":tool::NAME,"type":"function"});
            let available = if mcp {
                json!({"name":tool::NAMESPACE,"type":"namespace","tools":[echo]})
            } else {
                echo
            };
            let mut request = json!({"stream":true,"tools":[available],"input":[user(&prompt(1))]});
            assert_eq!(identify(&request, config), Some((1, 1, false)));
            let mut call = json!({"type":"function_call","call_id":"call_1_1","name":tool::NAME,"arguments":tool::arguments(1,1).to_string()});
            if mcp {
                call["namespace"] = json!(tool::NAMESPACE);
            }
            request["input"].as_array_mut().unwrap().push(call);
            assert!(identify(&request, config).is_none());
            let output = if mcp {
                json!([{"type":"input_text","text":tool::result(1,1)}])
            } else {
                json!(tool::result(1, 1))
            };
            request["input"]
                .as_array_mut()
                .unwrap()
                .push(json!({"type":"function_call_output","call_id":"call_1_1","output":output}));
            assert_eq!(identify(&request, config), Some((1, 1, true)));
            assert!(identify(&request, Config::default()).is_none());
            for (i, field, wrong) in [
                (1, "call_id", "wrong"),
                (1, "name", "different"),
                (1, "arguments", "{}"),
                (2, "call_id", "other"),
                (2, "output", "wrong result"),
            ] {
                let mut invalid = request.clone();
                invalid["input"][i][field] = json!(wrong);
                assert!(identify(&invalid, config).is_none(), "{field}");
            }
        }
    }

    #[test]
    fn configurable_chunks_preserve_every_byte() {
        let config = Config {
            reply_bytes: 513,
            chunk_bytes: 32,
            ..Default::default()
        };
        let events = stream("test", 1, 1, config, false);
        let chunks: Vec<_> = events
            .lines()
            .filter_map(|s| s.strip_prefix("data: "))
            .map(|s| serde_json::from_str::<Value>(s).unwrap())
            .filter_map(|event| event["delta"].as_str().map(str::to_owned))
            .collect();
        assert_eq!(chunks.len(), 17);
        assert_eq!(chunks.last().unwrap().len(), 1);
        assert_eq!(chunks.concat(), text(1, 1, 513));
    }

    #[test]
    fn stream_contains_matching_deltas_and_output() {
        let events: Vec<Value> = stream("model", 8, 4, Config::default(), false)
            .lines()
            .filter_map(|l| l.strip_prefix("data: "))
            .map(|s| serde_json::from_str(s).unwrap())
            .collect();
        assert_eq!(events.first().unwrap()["type"], "response.created");
        let chunks: Vec<&str> = events.iter().filter_map(|e| e["delta"].as_str()).collect();
        assert_eq!(chunks.len(), 2);
        assert_eq!(chunks.concat(), answer(8, 4));
        let last = events.last().unwrap();
        assert_eq!(last["type"], "response.completed");
        assert_eq!(
            last["response"]["output"][0]["content"][0]["text"],
            answer(8, 4)
        );
    }
}
