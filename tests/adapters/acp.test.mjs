import assert from "node:assert/strict"
import { mkdtemp, readFile, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import test from "node:test"
import { setTimeout as delay } from "node:timers/promises"
import { fileURLToPath } from "node:url"
import { createSessionManager } from "@lil-tech/harness-kit"
import { acp } from "@lil-tech/harness-kit/acp"

const script = fileURLToPath(new URL("./fake-acp.mjs", import.meta.url))
const run = (name, fn) => test("acp / " + name, { timeout: 8000 }, fn)
const ok = (text) => ({ status: "completed", text })
const make = (behavior, opts) =>
  acp({ command: process.execPath, args: [script, behavior], ...opts })
async function setup(t, behavior = "standard", opts = {}) {
  const home = await mkdtemp(join(tmpdir(), "kit-acp-"))
  const path = join(home, "frames")
  const frames = async () =>
    (await readFile(path, "utf8"))
      .trim()
      .split("\n")
      .map((line) => JSON.parse(line))
  const pids = []
  const harness = make(behavior, {
    env: { PATH: process.env.PATH, RECORD: path },
    onSpawn: (pid) => pids.push(pid),
    ...opts,
  })()
  t.after(async () => {
    await harness.close()
    await rm(home, { force: true, recursive: true })
  })
  return { harness, pids, frames }
}

run(
  "initializes once, selects a model and passes session-scoped MCP servers on reopen",
  async (t) => {
    const { harness, pids, frames } = await setup(t, "standard", {
      model: "large",
      authMethod: "key",
      mcpServers: [
        { name: "example", command: "tool", args: ["run"], env: { DEMO: "1" } },
        { name: "remote", type: "http", url: "https://example.com", headers: { test: "one" } },
      ],
    })
    assert.equal(harness.info, null)
    assert.deepEqual(pids, [])
    await Promise.all([harness.prewarm(), harness.prewarm()])
    assert.equal(harness.info.resume, "session/resume")
    const s = await harness.start({ cwd: "." })
    assert.equal(s.models.current, "large")
    assert.deepEqual(
      s.models.available.map((m) => m.id),
      ["small", "large"],
    )
    await assert.rejects(s.models.select("missing"), { code: "agent" })
    await s.models.select("small")
    await assert.rejects(harness.resume(s.ref, { cwd: "." }), { code: "busy" })
    await s.close()
    await assert.rejects(s.models.select("small"), { code: "closed" })
    const restored = await harness.resume(s.ref, { cwd: "." })
    assert.equal(restored.models.current, "large")
    assert.deepEqual(restored.ref, s.ref)
    const calls = await frames()
    assert.deepEqual(
      calls.map((f) => f.method),
      [
        "initialize",
        "authenticate",
        "session/new",
        "session/set_config_option",
        "session/set_config_option",
        "session/close",
        "session/resume",
        "session/set_config_option",
      ],
    )
    assert.equal(calls[2].params.cwd, resolve("."))
    assert.deepEqual(calls[2].params.mcpServers, [
      { name: "example", command: "tool", args: ["run"], env: [{ name: "DEMO", value: "1" }] },
      {
        name: "remote",
        type: "http",
        url: "https://example.com",
        headers: [{ name: "test", value: "one" }],
      },
    ])
    assert.deepEqual(calls[6].params.mcpServers, calls[2].params.mcpServers)
    assert.equal(pids.length, 1)
    await harness.close()
    assert.throws(() => process.kill(pids[0], 0), { code: "ESRCH" })
    await assert.rejects(harness.prewarm(), { code: "closed" })
  },
)

run(
  "falls back to load and legacy model selection without leaking old transcript events",
  async (t) => {
    const { harness, frames } = await setup(t, "legacy", { model: "large" })
    const s = await harness.resume({ agent: "acp", id: "saved" }, { cwd: "." })
    assert.equal(s.id, "saved")
    assert.equal(s.models.current, "large")
    const turn = s.prompt("latest")
    assert.deepEqual(await Array.fromAsync(turn.events), [
      { type: "text.delta", text: "latest" },
      { type: "usage", inputTokens: 7, outputTokens: 3 },
    ])
    assert.deepEqual(await turn.result, ok("latest"))
    assert.deepEqual(
      (await frames()).map((f) => f.method),
      ["initialize", "session/load", "session/set_model", "session/prompt"],
    )
  },
)

run("validates version, authentication and transports before opening", async (t) => {
  for (const [mode, opts, code] of [
    ["bad-version", {}, "protocol"],
    ["standard", { authMethod: "nope" }, "agent"],
    [
      "standard",
      { mcpServers: [{ name: "events", type: "sse", url: "http://localhost/" }] },
      "protocol",
    ],
  ]) {
    const { harness, frames } = await setup(t, mode, opts)
    await assert.rejects(harness.start({ cwd: "." }), { code })
    assert.deepEqual(
      (await frames()).map((f) => f.method),
      ["initialize"],
    )
  }
})

run("shares first-time setup across workers without sharing their processes", async (t) => {
  const home = await mkdtemp(join(tmpdir(), "kit-migration-"))
  const pids = new Set()
  const create = make("migrate", {
    env: { PATH: process.env.PATH, SCHEMA: join(home, "schema") },
    onSpawn: (pid) => pids.add(pid),
  })
  const manager = createSessionManager({ adapters: { custom: create } })
  t.after(async () => {
    await manager.close()
    await rm(home, { force: true, recursive: true })
  })
  const chats = ["a", "b", "c", "d"].map((id) =>
    manager.session({ agent: "custom", id, cwd: home }),
  )
  const turns = chats.map((chat) => chat.prompt(chat.id))
  assert.deepEqual(
    await Promise.all(turns.map((turn) => turn.result)),
    chats.map((chat) => ok(chat.id)),
  )
  assert.equal(pids.size, 4)
})

run("a failed first connection does not poison queued workers", async (t) => {
  const create = make("standard")
  const first = create({
    onSpawn: () => {
      throw new Error("failed to register PID")
    },
  })
  const second = create()
  t.after(() => Promise.all([first.close(), second.close()]))
  const failed = assert.rejects(first.prewarm(), /failed to register PID/)
  const next = second.start({ cwd: "." })
  await failed
  assert.deepEqual(await (await next).prompt("ok").result, ok("ok"))
})

run("ignores malformed optional capabilities and falls back to session/load", async (t) => {
  const { harness, frames } = await setup(t, "invalid-capabilities")
  const session = await harness.resume({ agent: "acp", id: "saved" }, { cwd: "." })
  assert.equal(harness.info.resume, "session/load")
  assert.equal(harness.info.close, false)
  assert.deepEqual(await session.prompt("next").result, ok("next"))
  await session.close()
  assert.deepEqual(
    (await frames()).map((f) => f.method),
    ["initialize", "session/load", "session/prompt"],
  )
})

run("does not replace an ephemeral chat after its worker has been released", async (t) => {
  const manager = createSessionManager({ adapters: { ephemeral: make("ephemeral") } })
  t.after(() => manager.close())
  const chat = manager.session({ agent: "ephemeral", id: "review", cwd: "." })
  assert.deepEqual(await chat.prompt("one").result, ok("one"))
  assert.equal(chat.ref, null)
  assert.equal(chat.persistenceError.code, "persistence")
  assert.deepEqual(await chat.prompt("two").result, ok("two"))
  await chat.release()
  assert.equal((await chat.prompt("three").result).error.code, "resume_failed")
})

run("never silently starts a new conversation on resume failure", async (t) => {
  const { harness, frames } = await setup(t)
  for (const id of ["missing", "wrong", ""]) {
    await assert.rejects(harness.resume({ agent: "acp", id }, { cwd: "." }), {
      code: "resume_failed",
    })
  }
  assert.equal(
    (await frames()).some((f) => f.method === "session/new"),
    false,
  )
  const other = await setup(t, "ephemeral")
  const s = await other.harness.start({ cwd: "." })
  assert.equal(s.ref, null)
  await s.close()
  await assert.rejects(other.harness.resume({ agent: "acp", id: s.id }, { cwd: "." }), {
    code: "resume_failed",
  })
  assert.deepEqual(
    (await other.frames()).map((f) => f.method),
    ["initialize", "session/new"],
  )
})

run(
  "routes concurrent sessions and separates reasoning, file updates, tools and text",
  async (t) => {
    const { harness } = await setup(t)
    const [a, b] = await Promise.all([harness.start({ cwd: "." }), harness.start({ cwd: ".." })])
    const slow = a.prompt("slow")
    assert.equal((await a.prompt("second").result).error.code, "busy")
    await assert.rejects(a.models.select("large"), { code: "busy" })
    const turn = b.prompt("edit")
    assert.deepEqual(await Array.fromAsync(turn.events), [
      { type: "reasoning.delta", text: "thinking" },
      { type: "tool.started", id: "t1", name: "edit", input: { path: "file.txt" } },
      { type: "file.change", id: "t1", path: "file.txt", oldText: null, newText: "hello" },
      {
        type: "tool.finished",
        id: "t1",
        outcome: "success",
        output: [{ type: "text", text: "ok" }],
      },
      { type: "text.delta", text: "ok" },
      { type: "text.delta", text: "!" },
      { type: "usage", inputTokens: 7, outputTokens: 3 },
    ])
    assert.equal(b.models.current, "large")
    assert.deepEqual(await turn.result, ok("ok!"))
    const again = b.prompt("edit")
    await again.result
    assert.equal(
      (await Array.fromAsync(again.events)).filter((e) => e.type === "file.change").length,
      1,
    )
    assert.deepEqual(await slow.result, ok("slow"))
    for (const prompt of ["limited", "error"])
      assert.equal((await a.prompt(prompt).result).error.code, "agent")
    assert.deepEqual(await a.prompt("retry").result, ok("retry"))
  },
)

run(
  "approval defaults to deny and cannot grant permanent access or execute client tools",
  async (t) => {
    const { harness } = await setup(t)
    for (const [onPermission, expected] of [
      [undefined, "no"],
      [
        async () => {
          throw Error()
        },
        "no",
      ],
      [async () => "allow-once", "once"],
    ]) {
      const s = await harness.start({ cwd: ".", onPermission })
      const ask = async (input) => JSON.parse((await s.prompt(input).result).text)
      const grant = await ask("approve")
      assert.equal(grant.outcome.optionId, expected)
      assert.equal((await ask("permanent")).outcome.optionId, "no")
      assert.deepEqual((await ask("ambiguous")).outcome, { outcome: "cancelled" })
      assert.deepEqual((await ask("two-grants")).outcome, { outcome: "cancelled" })
      assert.equal((await ask("unsupported")).code, -32601)
      assert.equal((await ask("question")).action, "decline")
    }
  },
)

run("cancelling a prompt interrupts a pending decision without blocking peers", async (t) => {
  const { harness } = await setup(t)
  const requested = Promise.withResolvers()
  const a = await harness.start({
    cwd: ".",
    onPermission: async (req, signal) => {
      requested.resolve({ req, signal })
      return new Promise(() => {})
    },
  })
  const b = await harness.start({ cwd: "." })
  const pending = a.prompt("approve")
  const { req, signal } = await requested.promise
  assert.equal(req.action, "command")
  assert.equal(req.turnId, pending.id)
  assert.deepEqual(await b.prompt("ok").result, ok("ok"))
  await pending.cancel()
  assert(signal.aborted)
  assert.deepEqual(await pending.result, { status: "cancelled" })
  assert.deepEqual(await a.prompt("continue").result, ok("continue"))
})

run("an aborted open releases its late response on the shared connection", async (t) => {
  const { harness, frames } = await setup(t, "slow")
  await harness.prewarm()
  const control = new AbortController()
  const opening = harness.start({ cwd: ".", signal: control.signal })
  while ((await frames()).length < 2) await delay(5)
  control.abort()
  await assert.rejects(opening, { code: "aborted" })
  const b = await harness.start({ cwd: "." })
  assert.deepEqual(await b.prompt("ok").result, ok("ok"))
  assert((await frames()).some((f) => f.method === "session/close"))
})

run(
  "named adapters isolate pools and references, restore after eviction, and route forms",
  async (t) => {
    const pids = []
    const records = new Map()
    const create = make("standard", { onSpawn: (pid) => pids.push(pid) })
    const manager = createSessionManager({
      adapters: { one: create, two: create },
      policies: {
        one: { strategy: "shared", maxIdleSessions: 1 },
        two: { strategy: "bounded-pool", poolSize: 2 },
      },
      store: {
        load: (key) => records.get(JSON.stringify(key)) ?? null,
        save: (key, ref) => records.set(JSON.stringify(key), ref),
        delete: () => assert.fail("lost reference"),
      },
    })
    t.after(() => manager.close())
    const requests = []
    const key = { agent: "one", cwd: ".", id: "x" }
    const a = manager.session({
      ...key,
      onQuestion: async (req) => {
        requests.push(req)
        return { branch: "main" }
      },
    })
    assert.throws(() => manager.session(key), { code: "busy" })
    const b = manager.session({ ...key, id: "y" })
    const c = manager.session({ ...key, agent: "two" })
    const ask = a.prompt("question")
    assert.deepEqual(JSON.parse((await ask.result).text), {
      action: "accept",
      content: { branch: "main" },
    })
    assert.equal(requests[0].turnId, ask.id)
    assert.equal(requests[0].schema.properties.branch.type, "string")
    assert.equal(a.models.current, "small")
    assert.equal(JSON.parse((await a.prompt("url").result).text).action, "decline")
    const saved = a.ref
    await b.prompt("evict").result
    assert.equal(a.models, undefined)
    await c.prompt("other").result
    assert.notDeepEqual(c.ref, saved)
    assert.deepEqual(await a.prompt("resume").result, ok("resume"))
    assert.deepEqual(a.ref, saved)
    assert.equal(pids.length, 2)
    assert.equal(records.size, 3)
  },
)

run(
  "a crashed process fails in-flight turns and a fresh process resumes without retrying",
  async (t) => {
    const pids = []
    const manager = createSessionManager({
      adapters: { custom: make("standard", { onSpawn: (id) => pids.push(id) }) },
      policies: { custom: { strategy: "shared" } },
    })
    t.after(() => manager.close())
    const a = manager.session({ agent: "custom", id: "a", cwd: "." })
    const b = manager.session({ agent: "custom", id: "b", cwd: "." })
    await a.prompt("first").result
    const ref = a.ref
    const busy = a.prompt("wait")
    await busy.events[Symbol.asyncIterator]().next()
    assert.equal((await b.prompt("crash").result).error.code, "transport")
    assert.equal((await busy.result).error.code, "transport")
    assert.equal(pids.length, 1)
    assert.deepEqual(await a.prompt("retry").result, ok("retry"))
    assert.deepEqual(a.ref, ref)
    assert.equal(pids.length, 2)
    assert.equal((await a.prompt("malformed").result).error.code, "protocol")
  },
)
