//! Gemini GenerateContent SSE replay. Validate each prompt and every prior
//! answer, including across a new ACP process. Titles never advance a turn.

use super::{Api, Config, Scenario, input, protocol, text, tool};
use serde_json::{Value, json};
use std::fmt::Write;

pub(super) const TITLE_MODEL: &str = "gemini-3.1-flash-lite";

fn part(item: &Value) -> Option<&str> {
    if item.as_object()?.len() != 1 {
        return None;
    }
    item["text"].as_str()
}

fn single(item: &Value) -> Option<&str> {
    let [block] = item["parts"].as_array()?.as_slice() else {
        return None;
    };
    part(block)
}

pub(super) fn title(body: &Value, config: Config) -> Option<usize> {
    if !single(&body["systemInstruction"])?.starts_with("You are a conversation title generator.")
        || body.get("tools").is_some()
    {
        return None;
    }
    let [message] = body["contents"].as_array()?.as_slice() else {
        return None;
    };
    let prompt = single(message)?;
    let session = protocol::session_id(prompt)?;
    (message["role"] == "user"
        && (1..=config.sessions).contains(&session)
        && prompt == input(session, 1, config.history_bytes))
    .then_some(session)
}

fn antigravity_request(value: &str) -> Option<&str> {
    let (prompt, metadata) = value
        .strip_prefix("<USER_REQUEST>\n")?
        .split_once("\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: ")?;
    let (time, rest) = metadata.split_once(".\n</ADDITIONAL_METADATA>")?;
    if !timestamp(time)
        || !(rest.is_empty()
            || (rest.starts_with(
                "\n<USER_SETTINGS_CHANGE>\nThe user changed setting `Model Selection` ",
            ) && rest.ends_with("\n</USER_SETTINGS_CHANGE>")
                && rest.lines().count() == 4
                && !rest.contains("<USER_REQUEST>")))
    {
        return None;
    }
    Some(prompt)
}

fn timestamp(value: &str) -> bool {
    value.contains('T')
        && value
            .bytes()
            .all(|b| b.is_ascii_digit() || b"-+:TZ.".contains(&b))
}

fn restarted(value: &str) -> bool {
    let Some((time, notice)) = value
        .strip_prefix("The following is a <SYSTEM_MESSAGE> not actually sent by the user. It is provided by the system as important information to pay attention to.\n\n<SYSTEM_MESSAGE>\n[Message] timestamp=")
        .and_then(|v| v.split_once(" sender=system priority=MESSAGE_PRIORITY_LOW content=[Notice] "))
    else { return false };
    timestamp(time)
        && notice.starts_with(
            "All your subagents and background tasks have been stopped due to server restart.",
        )
        && notice.ends_with("please check on status and restart as needed.\n</SYSTEM_MESSAGE>")
        && notice.lines().count() == 2
        && !notice.contains("<USER_REQUEST>")
}

// Gemini publishes a qualified function. Antigravity dispatches lazy
// tools through a single function and records the receipt as a model turn.
fn mcp_call(api: Api, session: usize, turn: usize) -> Value {
    let echo = tool::arguments(session, turn);
    let args = if api == Api::Antigravity {
        json!({"ServerName":tool::SERVER, "ToolName":tool::NAME, "Arguments":echo})
    } else {
        echo
    };
    json!({"id": tool::call_id(session, turn), "name": api.mcp_name(), "args": args})
}

fn mcp_returned(api: Api, session: usize, turn: usize, call: &Value, result: &Value) -> bool {
    let Some([part]) = call["parts"].as_array().map(Vec::as_slice) else {
        return false;
    };
    if part["functionCall"] != mcp_call(api, session, turn)
        || part
            .get("thoughtSignature")
            .is_some_and(|value| !value.is_string())
        || !part.as_object().is_some_and(|fields| {
            fields
                .keys()
                .all(|k| matches!(k.as_str(), "functionCall" | "thoughtSignature"))
        })
    {
        return false;
    }
    let receipt = tool::result(session, turn);
    let (role, output) = if api == Api::Antigravity {
        ("model", receipt)
    } else {
        (
            "user",
            format!("<untrusted_context>\n{receipt}\n</untrusted_context>"),
        )
    };
    result["role"] == role
        && result["parts"]
            == json!([{"functionResponse":{
                "id":tool::call_id(session,turn), "name":api.mcp_name(), "response":{"output":output}
            }}])
}

pub(super) fn identify(body: &Value, config: Config) -> Option<(usize, usize, bool)> {
    if config.scenario == Scenario::Tool {
        return None;
    }
    let mcp = config.scenario == Scenario::Mcp;
    if mcp
        && !body["tools"].as_array()?.iter().any(|t| {
            t["functionDeclarations"]
                .as_array()
                .is_some_and(|decls| decls.iter().any(|f| f["name"] == config.api.mcp_name()))
        })
    {
        return None;
    }
    if mcp
        && config.api == Api::Antigravity
        && !body["systemInstruction"]["parts"]
            .as_array()?
            .iter()
            .any(|s| {
                s["text"]
                    .as_str()
                    .is_some_and(|text| text.contains("\n# bench\nLazy:\nbench_echo\n"))
            })
    {
        return None;
    }
    let mut returned = false;
    let mut session = None;
    let mut prompts = 0;
    let mut replies = 0;
    let mut restart_at = 0;
    let mut messages = body["contents"].as_array()?.iter();
    while let Some(message) = messages.next() {
        match message["role"].as_str()? {
            "user" => {
                let value = if config.api == Api::Antigravity {
                    let value = single(message)?;
                    if prompts > 1
                        && prompts == replies + 1
                        && prompts != restart_at
                        && restarted(value)
                    {
                        restart_at = prompts;
                        continue;
                    }
                    antigravity_request(value)?
                } else {
                    match message["parts"].as_array()?.as_slice() {
                        [context, block]
                            if prompts == 0
                                && part(context)?.starts_with("<session_context>\n")
                                && part(context)?.ends_with("</session_context>") =>
                        {
                            part(block)?
                        }
                        [block] => part(block)?,
                        _ => return None,
                    }
                };
                let id = protocol::session_id(value)?;
                if prompts != replies
                    || id == 0
                    || *session.get_or_insert(id) != id
                    || value != input(id, prompts + 1, config.history_bytes)
                {
                    return None;
                }
                prompts += 1;
            }
            "model" => {
                if prompts != replies + 1 {
                    return None;
                }
                if mcp && !returned {
                    if !mcp_returned(config.api, session?, prompts, message, messages.next()?) {
                        return None;
                    }
                    returned = true;
                    continue;
                }
                returned = false;
                if single(message)? != text(session?, prompts, config.reply_bytes) {
                    return None;
                }
                replies += 1;
            }
            _ => return None,
        }
    }
    (prompts == replies + 1).then_some((session?, prompts, returned))
}

pub(super) fn stream(
    model: &str,
    session: usize,
    turn: usize,
    config: Config,
    call: bool,
) -> String {
    if call {
        let reply = json!({
            "candidates":[{"content":{"role":"model","parts":[{"functionCall":mcp_call(config.api,session,turn)}]},"index":0,"finishReason":"STOP"}],
            "modelVersion":model, "responseId":format!("replay-{session}-{turn}-call"),
            "usageMetadata":{"promptTokenCount":200,"candidatesTokenCount":5,"totalTokenCount":205}
        });
        return format!("data: {reply}\n\n");
    }
    let mut data = String::new();
    let answer = if turn == 0 {
        format!("Benchmark {session}")
    } else {
        text(session, turn, config.reply_bytes)
    };
    let mut parts = protocol::chunks(&answer, config.chunk_bytes).peekable();
    while let Some(delta) = parts.next() {
        let mut reply = json!({
            "candidates":[{"content":{"role":"model","parts":[{"text":delta}]},"index":0}],
            "modelVersion":model, "responseId":format!("replay-{session}-{turn}")
        });
        if parts.peek().is_none() {
            reply["candidates"][0]["finishReason"] = json!("STOP");
            reply["usageMetadata"] =
                json!({"promptTokenCount":200,"candidatesTokenCount":5,"totalTokenCount":205});
        }
        writeln!(data, "data: {reply}\n").unwrap();
    }
    data
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mcp_checks_each_agents_catalog_transcript_and_receipt() {
        for api in [Api::Gemini, Api::Antigravity] {
            let config = Config {
                api,
                scenario: Scenario::Mcp,
                turns: 2,
                ..Config::default()
            };
            let prompt = |turn| {
                let text = input(2, turn, 0);
                if api == Api::Gemini {
                    return text;
                }
                format!(
                    "<USER_REQUEST>\n{text}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-17T00:00:00Z.\n</ADDITIONAL_METADATA>"
                )
            };
            let mut body = json!({
                "tools":[{"functionDeclarations":[{"name":api.mcp_name()}]}],
                "systemInstruction":{"parts":[{"text":"<mcp_servers>\n# bench\nLazy:\nbench_echo\n</mcp_servers>"}]},
                "contents":[{"role":"user","parts":[{"text":prompt(1)}]}],
            });
            assert_eq!(identify(&body, config), Some((2, 1, false)));
            let sse = stream(api.model(), 2, 1, config, true);
            let value: Value = serde_json::from_str(sse.strip_prefix("data: ").unwrap()).unwrap();
            let call = &value["candidates"][0]["content"];
            let (role, output) = match api {
                Api::Gemini => (
                    "user",
                    "<untrusted_context>\nbench-receipt-0002-0001\n</untrusted_context>",
                ),
                _ => ("model", "bench-receipt-0002-0001"),
            };
            let function = &call["parts"][0]["functionCall"];
            assert_eq!(function["id"], "call_2_1");
            assert_eq!(function["name"], api.mcp_name());
            if api == Api::Antigravity {
                assert_eq!(
                    function["args"],
                    json!({"Arguments":{"session":2,"turn":1},"ServerName":"bench","ToolName":"bench_echo"})
                );
            } else {
                assert_eq!(function["args"], tool::arguments(2, 1));
            }
            let result = json!({"role":role,"parts":[{"functionResponse":{"id":"call_2_1","name":api.mcp_name(),"response":{"output":output}}}]});
            body["contents"]
                .as_array_mut()
                .unwrap()
                .extend([call.clone(), result]);
            assert_eq!(identify(&body, config), Some((2, 1, true)));
            body["contents"].as_array_mut().unwrap().extend([
                json!({"role":"model","parts":[{"text":text(2,1,0)}]}),
                json!({"role":"user","parts":[{"text":prompt(2)}]}),
            ]);
            assert_eq!(identify(&body, config), Some((2, 2, false)));
            for path in [
                "/tools/0/functionDeclarations/0/name",
                "/contents/1/parts/0/functionCall/id",
                "/contents/1/parts/0/functionCall/args",
                "/contents/2/role",
                "/contents/2/parts/0/functionResponse/name",
                "/contents/2/parts/0/functionResponse/response/output",
                "/contents/3/parts/0/text",
            ] {
                let mut broken = body.clone();
                *broken.pointer_mut(path).unwrap() = json!("wrong");
                assert_eq!(identify(&broken, config), None, "{path}");
            }
            if api == Api::Antigravity {
                body["systemInstruction"] = Value::Null;
                assert_eq!(identify(&body, config), None);
            }
        }
    }

    #[test]
    fn full_gemini_transcript_required() {
        let config = Config {
            api: Api::Gemini,
            history_bytes: 80,
            ..Default::default()
        };
        let mut body = json!({"contents":[
            {"role":"user","parts":[{"text":"<session_context>\ncontext\n</session_context>"},{"text":input(2,1,80)}]},
            {"role":"model","parts":[{"text":text(2,1,0)}]},
            {"role":"user","parts":[{"text":input(2,2,80)}]}
        ]});
        assert_eq!(identify(&body, config), Some((2, 2, false)));
        for (index, value) in [(0, input(2, 1, 0)), (1, text(1, 1, 0)), (2, input(1, 2, 0))] {
            let mut broken = body.clone();
            broken["contents"][index]["parts"] = json!([{"text":value}]);
            assert_eq!(identify(&broken, config), None);
        }
        body["contents"][2]["parts"]
            .as_array_mut()
            .unwrap()
            .push(json!({"text":"extra"}));
        assert_eq!(identify(&body, config), None);
    }

    #[test]
    fn antigravity_separates_titles_and_conversation() {
        let config = Config {
            api: Api::Antigravity,
            sessions: 2,
            ..Default::default()
        };
        let prompt = input(1, 1, 0);
        let title_request = json!({"systemInstruction":{"parts":[{"text":"You are a conversation title generator."}]},"contents":[{"role":"user","parts":[{"text":prompt}]}]});
        assert_eq!(title(&title_request, config), Some(1));
        assert_eq!(identify(&title_request, config), None);
        let message = format!(
            "<USER_REQUEST>\n{prompt}\n</USER_REQUEST>\n<ADDITIONAL_METADATA>\nThe current local time is: 2026-12-17T00:00:00Z.\n</ADDITIONAL_METADATA>"
        );
        let mut body = json!({"contents":[{"role":"user","parts":[{"text":message}]}]});
        assert_eq!(identify(&body, config), Some((1, 1, false)));
        assert_eq!(title(&body, config), None);
        body["contents"][0]["parts"][0]["text"] = json!(format!("{message}\nextra"));
        assert_eq!(identify(&body, config), None);
    }
}
