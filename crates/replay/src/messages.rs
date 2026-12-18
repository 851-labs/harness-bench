//! Anthropic Messages subset shared by Claude Code and OpenCode. Preserve
//! roles and block boundaries so an extra prompt cannot impersonate a resume.
use std::fmt::Write;

use serde_json::{Value, json};

use super::{Config, PROBE, Scenario, input, protocol, text, tool};

fn block(content: &Value) -> Option<&Value> {
    let [part] = content.as_array()?.as_slice() else {
        return None;
    };
    Some(part)
}

fn plain(content: &Value) -> Option<&str> {
    if let Some(value) = content.as_str() {
        return Some(value);
    }
    let part = block(content)?;
    (part["type"] == "text").then(|| part["text"].as_str())?
}

pub(super) fn is_probe(body: &Value) -> bool {
    matches!(body["messages"].as_array().map(Vec::as_slice),Some([msg]) if msg["role"] == "user" && plain(&msg["content"]) == Some(PROBE))
}

// OpenCode can advertise the MCP namespace through Code Mode instead of
// listing a direct tool. Only request the fixed echo call, never client code.
fn mcp_name(body: &Value, config: Config) -> &'static str {
    let advertises_bench = |block: &Value| {
        block["type"] == "text"
            && block["text"].as_str().is_some_and(|text| {
                text.starts_with("# Code Mode\n")
                    && text
                        .lines()
                        .any(|line| matches!(line, "- bench (1 tool, none shown)" | "- bench"))
            })
    };
    if config.api == super::Api::OpenCode
        && config.scenario == Scenario::Mcp
        && body["system"]
            .as_array()
            .is_some_and(|blocks| blocks.iter().any(advertises_bench))
    {
        "execute"
    } else {
        config.api.mcp_name()
    }
}

fn mcp_input(name: &str, session: usize, turn: usize) -> Value {
    let args = tool::arguments(session, turn);
    if name == "execute" {
        json!({"code":format!("return await tools.bench.bench_echo({args})")})
    } else {
        args
    }
}

pub(super) fn identify(body: &Value, config: Config) -> Option<(usize, usize, bool)> {
    if body["stream"] != true || config.scenario == Scenario::Tool {
        return None;
    }
    let mut iter = body["messages"].as_array()?.iter();
    let mcp = config.scenario == Scenario::Mcp;
    let tool_name = mcp_name(body, config);
    if mcp
        && !body["tools"]
            .as_array()?
            .iter()
            .any(|item| item["name"] == tool_name)
    {
        return None;
    }
    let mut session = None;
    for turn in 1..=config.turns {
        let request = iter.next()?;
        let prompt = plain(&request["content"])?;
        let id = protocol::session_id(prompt)?;
        if request["role"] != "user"
            || id == 0
            || *session.get_or_insert(id) != id
            || prompt != input(id, turn, config.history_bytes)
        {
            return None;
        }
        let Some(mut reply) = iter.next() else {
            return Some((id, turn, false));
        };
        if mcp {
            let call = block(&reply["content"])?;
            let receipt = iter.next()?;
            let result = block(&receipt["content"])?;
            if reply["role"] != "assistant"
                || call["type"] != "tool_use"
                || call["id"] != tool::call_id(id, turn)
                || call["name"] != tool_name
                || call["input"] != mcp_input(tool_name, id, turn)
                || receipt["role"] != "user"
                || result["type"] != "tool_result"
                || result["is_error"] == true
                || result["tool_use_id"] != call["id"]
                || plain(&result["content"])? != tool::result(id, turn)
            {
                return None;
            }
            let Some(next) = iter.next() else {
                return Some((id, turn, true));
            };
            reply = next;
        }
        if reply["role"] != "assistant"
            || plain(&reply["content"])? != text(id, turn, config.reply_bytes)
        {
            return None;
        }
    }
    None
}

pub(super) fn stream(
    body: &Value,
    model: &str,
    session: usize,
    turn: usize,
    config: Config,
    call: bool,
) -> String {
    let mut output = String::new();
    let mut emit = |event: Value| {
        let name = event["type"].as_str().unwrap();
        writeln!(output, "event: {name}\ndata: {event}\n").unwrap();
    };
    let id = format!(
        "msg_{session}_{turn}_{}",
        if call { "call" } else { "text" }
    );
    emit(json!({"type":"message_start","message":{
        "id":id,"type":"message","role":"assistant","model":model,"content":[],
        "stop_reason":null,"stop_sequence":null,"usage":{"input_tokens":12,"output_tokens":0}
    }}));
    if call {
        let name = mcp_name(body, config);
        emit(
            json!({"type":"content_block_start","index":0,"content_block":{
                "type":"tool_use","name":name,"id":tool::call_id(session,turn),"input":{}
            }}),
        );
        emit(json!({"type":"content_block_delta","index":0,"delta":{
            "type":"input_json_delta","partial_json":mcp_input(name, session,turn).to_string()
        }}));
    } else {
        emit(
            json!({"type":"content_block_start","index":0,"content_block":{"type":"text","text":""}}),
        );
        for part in protocol::chunks(&text(session, turn, config.reply_bytes), config.chunk_bytes) {
            emit(
                json!({"type":"content_block_delta","index":0,"delta":{"type":"text_delta","text":part}}),
            );
        }
    }
    emit(json!({"type":"content_block_stop","index":0}));
    let reason = if call { "tool_use" } else { "end_turn" };
    emit(
        json!({"type":"message_delta","delta":{"stop_reason":reason,"stop_sequence":null},"usage":{"output_tokens":8}}),
    );
    emit(json!({"type":"message_stop"}));
    output
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{Api, answer, prompt};
    #[test]
    fn mixed_string_and_block_content_must_match_the_entire_history() {
        let config = Config {
            api: Api::Claude,
            turns: 2,
            history_bytes: 1024,
            ..Config::default()
        };
        let mut body = json!({"stream":true,"messages":[
            {"role":"user","content":input(2,1,1024)},
            {"role":"assistant","content":[{"type":"text","text":answer(2,1)}]},
            {"role":"user","content":[{"type":"text","text":prompt(2),"cache_control":{"type":"ephemeral"}}]}
        ]});
        assert_eq!(identify(&body, config), Some((2, 2, false)));
        for (index, field, invalid) in [
            (0, "content", json!(prompt(2))),
            (1, "role", json!("user")),
            (1, "content", json!(answer(1, 1))),
            (2, "content", json!(prompt(1))),
            (
                2,
                "content",
                json!([{"type":"text","text":prompt(2)},{"type":"text","text":"extra"}]),
            ),
        ] {
            let mut bad = body.clone();
            bad["messages"][index][field] = invalid;
            assert_eq!(identify(&bad, config), None);
        }
        body["stream"] = json!(false);
        assert!(identify(&body, config).is_none());
    }
    #[test]
    fn code_mode_requires_the_advertised_namespace_and_exact_echo_script() {
        let config = Config {
            api: Api::OpenCode,
            scenario: Scenario::Mcp,
            turns: 2,
            ..Config::default()
        };
        let script = r#"return await tools.bench.bench_echo({"session":1,"turn":1})"#;
        let mut body = json!({
            "stream":true, "tools":[{"name":"execute"}],
            "system":[{"type":"text","text":"# Code Mode\n\n- bench (1 tool, none shown)\n"}],
            "messages":[{"role":"user","content":prompt(1)}]
        });
        assert_eq!(identify(&body, config), Some((1, 1, false)));
        body["system"][0]["text"] = json!("# Code Mode\n\n- bench\n");
        assert_eq!(identify(&body, config), Some((1, 1, false)));
        for decoy in [
            "# Code Mode\n- bench2",
            "# Tools\n- bench",
            "# Code Mode\n- bench extra",
        ] {
            let mut invalid = body.clone();
            invalid["system"][0]["text"] = json!(decoy);
            assert!(identify(&invalid, config).is_none());
        }
        let sse = stream(&body, "bench", 1, 1, config, true);
        assert!(sse.contains(r#""name":"execute""#));
        let args = json!({"code":script});
        assert!(sse.contains(&json!(args.to_string()).to_string()));
        body["messages"].as_array_mut().unwrap().extend([
            json!({"role":"assistant","content":[{"type":"tool_use","id":"call_1_1","name":"execute","input":args}]}),
            json!({"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1_1","content":tool::result(1,1)}]})
        ]);
        assert_eq!(identify(&body, config), Some((1, 1, true)));
        for bad in [
            "/tools",
            "/system",
            "/messages/1/content/0/input/code",
            "/messages/2/content/0/content",
        ] {
            let mut invalid = body.clone();
            *invalid.pointer_mut(bad).unwrap() = json!("wrong");
            assert!(identify(&invalid, config).is_none());
        }
        assert!(
            identify(
                &body,
                Config {
                    api: Api::Claude,
                    ..config
                }
            )
            .is_none()
        );
    }

    #[test]
    fn mcp_requires_the_matching_harness_name_arguments_and_receipt() {
        for api in [Api::Claude, Api::OpenCode] {
            let config = Config {
                api,
                turns: 2,
                scenario: Scenario::Mcp,
                ..Config::default()
            };
            let mut body = json!({"stream":true,"tools":[{"name":api.mcp_name()}],"messages":[
                {"role":"user","content":prompt(1)},
                {"role":"assistant","content":[{"type":"tool_use","name":api.mcp_name(),"input":tool::arguments(1,1),"id":"call_1_1"}]},
                {"role":"user","content":[{"type":"tool_result","tool_use_id":"call_1_1","content":tool::result(1,1)}]}
            ]});
            assert_eq!(identify(&body, config), Some((1, 1, true)));
            for (index, field) in [
                (1, "name"),
                (1, "id"),
                (1, "input"),
                (2, "content"),
                (2, "tool_use_id"),
            ] {
                let mut invalid = body.clone();
                invalid["messages"][index]["content"][0][field] = json!("wrong");
                assert!(identify(&invalid, config).is_none());
            }
            body["messages"][2]["content"][0]["is_error"] = json!(true);
            assert!(identify(&body, config).is_none());
        }
    }
}
