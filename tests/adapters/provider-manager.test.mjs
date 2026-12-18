import assert from "node:assert/strict"
import test from "node:test"
import { createSessionManager, createWorkerPool } from "@lil-tech/harness-kit"

const run = (name, fn) => test("manager / providers / " + name, { timeout: 5000 }, fn)
const request = (id, changes = {}) => ({
  agent: "codex",
  cwd: ".",
  scope: "one",
  context: {},
  onEvent() {},
  ...(id && { id }),
  ...changes,
})
const stop = { runtimeState: "reusable" }
const retire = { runtimeState: "retire", resumesInterruptedTurn: true }

function setup(t, policy = {}, hooks = {}) {
  const workers = [],
    bindings = [],
    events = [],
    errors = []
  let sequence = 0
  const provider = () => {
    const worker = { id: workers.length, closed: 0 }
    workers.push(worker)
    const connect = async (req, parent, saved) => {
      const id = hooks.id ?? saved ?? "native-" + ++sequence
      const pending = Promise.withResolvers()
      const binding = {
        id,
        metadata: { parent, id, worker: worker.id, context: req.context },
        controls: { finish: pending.resolve, recover: req.waitForRecovery },
        exited: () => !!binding.dead,
        resumable: hooks.resumable,
        canRelease: () => !binding.pinned,
        prompt: async (input) => {
          binding.count++
          await req.emit(input)
          if (input === "crash") {
            binding.dead = true
            throw new Error("lost worker")
          }
          if (input === "hold") return pending.promise
          return { input, id }
        },
        emit: req.emit,
        closed: 0,
        count: 0,
        cancelled: 0,
        async close() {
          binding.closed++
          pending.resolve("closed")
          await hooks.close?.(binding)
        },
        async cancel() {
          binding.cancelled++
          pending.resolve("cancel")
          return stop
        },
        async pauseForRestart() {
          pending.resolve("paused")
          return retire
        },
      }
      bindings.push(binding)
      await hooks.open?.(req, binding)
      return binding
    }
    return {
      start: (req) => connect(req),
      resume: (id, req) => connect(req, undefined, id),
      fork: (id, req) => connect(req, id),
      async close() {
        worker.closed++
      },
    }
  }
  const manager = createSessionManager({
    providers: { codex: provider, gemini: provider, claude: provider },
    policies: { codex: policy },
    onActivity(activity, key) {
      events.push([activity, key.id])
      hooks.observe?.(activity, key)
    },
    onError: (error) => errors.push(error),
  })
  t.after(async () => {
    await manager.close()
    for (const w of workers) assert.equal(w.closed, 1)
    for (const session of bindings) assert.equal(session.closed, 1)
  })
  return { manager, workers, bindings, errors, events }
}

run("keeps a rich turn and event stream alive across a reattachment", async (t) => {
  const { manager, bindings, workers, events } = setup(t)
  const incoming = [],
    other = []
  const started = Promise.withResolvers()
  const first = await manager.open(
    request(undefined, {
      onEvent: (state, e) => {
        incoming.push(e)
        started.resolve()
      },
    }),
  )
  const id = first.key.id
  const done = first.prompt("hold")
  await started.promise
  await assert.rejects(first.prompt("duplicate"), { code: "busy" })
  const attached = await Promise.all(
    [0, 1, 2].map(() => manager.open(request(id, { onEvent: (state, e) => other.push(e) }))),
  )
  for (const chat of attached) assert.equal(chat, first)
  assert.equal(manager.get(id), first)
  assert.equal(workers.length, 1)
  assert.equal(bindings.length, 1)
  await bindings[0].emit("after reconnect")
  await first.control(async (c) => c.finish("done"))
  assert.equal(await done, "done")
  assert.deepEqual(incoming, ["hold"])
  assert.deepEqual(other, ["after reconnect"])
  const input = { text: "analyze", images: ["asset"] }
  assert.deepEqual(await first.prompt(input), { input, id })
  assert.equal(events.filter(([type]) => type === "attach").length, 3)
})

run("fork, idle eviction and resume preserve native identity and never re-fork", async (t) => {
  const { manager, bindings, events } = setup(t, { maxIdleSessions: 1 })
  const a = await manager.open(request("a"))
  const b = await manager.open(request(undefined, { forkFrom: "a" }))
  assert.notEqual(b.key.id, "a")
  assert.equal(b.metadata.parent, "a")
  await b.prompt("first")
  await a.prompt("evict")
  assert.equal(b.loaded, false)
  assert.equal(bindings[1].closed, 1)
  assert.deepEqual(await b.prompt("resume"), { input: "resume", id: b.key.id })
  assert.equal(b.metadata.parent, undefined)
  assert.deepEqual(
    events.filter(([e, id]) => id === b.key.id).map(([e]) => e),
    ["fork", "prompt", "release", "resume", "prompt"],
  )
  assert.equal(a.loaded, false)
  assert.equal(Array.from(manager.sessions()).length, 2)
})

run("an active turn, control or background task is pinned through idle pressure", async (t) => {
  const { manager, bindings } = setup(t, { maxIdleSessions: 0 })
  const start = Promise.withResolvers(),
    finish = Promise.withResolvers()
  const a = await manager.open(request("a"))
  const control = a.control(async () => {
    start.resolve()
    await finish.promise
  })
  await start.promise
  await a.prompt("one")
  await assert.rejects(a.release(), { code: "busy" })
  assert.equal(a.loaded, true)
  finish.resolve()
  await control
  assert(!a.loaded)
  const b = await manager.open(request("b"))
  bindings.at(-1).pinned = true
  await b.prompt("busy")
  assert(b.loaded)
  bindings.at(-1).pinned = false
  await b.prompt("done")
  assert(!b.loaded)
})

run(
  "separates worker scopes and replaces the listener before another account starts",
  async (t) => {
    const { manager, bindings, workers } = setup(t)
    const old = [],
      latest = []
    const a = await manager.open(request("a", { onEvent: (_, x) => old.push(x) }))
    const b = await manager.open(request("b", { scope: "two" }))
    assert.notEqual(a.metadata.worker, b.metadata.worker)
    const updated = await manager.open(
      request("a", { scope: "two", onEvent: (_, x) => latest.push(x) }),
    )
    assert.notEqual(updated, a)
    assert.equal(updated.metadata.worker, b.metadata.worker)
    assert.equal(workers[0].closed, 1)
    await bindings[0].emit("late")
    await updated.prompt("fresh")
    assert.deepEqual(old, [])
    assert.deepEqual(latest, ["fresh"])
    await assert.rejects(a.prompt("old account"), { code: "closed" })
  },
)

run(
  "retiring a paused worker removes only its handle and permits an explicit resume",
  async (t) => {
    const { manager, bindings } = setup(t, { strategy: "per-session" })
    const started = Promise.withResolvers()
    const a = await manager.open(request("a", { onEvent: () => started.resolve() }))
    const peer = await manager.open(request("b"))
    const done = a.prompt("hold")
    await started.promise
    assert.deepEqual(await a.pauseForRestart(), retire)
    assert.equal(await done, "paused")
    assert.equal(manager.get("a"), undefined)
    assert.equal(bindings[0].closed, 1)
    assert(peer.loaded)
    const resumed = await manager.open(request("a", { context: { resumeInterruptedTurn: true } }))
    assert.equal(resumed.metadata.context.resumeInterruptedTurn, true)
    assert.equal(bindings.length, 3)
    assert.equal(bindings[2].count, 0)
  },
)

run("a worker crash fails once, discards stale events and resumes only on new input", async (t) => {
  const events = []
  const { manager, bindings } = setup(t)
  const session = await manager.open(request("a", { onEvent: (_, event) => events.push(event) }))
  await assert.rejects(session.prompt("crash"), /lost worker/)
  assert.equal(bindings.length, 1)
  assert(!session.loaded)
  await session.prompt("follow-up")
  assert.equal(bindings[0].closed, 1)
  await bindings[0].emit("stale")
  assert.deepEqual(events, ["crash", "follow-up"])
})

run("a failed listener cannot hide a completed native turn or prevent shutdown", async (t) => {
  const { manager, errors } = setup(t)
  const a = await manager.open(
    request("a", {
      onEvent: async () => {
        throw Error("sink")
      },
    }),
  )
  assert.deepEqual(await a.prompt("completed"), { id: "a", input: "completed" })
  assert.equal(errors[0].message, "sink")
  await Promise.all([a.close(), a.close(), manager.close()])
  await assert.rejects(manager.open(request("a")), { code: "closed" })
})

run("cancelling during resume closes a late binding without submitting the prompt", async (t) => {
  const ready = Promise.withResolvers(),
    allow = Promise.withResolvers()
  let attempt = 0
  const { manager, bindings } = setup(
    t,
    {},
    {
      open: async (req) => {
        if (++attempt === 2) {
          ready.resolve(req.signal)
          await allow.promise
        }
      },
    },
  )
  const a = await manager.open(request("a"))
  await a.prompt("initial")
  await a.release()
  const pending = a.prompt("do not send")
  const opening = await ready.promise
  assert.deepEqual(await a.cancel(), stop)
  assert(opening.aborted)
  allow.resolve()
  await assert.rejects(pending, { code: "aborted" })
  assert.equal(bindings[1].count, 0)
  assert.equal(bindings[1].closed, 1)
  assert.deepEqual(await a.prompt("new"), { id: "a", input: "new" })
})

run(
  "cancelling a running turn keeps its native worker and never affects a subsequent prompt",
  async (t) => {
    const started = Promise.withResolvers(),
      controller = new AbortController()
    const { manager, bindings } = setup(t)
    const a = await manager.open(request("a", { onEvent: () => started.resolve() }))
    const pending = a.prompt("hold", { signal: controller.signal })
    await started.promise
    controller.abort()
    assert.equal(await pending, "cancel")
    assert.equal(bindings[0].cancelled, 1)
    assert.deepEqual(await a.prompt("new"), { id: "a", input: "new" })
    assert.equal(bindings.length, 1)
  },
)

run("a failed or wrong resume never falls back to a new conversation", async (t) => {
  const { manager, bindings } = setup(t, {}, { id: "other" })
  await assert.rejects(manager.open(request("a")), { code: "resume_failed" })
  assert.equal(manager.get("a"), undefined)
  assert.equal(bindings.length, 1)
  assert.equal(bindings[0].closed, 1)
  await assert.rejects(manager.open(request("a", { forkFrom: "parent" })), TypeError)
  await assert.rejects(manager.open(request(undefined, { forkFrom: "other" })), {
    code: "protocol",
  })
  assert.equal(bindings.length, 2)
})

run("shutdown drains in-flight opens and rejects new work", async (t) => {
  const started = Promise.withResolvers(),
    finish = Promise.withResolvers()
  const { manager, bindings } = setup(
    t,
    {},
    {
      open: async () => {
        started.resolve()
        await finish.promise
      },
    },
  )
  const opening = manager.open(request("a"))
  await started.promise
  const closing = manager.close()
  finish.resolve()
  await assert.rejects(opening, { code: "aborted" })
  await closing
  assert.equal(bindings[0].closed, 1)
  assert.equal(Array.from(manager.sessions()).length, 0)
})

run("protects manager internals and rebinds a rotated endpoint on its original pool", async (t) => {
  const { manager, workers, bindings } = setup(t)
  const first = await manager.open(request("a", { bindingKey: "endpoint-a" }))
  const other = await manager.open(request("b", { bindingKey: "endpoint-b" }))
  assert.equal(manager.get("a"), first)
  assert(Object.isFrozen(first))
  for (const privateKey of [
    "scope",
    "bindingKey",
    "registry",
    "options",
    "pool",
    "attach",
    "dispose",
  ])
    assert(!(privateKey in first))
  const next = await manager.open(request("a", { bindingKey: "endpoint-c" }))
  assert.notEqual(first, next)
  assert.deepEqual([...manager.sessions()], [other, next])
  assert.equal(workers.length, 1)
  assert.deepEqual(
    bindings.map((b) => b.closed),
    [1, 0, 0],
  )
  await assert.rejects(first.prompt("stale"), { code: "closed" })
  assert.equal((await other.prompt("peer")).id, "b")
})

run("rechecks idle retention when background work finishes after a turn", async (t) => {
  const released = Promise.withResolvers()
  const { manager, bindings } = setup(
    t,
    { maxIdleSessions: 0 },
    {
      observe: (action) => {
        if (action === "release") released.resolve()
      },
    },
  )
  const chat = await manager.open(request("a"))
  bindings[0].pinned = true
  await chat.prompt("task")
  assert(chat.loaded)
  bindings[0].pinned = false
  await bindings[0].emit("done")
  await released.promise
  assert.equal(chat.loaded, false)
  assert.equal((await chat.prompt("next")).id, "a")
  assert.equal(bindings.length, 2)
})

run("reattaching an evicted conversation waits for input before starting a worker", async (t) => {
  const { manager, workers, bindings } = setup(t, { idleTimeoutMs: 0 })
  const chat = await manager.open(request("saved"))
  await chat.prompt("one")
  assert.equal(chat.loaded, false)
  const events = []
  const same = await manager.open(request("saved", { onEvent: (_, e) => events.push(e) }))
  assert.equal(same, chat)
  assert.equal(workers.length, 1)
  assert.equal(bindings.length, 1)
  await same.prompt("two")
  assert.equal(workers.length, 2)
  assert.equal(bindings.length, 2)
  assert.deepEqual(events, ["two"])
})

run("limits protocol recovery to the current turn without resending input", async (t) => {
  const { manager, bindings, events } = setup(t, { recoveryDelaysMs: [0] })
  const started = Promise.withResolvers()
  const chat = await manager.open(request("a", { onEvent: started.resolve }))
  const { recover, finish } = bindings[0].controls
  assert.equal(await recover(), false)
  const turn = chat.prompt("hold")
  await started.promise
  assert.equal(await recover(), true)
  assert.equal(await recover(), false)
  finish("done")
  assert.equal(await turn, "done")
  assert.equal(await recover(), false)
  assert.equal(bindings[0].count, 1)
  assert.equal(events.filter(([event]) => event === "recover").length, 1)
})
run("cancellation prevents a pending recovery from launching another process", async (t) => {
  const { manager, bindings } = setup(t, { recoveryDelaysMs: [60000] })
  const started = Promise.withResolvers()
  const chat = await manager.open(request("a", { onEvent: started.resolve }))
  const turn = chat.prompt("hold")
  await started.promise
  const recovery = bindings[0].controls.recover()
  await chat.cancel()
  assert.equal(await recovery, false)
  assert.equal(await turn, "cancel")
})
run("servers share startup, drain before replacement and stop just once", async () => {
  const stopped = Promise.withResolvers(),
    started = Promise.withResolvers()
  const pool = createWorkerPool(async (server) => {
    server.stops++
    if (server.id === 1) {
      started.resolve()
      await stopped.promise
    }
  })
  let calls = 0
  const open = () => pool.acquire("owner", async () => ({ stops: 0, id: ++calls }))
  const [a, b] = await Promise.all([open(), open()])
  assert.equal(calls, 1)
  assert.equal(a.worker, b.worker)
  await a.release()
  assert.equal(a.worker.stops, 0)
  const closing = b.release()
  await started.promise
  const next = open()
  assert.equal(calls, 1)
  stopped.resolve()
  await Promise.all([closing, b.release()])
  const c = await next
  assert.equal(c.worker.id, 2)
  assert.equal(a.worker.stops, 1)
  await c.release()
  assert.equal(c.worker.stops, 1)
})
run("startup errors and stale server releases never poison the next generation", async () => {
  const pool = createWorkerPool(
    async (server) => {
      server.stops++
    },
    (server) => server.dead,
  )
  const create = async () => ({ stops: 0, dead: false })
  await assert.rejects(
    pool.acquire("a", async () => {
      throw new Error("start failed")
    }),
    /start failed/,
  )
  const a = await pool.acquire("a", create)
  a.worker.dead = true
  const b = await pool.acquire("a", create)
  assert.notEqual(a.worker, b.worker)
  await a.release()
  const c = await pool.acquire("a", create)
  assert.equal(c.worker, b.worker)
  await Promise.all([c.release(), b.release()])
  assert.equal(a.worker.stops, 1)
  assert.equal(b.worker.stops, 1)
})

run("counts opened history against the idle cap while protecting unsaved chats", async (t) => {
  const { manager, bindings } = setup(t, { maxIdleSessions: 1 })
  const saved = await manager.open(request("saved"))
  const fresh = await manager.open(request())
  assert(saved.loaded)
  const displayed = await manager.open(request("second"))
  assert(!saved.loaded)
  assert(fresh.loaded)
  assert(displayed.loaded)
  assert.equal(bindings[0].count, 0)
  await saved.prompt("next")
  assert(!displayed.loaded)
  assert.equal(bindings.at(-1).id, "saved")
  assert.equal(bindings.at(-1).count, 1)
  assert.equal(bindings[1].closed, 0)
})

run("a broken eviction veto pins the session without losing a completed turn", async (t) => {
  const { manager, bindings, errors } = setup(t, { idleTimeoutMs: 0 })
  const chat = await manager.open(request())
  bindings[0].canRelease = () => {
    throw new Error("not ready")
  }
  assert.equal((await chat.prompt("hello")).input, "hello")
  assert(chat.loaded)
  assert.equal(errors[0].message, "not ready")
  bindings[0].canRelease = () => true
  await chat.release()
  assert(!chat.loaded)
})

run(
  "a zero idle budget drains read-only history without reopening for an immediate prompt",
  async (t) => {
    const released = Promise.withResolvers()
    const { manager, bindings } = setup(
      t,
      { maxIdleSessions: 0 },
      {
        observe: (action, key) => {
          if (action === "release" && key.id === "display") released.resolve()
        },
      },
    )
    const active = await manager.open(request("chat"))
    await active.prompt("now")
    assert.equal(bindings.length, 1)
    assert(!active.loaded)

    const viewed = await manager.open(request("display"))
    const fresh = await manager.open(request())
    const deadline = setTimeout(
      () => released.reject(new Error("saved chat stayed resident")),
      1000,
    )
    try {
      await released.promise
    } finally {
      clearTimeout(deadline)
    }
    assert(fresh.loaded)
    assert(!viewed.loaded)
    assert.equal(bindings.length, 3)
  },
)

run("reattaching during recovery never replaces a running turn's worker", async (t) => {
  const started = Promise.withResolvers()
  const { manager, bindings } = setup(t, { recoveryDelaysMs: [0] })
  const chat = await manager.open(request("saved", { onEvent: () => started.resolve() }))
  const running = chat.prompt("hold")
  await started.promise
  const [binding] = bindings
  binding.dead = true
  const received = []
  const attached = await manager.open(
    request("saved", {
      onEvent: (_, event) => received.push(event),
    }),
  )
  assert.equal(attached, chat)
  assert.equal(bindings.length, 1)
  assert.equal(await binding.controls.recover(), true)
  binding.dead = false
  await binding.emit("continued")
  binding.controls.finish("done")
  assert.equal(await running, "done")
  assert.deepEqual(received, ["continued"])
  assert.equal(binding.count, 1)
})
