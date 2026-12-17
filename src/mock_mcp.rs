//! Minimal stdio MCP fixture. The parent starts the same binary in a separate
//! process. Keep stdout exclusively for newline-delimited JSON-RPC.

use std::io::{self, BufRead, Read, Write};

use harness_bench_replay::tool;
use serde_json::{Value, json};

pub const ARG: &str = "__bench_mcp";

fn respond(request: &Value) -> Option<Value> {
    let id = request.get("id")?;
    let params = &request["params"];
    let error = |code: i32, message: &str| {
        Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":code,"message":message}}))
    };
    let result = match request["method"].as_str()? {
        "initialize" => json!({
            "protocolVersion": params["protocolVersion"].as_str().unwrap_or("2025-06-18"),
            "serverInfo":{"name":"harness-bench", "version":env!("CARGO_PKG_VERSION")},
            "capabilities":{"tools":{}}
        }),
        "ping" => json!({}),
        "tools/list" => json!({"tools":[{
            "name":tool::NAME, "description":tool::DESCRIPTION, "inputSchema":tool::schema(),
            "annotations":{"readOnlyHint":true,"destructiveHint":false,"openWorldHint":false}
        }]}),
        "tools/call" if params["name"] == tool::NAME => {
            let Some(text) = tool::execute(&params["arguments"]) else {
                return error(-32602, "invalid benchmark arguments");
            };
            json!({"content":[{"type":"text","text":text}],"isError":false})
        }
        "resources/list" => json!({"resources":[]}),
        "resources/templates/list" => json!({"resourceTemplates":[]}),
        "prompts/list" => json!({"prompts":[]}),
        _ => return error(-32601, "unknown benchmark method"),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result": result}))
}

pub fn serve() -> io::Result<()> {
    let mut reader = io::stdin().lock();
    let mut writer = io::stdout().lock();
    let mut line = Vec::new();
    loop {
        line.clear();
        if (&mut reader)
            .take(1024 * 1024)
            .read_until(b'\n', &mut line)?
            == 0
        {
            return Ok(());
        }
        if !line.ends_with(b"\n") {
            return Err(io::Error::other("invalid or oversized MCP frame"));
        }
        if let Some(reply) = respond(&serde_json::from_slice(&line)?) {
            writeln!(writer, "{reply}")?;
            writer.flush()?;
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fixture_only_accepts_known_requests() {
        assert!(respond(&json!({"method":"notifications/initialized"})).is_none());
        let mut request = json!({"id":3,"method":"tools/call","params":{
            "name":"bench_echo","arguments":{"session":2,"turn":3}
        }});
        let response = respond(&request).unwrap();
        assert_eq!(response["id"], 3);
        assert_eq!(response["result"]["content"][0]["text"], tool::result(2, 3));
        request["params"]["arguments"]["extra"] = json!(0);
        assert_eq!(respond(&request).unwrap()["error"]["code"], -32602);
        request["params"]["name"] = json!("unsupported");
        assert_eq!(respond(&request).unwrap()["error"]["code"], -32601);
    }
}
