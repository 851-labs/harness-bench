# Harness Kit for Rust

Run Codex, Claude Code, OpenCode, Gemini CLI and Antigravity from a Tokio application. The crate speaks each CLI's stdio protocol directly. It owns worker lifetimes, routes streamed events by session, and can resume a conversation after its worker exits.

Use Rust 1.88+ and install the CLIs you need. Add the crate to your server's `Cargo.toml` from a sibling checkout.

```toml
[dependencies]
harness-kit = { path = "../lil-harness-kit/crates/harness-kit" }
tokio = { version = "1", features = ["rt-multi-thread", "macros"] }
serde_json = "1" # for storing session references as JSON
```

## Manage chats

Build one `SessionManager` per account and trust boundary. Keep it in application state. Clones share the same sessions and processes. Registration is lazy, so the first prompt starts only the selected CLI.

```no_run
use harness_kit::{Agent, Error, Event, Result, SessionManager, SessionRef};

fn clients(account: &str) -> Result<SessionManager> {
    SessionManager::builder()
        .register("codex", Agent::codex().scope(account))
        .register("claude", Agent::claude_code().scope(account))
        .register("opencode", Agent::opencode().scope(account))
        .register("gemini", Agent::gemini().scope(account))
        .register("antigravity", Agent::antigravity().scope(account))
        .build()
}

async fn ask(agents: &SessionManager, message: &str) -> Result<Option<SessionRef>> {
    let chat = agents.session("codex", "chat-42", "/srv/workspaces/demo")?;
    let mut turn = chat.prompt(message)?;

    loop {
        match turn.next_event().await {
            Ok(Some(event)) => {
                if let Event::TextDelta { text } = event.as_ref() {
                    print!("{text}");
                }
            }
            Ok(None) => break,
            Err(Error::Lagged(_)) => break, // recover the full text below
            Err(error) => return Err(error),
        }
    }
    let reply = turn.result().await?;
    // Replace the streamed draft with reply.text and persist reply.reference.
    Ok(reply.reference.clone())
}

#[tokio::main]
async fn main() -> Result<()> {
    let agents = clients("account-7")?;
    let result = ask(&agents, "Where are the tests?").await;
    // In a server, close only on shutdown.
    let shutdown = agents.close().await;
    result?;
    shutdown
}
```

For one agent, `Client::new(Agent::codex())?` has the same lifecycle and budget controls. Use `client.start(cwd).await?` to open a fresh session immediately, `client.resume(&saved).await?` to reopen it, or `client.session(key, cwd)?` for lazy access by application key.

## Reconnect and recover

- Each chat admits one turn at a time. A second prompt returns `Error::Busy`. A disconnected reader can drop its `Turn` without cancelling the work. `chat.active_turn()` subscribes to **future** events on that turn. Keep a `turn.control()` in a background task to collect the final result even if every reader disconnects.
- Use `control.cancel()` followed by `control.result().await`. A completion in flight can win the race. Codex also supports `control.steer("additional context").await`. A control handle cannot affect the next turn.
- `turn.next_event()` yields text, reasoning, tool activity, file changes and token usage when the CLI reports them. Events serialize with the TypeScript SDK's event names. `Error::Lagged(n)` affects one reader. The full text remains available through `result()`. A cancelled turn can have partial text.
- Persist the latest confirmed `SessionRef` in an account-scoped store. Keep the CLI's transcript directory across restarts. A reference contains an ID, agent name, protocol, scope and canonical workspace path. It carries no transcript. Read it from trusted storage before opening the key in a fresh manager.

```no_run
use harness_kit::{Result, Session, SessionManager, SessionRef};

fn reopen(agents: &SessionManager, stored: &[u8]) -> Result<Session> {
    let saved: SessionRef = serde_json::from_slice(stored)?;
    agents.restore("codex", "chat-42", "/srv/workspaces/demo", &saved)
}
```

If a worker dies mid-turn, the SDK reports the failure and never resubmits the prompt. A later explicit prompt can resume a confirmed transcript. Verify side effects before retrying a failed operation. A missing transcript, changed identity or ambiguous first turn cannot silently create a fresh conversation. For multiple server replicas, ensure a single owner of each chat and persist your own request IDs and outcomes.

## Pick an ACP model

Set the registration default with `Agent::opencode().model("provider/model")`. On a loaded, idle ACP chat, `chat.models()` returns the current model and the choices advertised by that CLI. Use a model ID from this list. Selection is exclusive with prompts and survives worker eviction for this chat key. Store the preference separately if it must survive a server restart.

```no_run
use harness_kit::{Result, Session};

async fn choose(chat: &Session, choice: &str) -> Result<()> {
    if let Some(models) = chat.models() {
        for model in models.available {
            println!("{} ({})", model.name, model.id);
        }
    }
    chat.select_model(choice).await
}
```

## Permissions and tools

Permission requests default to denial. Pass a callback on a `Prompt` to make one-shot decisions. The callback can await a user's decision. Correlate it with the authenticated account, turn, session and request. It can run concurrently with other requests and be dropped after cancellation, withdrawal or timeout.

```no_run
use harness_kit::{Action, Decision, Prompt, Request, Result, Session, Turn};

fn send(chat: &Session, review: fn(&Request) -> bool) -> Result<Turn> {
    let prompt = Prompt::new("Run the unit tests").on_request(move |request| async move {
        match request.action {
            Action::Command if review(&request) => Decision::AllowOnce,
            _ => Decision::Deny,
        }
    });
    chat.prompt(prompt)
}
```

Inspect the native `request.details` before allowing anything. `Decision::Answer` supplies a form or question response. `Decision::ToolResult` replies to a host tool registered in `Agent::dynamic_tools` for Codex. ACP clients can pass MCP descriptors in `Agent::mcp_servers`. The SDK declines unsupported requests and never selects a permanent permission grant.

**The CLI can perform actions without asking the callback.** Codex starts with a read-only sandbox and on-request approvals. Claude Code and ACP agents use their own configured policies. Enforce workspace and OS isolation separately. Agent configuration, executables, flags, paths, MCP servers and environment variables are trusted server inputs. The default environment inherits a snapshot of the host process. For a multi-user server use `env_clear()`, supply an explicit environment and isolate credential and transcript directories per account. `scope` checks reference identity only. CLI stderr is discarded unless `inherit_stderr` is enabled. Agent messages and tool output may contain secrets.

## Process policy

| Agent | Transport | Default placement | Warm sessions |
| --- | --- | --- | --- |
| Codex | `codex app-server` | Shared | 32 idle threads |
| Claude Code | `claude` stream JSON | Per session, required | 4 idle for 60 s |
| OpenCode | `opencode acp` | Per session | 4 idle for 60 s |
| Gemini CLI | `gemini --acp` | Per session | 4 idle for 60 s |
| Antigravity | `agy acp` | Per session | 4 idle for 60 s |

Choose a policy before registering the agent. Share only among mutually trusted sessions on a CLI that supports multiplexing. A shared worker failure affects every in-flight turn on it.

```rust
use harness_kit::{Agent, Client, Placement};

let mut agent = Agent::opencode();
agent.policy.placement = Placement::Pool(2);
agent.policy.max_idle = 8;
agent.limits.workers = 2;
let client = Client::new(agent)?;
# Ok::<(), harness_kit::Error>(())
```

- `Placement` also supports `Shared`, `PerWorkspace` and `PerSession`. The manager evicts least-recently-used idle sessions first. Active turns are exempt. `max_idle = 0` releases each binding after its turn. `chat.release().await` releases a binding while keeping the application key. `chat.close().await` retires the key and its clones. Neither operation deletes the CLI's transcript.
- On the managed Codex child, the SDK sets `thread_unload_delay_secs=0` and waits for `thread/closed` before reusing a released ID. This keeps the manager in charge of the idle window and leaves the user's Codex settings file untouched.
- Default limits per registration are 1,024 application keys and 32 workers. Close retired chats to free keys. Each turn has a 512-event subscription buffer and a 16 MiB output budget including event overhead. Frames are capped at 8 MiB with bounded queues. Inspect `client.stats()` for admission and worker counts.
- Defaults allow 45 s for startup, 30 min per turn, 120 s per permission decision, 5 s to interrupt and 3 s for shutdown steps. An unconfirmed interrupt or a corrupt protocol stream invalidates the worker. `manager.close().await` stops admission, cancels active turns and waits for process cleanup. On Unix the SDK starts a private process group for each worker. Descendants that start a separate group require external supervision.
- For another ACP v1 command, use `Agent::acp("binary").arg("acp")`. Set `auth_method` only when required by the configured agent. The adapter negotiates model selection, close and resume capabilities. A CLI without load or resume yields no durable reference. A CLI without a close method may retain resources until its process exits.
- `Status::Completed` means the agent reported completion. Check tool results as well. Some agents, including Antigravity, can report an executor error as ordinary text. Antigravity can also discover configured tools after it has opened a session.

## Measure session latency

[Compare the Rust and TypeScript session managers](https://github.com/851-labs/lil-harness-kit/blob/main/docs/sdk-benchmark.md) on all five CLIs. The paired benchmark measures time to first text on fresh and warm workers, then throughput across four simultaneous chats.

## Try it locally

From the repository root, the example streams one live turn and accepts Ctrl-C. It uses the CLI's configured account and can incur charges.

```sh
cargo run --locked -p harness-kit --example chat -- codex "Where are the tests?"
```

The default SDK tests use scripted peers. The optional replay suite runs the installed CLIs with isolated homes and local model replies. The MCP checks use the compiled benchmark binary as an echo server. Set `HARNESS_BENCH_BIN` to its path if using a custom target directory.

```sh
cargo test --locked -p harness-kit
cargo build --locked --bin harness-bench
cargo test --locked -p harness-bench --bin harness-bench sdk_replay:: -- --ignored --test-threads=1
```
