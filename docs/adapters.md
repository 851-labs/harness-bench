# Low-level TypeScript adapters

Start with the [session manager](session-manager.md) for automatic reuse, eviction and resume. The factories below are also available directly for applications that already manage native sessions.

Use the same application code for a Codex thread or a Claude Code conversation. The application owns workspace selection, account boundaries, UI and storage. The adapter owns the process, the native conversation and the current turn.

| Import path | API | External runtime dependencies |
| --- | --- | --- |
| [`@lil-tech/harness-kit`](../packages/harness-kit/src/index.ts) | `createSessionManager`, shared types and `HarnessError` | None |
| [`@lil-tech/harness-kit/codex`](../packages/harness-kit/src/codex/index.ts) | `createCodex(options?)` | None |
| [`@lil-tech/harness-kit/claude-code`](../packages/harness-kit/src/claude-code/index.ts) | `createClaudeCode(options?)` | [Claude Agent SDK](https://code.claude.com/docs/en/agent-sdk/typescript) |

Install `@lil-tech/harness-kit` once. Import shared types from the package root and each adapter from its own ESM subpath. Use Node.js 22.14+ and install the native `codex` or `claude` executable on PATH, or supply `executable` explicitly.

```sh
bun add @lil-tech/harness-kit
# For Claude Code, add the optional SDK peer
bun add @anthropic-ai/claude-agent-sdk@^0.3.348
```

Apps can use the adapters without Rust, the benchmark bridge or an Effect runtime. The SDK brings its own peer and optional dependencies. TypeScript apps using Claude Code need `@types/node` for the SDK declarations. To develop the package in this repository, run `bun install --frozen-lockfile && bun run build` at the root.

## A conversation

This is application code. It can use the CLI's configured account, tools and model. Use [local replay](methodology.md#typescript-drivers) for offline experiments.

```ts
import { createClaudeCode } from "@lil-tech/harness-kit/claude-code"

const harness = createClaudeCode()
const options = { cwd: process.cwd() }

try {
  const session = await harness.start(options)
  const turn = session.prompt("Where are the tests?")
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }

  const result = await turn.result
  if (result.status === "failed") console.error(result.error)
  const saved = session.ref
  await session.close()

  if (result.status === "completed" && saved) {
    const restored = await harness.resume(saved, options)
    const next = restored.prompt("Which test covers startup?")
    const answer = await next.result
    if (answer.status === "completed") console.log(answer.text)
  }
} finally {
  await harness.close()
}
```

Keep a session open for ordinary follow-ups. Use `close()` and `resume()` when releasing resources between turns. An opened session has a native `id`. The persistable `ref` is initially null for fresh conversations. The adapter exposes it after a successful turn or a successful resume. Claude can also report lost transcript writes, in which case the adapter clears the reference.

Save the JSON pair `{ agent, id }` alongside your own workspace and profile identifiers. Validate references from storage and restore in the same workspace and account. If a resume fails, let the user choose whether to start over. No prompt is automatically resubmitted after transport failure.

## Ownership and parallelism

- Each `createCodex()` lazily starts one [Codex app-server](https://learn.chatgpt.com/docs/app-server). Call `prewarm()` to initialize it early. Compatible sessions share the server. Closing one session unsubscribes its thread. Closing the harness shuts down its server. A later start on a still-open harness can launch a fresh server after a crash. Existing sessions stay failed.
- Each Claude Code session owns one streaming SDK query and one CLI process. Close the session to stop it. A single harness can supervise multiple sessions.
- A second simultaneous `prompt()` on the same session yields a failed turn with code `busy`. Use separate sessions for parallel work. Each local turn ID is distinct from the session ID and any native turn ID.
- Create separate harness instances for different accounts, environments and trust boundaries. Both factories snapshot the current environment by default. A supplied `env` replaces that snapshot. Include PATH when using executable names. Both accept `model` and an optional `onSpawn(pid)` hook for observing initialized processes.
- Use `await harness.close()` in a `finally` block. Closing a session or a harness is idempotent. Closing a session keeps its saved history in the agent's store.

## Turns

`session.prompt(text, { signal })` returns immediately. The signal passed to `start` or `resume` only cancels opening. Pass a signal to the prompt to cancel that turn. You can also call `await turn.cancel()`. Await `turn.result` for the terminal outcome. A normal completion can win a cancellation race. Failure to confirm a stop or loss of the process yields a failure.

`turn.steer?.(text)` targets the current Codex turn with the expected native turn ID. It resolves to `accepted` or `too-late`. Check the method exists before offering steering in a UI. Claude has no steering method in this version.

| Event | Data |
| --- | --- |
| `text.delta` | Incremental assistant text |
| `tool.started` | Native call ID, name and input |
| `tool.finished` | Native call ID, outcome and optional output |
| `usage` | Input and output token counts as reported by that provider |

The event stream has one reader. You may ignore it or leave a loop early and still await the result. The adapter keeps reading the provider. A backlog over 2,048 unread events raises `overflow` for the reader. `turn.result` remains independent. Text includes top-level assistant output across tool rounds. Tool payloads are provider-specific. Providers report usage at different points, so avoid summing every update.

An open failure rejects with a `HarnessError`. A turn resolves once to `completed` with text, `cancelled`, or `failed` with a code and message. See [the full type contract](../packages/harness-kit/src/core/index.ts) and [a type-checked consumer](../tests/adapters/contract.ts).

## Permissions

The callback runs only when the native CLI asks. Keep the CLI's own sandbox, tool list and workspace policy configured for the application. An omitted, rejected or invalid callback denies the request. A pending UI should dismiss when its signal aborts.

```ts
import type { SessionOptions } from "@lil-tech/harness-kit"

const options: SessionOptions = {
  cwd: process.cwd(),
  async onPermission(request, signal) {
    // Replace with your own one-action confirmation UI.
    console.log(request.action, request.description, signal.aborted)
    return "deny"
  },
}
```

The only affirmative answer is `"allow-once"`. The adapters grant no persistent permissions. Codex defaults to `read-only` and `on-request`. It handles single command and file-change approvals, and declines grants that require wider scopes. The Claude SDK uses its tool permission callback. User questions and MCP elicitation are outside this version's common API. Treat prompts, permission details and tool outputs as sensitive data.

## Testing

`bun run test` type-checks the public API and exercises the adapters with controlled local CLI peers, including the real Claude SDK. `bun run test:package` installs the tarball in an isolated app and checks that core and Codex work without the SDK or Node type definitions. `bun run test:live` uses the installed CLIs against private temporary homes and the Rust loopback server. It checks lifecycle policies, idle release, concurrent cancellations, streaming and MCP tools. See [benchmark methodology](methodology.md#typescript-drivers) for the direct CLI comparison.
