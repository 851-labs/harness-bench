# Session manager

Use `createSessionManager` for an app that returns to the same conversation across requests. The manager opens a native session on the first prompt, keeps it warm within a budget and resumes it after eviction. The [low-level factories](adapters.md) expose the same turns if your app already manages workers and references.

If your app already speaks a native protocol and uses structured input or live controls, see [managed providers](managed-providers.md). Both APIs use the same worker, retention and shutdown mechanisms.

## One manager per account

Create the manager once at application startup. Each factory must create a fresh harness when called. Supply only the adapters you use. Codex and [ACP](acp.md) need no additional npm packages. Claude Code uses the optional Claude Agent SDK peer. See [installation](../README.md#install).

```ts
import { createSessionManager, type SessionStore } from "@lil-tech/harness-kit"
import { createCodex } from "@lil-tech/harness-kit/codex"
import { acp } from "@lil-tech/harness-kit/acp"
import { createClaudeCode } from "@lil-tech/harness-kit/claude-code"

function forAccount(store: SessionStore) {
  return createSessionManager({
    adapters: {
      codex: createCodex,
      claude: createClaudeCode,
      gemini: acp({ command: "gemini", args: ["--acp"] }),
    },
    store,
    onError(error, key) {
      console.error(key.id, error.code, error.message)
    },
  })
}
```

Configure separate managers, CLI environments and storage namespaces for separate accounts or trust boundaries. A worker can serve several workspaces. Use factories such as `() => createCodex({ env })` to bind a particular CLI configuration. A supplied environment replaces the inherited environment, so include `PATH` if you use executable names.

## Send a prompt

```ts
async function ask(manager: ReturnType<typeof forAccount>, text: string, signal: AbortSignal) {
  const chat = manager.session({ id: "chat-42", agent: "codex", cwd: process.cwd() })
  const turn = chat.prompt(text, { signal })
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }
  return await turn.result
}
```

- The key consists of your ID, the registered adapter name and the resolved absolute directory. The same key returns the same open handle. `chat.id` is the application ID. `chat.ref` is the native reference, initially null until the first successful open of a saved conversation or a resumable turn.
- Use `agent: "claude"` for the factory registered above. The native reference always uses `"claude-code"`. You can also register the factory as `"claude-code"` and use that spelling consistently.
- Use `agent: "gemini"` for the ACP command above. Apart from `codex`, `claude` and `claude-code`, names identify independently configured ACP factories. Each stores `{ agent: "acp", id }` under its own key. Keep names stable when persisting references.
- The turn is available immediately, including during startup. Await `turn.result` for the final `completed`, `cancelled` or `failed` status. Parallel work belongs in different chats. A second prompt on a busy chat returns a failed turn with code `busy`.
- Call `turn.cancel()` or abort the supplied signal. For Codex, `turn.steer?.(text)` can add input to that turn while it is running. A cancellation request can race with completion. The final result is authoritative.
- The single-reader event stream can be skipped or abandoned. A backlog above 2,048 unread events raises `overflow` for the reader. The final result stays available separately.
- Pass a stable `onPermission(request, signal)` callback to `manager.session`. It receives the managed turn ID and can return `"allow-once"` or `"deny"` asynchronously. A missing or failing handler denies access. The manager rejects a conflicting handler on an existing key. Close the handle before changing its permission policy.
- For ACP, pass a stable `onQuestion(request, signal)` to answer form requests. `chat.models` is available while a supporting agent's session is loaded. An agent that cannot restore a transcript can continue while loaded, but the handle reports `persistenceError` and cannot resume after eviction.

A UI can follow an open chat across turns with a subscription. It receives future events and can coexist with a reader of `turn.events`. The manager does not await listeners. Catch-up history and durable UI state belong to the application.

```ts
const unsubscribe = chat.subscribe((event, turnId) => {
  if (event.type === "text.delta") renderDelta(turnId, event.text)
})
// When the view unmounts, the turn can continue.
unsubscribe()
```

## Choose a policy

These defaults are starting values for interactive apps. Compare them against your session count and idle intervals using the [paired benchmark](manager-benchmark.md).

| Adapter | Worker placement | Maximum idle sessions | Idle timeout |
| --- | --- | ---: | ---: |
| Codex | One shared app-server | 32 | Disabled |
| Claude Code | One CLI per session | 4 | 60 seconds |
| Each ACP registration | One CLI per session | 4 | 60 seconds |

```ts
const manager = createSessionManager({
  adapters: {
    codex: createCodex,
    claude: createClaudeCode,
    gemini: acp({ command: "gemini", args: ["--acp"] }),
  },
  policies: {
    codex: { strategy: "bounded-pool", poolSize: 2, maxIdleSessions: 16 },
    claude: { maxIdleSessions: 2, idleTimeoutMs: 30_000 },
    gemini: { strategy: "shared" },
  },
})
```

Codex and ACP support `shared`, `per-workspace`, `per-session` and `bounded-pool`. Choose `shared` for a tested agent that can multiplex conversations within one trust boundary. [Compare the ACP measurements](acp-benchmark.md) for the three CLIs. A bounded pool opens workers lazily and chooses an available slot or a least-loaded worker. Claude Code supports `per-session`. Only idle sessions count toward `maxIdleSessions`. An arriving request can temporarily increase the process count above that idle budget. Active turns are never evicted to meet it.

A settled turn becomes the most recently used idle session. The manager releases the oldest idle session on overflow. Set either limit to zero to release after every turn. Set `idleTimeoutMs: null` to disable time-based expiry. Native shutdown begins when the last session on a worker is released. Codex thread unloading also depends on the app-server's own delay settings. A shared ACP agent without `session/close` can retain state until its last user releases the process.

| Call | Effect |
| --- | --- |
| `await chat.release()` | Release idle native resources. The same handle can resume. Rejects with `busy` during a turn. |
| `await chat.close()` | Cancel any active work, unsubscribe listeners and retire this handle. A new lookup can use the saved reference. |
| `await manager.close()` | Reject new work, settle outstanding turns and close all owned workers. Call on application shutdown. |

Idle eviction releases native resources. Application handles and subscriptions live until closed. Close retired chats in long-running applications.

## Persist session references

The default store is in memory. To restore chats after a restart, supply a `SessionStore` scoped to the same account. Methods may be synchronous or asynchronous.

| Method | Application responsibility |
| --- | --- |
| `load(key)` | Read the saved `{ agent, id }` pair or return `null` for a new chat. |
| `save(key, ref)` | Upsert the pair using all three key fields. |
| `delete(key)` | Invalidate a stale reference when the CLI reports loss of the transcript. |

The CLI owns the transcript. Preserve its home directory and account along with the application's reference store. Each handle loads once on demand and saves when the native reference changes. Serializing writes across multiple application processes is the caller's responsibility.

- A failed load, invalid reference or rejected resume fails the turn before any prompt is sent. The manager never falls back to a fresh session on a failed resume.
- A failed save leaves the answer intact. Inspect `chat.persistenceError` or provide `onError`. A subsequent turn or an explicit release retries a pending write. A lost transcript also sets `persistenceError`. The affected handle cannot reopen after release.
- A process crash fails in-flight work. The next explicit prompt can resume the last saved conversation. Check whether tools already ran before asking to repeat an interrupted action. The manager never automatically resubmits a prompt.
