import type { Agent, Harness, SessionRef, TurnResult } from "@lil-tech/harness-kit/core"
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

export { check }
