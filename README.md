# @lil-tech/harness-kit

Run Codex and Claude Code from a Node.js app with one TypeScript session API. Stream text, observe tool calls, handle permission requests, cancel a turn, and resume a saved conversation.

## Install

Use Node.js 22.14+ with ESM and the native `codex` or `claude` executable on PATH.

```sh
npm install @lil-tech/harness-kit
```

The shared API and Codex adapter have no external runtime dependencies. For Claude Code, also install the official Claude Agent SDK.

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

Codex shares one server and keeps up to 32 idle threads. Claude Code runs one process per active session and keeps up to four idle processes for 60 seconds. Override these defaults with `policies`. Active turns are exempt from eviction. Use `chat.subscribe(listener)` for events across turns, `chat.close()` to retire a handle and `manager.close()` on shutdown. A failed turn is never replayed automatically.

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

## Turn behavior

- Keep a session open for follow-ups. A second concurrent prompt in the same session returns a `busy` failure. Separate sessions can run in parallel.
- When using the low-level API, save `session.ref` once it becomes available. Store the workspace and account separately. Resuming a missing conversation fails explicitly.
- Read `turn.events` once or skip the stream and await `turn.result`. The result resolves to `completed`, `cancelled`, or `failed`. A backlog exceeding 2,048 unread events raises `overflow` for the stream reader.
- Pass an `AbortSignal` to `session.prompt(text, { signal })` or call `await turn.cancel()`. Await the result for the final outcome. Codex also offers `turn.steer?.(text)`.
- Supply `onPermission(request, signal)` to `manager.session`, `start` or `resume` for native approval requests. Resolve to `"allow-once"` or `"deny"`. Missing or failed handlers deny the request. Native CLI tool and sandbox settings still apply.
- Close the harness to release its sessions and processes.

[Source](https://github.com/851-labs/lil-harness-kit) · [Benchmarks](https://harness-kit.lil.tech/) · MIT
