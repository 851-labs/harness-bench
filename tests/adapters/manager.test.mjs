import assert from "node:assert/strict"
import { mkdtemp, rm } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"
import test from "node:test"
import { fileURLToPath } from "node:url"
import { setTimeout as delay } from "node:timers/promises"
import { createSessionManager } from "@lil-tech/harness-kit"
import { createCodex } from "@lil-tech/harness-kit/codex"
import { createClaudeCode } from "@lil-tech/harness-kit/claude-code"

const run = (name, fn) => test("manager / " + name, { timeout: 8000 }, fn)
const key = (id, cwd = ".") => ({ id, agent: "codex", cwd })
const ok = (text) => ({ status: "completed", text })
const dead = (pid) => assert.throws(() => process.kill(pid, 0), { code: "ESRCH" })
function setup(t, options = {}, beforeClose) {
  const pids = []
  const opens = []
  const manager = createSessionManager({
    adapters: {
      codex: () => {
        const harness = createCodex({
          executable: fileURLToPath(new URL("./fake-codex.mjs", import.meta.url)),
          env: { PATH: process.env.PATH },
          onSpawn: (pid) => pids.push(pid),
          waitForThreadClosed: true,
        })
        return {
          ...harness,
          start(options) {
            opens.push("start")
            return harness.start(options)
          },
          resume(ref, options) {
            opens.push(ref.id)
            return harness.resume(ref, options)
          },
          async close() {
            await beforeClose?.()
            await harness.close()
          },
        }
      },
    },
    ...options,
  })
  t.after(() => manager.close())
  return { manager, pids, opens }
}

run("lazy shared Codex, independent concurrent turns and stable identity", async (t) => {
  const { manager, pids } = setup(t)
  const s = manager.session(key("a"))
  const b = manager.session(key("b"))
  const c = manager.session(key("a", ".."))
  assert.equal(s, manager.session(key("a", resolve("."))))
  assert(Object.isFrozen(s))
  assert(Object.isFrozen(s.key))
  assert.notEqual(s, c)
  assert.deepEqual(s.key, key("a", resolve(".")))
  assert.equal(s.ref, null)
  assert.equal(pids.length, 0)
  assert.deepEqual(
    await Promise.all([s.prompt("early").result, b.prompt("b").result, c.prompt("c").result]),
    [ok("🚀"), ok("b"), ok("c")],
  )
  assert.equal(pids.length, 1)
  assert.notEqual(s.ref.id, b.ref.id)
  const saved = s.ref
  await s.release()
  assert.deepEqual(s.ref, saved)
  assert.deepEqual(await s.prompt("return").result, ok("return"))
  assert.deepEqual(s.ref, saved)
  assert.equal(pids.length, 1)
  await manager.close()
  dead(pids[0])
})

for (const [policy, expected] of [
  [{ strategy: "per-workspace" }, 2],
  [{ strategy: "per-session" }, 4],
  [{ strategy: "bounded-pool", poolSize: 2 }, 2],
]) {
  run(policy.strategy + " selects workers during simultaneous opens", async (t) => {
    const { manager, pids } = setup(t, { policies: { codex: policy } })
    const results = await Promise.all(
      [".", "..", ".", ".."].map(
        (cwd, i) => manager.session(key(String(i), cwd)).prompt("ok").result,
      ),
    )
    for (const result of results) assert.deepEqual(result, ok("ok"))
    assert.equal(pids.length, expected)
    await manager.close()
    pids.forEach(dead)
  })
}

run("LRU counts only inactive sessions and reloads the oldest saved thread", async (t) => {
  const { manager, opens, pids } = setup(t, { policies: { codex: { maxIdleSessions: 2 } } })
  const [a, b, c, busy] = ["a", "b", "c", "busy"].map((id) => manager.session(key(id)))
  const waiting = busy.prompt("wait")
  assert.equal((await waiting.events[Symbol.asyncIterator]().next()).value.text, "waiting")
  for (const s of [a, b, a, c, a, b]) assert.deepEqual(await s.prompt(s.id).result, ok(s.id))
  assert.deepEqual(opens, ["start", "start", "start", "start", b.ref.id])
  assert.equal(pids.length, 1)
  assert.equal(await waiting.steer("!"), "accepted")
  assert.deepEqual(await waiting.result, ok("waiting!"))
})

run(
  "zero idle capacity releases resources before settling, and close retires the handle",
  async (t) => {
    const { manager, opens, pids } = setup(t, { policies: { codex: { maxIdleSessions: 0 } } })
    const s = manager.session(key("a"))
    assert.deepEqual(await s.prompt("first").result, ok("first"))
    dead(pids[0])
    const ref = s.ref
    assert.deepEqual(await s.prompt("two").result, ok("two"))
    dead(pids[1])
    const closing = s.close()
    assert.equal(closing, s.close())
    assert.throws(() => manager.session(key("a")), { code: "busy" })
    await closing
    assert.equal((await s.prompt("late").result).error.code, "closed")
    const another = manager.session(key("a"))
    assert.notEqual(another, s)
    assert.deepEqual(await another.prompt("three").result, ok("three"))
    assert.deepEqual(opens, ["start", ref.id, ref.id])
    dead(pids[2])
  },
)

run("idle timers expire the final worker and never interrupt an active turn", async (t) => {
  const { manager, opens, pids } = setup(t, { policies: { codex: { idleTimeoutMs: 40 } } })
  const s = manager.session(key("a"))
  await s.prompt("one").result
  const wait = s.prompt("wait")
  assert.equal((await wait.events[Symbol.asyncIterator]().next()).value.text, "waiting")
  await delay(90)
  assert.equal(await wait.steer("!"), "accepted")
  assert.deepEqual(await wait.result, ok("waiting!"))
  const end = Date.now() + 3000
  while (Date.now() < end) {
    try {
      process.kill(pids[0], 0)
    } catch {
      break
    }
    await delay(10)
  }
  dead(pids[0])
  assert.deepEqual(await s.prompt("back").result, ok("back"))
  assert.deepEqual(opens, ["start", s.ref.id])
  assert.equal(pids.length, 2)
})

run("subscriptions observe future turns without stealing the event iterator", async (t) => {
  const errors = []
  const { manager } = setup(t, {
    onError: (e) => {
      errors.push(e.message)
      throw new Error("log")
    },
  })
  const s = manager.session(key("sub"))
  const seen = []
  const off = s.subscribe((event, id) => seen.push([event, id]))
  const broken = s.subscribe(async () => {
    throw new Error("sink")
  })
  const turn = s.prompt("snapshot")
  assert.deepEqual(await turn.result, ok("snapshot"))
  const events = await Array.fromAsync(turn.events)
  assert.equal(events.length, 4)
  assert.deepEqual(
    seen,
    events.map((event) => [event, turn.id]),
  )
  assert.deepEqual(errors, Array(4).fill("sink"))
  broken()
  await s.release()
  const next = s.prompt("next")
  assert.deepEqual(await next.result, ok("next"))
  assert.deepEqual(seen.at(-1), [{ type: "text.delta", text: "next" }, next.id])
  off()
  await s.prompt("later").result
  assert.equal(seen.length, 5)
})

run("turn identity, cancellation, busy and permission scope survive the proxy", async (t) => {
  const { manager } = setup(t)
  const asked = Promise.withResolvers()
  const answer = Promise.withResolvers()
  const s = manager.session({
    ...key("a"),
    onPermission: (request, signal) => {
      asked.resolve({ request, signal })
      return answer.promise
    },
  })
  assert.throws(() => manager.session(key("a")), { code: "busy" })
  const turn = s.prompt("ask")
  const { request, signal } = await asked.promise
  assert.equal(request.turnId, turn.id)
  assert.equal((await s.prompt("too soon").result).error.code, "busy")
  await assert.rejects(s.release(), { code: "busy" })
  await Promise.all([turn.cancel(), turn.cancel()])
  assert.equal(signal.aborted, true)
  answer.resolve("allow-once")
  assert.deepEqual(await turn.result, { status: "cancelled" })
  const next = s.prompt("wait")
  await turn.cancel()
  assert.equal(await turn.steer("late"), "too-late")
  assert.equal(await next.steer("!"), "accepted")
  assert.deepEqual(await next.result, ok("waiting!"))
  const done = s.prompt("wait")
  await done.events[Symbol.asyncIterator]().next()
  const closing = manager.close()
  assert.equal(closing, manager.close())
  assert.throws(() => manager.session(key("a")), { code: "closed" })
  assert.throws(() => s.subscribe(() => {}), { code: "closed" })
  assert.equal((await s.prompt("late").result).error.code, "closed")
  await closing
  assert.deepEqual(await done.result, { status: "cancelled" })
})

run(
  "saved references survive a new manager, and warm turns avoid database round trips",
  async (t) => {
    const log = []
    let stored = null
    const store = {
      load(key) {
        log.push(["load", key])
        return stored
      },
      async save(key, ref) {
        log.push(["save", key])
        stored = structuredClone(ref)
      },
      delete() {
        assert.fail("unexpected invalidation")
      },
    }
    const { manager } = setup(t, { store })
    const s = manager.session(key("a"))
    assert.deepEqual(await s.prompt("first").result, ok("first"))
    assert.deepEqual(stored, s.ref)
    await s.prompt("second").result
    await manager.close()
    const b = setup(t, { store })
    const resumed = b.manager.session(key("a"))
    assert.deepEqual(await resumed.prompt("third").result, ok("third"))
    assert.deepEqual(b.opens, [stored.id])
    assert.deepEqual(log, [
      ["load", s.key],
      ["save", s.key],
      ["load", s.key],
    ])
  },
)

run("bad or missing transcripts fail closed without starting over", async (t) => {
  let ref = { agent: "claude-code", id: "x" }
  const { manager, opens } = setup(t, {
    store: {
      load: () => ref,
      save: () => assert.fail("overwrite"),
      delete: () => assert.fail("delete"),
    },
  })
  assert.equal((await manager.session(key("a")).prompt("bad").result).error.code, "resume_failed")
  ref = { agent: "codex", id: "missing" }
  const s = manager.session(key("b"))
  assert.equal((await s.prompt("missing").result).error.code, "resume_failed")
  assert.equal((await s.prompt("still missing").result).error.code, "resume_failed")
  assert.deepEqual(opens, ["missing", "missing"])
})

run("storage errors do not turn completed work into a retryable prompt", async (t) => {
  const errors = []
  let loads = 0
  let saves = 0
  const { manager, opens } = setup(t, {
    store: {
      async load() {
        if (!loads++) throw new Error("read")
        return null
      },
      async save() {
        if (!saves++) throw new Error("write")
      },
      delete() {},
    },
    onError(e, k) {
      errors.push([e.code, k.id])
    },
  })
  const s = manager.session(key("a"))
  assert.equal((await s.prompt("no read").result).error.code, "persistence")
  assert.equal(opens.length, 0)
  assert.deepEqual(await s.prompt("once").result, ok("once"))
  assert.equal(s.persistenceError.code, "persistence")
  assert.deepEqual(errors, [["persistence", "a"]])
  await s.release()
  assert.equal(s.persistenceError, null)
  assert.equal(saves, 2)
  assert.deepEqual(opens, ["start"])
})

run("cancelling before dispatch or during a pending load starts no process", async (t) => {
  const loading = Promise.withResolvers()
  const { manager, opens } = setup(t, {
    store: {
      load() {
        loading.resolve()
        return new Promise(() => {})
      },
      save() {},
      delete() {},
    },
  })
  const s = manager.session(key("a"))
  assert.deepEqual(await s.prompt("never", { signal: AbortSignal.abort() }).result, {
    status: "cancelled",
  })
  const immediate = s.prompt("nope")
  await immediate.cancel()
  assert.deepEqual(await immediate.result, { status: "cancelled" })
  const controller = new AbortController()
  const pending = s.prompt("nope", { signal: controller.signal })
  await loading.promise
  controller.abort()
  assert.deepEqual(await pending.result, { status: "cancelled" })
  assert.equal(opens.length, 0)
})

run(
  "a crash fails the submitted turn once and restores idle and active peers on demand",
  async (t) => {
    const { manager, pids, opens } = setup(t)
    const a = manager.session(key("a"))
    const b = manager.session(key("b"))
    await a.prompt("one").result
    await b.prompt("two").result
    const ids = [a.ref.id, b.ref.id]
    assert.equal((await a.prompt("crash").result).error.code, "transport")
    assert.equal(pids.length, 1)
    assert.deepEqual(await b.prompt("back").result, ok("back"))
    assert.deepEqual(await a.prompt("next").result, ok("next"))
    assert.deepEqual(opens, ["start", "start", ids[1], ids[0]])
    assert.equal(pids.length, 2)
  },
)

run(
  "Claude sessions own distinct processes, resume natively, and invalidate lost transcripts",
  async (t) => {
    const cwd = await mkdtemp(join(tmpdir(), "kit-manager-"))
    t.after(() => rm(cwd, { recursive: true, force: true }))
    const pids = []
    const invalid = []
    const manager = createSessionManager({
      adapters: {
        claude: () =>
          createClaudeCode({
            executable: fileURLToPath(new URL("./fake-claude.mjs", import.meta.url)),
            env: { PATH: process.env.PATH, HOME: cwd, CLAUDE_CONFIG_DIR: cwd },
            onSpawn: (pid) => pids.push(pid),
          }),
      },
      store: {
        load: () => null,
        save() {},
        delete(key) {
          invalid.push(key)
        },
      },
    })
    t.after(() => manager.close())
    const a = manager.session({ id: "a", agent: "claude", cwd })
    const b = manager.session({ id: "b", agent: "claude", cwd })
    const turn = a.prompt("resume")
    assert.equal(turn.steer, undefined)
    assert.deepEqual(await turn.result, ok("--session-id"))
    const saved = a.ref
    assert.equal(saved.agent, "claude-code")
    assert.deepEqual(await b.prompt("b").result, ok("b"))
    assert.equal(pids.length, 2)
    await a.release()
    dead(pids[0])
    assert.deepEqual(await a.prompt("resume").result, ok("--resume"))
    assert.deepEqual(a.ref, saved)
    assert.deepEqual(await a.prompt("lost").result, ok("lost"))
    assert.deepEqual(invalid, [a.key])
    assert.equal(a.ref, null)
    assert.equal(a.persistenceError.code, "persistence")
    await a.release()
    assert.equal((await a.prompt("lost history").result).error.code, "resume_failed")
    assert.equal(pids.length, 3)
    assert.deepEqual(await b.prompt("fine").result, ok("fine"))
    await manager.close()
    pids.forEach(dead)
  },
)

test("manager / reject invalid policies and unknown keys before spawning", () => {
  const adapters = { codex: createCodex, claude: createClaudeCode }
  for (const policies of [
    { claude: { strategy: "shared" } },
    { codex: { maxIdleSessions: -1 } },
    { codex: { idleTimeoutMs: 2 ** 31 } },
    { claude: { idleTimeoutMs: 1.5 } },
    { codex: { strategy: "bounded-pool" } },
    { codex: { strategy: "bounded-pool", poolSize: 0 } },
    { codex: { poolSize: 1 } },
    { other: {} },
  ])
    assert.throws(() => createSessionManager({ adapters, policies }))
  assert.throws(() => createSessionManager({ adapters: {} }))
  const manager = createSessionManager({ adapters })
  for (const k of [key(""), key("x", ""), { ...key("x"), agent: "other" }])
    assert.throws(() => manager.session(k))
})

run("a closing worker holds its pool slot until exit, and waiters can cancel", async (t) => {
  const stopping = Promise.withResolvers()
  const finish = Promise.withResolvers()
  const { manager, opens, pids } = setup(
    t,
    { policies: { codex: { strategy: "bounded-pool", poolSize: 1 } } },
    () => {
      stopping.resolve()
      return finish.promise
    },
  )
  const first = manager.session(key("a"))
  await first.prompt("one").result
  const release = first.release()
  await stopping.promise
  const queued = manager.session(key("b")).prompt("two")
  const cancelled = manager.session(key("c")).prompt("three")
  try {
    await delay(15)
    assert.equal(opens.length, 1)
    await cancelled.cancel()
    assert.deepEqual(await cancelled.result, { status: "cancelled" })
  } finally {
    finish.resolve()
  }
  await release
  assert.deepEqual(await queued.result, ok("two"))
  assert.equal(opens.length, 2)
  dead(pids[0])
})

run("default Codex policy drops the oldest idle thread after 32 on one server", async (t) => {
  const { manager, opens, pids } = setup(t)
  const sessions = Array.from({ length: 33 }, (_, i) => manager.session(key(String(i))))
  for (const s of sessions) assert.deepEqual(await s.prompt("ok").result, ok("ok"))
  assert.equal(opens.length, 33)
  assert.deepEqual(await sessions[1].prompt("hit").result, ok("hit"))
  assert.deepEqual(await sessions[0].prompt("resume").result, ok("resume"))
  assert.equal(opens.length, 34)
  assert.equal(opens.at(-1), sessions[0].ref.id)
  assert.equal(pids.length, 1)
})

run(
  "default Claude policy retains four idle CLI processes and restores the fifth chat",
  async (t) => {
    const cwd = await mkdtemp(join(tmpdir(), "kit-claude-policy-"))
    const pids = []
    const manager = createSessionManager({
      adapters: {
        "claude-code": () =>
          createClaudeCode({
            executable: fileURLToPath(new URL("./fake-claude.mjs", import.meta.url)),
            env: { PATH: process.env.PATH, HOME: cwd, CLAUDE_CONFIG_DIR: cwd },
            onSpawn: (pid) => pids.push(pid),
          }),
      },
    })
    t.after(async () => {
      try {
        await manager.close()
      } finally {
        await rm(cwd, { recursive: true, force: true })
      }
    })
    const sessions = Array.from({ length: 5 }, (_, i) =>
      manager.session({ id: String(i), agent: "claude-code", cwd }),
    )
    for (const s of sessions) assert.deepEqual(await s.prompt("resume").result, ok("--session-id"))
    dead(pids[0])
    assert.deepEqual(await sessions[1].prompt("resume").result, ok("--session-id"))
    const first = sessions[0].ref
    assert.deepEqual(await sessions[0].prompt("resume").result, ok("--resume"))
    assert.deepEqual(sessions[0].ref, first)
    assert.equal(pids.length, 6)
    dead(pids[2])
    await manager.close()
    pids.forEach(dead)
  },
)

run("release can retry a failed write after the worker was evicted", async (t) => {
  let attempts = 0
  const { manager, pids, opens } = setup(t, {
    policies: { codex: { maxIdleSessions: 0 } },
    store: {
      load() {
        return null
      },
      save() {
        if (++attempts < 3) throw new Error("offline")
      },
      delete() {},
    },
  })
  const session = manager.session(key("a"))
  assert.deepEqual(await session.prompt("once").result, ok("once"))
  dead(pids[0])
  assert.equal(session.persistenceError.code, "persistence")
  await session.release()
  assert.equal(attempts, 3)
  assert.equal(session.persistenceError, null)
  assert.equal(opens.length, 1)
})
