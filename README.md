# @lil-tech/harness-kit

Run Codex, Claude Code and Agent Client Protocol (ACP) tools from a Node.js app with one TypeScript session API. Stream text, observe tool calls, handle permission requests, cancel a turn, and resume a saved conversation.

For a Rust server, see the [Rust SDK](crates/harness-kit/README.md). It talks directly to the five CLIs over stdio and manages sessions with Tokio. [Compare Rust and TypeScript session latency](https://github.com/851-labs/lil-harness-kit/blob/main/docs/sdk-benchmark.md).

## Install

Use Node.js 22.14+ with ESM. Install the CLI you want to run and put its executable on `PATH`.

```sh
npm install @lil-tech/harness-kit
```

The manager, Codex and ACP adapters have no external runtime dependencies. For Claude Code, also install the official Claude Agent SDK.

```sh
npm install @anthropic-ai/claude-agent-sdk@^0.3.348
# TypeScript apps need Node types for the SDK declarations
npm install --save-dev @types/node
```

| Import | Use |
| --- | --- |
| `@lil-tech/harness-kit` | `createSessionManager`, shared types and `HarnessError` |
| `@lil-tech/harness-kit/codex` | `createCodex()` starts one app-server on demand and shares it across threads |
| `@lil-tech/harness-kit/claude-code` | `createClaudeCode()` runs a streaming SDK query per session |
| `@lil-tech/harness-kit/acp` | `acp({ command, args })` returns a factory for an ACP v1 agent over stdio (v0.8+) |

## Manage conversations

Application calls use the CLI's configured account and can incur charges.

```ts
import { createSessionManager } from "@lil-tech/harness-kit"
import { createCodex } from "@lil-tech/harness-kit/codex"

const manager = createSessionManager({ adapters: { codex: createCodex } })
try {
  const chat = manager.session({ agent: "codex", id: "chat-42", cwd: process.cwd() })
  const first = await chat.prompt("Where are the tests?").result
  if (first.status === "completed") {
    console.log(first.text)
    await chat.release() // Optional. The next prompt resumes this conversation.
    const next = await chat.prompt("Which one covers startup?").result
    if (next.status === "completed") console.log(next.text)
  }
} finally {
  await manager.close()
}
```

Keep one manager per account and trust boundary. Register factories, with `claude: createClaudeCode` for Claude Code. Each conversation uses an application ID, adapter name and absolute working directory. A manager remembers native references in memory. Supply a `SessionStore` with `load(key)`, `save(key, ref)` and `delete(key)` to resume across restarts.

Codex shares one server and keeps up to 32 idle threads. Claude Code and ACP default to one process per session and keep up to four idle sessions per adapter for 60 seconds. Override these defaults with `policies`. Active turns are exempt from eviction. Use `chat.subscribe(listener)` for events across turns, `chat.close()` to retire a handle and `manager.close()` on shutdown. A failed turn is never replayed automatically.

## OpenCode, Gemini CLI and Antigravity

Register each ACP command under a name you choose. Each name gets its own worker pool. This example shares one OpenCode process across chats and uses the default policy for the other agents.

```ts
import { createSessionManager } from "@lil-tech/harness-kit"
import { acp } from "@lil-tech/harness-kit/acp"

const manager = createSessionManager({
  adapters: {
    opencode: acp({ command: "opencode", args: ["acp"] }),
    gemini: acp({ command: "gemini", args: ["--acp"] }),
    antigravity: acp({ command: "agy", args: ["acp"], authMethod: "gemini-api-key" }),
  },
  policies: { opencode: { strategy: "shared" } },
})

try {
  const chat = manager.session({ agent: "opencode", id: "chat-42", cwd: process.cwd() })
  const turn = chat.prompt("Where are the tests?")
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }
  const result = await turn.result
  if (result.status === "failed") console.error(result.error.message)
} finally {
  await manager.close()
}
```

Only the selected CLI starts. Configure its credentials first. The Antigravity example uses `GEMINI_API_KEY`. For another setup, select an authentication method advertised by your CLI. See the [ACP guide](https://github.com/851-labs/lil-harness-kit/blob/main/docs/acp.md) for models, MCP servers, forms and resume support, and [benchmarks](https://harness-kit.lil.tech/#acp) for process trade-offs.

## Use a low-level adapter

Manage the native reference and process lifetime yourself with the same turn API.

```ts
import type { SessionOptions } from "@lil-tech/harness-kit"
import { createCodex } from "@lil-tech/harness-kit/codex"

const harness = createCodex()
const options: SessionOptions = { cwd: process.cwd() }

try {
  const session = await harness.start(options)
  const turn = session.prompt("What are the entry points in this repository?")
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }

  const result = await turn.result
  if (result.status === "failed") console.error(result.error.message)
  const ref = session.ref
  await session.close()

  if (result.status === "completed" && ref) {
    const restored = await harness.resume(ref, options)
    const next = await restored.prompt("Which one runs the tests?").result
    if (next.status === "completed") console.log(next.text)
  }
} finally {
  await harness.close()
}
```

To run the same example with Claude Code, replace the factory and its import.

```ts
import { createClaudeCode } from "@lil-tech/harness-kit/claude-code"

const harness = createClaudeCode()
```

For ACP, call the factory to own the process directly.

```ts
import { acp } from "@lil-tech/harness-kit/acp"

const createGemini = acp({ command: "gemini", args: ["--acp"] })
const harness = createGemini()
```

## Keep an existing protocol client

Already have a protocol client with rich prompts, approval replies or steering? Give `createSessionManager` a [typed provider](https://github.com/851-labs/lil-harness-kit/blob/codex/native-adapters/docs/managed-providers.md) to keep those controls while Kit handles worker lifetime, reconnection, idle eviction and recovery. You can also use the transport helpers directly.

These APIs are experimental and require a build from this branch.

- `/codex` provides `createCodexClient` for a framed app-server connection. Use `createCodexPool` to share initialized servers within one account and workspace.
- `/claude-code` provides `openClaudeCodeQuery` to manage the CLI child while keeping the official SDK query and its controls.
- `/acp` provides `acpStream` and `initializeAcp` for clients with custom capabilities, authentication and permission handlers.

See [native integrations](https://github.com/851-labs/lil-harness-kit/blob/codex/native-adapters/docs/native.md) for ownership, shutdown and recovery.

## Turn behavior

- Keep a session open for follow-ups. A second concurrent prompt in the same session returns a `busy` failure. Separate sessions can run in parallel.
- When using the low-level API, save `session.ref` once it becomes available. Store the workspace and account separately. Resuming a missing conversation fails explicitly.
- Read `turn.events` once or skip the stream and await `turn.result`. The result resolves to `completed`, `cancelled`, or `failed`. A backlog exceeding 2,048 unread events raises `overflow` for the stream reader.
- Pass an `AbortSignal` to `session.prompt(text, { signal })` or call `await turn.cancel()`. Await the result for the final outcome. Codex also offers `turn.steer?.(text)`.
- Supply `onPermission(request, signal)` to `manager.session`, `start` or `resume` for native approval requests. Resolve to `"allow-once"` or `"deny"`. Missing or failed handlers deny the request. Native CLI tool and sandbox settings still apply.
- ACP agents can also request form input through `onQuestion(request, signal)`. Return the reviewed answers or `null` to decline.
- Close the harness to release its sessions and processes.

[Source](https://github.com/851-labs/lil-harness-kit) · [Benchmarks](https://harness-kit.lil.tech/) · MIT
