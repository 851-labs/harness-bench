import assert from "node:assert/strict"
import test from "node:test"
import { fileURLToPath } from "node:url"
import { setTimeout as delay } from "node:timers/promises"
import { createCodex } from "@lil-tech/harness-kit/codex"

const cwd = process.cwd()
const executable = fileURLToPath(new URL("./fake-codex.mjs", import.meta.url))
const options = { cwd }
const ref = (id) => ({ agent: "codex", id })
const client = (t, extra = {}) => {
  const c = createCodex({
    executable,
    env: { PATH: process.env.PATH },
    waitForThreadClosed: true,
    ...extra,
  })
  t.after(() => c.close())
  return c
}
const ok = (text) => ({ status: "completed", text })
const run = (name, fn) => test(name, { timeout: 5000 }, fn)

run("Codex fills in the missing text suffix and rejects malformed terminal events", async (t) => {
  const session = await client(t).start(options)
  const turn = session.prompt("suffix")
  assert.deepEqual(await turn.result, ok("partial"))
  assert.deepEqual(
    (await Array.fromAsync(turn.events)).map((e) => e.text),
    ["part", "ial"],
  )
  assert.equal((await session.prompt("bad-terminal").result).error.code, "protocol")
})

run("harness shutdown synchronously blocks new prompts", async (t) => {
  const c = client(t)
  const session = await c.start(options)
  const closing = c.close()
  const late = session.prompt("too late")
  assert.equal((await late.result).error.code, "closed")
  await closing
})

run("Codex multiplexes sessions and binds early events to the correct native turn", async (t) => {
  const pids = []
  const c = client(t, { onSpawn: (pid) => pids.push(pid) })
  const [, a, b] = await Promise.all([c.prewarm(), c.start(options), c.start(options)])
  assert.equal(pids.length, 1)
  assert.equal(a.ref, null)
  const [first, second] = await Promise.all([a.prompt("early").result, b.prompt("hello").result])
  assert.deepEqual(first, ok("🚀"))
  assert.deepEqual(second, ok("hello"))
  const saved = JSON.parse(JSON.stringify(a.ref))
  assert.deepEqual(saved, ref(a.id))
  await assert.rejects(c.resume(saved, options), { code: "busy" })
  await a.close()
  assert.equal((await a.prompt("late").result).error.code, "closed")
  assert.deepEqual(await b.prompt("sibling").result, ok("sibling"))
  const resumed = await c.resume(saved, options)
  assert.deepEqual(resumed.ref, saved)
  assert.deepEqual(await resumed.prompt("again").result, ok("again"))
  await Promise.all([c.close(), c.close()])
  assert.throws(() => process.kill(pids[0], 0), { code: "ESRCH" })
  await assert.rejects(c.prewarm(), { code: "closed" })
  await assert.rejects(c.start(options), { code: "closed" })
})

run("Codex validates saved refs and never creates a replacement on failed resume", async (t) => {
  const c = client(t)
  for (const invalid of [
    null,
    ref(""),
    { agent: "claude-code", id: "a" },
    ref("missing"),
    ref("other"),
  ]) {
    await assert.rejects(c.resume(invalid, options), { code: "resume_failed" })
  }
  const session = await c.start(options)
  const turn = session.prompt("snapshot")
  assert.deepEqual(await turn.result, ok("snapshot"))
  assert.deepEqual(await Array.fromAsync(turn.events), [
    { type: "tool.started", id: "call", name: "test", input: { arg: 1 } },
    { type: "tool.finished", id: "call", outcome: "success", output: { value: 2 } },
    { type: "usage", inputTokens: 3, outputTokens: 5 },
    { type: "text.delta", text: "snapshot" },
  ])
  assert.deepEqual(await session.prompt("error").result, {
    status: "failed",
    error: { code: "agent", message: "denied" },
  })
  assert.deepEqual(await session.prompt("continue").result, ok("continue"))
})

run("busy, steering, repeated stops and late cancellation are turn-scoped", async (t) => {
  const c = client(t)
  const open = new AbortController()
  const s = await c.start({ cwd, signal: open.signal })
  open.abort()
  assert.deepEqual(await s.prompt("never sent", { signal: AbortSignal.abort() }).result, {
    status: "cancelled",
  })
  const first = s.prompt("wait")
  assert.equal((await s.prompt("busy").result).error.code, "busy")
  assert.equal(await first.steer("!"), "accepted")
  assert.deepEqual(await first.result, ok("waiting!"))
  const controller = new AbortController()
  const next = s.prompt("wait", { signal: controller.signal })
  assert.notEqual(first.id, next.id)
  await first.cancel()
  assert.equal(await first.steer("late"), "too-late")
  controller.abort()
  await Promise.all([next.cancel(), next.cancel()])
  assert.deepEqual(await next.result, { status: "cancelled" })
  const last = s.prompt("wait")
  await s.close()
  assert.deepEqual(await last.result, { status: "cancelled" })
})

run(
  "permission decisions are limited to one action, revoked on resolution, and default to deny",
  async (t) => {
    const c = client(t)
    const request = async (s, text) => JSON.parse((await s.prompt(text).result).text)
    const no = await c.start(options)
    const broken = await c.start({
      cwd,
      onPermission: async () => {
        throw new Error("no UI")
      },
    })
    assert.deepEqual(await request(no, "ask"), { decision: "decline" })
    assert.deepEqual(await request(broken, "ask"), { decision: "decline" })
    const seen = []
    const yes = await c.start({
      cwd,
      onPermission: async (r) => {
        seen.push(r)
        return "allow-once"
      },
    })
    assert.deepEqual(await request(yes, "ask-file"), { decision: "accept" })
    assert.deepEqual(await request(yes, "ask-session"), { decision: "decline" })
    assert.deepEqual(await request(yes, "ask-broad"), { permissions: {}, scope: "turn" })
    // Keep the decision pending until the server resolves it. The two wire
    // messages may arrive in separate reads.
    const ui = Promise.withResolvers()
    const pending = await c.start({ cwd, onPermission: () => ui.promise })
    assert.deepEqual(await request(pending, "ask-resolved"), { decision: "decline" })
    ui.resolve("allow-once")
    assert.deepEqual(
      seen.map((r) => r.action),
      ["file-change"],
    )
  },
)

run(
  "pending approval leaves the shared server responsive and is revoked by cancellation",
  async (t) => {
    const c = client(t)
    const asked = Promise.withResolvers()
    const answer = Promise.withResolvers()
    const a = await c.start({
      cwd,
      onPermission: (req, signal) => {
        asked.resolve({ req, signal })
        return answer.promise
      },
    })
    const b = await c.start(options)
    const current = a.prompt("ask")
    const { req, signal } = await asked.promise
    assert.equal(req.turnId, current.id)
    assert.equal(req.description, "ls")
    assert.equal(req.action, "command")
    assert.deepEqual(await b.prompt("sibling").result, ok("sibling"))
    await current.cancel()
    assert(signal.aborted)
    answer.resolve("allow-once")
    assert.deepEqual(await current.result, { status: "cancelled" })
    assert.deepEqual(await a.prompt("again").result, ok("again"))
  },
)

for (const [action, code] of [
  ["crash", "transport"],
  ["malformed", "protocol"],
]) {
  run(
    "Codex " + action + " settles every active turn and only reconnects on a new open",
    async (t) => {
      const pids = []
      const c = client(t, { onSpawn: (pid) => pids.push(pid) })
      const a = await c.start(options)
      const b = await c.start(options)
      const waiting = a.prompt("wait")
      const failure = b.prompt(action)
      for (const turn of [waiting, failure]) assert.equal((await turn.result).error.code, code)
      assert.equal((await a.prompt("stale").result).error.code, code)
      assert.equal(pids.length, 1)
      const fresh = await c.start(options)
      assert.deepEqual(await fresh.prompt("new").result, ok("new"))
      assert.equal(pids.length, 2)
    },
  )
}

run("aborting an open keeps other threads alive even if the RPC has not replied", async (t) => {
  const c = client(t)
  const a = await c.start(options)
  const controller = new AbortController()
  const opening = assert.rejects(c.resume(ref("stalled"), { cwd, signal: controller.signal }), {
    code: "aborted",
  })
  await delay(15)
  controller.abort()
  await opening
  assert.deepEqual(await a.prompt("works").result, ok("works"))
})

run("closing during initialization releases the process", async (t) => {
  const c = client(t, { env: { PATH: process.env.PATH, STALL: "boot" } })
  await assert.rejects(c.start({ cwd, signal: AbortSignal.abort() }), { code: "aborted" })
  const opening = assert.rejects(c.start(options), { code: "aborted" })
  await c.close()
  await opening
})

run("spawn errors are typed", async (t) => {
  const c = client(t, { executable: executable + ".missing" })
  await assert.rejects(c.start(options), { code: "transport" })
})
