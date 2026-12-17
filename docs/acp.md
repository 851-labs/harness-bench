# ACP agents in TypeScript

The [Agent Client Protocol](https://agentclientprotocol.com/protocol/initialization) lets a client drive a coding agent over JSON-RPC. In v0.8, `@lil-tech/harness-kit/acp` speaks ACP v1 over newline-delimited stdio. Each factory binds a command and its configuration. Your app uses the same session and turn APIs as Codex and Claude Code.

## Register an agent

Use v0.8.0 or later. To install directly from a checkout, run `bun install --frozen-lockfile` and `bun run pack` from the repository root, then install the tarball from `packages/harness-kit/` in your app.

Install the CLI, configure its account and run your app in a trusted workspace. Application prompts can run tools and incur provider charges. For offline measurements, use [local replay](acp-benchmark.md).

```ts
import { createSessionManager } from "@lil-tech/harness-kit"
import { acp } from "@lil-tech/harness-kit/acp"

const createOpenCode = acp({ command: "opencode", args: ["acp"] })
const manager = createSessionManager({
  adapters: {
    opencode: createOpenCode,
    gemini: acp({ command: "gemini", args: ["--acp"] }),
    antigravity: acp({
      command: "agy",
      args: ["acp"],
      authMethod: "gemini-api-key",
    }),
  },
  policies: {
    opencode: { strategy: "shared" },
    gemini: { strategy: "per-workspace" },
  },
})

try {
  const chat = manager.session({ agent: "gemini", cwd: process.cwd(), id: "review-1" })
  const turn = chat.prompt("Summarize the changes in this workspace.")
  for await (const event of turn.events) {
    if (event.type === "text.delta") process.stdout.write(event.text)
  }
  const result = await turn.result
  if (result.status === "failed") console.error(result.error)
} finally {
  await manager.close()
}
```

Pass the factory itself to the manager. No process starts until the first prompt. Use one long-lived manager per account and trust boundary. Choose any stable registration name except the reserved `codex`, `claude` and `claude-code`. Keep the full registration name, workspace and app conversation ID in your [store key](session-manager.md#persist-session-references). Each ACP reference has the shape `{ agent: "acp", id }`, so the reference alone cannot identify a CLI or account.

Reuse one factory per CLI configuration. When several workers start together, the first completes its handshake before the others launch. This lets a CLI initialize a fresh shared home once. The remaining workers start in parallel. The guard is local to that factory in this Node process. It cannot coordinate separate applications.

The manager defaults to a process per session with up to four idle sessions per registration and a 60-second idle timeout. This works with agents that can run only one session at a time. For agents that can multiplex, choose `shared` to reuse one worker or `per-workspace` to separate directories. A `bounded-pool` distributes sessions across up to `poolSize` workers. An agent crash can interrupt all turns on the affected worker. The manager never retries a submitted prompt automatically.

## Inspect capabilities and change models

Call a factory to use the [low-level adapter](adapters.md) directly. Each invocation owns an independent connection. `prewarm()` starts the CLI and performs initialization without creating a session. `info` is null before initialization and after disconnect.

```ts
import { acp } from "@lil-tech/harness-kit/acp"

const createAgent = acp({ command: "opencode", args: ["acp"] })
const agent = createAgent()
try {
  await agent.prewarm()
  console.log(agent.info?.authMethods, agent.info?.resume)

  const session = await agent.start({ cwd: process.cwd() })
  const models = session.models
  if (models) {
    console.log(models.current, models.available)
    const wanted = process.env.PREFERRED_MODEL
    if (wanted && models.available.some(({ id }) => id === wanted)) {
      await models.select(wanted)
    }
  }
  const response = await session.prompt("What does this repository do?").result
  if (response.status === "completed") console.log(response.text)
} finally {
  await agent.close()
}
```

- The adapter checks protocol version 1, reads the advertised authentication methods and negotiates session and MCP capabilities. Set `authMethod` to request an advertised method after initialization. Without it, the adapter leaves authentication to the configured CLI. The Antigravity example expects `GEMINI_API_KEY` in its environment.
- Use `model` on the factory to select a model before the first prompt on every new or restored session. For an interactive picker, read `session.models` and call `select(id)` between turns. The adapter prefers model config options and falls back to the older `session/set_model` interface. A managed chat exposes this live catalog only while loaded. Keep the desired default in the factory if it must survive eviction.
- When restoring, the adapter prefers `session/resume`, then `session/load`. History received during load stays out of the next turn's stream. An agent that advertises neither method has a null reference. The manager exposes a persistence error after the first successful turn on such a conversation. It can keep running while the session is live. After release the next prompt fails with `resume_failed`. A missing transcript or mismatched ID fails explicitly.
- Closing one session sends `session/close` when supported. Otherwise the adapter releases its local handle and the agent may retain remote state until the process stops. Close the harness to stop the process.

## Configure tools and handle requests

`command` is the executable. Supply individual arguments in `args` without shell quoting. The factory's optional `cwd` sets the process directory. The session's `cwd` sets the absolute workspace sent to the agent. A supplied `env` replaces the inherited environment. Include `PATH` for executable names. The optional `onSpawn(pid)` callback runs after the handshake. Pass it to `acp` to observe all workers or to `createAgent({ onSpawn })` for a single worker.

Pass MCP servers to every new or restored session on a factory. Here the HTTP endpoint and local tool executable are examples to replace with your own.

```ts
import { acp } from "@lil-tech/harness-kit/acp"

const createAgent = acp({
  command: "opencode",
  args: ["acp"],
  mcpServers: [
    { name: "local", command: "my-mcp-server", args: ["--stdio"], env: { MODE: "read" } },
    { name: "docs", type: "http", url: "https://docs.example.com/mcp" },
  ],
})
```

Local MCP entries use stdio. HTTP and SSE entries accept a `headers` map and require the corresponding advertised transport. The adapter rejects unsupported transports before opening a session. An agent's own settings determine whether and how it runs a server.

| Hook or event | Behavior |
| --- | --- |
| `onPermission(request, signal)` | Return `"allow-once"` for an approved operation or `"deny"`. Only a unique `allow_once` option can grant access. Missing, rejected or aborted decisions never authorize a tool. |
| `onQuestion(request, signal)` | Present `request.message` and `request.schema` for a session-scoped form. Return a record of reviewed answers or `null` to decline. URL and out-of-session requests are declined. |
| `reasoning.delta` | Thought text is separate from `text.delta` and the final answer. |
| `tool.started` and `tool.finished` | Tool identity and arguments, then the terminal outcome and available output. |
| `file.change` | A tool reported a diff. This event describes the change. The adapter does not write the file. |

Pass handlers to `manager.session`, `start` or `resume`. Keep their identity stable for a managed chat. Dismiss pending UI when its signal aborts. File and terminal services are not advertised by the client. Agent-native tools still run with the CLI's own permissions.

## Tested integrations

These capabilities came from the actual CLI handshakes during the [v0.8 comparison](acp-benchmark.md). Other versions can advertise different methods.

| CLI | Invocation | Restore | Model interface | Remote MCP advertised |
| --- | --- | --- | --- | --- |
| OpenCode 2.5.1 | `opencode acp` | `session/resume` | Config options | HTTP |
| Gemini CLI 0.74.0 | `gemini --acp` | `session/load` | Legacy models | HTTP and SSE |
| Antigravity 1.5.32 | `agy acp --disable-telemetry` | `session/resume` | Config options | HTTP |

All three advertised session close. The [live tests](../tests/adapters.rs) cover real text, history, cancellation and parallel work with loopback model responses. OpenCode also runs the MCP echo workload. [Protocol fixtures](../tests/adapters/acp.test.mjs) exercise permissions, forms, file changes, model switching, malformed messages and crash recovery independently of provider behavior.
