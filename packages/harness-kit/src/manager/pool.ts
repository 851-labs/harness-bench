import { HarnessError, type Agent, type Harness, type Session } from "../core/index.js"
import { abortable, checkSignal } from "../core/adapter.js"
import type { AdapterName, SessionPolicy } from "./types.js"

interface Lease {
  harness: Harness
  release(session?: Session): Promise<void>
}

type Worker = { harness: Harness; users: number; closing?: Promise<void> }
type Idle = () => Promise<void>

function limit(name: string, value: number, min = 0, max = Number.MAX_SAFE_INTEGER) {
  if (!Number.isSafeInteger(value) || value < min || value > max)
    throw new RangeError(`Invalid ${name}`)
  return value
}

// Each pool belongs to exactly one configured adapter. A lease counts while
// opening, so an unrelated close cannot stop a worker that is still in use.
class Pool {
  readonly agent: Agent
  readonly #strategy: NonNullable<SessionPolicy["strategy"]>
  readonly #size: number
  readonly #maxIdle: number
  readonly timeout: number | null
  readonly #workers = new Map<string | symbol | number, Worker>()
  readonly #idle = new Set<Idle>()

  constructor(
    name: AdapterName,
    private readonly factory: () => Harness,
    policy: SessionPolicy = {},
  ) {
    const codex = name === "codex"
    const claude = name === "claude" || name === "claude-code"
    this.agent = codex ? "codex" : claude ? "claude-code" : "acp"
    this.#strategy =
      policy.strategy === undefined ? (codex ? "shared" : "per-session") : policy.strategy
    if (
      !["shared", "per-workspace", "per-session", "bounded-pool"].includes(this.#strategy) ||
      (claude && this.#strategy !== "per-session")
    )
      throw new TypeError(`Unsupported strategy for ${name}`)
    if (this.#strategy !== "bounded-pool" && policy.poolSize !== undefined)
      throw new TypeError("poolSize requires bounded-pool")
    this.#size = policy.strategy === "bounded-pool" ? limit("poolSize", policy.poolSize, 1) : 1
    this.#maxIdle = limit(
      "maxIdleSessions",
      policy.maxIdleSessions === undefined ? (codex ? 32 : 4) : policy.maxIdleSessions,
    )
    const timeout =
      policy.idleTimeoutMs === undefined ? (codex ? null : 60_000) : policy.idleTimeoutMs
    this.timeout = timeout === null ? null : limit("idleTimeoutMs", timeout, 0, 2_147_483_647)
  }

  #slot(cwd: string) {
    switch (this.#strategy) {
      case "per-session":
        return Symbol()
      case "per-workspace":
        return cwd
      case "shared":
        return 0
      case "bounded-pool": {
        let best = 0
        let count = Infinity
        for (let i = 0; i < this.#size; i++) {
          const worker = this.#workers.get(i)
          if (!worker) return i
          if (!worker.closing && worker.users < count) {
            count = worker.users
            best = i
          }
        }
        return best
      }
    }
  }

  async acquire(cwd: string, signal: AbortSignal): Promise<Lease> {
    checkSignal(signal)
    const slot = this.#slot(cwd)
    let worker = this.#workers.get(slot)
    // A slot still belongs to a terminating process. Recheck placement after
    // waiting because other opens may also have been queued on that slot.
    if (worker?.closing) {
      await abortable(worker.closing, signal)
      return this.acquire(cwd, signal)
    }
    if (!worker) {
      const harness = this.factory()
      if (harness.agent !== this.agent) {
        void harness.close().catch(() => {})
        throw new HarnessError("protocol", "Adapter factory returned a different agent")
      }
      worker = { harness, users: 0 }
      this.#workers.set(slot, worker)
    }
    worker.users++
    const owner = worker
    return {
      harness: owner.harness,
      release: async (session) => {
        if (--owner.users === 0) {
          owner.closing = Promise.resolve()
            .then(() => owner.harness.close())
            .finally(() => this.#workers.delete(slot))
          await owner.closing
        } else {
          await session?.close()
        }
      },
    }
  }

  activate(idle: Idle) {
    this.#idle.delete(idle)
  }

  park(idle: Idle) {
    if (this.timeout === 0 || this.#maxIdle === 0) return idle()
    this.#idle.add(idle)
    if (this.#idle.size > this.#maxIdle) {
      const oldest = this.#idle.values().next().value!
      this.#idle.delete(oldest)
      return oldest()
    }
  }
}

export { Pool }
export type { Lease }
