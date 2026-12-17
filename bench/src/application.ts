// Paired application drivers. Both use exactly the same native factory,
// instrumentation, event reader and local replay. No benchmark hooks in the SDK.
import assert from "node:assert/strict"
import {
  createSessionManager,
  type Harness,
  type Session,
  type SessionOptions,
  type SessionManager,
  type SessionRef,
} from "@lil-tech/harness-kit"

type Strategy = "shared" | "per-workspace" | "per-session" | "per-turn" | "bounded-pool"
type Factory = (spawn: (pid: number) => void) => Harness
type Chat = Pick<Session, "ref" | "prompt">
type Options = Required<Pick<SessionOptions, "cwd" | "onPermission">>

interface Application {
  session(id: string, options: Options): Chat | Promise<Chat>
  settle?(id: string): Promise<void>
  close(): Promise<void>
}

// A deliberately small manual baseline. Parallel trials retain all chats. A Map in
// insertion order is enough to implement the same idle-session budget.
function primitives(
  create: () => Harness,
  strategy: Strategy,
  maxIdle: number,
  poolSize: number,
): Application {
  const workers = new Map<string, Harness>()
  const sessions = new Map<string, { slot: string; session: Session }>()
  const saved = new Map<string, SessionRef>()
  return {
    async session(id, options) {
      const existing = sessions.get(id)
      if (existing) {
        sessions.delete(id)
        sessions.set(id, existing)
        return existing.session
      }
      const slot =
        strategy === "shared"
          ? "*"
          : strategy === "per-workspace"
            ? options.cwd
            : strategy === "bounded-pool"
              ? String((Number(id) - 1) % poolSize)
              : id
      const worker = workers.get(slot) ?? create()
      workers.set(slot, worker)
      const ref = saved.get(id)
      const session = ref ? await worker.resume(ref, options) : await worker.start(options)
      sessions.set(id, { slot, session })
      return session
    },
    async settle(id) {
      const ref = sessions.get(id)!.session.ref
      assert(ref)
      saved.set(id, ref)
      if (sessions.size <= maxIdle) return
      const [old, { slot, session }] = sessions.entries().next().value!
      sessions.delete(old)
      if ([...sessions.values()].some((entry) => entry.slot === slot)) {
        await session.close()
      } else {
        await workers.get(slot)!.close()
        workers.delete(slot)
      }
    },
    async close() {
      await Promise.all([...workers.values()].map((h) => h.close()))
      workers.clear()
      sessions.clear()
    },
  }
}

function managed(
  create: () => Harness,
  agent: "codex" | "claude" | "acp",
  strategy: Strategy,
  maxIdle: number,
  poolSize: number,
): Application {
  const errors: Error[] = []
  const onError = (error: Error) => {
    errors.push(error)
  }
  function use<K extends string>(name: K, manager: SessionManager<K>): Application {
    return {
      session: (id, options) => manager.session({ agent: name, id, ...options }),
      async close() {
        await manager.close()
        assert.deepEqual(errors, [])
      },
    }
  }
  const maxIdleSessions = maxIdle
  if (agent === "claude") {
    assert(strategy === "per-session" || strategy === "per-turn")
    return use(
      agent,
      createSessionManager({
        adapters: { claude: () => create() as Harness<"claude-code"> },
        policies: { claude: { maxIdleSessions } },
        onError,
      }),
    )
  }
  const policy =
    strategy === "bounded-pool"
      ? ({ strategy, poolSize, maxIdleSessions } as const)
      : ({ strategy: strategy === "per-turn" ? "per-session" : strategy, maxIdleSessions } as const)
  if (agent === "codex")
    return use(
      agent,
      createSessionManager({
        adapters: { codex: () => create() as Harness<"codex"> },
        policies: { codex: policy },
        onError,
      }),
    )
  return use(
    agent,
    createSessionManager({
      adapters: { acp: () => create() as Harness<"acp"> },
      policies: { acp: policy },
      onError,
    }),
  )
}

// Observe actual factory calls. Map logical chat IDs to native IDs after each
// reply, including parallel replies whose open operations finish out of order.
function application(
  factory: Factory,
  agent: "codex" | "claude" | "acp",
  driver: string,
  strategy: Strategy,
  limit: number,
  poolSize: number,
) {
  const refs = new Map<string, string>()
  const live = new Map<string, number>()
  const opened = new Map<string, { pid: number; startupMs: number | undefined; openMs: number }>()
  const removed = new Set<string>()
  let servers = 0
  function create(): Harness {
    const start = performance.now()
    let worker: number
    let startupMs: number | undefined
    const harness = factory((child) => {
      assert(!worker, "Unexpected process replacement")
      worker = child
      servers++
      startupMs = performance.now() - start
    })
    function remove(native: string) {
      assert(live.delete(native))
      removed.add(native)
    }
    async function observe(open: () => Promise<Session>) {
      const before = performance.now()
      const session = await open()
      const openMs = performance.now() - before
      assert(worker && !live.has(session.id))
      live.set(session.id, worker)
      opened.set(session.id, { pid: worker, startupMs, openMs })
      startupMs = undefined
      return {
        id: session.id,
        get isClosed() {
          return session.isClosed ?? false
        },
        get ref() {
          return session.ref
        },
        prompt: session.prompt.bind(session),
        async close() {
          await session.close()
          remove(session.id)
        },
      }
    }
    return {
      agent: harness.agent,
      start: (options) => observe(() => harness.start(options)),
      resume: (ref, options) => observe(() => harness.resume(ref, options)),
      async close() {
        await harness.close()
        for (const [native, child] of live) if (child === worker) remove(native)
      },
    }
  }

  const maxIdle = strategy === "per-turn" ? 0 : limit
  const app =
    driver === "typescript-manager"
      ? managed(create, agent, strategy, maxIdle, poolSize)
      : primitives(create, strategy, maxIdle, poolSize)
  return {
    begin() {
      servers = new Set(live.values()).size
      opened.clear()
      removed.clear()
    },
    session: app.session,
    async settle(id: string, chat: Chat) {
      await app.settle?.(id)
      const native = chat.ref?.id
      assert(native, "Missing native reference")
      if (refs.has(id)) assert.equal(native, refs.get(id), "A resumed thread changed identity")
      else refs.set(id, native)
    },
    snapshot(ids: string[]) {
      const observations = ids.map((id) => {
        const native = refs.get(id)!
        removed.delete(native)
        const observation = opened.get(native) ?? { pid: live.get(native) }
        assert(observation.pid, "Missing worker for completed turn")
        return observation
      })
      let evicted: number | undefined
      if (removed.size) {
        assert.equal(removed.size, 1)
        for (const [id, native] of refs) if (removed.has(native)) evicted = Number(id)
        assert(evicted)
      }
      return {
        observations,
        servers,
        retained: [...new Set(live.values())],
        loaded: live.size,
        evicted,
      }
    },
    async close() {
      await app.close()
      assert.equal(live.size, 0, "Application left a live thread")
    },
  }
}

export { application }
export type { Strategy, Chat }
