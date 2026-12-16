//! The subset of the Responses API used by the text-only lifecycle workload.

use serde_json::{Value, json};
use std::fmt::Write;

const PREFIX: &str = "replay:harness-bench-";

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

/// Reconstruct the turn from the transcript. In particular, an empty history
/// on a resumed thread must never produce the expected follow-up answer.
pub fn identify(body: &Value, history_bytes: usize) -> Option<(usize, usize)> {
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
                let id = text
                    .lines()
                    .next()?
                    .strip_prefix(PREFIX)?
                    .parse::<usize>()
                    .ok()?;
                if id == 0
                    || text != input(id, prompts + 1, history_bytes)
                    || prompts != replies
                    || *session.get_or_insert(id) != id
                {
                    return None;
                }
                prompts += 1;
            }
            Some("assistant") => {
                let parts = item["content"].as_array()?;
                let text = parts
                    .iter()
                    .map(|p| p["text"].as_str())
                    .collect::<Option<String>>()?;
                replies += 1;
                if replies != prompts || text != answer(session?, replies) {
                    return None;
                }
            }
            _ => {}
        }
    }
    (prompts == replies + 1).then_some((session?, prompts))
}

/// Emit two deltas without sleeps. IDs are unique within a trial and stable
/// across policies, so streaming clients get the same work on every run.
pub fn stream(model: &str, session: usize, turn: usize) -> String {
    let id = format!("resp_{session}_{turn}");
    let item_id = format!("msg_{session}_{turn}");
    let text = answer(session, turn);
    let mut output = String::new();
    let mut emit = |event: Value| {
        let name = event["type"].as_str().unwrap();
        writeln!(output, "event: {name}\ndata: {event}\n").unwrap();
    };
    emit(json!({
        "type": "response.created",
        "response": {"id": id, "object": "response", "model": model, "status": "in_progress", "output": []}
    }));
    let mut item = json!({
        "id": item_id, "type": "message", "role": "assistant", "status": "in_progress", "content": []
    });
    emit(json!({"type":"response.output_item.added", "output_index":0, "item":item}));
    let (first, second) = text.split_at(16);
    for delta in [first, second] {
        emit(json!({
            "type":"response.output_text.delta", "item_id":item_id,
            "output_index":0, "content_index":0, "delta":delta
        }));
    }
    emit(json!({
        "type":"response.output_text.done", "item_id":item_id,
        "output_index":0, "content_index":0, "text":text
    }));
    item["status"] = json!("completed");
    item["content"] = json!([{"type":"output_text", "text":text, "annotations":[]}]);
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
        assert_eq!(identify(&body, 16384), Some((3, 2)));
        body["input"][0] = user(&input(3, 1, 16383));
        assert_eq!(identify(&body, 16384), None);
    }

    #[test]
    fn follow_up_requires_the_same_session_and_the_exact_history() {
        let mut body = json!({"stream":true, "input":[
            user("<environment_context>"), user(&prompt(3)),
            {"role":"assistant","content":[{"type":"output_text","text":answer(3,1)}]},
            user(&prompt(3))
        ]});
        assert_eq!(identify(&body, 0), Some((3, 2)));
        body["input"][3] = user(&prompt(2));
        assert_eq!(identify(&body, 0), None);
        body["input"][3] = user(&prompt(3));
        body["input"][2]["content"][0]["text"] = json!(answer(3, 2));
        assert_eq!(identify(&body, 0), None);
        body["input"].as_array_mut().unwrap().remove(2);
        assert_eq!(identify(&body, 0), None);
    }

    #[test]
    fn unrelated_text_cannot_match_a_marker_earlier_in_the_transcript() {
        let mut body = json!({"stream":true, "input":[user(&prompt(1)), user("unrelated text")]});
        assert_eq!(identify(&body, 0), None);
        body["input"].as_array_mut().unwrap().pop();
        body["input"][0]["content"]
            .as_array_mut()
            .unwrap()
            .push(json!({"text":"extra"}));
        assert_eq!(identify(&body, 0), None);
        body["input"] = json!([user(&prompt(1))]);
        body["stream"] = json!(false);
        assert_eq!(identify(&body, 0), None);
    }

    #[test]
    fn stream_contains_matching_deltas_and_output() {
        let events: Vec<Value> = stream("model", 8, 4)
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
