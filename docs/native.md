# Native clients

These experimental exports are for apps that already own chat state, provider-specific controls and event delivery. The session manager is a simpler starting point for a new app. To use these helpers with [managed providers](managed-providers.md), return each native handle from your driver and let the manager release it.

## Codex

Connect `createCodexClient` to an existing transport. It takes parsed JSON objects through `onMessage` and sends objects through `send`. Report process exits and read or write errors through `onFailure`. Your transport owns stdio framing, child shutdown and stderr. The client owns request IDs, responses, pending calls and the abort signals passed to approval handlers.

```ts
import { createCodexClient, createCodexPool, type CodexTransport } from "@lil-tech/harness-kit/codex"

const pool = createCodexPool()

async function initialize(transport: CodexTransport) {
  const client = createCodexClient(transport)
  try {
    await client.request("initialize", {
      clientInfo: { name: "example", version: "1.0.0" },
    })
    client.notify("initialized")
    return client
  } catch (error) {
    client.close()
    throw error
  }
}

async function openChat(scope: string, cwd: string, launch: () => Promise<CodexTransport>) {
  const client = await pool.acquire(scope, async () => initialize(await launch()))
  try {
    const { thread } = await client.request<{ thread: { id: string } }>("thread/start", { cwd })
    return { client, threadId: thread.id }
  } catch (error) {
    await client.closeAndWait?.()
    throw error
  }
}
```

Keep the pool alive in the host. Scope workers by account, workspace and the entire launch configuration, including environment and tool credentials. Use an opaque key. Authenticate once inside the factory when the app owns credentials. The factory runs once per worker. Use a dedicated client for process-wide settings, a guaranteed hard stop or a different trust boundary. A shared process has access to all its threads.

Each call to `acquire` returns a lease. Set its `onRequest`, `onNotification` and `onClose` handlers before prompting. Open or resume threads through that lease. The pool routes decisions, turn events and child activity by thread ID. It broadcasts skills and rate-limit updates. An unhandled request receives an error. Update the UI when the approval signal aborts and discard any late decision.

Await `client.closeAndWait?.()` when the chat unloads. Closing a lease interrupts its active turns and unsubscribes its threads. Releasing the last lease closes the underlying transport. If the host supplies a `killAndWait` hook, a sole lease can use it during a restart. A shared lease returns `undefined` synchronously when another chat still needs the worker. Use a per-turn interrupt in that case. A crash rejects pending calls and invalidates all leases on the affected worker. Persist the thread ID, acquire a new lease and resume on the next explicit user action. Never resend a submitted prompt automatically.

## Claude Code

Use the SDK already installed by your app. Pass the same options to the helper and to `query`. The handle exposes the original query, including native hooks, model selection, interruption and streaming.

```ts
import { query, type Options } from "@anthropic-ai/claude-agent-sdk"
import { openClaudeCodeQuery } from "@lil-tech/harness-kit/claude-code"

const options: Options = { cwd: process.cwd(), abortController: new AbortController() }
const handle = openClaudeCodeQuery(options, (spawnClaudeCodeProcess) =>
  query({
    prompt: "Explain the entry points.",
    options: { ...options, spawnClaudeCodeProcess },
  }),
)

try {
  for await (const message of handle.query) console.log(message.type)
} finally {
  await handle.close()
}
```

Use one handle per query. The wrapper launches the executable selected by the SDK and waits for its child to exit on close. Aborting the controller closes the query. To interrupt just one turn of a streaming session, use the query's native interrupt method.

### Checking a saved prompt

If your app continues a turn after a crash, give each streaming user message a fresh `uuid`. Pass the trusted CLI's transcript location to Kit through a `UserPromptSubmit` hook.

```ts
import { query, type Options, type SDKUserMessage } from "@anthropic-ai/claude-agent-sdk"
import { openClaudeCodeQuery } from "@lil-tech/harness-kit/claude-code"

function openStreamingQuery(options: Options, messages: AsyncIterable<SDKUserMessage>) {
  return openClaudeCodeQuery(options, (spawnClaudeCodeProcess, recordTranscript) =>
    query({
      prompt: messages,
      options: {
        ...options,
        spawnClaudeCodeProcess,
        hooks: {
          ...options.hooks,
          UserPromptSubmit: [
            ...(options.hooks?.UserPromptSubmit ?? []),
            {
              hooks: [
                async (input) => {
                  recordTranscript(input)
                  return {}
                },
              ],
            },
          ],
        },
      },
    }),
  )
}
```

After a crash, check `await handle.hasUserMessage(sessionId, uuid)` **before** requesting recovery. Kit looks for the exact session and message IDs in complete, top-level user records in the last 4 MiB of the local transcript. Missing hooks, older records, unreadable files and partial writes can all return `false`. End the turn and let the user decide how to proceed in that case. A saved input alone cannot tell you whether a tool already changed an external system.

## ACP

Pass `acpStream(output, input)` from `@lil-tech/harness-kit/acp` to an ACP client that accepts Web Streams. The output is the writable side of the agent's stdin and the input is its readable stdout. Keep stderr separate. The caller owns process lifetime, transport errors and request handlers.

```ts
import { initializeAcp } from "@lil-tech/harness-kit/acp"

async function negotiate<T extends object>(
  initialize: () => Promise<T>,
  methodId: string,
  authenticate: (methodId: string) => Promise<unknown>,
) {
  return initializeAcp({
    initialize,
    authentication: { methodId, authenticate },
    requiredTransports: ["http"],
  })
}
```

The helper calls your typed initializer, checks protocol version 1 and any required MCP transports, then authenticates only if the requested method is advertised. Omit `authentication` for a preconfigured CLI. The result contains the original `response` with vendor fields intact, plus `info` with negotiated capabilities. Check each agent's advertised support for loading, resuming and closing sessions.
