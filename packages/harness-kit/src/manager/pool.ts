import { HarnessError, type Agent, type Harness, type Session } from "../core/index.js"
import { WorkerSlots } from "./workers.js"
import type { ProviderPolicy } from "./provider-types.js"
import type { AdapterName, SessionPolicy } from "./types.js"

interface Lease<W = Harness> {
  harness: W
  release(session?: Session): Promise<void>
}

type Resource = { agent?: Agent; close?(): Promise<void> }
type Idle = () => Promise<void>

function limit(name: string, value: number, min = 0, max = Number.MAX_SAFE_INTEGER) {
  if (!Number.isSafeInteger(value) || value < min || value > max)
    throw new RangeError(`Invalid ${name}`)
  return value
}

// Each pool belongs to exactly one configured adapter. A lease counts while
// opening, so an unrelated close cannot stop a worker that is still in use.
class Pool<W extends Resource = Harness> {
  readonly agent: Agent
  readonly #strategy: NonNullable<SessionPolicy["strategy"]>
  readonly #size: number
  readonly #maxIdle: number
  readonly recoveryDelays: readonly number[]
  readonly timeout: number | null
  readonly #workers = new WorkerSlots<W>((worker) => worker.close?.())
  readonly #idle = new Set<Idle>()

  constructor(
    name: AdapterName,
    private readonly factory: () => W,
    policy: ProviderPolicy = {},
  ) {
    const codex = name === "codex"
    const claude = name === "claude" || name === "claude-code"
    const delays = policy.recoveryDelaysMs ?? (claude ? [1000, 2000] : [])
    this.recoveryDelays = delays.map((ms) => limit("recoveryDelaysMs", ms, 0, 2_147_483_647))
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

  #slot(cwd: string, scope: string) {
    const slot = (key: number | string) => JSON.stringify([scope, key])
    switch (this.#strategy) {
      case "per-session":
        return Symbol()
      case "per-workspace":
        return slot(cwd)
      case "shared":
        return slot(0)
      case "bounded-pool": {
        let best = 0
        let count = Infinity
        for (let i = 0; i < this.#size; i++) {
          const worker = this.#workers.get(slot(i))
          if (!worker) return slot(i)
          if (!worker.closing && worker.users < count) {
            count = worker.users
            best = i
          }
        }
        return slot(best)
      }
    }
  }

  async acquire(cwd: string, signal: AbortSignal, scope = ""): Promise<Lease<W>> {
    const claim = await this.#workers.acquire(
      () => this.#slot(cwd, scope),
      () => {
        const harness = this.factory()
        if (harness.agent !== undefined && harness.agent !== this.agent) {
          void harness.close?.().catch(() => {})
          throw new HarnessError("protocol", "Adapter factory returned a different agent")
        }
        return harness
      },
      signal,
    )
    return {
      harness: claim.worker,
      release: (session) => claim.release(session ? () => session.close() : undefined),
    }
  }

  activate(idle: Idle) {
    this.#idle.delete(idle)
  }

  get retainsIdle() {
    return this.timeout !== 0 && this.#maxIdle !== 0
  }

  park(idle: Idle) {
    if (!this.retainsIdle) return idle()
    this.#idle.add(idle)
    if (this.#idle.size > this.#maxIdle) {
      const oldest = this.#idle.values().next().value!
      this.#idle.delete(oldest)
      return oldest()
    }
  }
}

function createPools<W extends Resource>(
  adapters: Readonly<Record<string, () => W>>,
  policies?: Readonly<Record<string, SessionPolicy | undefined>>,
) {
  const pools = new Map<string, Pool<W>>()
  for (const [name, factory] of Object.entries(adapters)) {
    if (!name.trim() || typeof factory !== "function")
      throw new TypeError(`Invalid adapter: ${name}`)
    pools.set(name, new Pool(name, factory, policies?.[name]))
  }
  if (!pools.size) throw new TypeError("At least one adapter is required")
  for (const name of Object.keys(policies ?? {})) {
    if (!pools.has(name)) throw new TypeError(`No adapter for policy: ${name}`)
  }
  return pools
}

export { createPools, Pool }
export type { Lease, Resource }
