import {
  createSessionManager,
  type Agent,
  type Harness,
  type SessionProvider,
  type SessionRef,
  type TurnResult,
} from "@lil-tech/harness-kit"
import { acp } from "@lil-tech/harness-kit/acp"
import { createCodex } from "@lil-tech/harness-kit/codex"
import { createClaudeCode } from "@lil-tech/harness-kit/claude-code"

async function ask<A extends Agent>(
  client: Harness<A>,
  cwd: string,
  signal: AbortSignal,
  ref?: SessionRef<A>,
): Promise<TurnResult> {
  const options = { cwd, signal }
  const session = ref ? await client.resume(ref, options) : await client.start(options)
  try {
    const turn = session.prompt("Explain the entry point", { signal })
    for await (const event of turn.events) {
      if (event.type === "text.delta") process.stdout.write(event.text)
    }
    const result = await turn.result
    if (result.status === "completed" && session.ref) JSON.stringify(session.ref)
    if (result.status === "failed") console.error(result.error.code)
    return result
  } finally {
    await session.close()
  }
}

async function check(ref: SessionRef<"codex">) {
  const options = { cwd: process.cwd() }
  const codex = createCodex()
  const claude = createClaudeCode()
  await codex.prewarm()
  await codex.resume(ref, options)
  // @ts-expect-error A native session belongs to its provider.
  await claude.resume(ref, options)
  // @ts-expect-error The kit never grants permanent permission.
  await codex.start({ ...options, onPermission: async () => "allow-always" })
  const session = await claude.start({
    ...options,
    onPermission: async (_request, signal) => (signal.aborted ? "deny" : "allow-once"),
  })
  // @ts-expect-error A session may not have been persisted yet.
  await claude.resume(session.ref, options)
  // @ts-expect-error The shared interface does not promise steering.
  await session.prompt("hello").steer("later")
  await ask(claude, options.cwd, new AbortController().signal)
}

async function managed() {
  const manager = createSessionManager({
    adapters: { codex: createCodex, claude: createClaudeCode },
    policies: {
      codex: { strategy: "bounded-pool", poolSize: 2 },
      claude: { maxIdleSessions: 4, idleTimeoutMs: 60_000 },
    },
  })
  const key = { id: "chat", cwd: process.cwd() }
  const session = manager.session({ agent: "claude", ...key })
  const saved: SessionRef<"claude-code"> | null = session.ref
  if (saved) await createClaudeCode().resume(saved, key)
  // @ts-expect-error The adapter alias is part of the manager's key.
  manager.session({ agent: "claude-code", ...key })
  // @ts-expect-error A Codex reference cannot point to a Claude transcript.
  await createClaudeCode().resume(manager.session({ agent: "codex", ...key }).ref!, key)
  createSessionManager({
    adapters: { claude: createClaudeCode },
    // @ts-expect-error Claude does not support multiplexing sessions.
    policies: { claude: { strategy: "shared" } },
  })
  createSessionManager({
    adapters: { codex: createCodex },
    // @ts-expect-error A bounded pool requires a size.
    policies: { codex: { strategy: "bounded-pool" } },
  })
  // @ts-expect-error Adapter factories must match the configured agent.
  createSessionManager({ adapters: { codex: createClaudeCode } })
  // @ts-expect-error A policy cannot register a missing adapter.
  createSessionManager({ adapters: { codex: createCodex }, policies: { claude: {} } })
  await manager.close()
}

async function protocol() {
  const opencode = acp({ command: "opencode", args: ["acp"] })
  const manager = createSessionManager({
    adapters: {
      opencode,
      gemini: acp({ command: "gemini", args: ["--acp"] }),
      antigravity: acp({ command: "agy", args: ["acp"] }),
      codex: createCodex,
      claude: createClaudeCode,
    },
    policies: {
      gemini: { strategy: "shared" },
      opencode: { strategy: "bounded-pool", poolSize: 2 },
    },
  })
  const key = { id: "chat", cwd: process.cwd() }
  const chat = manager.session({
    ...key,
    agent: "opencode",
    onQuestion: async ({ message }) => ({ text: message }),
  })
  const ref: SessionRef<"acp"> | null = chat.ref
  const worker = opencode()
  if (ref) await worker.resume(ref, key)
  // @ts-expect-error The alias must be registered.
  manager.session({ ...key, agent: "other" })
  // @ts-expect-error ACP references cannot be used with a Codex worker.
  if (ref) await createCodex().resume(ref, key)
  // @ts-expect-error A named ACP factory cannot be a Codex worker.
  createSessionManager({ adapters: { opencode: createCodex } })
  // @ts-expect-error Reserved adapter names keep their native types.
  createSessionManager({ adapters: { claude: opencode } })
  await worker.close()
  await manager.close()
}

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

async function rich(driver: () => SessionProvider<Chat>) {
  const host = createHost(driver)
  const chat = await host.open(".", ".profile", "account-1", (event) => {
    if (event.type === "text") event.delta.toUpperCase()
  })
  const result = await chat.prompt({ text: "test", files: [] })
  result.stopReason.toLowerCase()
  await chat.control((controls) => controls.decide("approval", false))
  // @ts-expect-error Rich prompts must include attachment data.
  await chat.prompt("wrong")
  // @ts-expect-error Controls must come from the provider.
  await chat.control((controls) => controls.steer("wrong"))
  // @ts-expect-error Each provider connection requires a scope.
  await host.manager.open({
    agent: "example",
    cwd: ".",
    context: { profileDir: ".profile" },
    onEvent() {},
  })
  await host.manager.close()
}

export { check, managed, protocol, rich }
