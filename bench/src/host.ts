// Private benchmark protocol. Rust owns isolation, cases, timing and validation.
// Each worker wraps a public kit instance. Application code never needs this bridge.
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { createInterface } from "node:readline"
import type { Harness, Session, SessionOptions } from "@lil-harness-kit/core"

type Input = { id: string; text: string; interrupt: boolean }
type Command = { seq: number } & (
  | { method: "ping" }
  | { method: "launch"; cwd: string; existing: string | null }
  | { method: "open"; pid: number; cwd: string; existing: string | null }
  | { method: "unload"; pid: number; id: string }
  | { method: "stop"; pid: number }
  | { method: "prompt"; pid: number; turns: Input[] }
)
type Worker = { harness: Harness; sessions: Map<string, Session>; initial?: Session }

const [, , driver, agent, file, ...args] = process.argv
assert(file && (agent === "codex" || agent === "claude"))
assert(driver === "typescript" || (driver === "typescript-cli" && agent === "claude"))
const executable = file
const workers = new Map<number, Worker>()
const write = (frame: object) => {
  process.stdout.write(JSON.stringify(frame) + "\n")
}

function version(path: string) {
  return JSON.parse(readFileSync(new URL(path, import.meta.url), "utf8")).version as string
}

const codex = agent === "codex" ? await import("@lil-harness-kit/codex") : undefined
const claude =
  agent === "claude" && driver === "typescript"
    ? await import("@lil-harness-kit/claude-code")
    : undefined
const direct = driver === "typescript-cli" ? await import("./direct.js") : undefined
const adapter = agent === "codex" ? "codex" : "claude-code"
const sdk = claude
  ? version(new URL("package.json", import.meta.resolve("@anthropic-ai/claude-agent-sdk")).href)
  : undefined
const kitVersion = version("../../packages/" + adapter + "/package.json")

if (codex) {
  assert(process.env.CODEX_HOME)
  const config = readFileSync(process.env.CODEX_HOME + "/config.toml", "utf8")
  assert.match(config, /base_url = "http:\/\/127\.0\.0\.1:[0-9]+\/v1"/)
} else {
  assert.match(process.env.ANTHROPIC_BASE_URL ?? "", /^http:\/\/127\.0\.0\.1:[0-9]+$/)
  assert.equal(process.env.ANTHROPIC_API_KEY, "replay-only")
  assert.equal(args[0], "--model")
}

let unexpectedPermission = false
function open(harness: Harness, cwd: string, id: string | null) {
  const options: SessionOptions = {
    cwd,
    async onPermission() {
      unexpectedPermission = true
      return "deny"
    },
  }
  return id ? harness.resume({ agent: harness.agent, id }, options) : harness.start(options)
}

async function launch(cwd: string, existing: string | null) {
  let pid: number | undefined
  const onSpawn = (id: number) => {
    assert(!pid)
    pid = id
  }
  let worker: Worker
  if (codex) {
    const harness = codex.createCodex({
      executable,
      onSpawn,
      modelProvider: "harness_bench",
      sandbox: "read-only",
      approvalPolicy: "never",
      waitForThreadClosed: true,
    })
    await harness.prewarm()
    worker = { harness, sessions: new Map() }
  } else {
    const mcp = args.indexOf("--mcp-config")
    const harness = direct
      ? direct.createDirect(executable, args, onSpawn)
      : claude!.createClaudeCode({
          executable,
          onSpawn,
          model: args[1]!,
          tools: [],
          bare: true,
          strictMcpConfig: true,
          systemPrompt: "Reply with benchmark text.",
          ...(mcp !== -1 && {
            mcpServers: JSON.parse(args[mcp + 1]!).mcpServers,
            allowedTools: [args[args.indexOf("--allowedTools") + 1]!],
          }),
        })
    worker = { harness, sessions: new Map(), initial: await open(harness, cwd, existing) }
  }
  assert(pid && !workers.has(pid), "Missing or duplicate agent PID")
  workers.set(pid, worker)
  return { pid }
}

async function prompt(seq: number, pid: number, worker: Worker, input: Input, index: number) {
  const session = worker.sessions.get(input.id)
  assert(session, "No active session for this worker")
  const base = { seq, pid, id: input.id, index }
  const start = performance.now()
  const turn = session.prompt(input.text)
  let firstMs: number | undefined
  let text = ""
  for await (const event of turn.events) {
    if (event.type === "text.delta" && event.text) {
      firstMs ??= performance.now() - start
      text += event.text
      write({ ...base, event: event.type, text: event.text })
      if (input.interrupt && text === event.text) {
        write({ ...base, event: "interrupt" })
        await turn.cancel()
      }
    } else if (event.type === "tool.started" || event.type === "tool.finished") {
      write({ ...event, ...base, event: event.type, toolId: event.id })
    }
  }
  const result = await turn.result
  const completeMs = performance.now() - start
  assert(!unexpectedPermission, "Unexpected permission request during local replay")
  if (result.status === "failed") throw new Error(result.error.code + ": " + result.error.message)
  if (result.status === "completed") {
    assert.equal(result.text, text, "Stream and final result differ")
    assert.equal(session.ref?.id, session.id, "No durable session reference")
  }
  write({ ...base, event: "result", status: result.status, firstMs, completeMs })
}

async function handle(cmd: Command): Promise<object> {
  if (cmd.method === "ping") return {}
  if (cmd.method === "launch") return launch(cmd.cwd, cmd.existing)
  const worker = workers.get(cmd.pid)
  assert(worker, "Unknown worker")
  switch (cmd.method) {
    case "open": {
      const session = worker.initial ?? (await open(worker.harness, cmd.cwd, cmd.existing))
      delete worker.initial
      assert(!worker.sessions.has(session.id))
      if (cmd.existing) assert.equal(session.id, cmd.existing)
      worker.sessions.set(session.id, session)
      return { id: session.id }
    }
    case "unload": {
      const session = worker.sessions.get(cmd.id)
      assert(session)
      await session.close()
      worker.sessions.delete(cmd.id)
      return {}
    }
    case "stop":
      await worker.harness.close()
      workers.delete(cmd.pid)
      return {}
    case "prompt":
      await Promise.all(
        cmd.turns.map((input, index) => prompt(cmd.seq, cmd.pid, worker, input, index)),
      )
      return {}
  }
}

write({
  event: "ready",
  protocol: 1,
  pid: process.pid,
  node: process.version,
  driver,
  adapter: kitVersion,
  sdk,
})
const pending = new Set<Promise<void>>()
try {
  for await (const line of createInterface({ input: process.stdin, crlfDelay: Infinity })) {
    const cmd: Command = JSON.parse(line)
    const task = handle(cmd)
      .then(
        (response) => write({ ...response, seq: cmd.seq, event: "ok" }),
        (error: unknown) =>
          write({
            seq: cmd.seq,
            event: "error",
            message: error instanceof Error ? error.message : String(error),
          }),
      )
      .finally(() => pending.delete(task))
    pending.add(task)
  }
  await Promise.all(pending)
  assert.equal(workers.size, 0, "Worker left open")
} finally {
  await Promise.allSettled([...workers.values()].map((worker) => worker.harness.close()))
}
