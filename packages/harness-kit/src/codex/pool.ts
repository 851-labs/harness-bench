import { HarnessError } from "../core/index.js"
import { abortable, deadline } from "../core/adapter.js"
import type { CodexClient } from "./client.js"

interface CodexPool {
  /** One scope must represent exactly one identity, environment and trust boundary. */
  acquire(scope: string, open: () => Promise<CodexClient>): Promise<CodexClient>
}

type Handlers = {
  readonly lifetime: AbortController
  readonly closed: Set<(error: Error) => void>
  readonly threads: Map<string, string | undefined>
  readonly children: Map<string, string>
  notify?: Parameters<CodexClient["onNotification"]>[0]
  respond?: Parameters<CodexClient["onRequest"]>[0]
}

const opens = new Set(["thread/start", "thread/resume", "thread/fork"])
const globalNotifications = new Set(["account/rateLimits/updated", "skills/changed"])

function field(value: unknown, key: string): unknown {
  if (!value || typeof value !== "object") return undefined
  return Reflect.get(value, key)
}

function identifier(value: unknown) {
  return typeof value === "string" && value ? value : undefined
}

function threadId(params: unknown) {
  return identifier(field(params, "threadId")) ?? identifier(field(field(params, "thread"), "id"))
}

function spawnedThreads(item: unknown): string[] {
  if (field(item, "type") === "collabAgentToolCall" && field(item, "tool") === "spawnAgent") {
    const ids = field(item, "receiverThreadIds")
    if (Array.isArray(ids)) return ids.filter((id) => identifier(id))
  }
  if (
    field(item, "type") === "subAgentActivity" &&
    ["started", "interacted"].includes(String(field(item, "kind")))
  ) {
    const id = identifier(field(item, "agentThreadId"))
    if (id) return [id]
  }
  return []
}

function rejectClosed() {
  return new HarnessError("closed", "Codex client closed")
}

class Server {
  readonly #clients = new Set<Handlers>()
  readonly #owners = new Map<string, Handlers>()
  readonly #resuming = new Set<string>()
  #failure?: Error
  #killing = false
  stopping?: Promise<void>

  constructor(
    private readonly client: CodexClient,
    private readonly retire: () => void,
  ) {
    client.onClose((error) => {
      // Exit can precede cleanup. The last lease retires the worker after both finish.
      if (this.#killing || this.stopping) return
      this.#failure = error
      retire()
      for (const handlers of this.#clients) {
        handlers.lifetime.abort(error)
        for (const callback of handlers.closed) callback(error)
      }
      this.#clients.clear()
      this.#owners.clear()
    })
    client.onRequest(async (method, params, signal) => {
      const id = threadId(params)
      const owner = id && this.#owners.get(id)
      if (!owner || !owner.respond || owner.lifetime.signal.aborted)
        throw new HarnessError("protocol", "No owner for Codex request")
      const combined = AbortSignal.any([signal, owner.lifetime.signal])
      return abortable(owner.respond(method, params, combined), combined)
    })
    client.onNotification((method, params) => {
      const id = threadId(params)
      if (!id) {
        if (globalNotifications.has(method)) {
          for (const listener of this.#clients) listener.notify?.(method, params)
        }
        return
      }
      const owner = this.#owners.get(id)
      if (!owner || owner.lifetime.signal.aborted) return
      if (method === "item/started" || method === "item/completed") {
        for (const child of spawnedThreads(field(params, "item"))) {
          if (this.#owners.has(child) || this.#resuming.has(child)) continue
          owner.children.set(child, owner.children.get(id) ?? id)
          this.#owners.set(child, owner)
        }
      }
      if (owner.threads.has(id)) {
        if (method === "turn/started")
          owner.threads.set(id, identifier(field(field(params, "turn"), "id")))
        if (method === "turn/completed") owner.threads.set(id, undefined)
      }
      if (method === "thread/closed") this.#forget(owner, id)
      owner.notify?.(method, params)
    })
  }

  #forget(owner: Handlers, id: string) {
    if (this.#owners.get(id) === owner) this.#owners.delete(id)
    owner.threads.delete(id)
    owner.children.delete(id)
    for (const [child, root] of owner.children) {
      if (root !== id) continue
      this.#owners.delete(child)
      owner.children.delete(child)
    }
  }

  async #unsubscribe(id: string) {
    await deadline(
      this.client.request("thread/unsubscribe", { threadId: id }),
      3000,
      "Unsubscribe timed out",
    )
  }

  async #request<T>(owner: Handlers, method: string, params?: unknown): Promise<T> {
    if (owner.lifetime.signal.aborted) throw rejectClosed()
    const id = threadId(params)
    const resume = method === "thread/resume" && id
    if (resume) {
      if (this.#owners.has(resume) || this.#resuming.has(resume))
        throw new HarnessError("busy", "Codex thread is already in use")
      this.#resuming.add(resume)
    } else if (id && method !== "thread/fork" && this.#owners.get(id) !== owner) {
      throw new HarnessError("protocol", "A client may only address its own Codex thread")
    }
    try {
      const result = await this.client.request<T>(method, params)
      if (opens.has(method)) {
        const actual = threadId(result)
        if (!actual) throw new HarnessError("protocol", "Missing Codex thread ID")
        if (this.#owners.has(actual)) throw new HarnessError("busy", "Duplicate Codex thread ID")
        if (owner.lifetime.signal.aborted || (resume && actual !== resume)) {
          await this.#unsubscribe(actual).catch(() => {})
          if (resume && actual !== resume)
            throw new HarnessError("resume_failed", "Unexpected Codex thread ID")
          throw rejectClosed()
        }
        owner.threads.set(actual, undefined)
        this.#owners.set(actual, owner)
      } else if (id && method === "thread/unsubscribe") {
        this.#forget(owner, id)
      }
      if (owner.lifetime.signal.aborted) throw rejectClosed()
      return result
    } finally {
      if (resume) this.#resuming.delete(resume)
    }
  }

  async #release(owner: Handlers, exiting?: Promise<void>) {
    if (!this.#clients.delete(owner)) return exiting
    owner.lifetime.abort(rejectClosed())
    owner.closed.clear()
    if (!this.#clients.size) {
      this.#owners.clear()
      this.stopping = (
        exiting ??
        Promise.resolve().then(() => {
          if (this.client.closeAndWait) return this.client.closeAndWait()
          this.client.close()
        })
      ).finally(this.retire)
      return this.stopping
    }
    await Promise.all(
      Array.from(owner.threads, async ([id, turnId]) => {
        try {
          if (turnId) {
            await deadline(
              this.client.request("turn/interrupt", { threadId: id, turnId }),
              3000,
              "Interrupt timed out",
            ).catch(() => {})
          }
          await this.#unsubscribe(id).catch(() => {})
        } finally {
          this.#forget(owner, id)
        }
      }),
    )
  }

  attach(): CodexClient {
    if (this.#failure) throw this.#failure
    const owner: Handlers = {
      lifetime: new AbortController(),
      closed: new Set(),
      threads: new Map(),
      children: new Map(),
    }
    this.#clients.add(owner)
    let closing: Promise<void> | undefined
    const closeAndWait = () => (closing ??= this.#release(owner))
    return {
      request: (method, params) => {
        if (owner.lifetime.signal.aborted) return Promise.reject(rejectClosed())
        return abortable(
          this.#request(owner, method, params),
          owner.lifetime.signal,
          () => this.#failure ?? rejectClosed(),
        )
      },
      notify: (method, params) => {
        if (owner.lifetime.signal.aborted) throw rejectClosed()
        const id = threadId(params)
        if (!id || this.#owners.get(id) !== owner)
          throw new HarnessError("protocol", "Expected an owned thread ID")
        this.client.notify(method, params)
      },
      onNotification(handler) {
        owner.notify = handler
      },
      onRequest(handler) {
        owner.respond = handler
      },
      onClose: (handler) => {
        if (this.#failure) handler(this.#failure)
        else if (!owner.lifetime.signal.aborted) owner.closed.add(handler)
      },
      close() {
        void closeAndWait().catch(() => {})
      },
      closeAndWait,
      killAndWait: () => {
        if (closing || this.#clients.size !== 1 || !this.#clients.has(owner)) return
        this.#killing = true
        try {
          const exiting = this.client.killAndWait?.()
          if (exiting) return (closing = this.#release(owner, exiting))
        } finally {
          this.#killing = false
        }
      },
      ...(this.client.authRejected && { authRejected: this.client.authRejected.bind(this.client) }),
    }
  }
}

/** Multiplex initialized app-servers. Each lease owns its threads and inbound decisions.
 * Use dedicated clients when a session requires process-global state or a hard stop. */
function createCodexPool(): CodexPool {
  const groups = new Map<string, Promise<Server>>()
  async function acquire(scope: string, open: () => Promise<CodexClient>): Promise<CodexClient> {
    if (!scope.trim()) throw new TypeError("A non-empty worker scope is required")
    let pending = groups.get(scope)
    if (!pending) {
      const retire = () => {
        if (groups.get(scope) === pending) groups.delete(scope)
      }
      pending = Promise.resolve()
        .then(open)
        .then((client) => new Server(client, retire))
      groups.set(scope, pending)
      void pending.catch(retire)
    }
    const server = await pending
    if (server.stopping) {
      await server.stopping
      return acquire(scope, open)
    }
    return server.attach()
  }
  return { acquire }
}

export { createCodexPool }
export type { CodexPool }
