# Managed providers

Use this experimental API when your app already speaks a native protocol. For a new app that just needs chat turns, start with the [built-in adapters](session-manager.md).

The host stores chat IDs, transcripts and credentials. Kit owns the live handles, listeners, worker leases, idle budget and shutdown. A provider translates the agent protocol. It can keep structured input, attachments, approval replies, steering and background operations without reducing them to text.

## Connect a driver

Build one host at application startup. Supply a factory for the driver that implements your protocol. The generic parameter describes the types shared between the host and the driver.

```ts
import {
  createSessionManager,
  type SessionProvider,
} from "@lil-tech/harness-kit"

interface Chat {
  context: { profileDir: string }
  metadata: { model: string }
  input: { text: string; files: string[] }
  result: { stopReason: string }
  event: { type: "text"; delta: string } | { type: "approval"; id: string }
  controls: { decide(id: string, allow: boolean): Promise<void> }
}

function createHost(driver: () => SessionProvider<Chat>) {
  const manager = createSessionManager<Chat>({
    providers: { example: driver },
    policies: { example: { strategy: "per-session", maxIdleSessions: 4 } },
  })

  function open(
    cwd: string,
    profileDir: string,
    scope: string,
    publish: (event: Chat["event"]) => void,
    id?: string,
  ) {
    return manager.open({
      agent: "example",
      cwd,
      scope,
      context: { profileDir },
      ...(id === undefined ? {} : { id }),
      onEvent: (_metadata, event) => publish(event),
    })
  }

  return { manager, open }
}
```

A new conversation gets its ID from the agent. Store `chat.key.id` with its agent, directory and account. Opening the same chat again replaces its listener. The listener receives future events. Use your own persisted event cursor for anything missed while disconnected.

```ts
const host = createHost(driver)
const chat = await host.open(cwd, profileDir, accountScope, publish)
const result = chat.prompt({ text: "Review this change", files: ["change.diff"] })

// A second connection to the same conversation can handle a pending approval.
const attached = await host.open(cwd, profileDir, accountScope, publishToNewView, chat.key.id)
if (pendingApproval) {
  await attached.control((controls) => controls.decide(pendingApproval.id, false))
}
await result
```

Use a separate manager for each independent account or ID namespace. Native IDs must be unique within a manager. Supply an opaque, stable `scope` covering all credential and trust boundaries. Include chat-specific resources such as a tool endpoint in `bindingKey` if they require rebinding. Changing the scope, agent, directory or binding key for an existing ID closes the old binding before opening a replacement. Keep credentials in the trusted connection context. Avoid putting them in logs, keys or events.

## Implement the provider

- `start(request)` creates a native chat. `resume(id, request)` must load that exact ID. Optional `fork(parent, request)` creates a distinct ID. An unsupported fork or a failed resume rejects the request.
- Return a `ProviderSession` with `id`, `metadata`, `controls`, `prompt`, `cancel` and `close`. Honor `request.signal` during startup. Release partially constructed resources on failure. If a handle arrives after cancellation, Kit closes it.
- Forward updates with `request.emit(event)` after startup. Include initial state in the returned metadata. Kit serializes delivery, ignores stale bindings and reports listener failures to `onError`. The manager passes the last metadata back as `request.previous` when a released or dead binding needs restoration. Use it to reapply model and mode choices.
- Set `resumable: false` for a session the agent cannot reopen. Report a dead transport through `exited()`. Return `false` from `canRelease()` while a background task, goal or pending decision needs a live worker. Emit an update when that work ends so Kit can check eligibility again.
- Return `{ runtimeState: "reusable" }` or `{ runtimeState: "retire" }` from cancellation. Retirement drains the session and forgets the handle. An optional `pauseForRestart` can prepare native continuation and report `resumesInterruptedTurn`. Without it, pause uses cancellation.
- A driver that can continue a broken stream without resending user input may call `await request.waitForRecovery()`. Only continue when it returns `true`. The delay budget resets per turn and stops on cancellation or close. Claude defaults to one and two seconds. Other providers default to no attempts. Override with `recoveryDelaysMs`. Kit never resubmits an interrupted prompt.

## Bound resource use

The [session policies](session-manager.md) apply per agent. The [worker lifetime benchmarks](lifetime-results.md) illustrate the cost of reopening a conversation. One provider instance represents one worker slot. A shared driver must multiplex conversations safely. A dedicated driver can launch a fresh CLI for each binding. If a protocol has a server with a separate launch key, `createWorkerPool(stop, exited)` shares its startup and stops the server on its last release. Release each server lease from the binding's `close`. Keep the idle timer in the manager.

One prompt can run at a time on a handle. Controls remain available during that prompt. Pending turns, controls and non-resumable chats are protected from automatic eviction. A fresh chat stays resident until its first turn settles. A saved history can enter the idle budget as soon as it opens. With a zero budget, release follows the turn. A saved chat opened only for display is released on the next timer tick, so an immediate prompt can still reuse the open binding. Eviction preserves the ID and metadata. Reattaching to an evicted chat leaves it asleep until the next prompt or control.

| Operation | Result |
| --- | --- |
| `manager.get(id)` / `manager.sessions()` | Look up or enumerate open handles, including evicted chats. |
| `chat.loaded` | Check whether this handle has a live native binding. |
| `chat.cancel()` | Interrupt the current turn. |
| `chat.release()` | Drop an idle, resumable binding while retaining the handle. |
| `chat.close()` | Release the binding and remove the handle. The provider keeps the saved transcript. |
| `manager.close()` | Stop new work, abort opens, drain events and release all leases. Call once when the host shuts down. |

Use `onActivity(action, key)` for diagnostics. A warm reconnect emits `attach`. A cold start from saved history emits `resume`. The observer only sees the action and session key. Treat directory paths and native IDs as sensitive.
