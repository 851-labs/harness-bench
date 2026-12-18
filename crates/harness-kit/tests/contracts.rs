use harness_kit::{
    Agent, Client, Event, Session, SessionManager, ToolStatus, Turn, TurnControl, Usage,
};
use serde_json::{json, to_value};

#[test]
fn normalized_events_match_typescript_consumers() {
    for (event, wire) in [
        (
            Event::TextDelta { text: "hi".into() },
            json!({"type":"text.delta","text":"hi"}),
        ),
        (
            Event::ReasoningDelta { text: "x".into() },
            json!({"type":"reasoning.delta","text":"x"}),
        ),
        (
            Event::Usage(Usage {
                input_tokens: 10,
                output_tokens: 2,
            }),
            json!({"type":"usage","inputTokens":10,"outputTokens":2}),
        ),
        (
            Event::ToolStarted {
                id: "1".into(),
                name: "read".into(),
                input: json!({}),
            },
            json!({"type":"tool.started","id":"1","name":"read","input":{}}),
        ),
        (
            Event::ToolFinished {
                id: "1".into(),
                status: ToolStatus::Success,
                output: json!(true),
            },
            json!({"type":"tool.finished","id":"1","outcome":"success","output":true}),
        ),
        (
            Event::FileChange {
                id: "2".into(),
                path: "x".into(),
                old_text: None,
                new_text: "new".into(),
            },
            json!({"type":"file.change","id":"2","path":"x","oldText":null,"newText":"new"}),
        ),
    ] {
        assert_eq!(to_value(event).unwrap(), wire);
    }
}

#[test]
fn server_handles_can_be_sent_across_tasks() {
    fn check<T: Send + Sync + 'static>() {}
    check::<Agent>();
    check::<Client>();
    check::<SessionManager>();
    check::<Session>();
    check::<Turn>();
    check::<TurnControl>();
}

#[test]
fn invalid_models_and_ambiguous_tools_are_rejected_at_registration() {
    use harness_kit::Error;
    let mut malformed = Agent::codex();
    malformed.dynamic_tools.push(json!({"name":"echo"}));
    let mut duplicate = Agent::codex();
    let tool = json!({"name":"echo", "description":"Echo", "inputSchema":{"type":"object"}});
    duplicate.dynamic_tools = vec![tool.clone(), tool];
    let mut servers = Agent::opencode();
    servers.mcp_servers = vec![
        json!({"type":"http", "name":"x", "url":"http://localhost"}),
        json!({"name":"x", "command":"echo"}),
    ];
    let mut transport = Agent::gemini();
    transport
        .mcp_servers
        .push(json!({"type":"missing", "name":"x"}));
    for bad in [
        malformed,
        duplicate,
        servers,
        transport,
        Agent::codex().model(" "),
    ] {
        assert!(matches!(Client::new(bad), Err(Error::Invalid(_))));
    }
}
