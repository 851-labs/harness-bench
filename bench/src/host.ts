// Private benchmark protocol. Rust owns isolation, cases, timing and validation.
// Each worker wraps a public kit instance. Application code never needs this bridge.
import assert from "node:assert/strict"
import { readFileSync } from "node:fs"
import { createInterface } from "node:readline"
import type { Harness, Session, SessionOptions } from "@lil-tech/harness-kit"
import type { Chat, Strategy, application } from "./application.js"

type Input = { id: string; text: string; interrupt: boolean }
type Command = { seq: number } & (
  | { method: "ping" }
  | {
      method: "configure"
      strategy: Strategy
      maxIdle: number
      poolSize: number
      bufferEvents?: boolean
    }
  | { method: "close" }
  | { method: "prompt"; pid: null; cwds: string[]; turns: Input[] }
  | { method: "launch"; cwd: string; existing: string | null }
  | { method: "open"; pid: number; cwd: string; existing: string | null }
  | { method: "unload"; pid: number; id: string }
  | { method: "stop"; pid: number }
  | { method: "prompt"; pid: number; turns: Input[] }
)
type Worker = { harness: Harness; sessions: Map<string, Session>; initial?: Session }

const [, , driver, agent, file, ...args] = process.argv
const isAcp = agent === "opencode" || agent === "gemini" || agent === "agy"
assert(file && (agent === "codex" || agent === "claude" || isAcp))
const applicationAgent = agent === "codex" || agent === "claude" ? agent : "acp"
const apps =
  driver === "typescript-manager" || driver === "typescript-primitives"
    ? await import("./application.js")
    : undefined
assert(
  driver &&
    (apps || driver === "typescript" || (driver === "typescript-cli" && agent === "claude")),
)
let app: ReturnType<typeof application> | undefined
const executable = file
const workers = new Map<number, Worker>()
const write = (frame: object) => {
  process.stdout.write(JSON.stringify(frame) + "\n")
}

function version(path: string) {
  return JSON.parse(readFileSync(new URL(path, import.meta.url), "utf8")).version as string
}

const createAcp = isAcp ? await configureAcp() : undefined

async function configureAcp() {
  const { acp } = await import("@lil-tech/harness-kit/acp")
  const [model, authMethod, ...commandArgs] = args
  assert(model)
  return acp({
    command: executable,
    args: commandArgs,
    model,
    ...(authMethod && { authMethod }),
  })
}
const codex = agent === "codex" ? await import("@lil-tech/harness-kit/codex") : undefined
const claude =
  agent === "claude" && driver !== "typescript-cli"
    ? await import("@lil-tech/harness-kit/claude-code")
    : undefined
const direct = driver === "typescript-cli" ? await import("./direct.js") : undefined
const sdk = claude
  ? version(new URL("package.json", import.meta.resolve("@anthropic-ai/claude-agent-sdk")).href)
  : undefined
const kitVersion = version("../../packages/harness-kit/package.json")

if (codex) {
  assert(process.env.CODEX_HOME)
  const config = readFileSync(process.env.CODEX_HOME + "/config.toml", "utf8")
  assert.match(config, /base_url = "http:\/\/127\.0\.0\.1:[0-9]+\/v1"/)
} else if (agent === "opencode") {
  const config = JSON.parse(process.env.OPENCODE_CONFIG_CONTENT ?? "{}")
  assert.equal(config.model, "harness-bench/bench")
  const settings = config.providers["harness-bench"].settings
  assert.match(settings.baseURL, /^http:\/\/127\.0\.0\.1:[0-9]+\/v1$/)
  assert.equal(settings.apiKey, "replay-only")
} else if (isAcp) {
  assert.match(process.env.GOOGLE_GEMINI_BASE_URL ?? "", /^http:\/\/127\.0\.0\.1:[0-9]+$/)
  assert.equal(process.env.GEMINI_API_KEY, "replay-only")
} else {
  assert.match(process.env.ANTHROPIC_BASE_URL ?? "", /^http:\/\/127\.0\.0\.1:[0-9]+$/)
  assert.equal(process.env.ANTHROPIC_API_KEY, "replay-only")
  assert.equal(args[0], "--model")
}

let bufferEvents = false
let unexpectedPermission = false
const onPermission = async () => {
  unexpectedPermission = true
  return "deny" as const
}
function open(harness: Harness, cwd: string, id: string | null) {
  const options: SessionOptions = { cwd, onPermission }
  return id ? harness.resume({ agent: harness.agent, id }, options) : harness.start(options)
}

function create(onSpawn: (id: number) => void) {
  if (codex) {
    return codex.createCodex({
      executable,
      onSpawn,
      modelProvider: "harness_bench",
      sandbox: "read-only",
      approvalPolicy: "never",
      waitForThreadClosed: true,
    })
  }
  if (createAcp) return createAcp({ onSpawn })
  const mcp = args.indexOf("--mcp-config")
  return direct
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
}

async function launch(cwd: string, existing: string | null) {
  let pid: number | undefined
  const harness = create((id) => {
    assert(!pid)
    pid = id
  })
  const worker: Worker = { harness, sessions: new Map() }
  if ("prewarm" in harness) await harness.prewarm()
  else worker.initial = await open(harness, cwd, existing)
  assert(pid && !workers.has(pid), "Missing or duplicate agent PID")
  workers.set(pid, worker)
  return { pid }
}

async function prompt(
  seq: number,
  pid: number | null,
  input: Input,
  index: number,
  worker?: Worker,
  cwd?: string,
  emit = write,
) {
  const start = performance.now()
  const session: Chat | undefined = worker
    ? worker.sessions.get(input.id)
    : await app?.session(input.id, { cwd: cwd!, onPermission })
  assert(session, "No active session for this worker")
  const base = { seq, pid, id: input.id, index }
  const turn = session.prompt(input.text)
  let firstMs: number | undefined
  let text = ""
  for await (const event of turn.events) {
    if (event.type === "text.delta" && event.text) {
      firstMs ??= performance.now() - start
      text += event.text
      emit({ ...base, event: event.type, text: event.text })
      if (input.interrupt && text === event.text) {
        emit({ ...base, event: "interrupt" })
        await turn.cancel()
      }
    } else if (event.type === "tool.started" || event.type === "tool.finished") {
      emit({ ...event, ...base, event: event.type, toolId: event.id })
    }
  }
  const result = await turn.result
  assert(!unexpectedPermission, "Unexpected permission request during local replay")
  if (result.status === "failed") throw new Error(result.error.code + ": " + result.error.message)
  if (result.status === "completed") {
    assert.equal(result.text, text, "Stream and final result differ")
    if (worker) assert.equal(session.ref?.id, input.id, "No durable session reference")
  }
  if (app) await app.settle(input.id, session)
  const completeMs = performance.now() - start
  emit({ ...base, event: "result", status: result.status, firstMs, completeMs })
}

async function handle(cmd: Command): Promise<object> {
  if (cmd.method === "ping") return {}
  if (cmd.method === "configure") {
    assert(apps && driver && !app)
    bufferEvents = cmd.bufferEvents ?? false
    app = apps.application(
      create,
      applicationAgent,
      driver,
      cmd.strategy,
      cmd.maxIdle,
      cmd.poolSize,
    )
    return {}
  }
  if (cmd.method === "close") {
    assert(app)
    await app.close()
    app = undefined
    return {}
  }
  if (cmd.method === "prompt" && cmd.pid === null) {
    assert(app && cmd.turns.length && cmd.turns.length === cmd.cwds.length)
    app.begin()
    // The paired SDK benchmark times the application locally. Defer IPC until
    // the clock stops. Ordinary CLI trials still forward each event live.
    const pending: object[] = []
    const emit = bufferEvents ? (frame: object) => pending.push(frame) : write
    const start = performance.now()
    await Promise.all(
      cmd.turns.map((input, index) =>
        prompt(cmd.seq, null, input, index, undefined, cmd.cwds[index], emit),
      ),
    )
    const waveMs = performance.now() - start
    for (const frame of pending) write(frame)
    return { waveMs, ...app.snapshot(cmd.turns.map((turn) => turn.id)) }
  }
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
        cmd.turns.map((input, index) => prompt(cmd.seq, cmd.pid, input, index, worker)),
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
  assert(!app, "Application left open")
} finally {
  await app?.close()
  await Promise.allSettled([...workers.values()].map((worker) => worker.harness.close()))
}
