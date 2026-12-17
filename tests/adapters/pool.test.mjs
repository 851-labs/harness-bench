import assert from "node:assert/strict"
import test from "node:test"
import { createCodexPool } from "@lil-tech/harness-kit/codex"

function appServer() {
  const calls = []
  let closed = 0
  let count = 0
  return {
    calls,
    onNotification(fn) {
      this.event = fn
    },
    onRequest(fn) {
      this.ask = fn
    },
    onClose(fn) {
      this.crash = fn
    },
    notify(method, params) {
      calls.push({ method, params })
    },
    request(method, params) {
      calls.push({ method, params })
      if (method === "thread/resume") return Promise.resolve({ thread: { id: params.threadId } })
      if (method === "thread/start" || method === "thread/fork")
        return Promise.resolve({ thread: { id: "t" + ++count } })
      return Promise.resolve({})
    },
    close() {
      closed++
    },
    authRejected() {
      return true
    },
    get closed() {
      return closed
    },
  }
}

function setup(t) {
  const pool = createCodexPool()
  const servers = []
  const open = async () => {
    const server = appServer()
    servers.push(server)
    return server
  }
  const acquire = async (scope = "same") => {
    const client = await pool.acquire(scope, open)
    t.after(() => client.closeAndWait())
    return client
  }
  return { servers, pool, open, acquire }
}

test("pool coalesces simultaneous launches, isolates scopes and retries after a failed start", async (t) => {
  const { servers, pool, open, acquire } = setup(t)
  await assert.rejects(pool.acquire(" ", open), TypeError)
  const fail = () => {
    throw new Error("spawn failed")
  }
  await Promise.all(
    [pool.acquire("same", fail), acquire()].map((x) => assert.rejects(x, /spawn failed/)),
  )
  const [first, second, other] = await Promise.all([acquire(), acquire(), acquire("other")])
  assert.equal(servers.length, 2)
  assert.equal(first.authRejected(), true)
  assert.equal(first.closeAndWait(), first.closeAndWait())
  await first.closeAndWait()
  await other.closeAndWait()
  assert.deepEqual(
    servers.map((s) => s.closed),
    [0, 1],
  )
  await second.closeAndWait()
  assert.equal(servers[0].closed, 1)
  await acquire()
  assert.equal(servers.length, 3)
})

test("pool isolates prompt events, requests, descendant threads and title threads", async (t) => {
  const { servers, acquire } = setup(t)
  const [one, two] = await Promise.all([acquire(), acquire()])
  const [server] = servers
  const events = [[], []]
  for (const [n, lease] of [one, two].entries()) {
    lease.onNotification((method, params) => events[n].push([method, params.threadId]))
    lease.onRequest(async () => n)
  }
  await one.request("thread/start")
  await two.request("thread/fork", { threadId: "t1" })
  await one.request("thread/start", { ephemeral: true })
  const spawn = {
    type: "collabAgentToolCall",
    tool: "spawnAgent",
    receiverThreadIds: ["child", "t2"],
  }
  server.event("item/completed", { threadId: "t1", item: spawn })
  server.event("item/started", {
    threadId: "child",
    item: { type: "subAgentActivity", kind: "started", agentThreadId: "nested" },
  })
  server.event("item/completed", { threadId: "t2" })
  server.event("item/completed", { threadId: "nested" })
  server.event("turn/completed", { threadId: "t3" })
  server.event("account/rateLimits/updated", {})
  server.event("unscoped", {})
  assert.deepEqual(events, [
    [
      ["item/completed", "t1"],
      ["item/started", "child"],
      ["item/completed", "nested"],
      ["turn/completed", "t3"],
      ["account/rateLimits/updated", undefined],
    ],
    [
      ["item/completed", "t2"],
      ["account/rateLimits/updated", undefined],
    ],
  ])
  const ask = (threadId) =>
    server.ask("command/requestApproval", { threadId }, new AbortController().signal)
  assert.equal(await ask("nested"), 0)
  assert.equal(await ask("t2"), 1)
  await assert.rejects(ask("orphan"), { code: "protocol" })
  await assert.rejects(one.request("turn/steer", { threadId: "t2" }), { code: "protocol" })
  assert.throws(() => two.notify("test", { threadId: "t1" }), { code: "protocol" })
  one.notify("test", { threadId: "t1" })
  assert.equal(server.calls.at(-1).method, "test")
  server.event("thread/closed", { threadId: "t1" })
  await assert.rejects(ask("nested"), { code: "protocol" })
  await two.request("thread/resume", { threadId: "t1" })
  assert.equal(await ask("t1"), 1)
})

test("closing a lease interrupts only its active turn and aborts decisions before unsubscribe", async (t) => {
  const { servers, acquire } = setup(t)
  const [one, two] = await Promise.all([acquire(), acquire()])
  const [server] = servers
  await one.request("thread/start")
  await two.request("thread/start")
  let approval
  one.onRequest((_method, _params, signal) => {
    approval = signal
    return new Promise(() => {})
  })
  server.event("turn/started", { threadId: "t1", turn: { id: "turn" } })
  const pending = server.ask(
    "file/requestApproval",
    { threadId: "t1" },
    new AbortController().signal,
  )
  const rejection = assert.rejects(pending, { code: "aborted" })
  one.close()
  await one.closeAndWait()
  await rejection
  assert.equal(approval.aborted, true)
  assert.deepEqual(server.calls.slice(2), [
    { method: "turn/interrupt", params: { threadId: "t1", turnId: "turn" } },
    { method: "thread/unsubscribe", params: { threadId: "t1" } },
  ])
  assert.equal(server.closed, 0)
  await assert.rejects(one.request("thread/start"), { code: "closed" })
  await two.request("turn/start", { threadId: "t2" })
  await two.request("thread/resume", { threadId: "t1" })
})

test("pool refuses simultaneous resumes and detaches an open completed after release", async (t) => {
  const { servers, acquire } = setup(t)
  const [one, two] = await Promise.all([acquire(), acquire()])
  const [server] = servers
  const reply = Promise.withResolvers()
  const detached = Promise.withResolvers()
  server.request = async (method, params) => {
    if (method === "thread/unsubscribe") return detached.resolve(params)
    return reply.promise
  }
  const pending = one.request("thread/resume", { threadId: "saved" })
  await assert.rejects(two.request("thread/resume", { threadId: "saved" }), { code: "busy" })
  const rejected = assert.rejects(pending, { code: "closed" })
  await one.closeAndWait()
  await rejected
  reply.resolve({ thread: { id: "saved" } })
  assert.deepEqual(await detached.promise, { threadId: "saved" })
})

test("a crashed server rejects all affected leases without replaying the prompt", async (t) => {
  const { servers, acquire } = setup(t)
  const [one, two, other] = await Promise.all([acquire(), acquire(), acquire("other")])
  const [server] = servers
  const failure = new Error("app-server exited")
  const errors = []
  for (const client of [one, two, other]) client.onClose((error) => errors.push(error))
  await one.request("thread/start")
  let prompts = 0
  server.request = async () => {
    prompts++
    return new Promise(() => {})
  }
  const pending = one.request("turn/start", { threadId: "t1" })
  server.crash(failure)
  await assert.rejects(pending, (error) => error === failure)
  assert.deepEqual(errors, [failure, failure])
  await assert.rejects(two.request("thread/start"), { code: "closed" })
  assert.equal(servers.length, 2)
  const next = await acquire()
  await next.request("thread/resume", { threadId: "t1" })
  assert.equal(servers.length, 3)
  assert.equal(prompts, 1)
})

test("a replacement waits for the last worker to finish shutting down", async (t) => {
  const { servers, acquire } = setup(t)
  const first = await acquire()
  const drain = Promise.withResolvers()
  const stopping = Promise.withResolvers()
  servers[0].closeAndWait = () => {
    stopping.resolve()
    return drain.promise
  }
  first.close()
  const next = acquire()
  await stopping.promise
  assert.equal(servers.length, 1)
  drain.resolve()
  await next
  assert.equal(servers.length, 2)
})

for (const timing of ["sync", "async"]) {
  test(
    "only the sole lease can kill a worker and relaunch waits through " + timing + " exit",
    async (t) => {
      const pool = createCodexPool()
      const done = Promise.withResolvers()
      const worker = appServer()
      let kills = 0
      worker.killAndWait = () => {
        kills++
        if (timing === "sync") worker.crash(new Error("immediate exit"))
        return done.promise
      }
      const open = async () => worker
      const a = await pool.acquire("workspace", open)
      const b = await pool.acquire("workspace", open)
      t.after(() => done.resolve())
      const kill = a.killAndWait
      assert.equal(typeof kill, "function")
      assert.equal(kill(), undefined)
      assert.equal(kills, 0)
      assert.deepEqual(await b.request("thread/start"), { thread: { id: "t1" } })
      await b.closeAndWait()
      assert.equal(b.killAndWait(), undefined)
      const stopped = kill()
      assert.ok(stopped)
      assert.equal(kill(), undefined)
      assert.equal(a.closeAndWait(), stopped)
      if (timing === "async") worker.crash(new Error("child exited before cleanup finished"))
      await assert.rejects(a.request("thread/start"), { code: "closed" })
      let launches = 0
      const next = pool.acquire("workspace", async () => {
        launches++
        return appServer()
      })
      await new Promise((resolve) => setImmediate(resolve))
      assert.equal(launches, 0)
      assert.equal(kills, 1)
      done.resolve()
      await stopped
      await (await next).closeAndWait()
      assert.equal(launches, 1)
      assert.equal(worker.closed, 0)
    },
  )
}
