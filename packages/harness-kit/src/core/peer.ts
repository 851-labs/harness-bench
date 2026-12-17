import { deadline, failure } from "./adapter.js"
import { object, type Json, type RequestId } from "./frames.js"
import { HarnessError } from "./index.js"

interface Inbox {
  notify(method: string, params: Json): void
  request(
    method: string,
    params: Json,
    id: RequestId,
    signal: AbortSignal,
  ): Promise<unknown> | undefined
  disconnected(error: HarnessError): void
}

// Both stdio and externally framed connections use one bidirectional pump.
// Decisions can remain pending while the peer answers unrelated requests.
class Peer {
  readonly #pending = new Map<
    number,
    { resolve(value: unknown): void; reject(error: HarnessError): void }
  >()
  readonly #inbound = new Map<RequestId, AbortController>()
  #next = 0
  #closed: HarnessError | undefined

  constructor(
    private readonly send: (frame: Json) => void,
    private readonly inbox: Inbox,
    private readonly jsonrpc = false,
  ) {}

  get closed() {
    return !!this.#closed
  }

  close(error = new HarnessError("closed", "Agent connection closed"), notify = false) {
    if (this.#closed) return
    this.#closed = error
    for (const call of this.#pending.values()) call.reject(error)
    this.#pending.clear()
    for (const controller of this.#inbound.values()) controller.abort(error)
    this.#inbound.clear()
    if (notify) this.inbox.disconnected(error)
  }

  fail = (error: unknown) => this.close(failure(error), true)

  #write(frame: Json) {
    if (this.#closed) throw this.#closed
    this.send(this.jsonrpc ? { jsonrpc: "2.0", ...frame } : frame)
  }

  async #answer(method: string, params: Json, id: RequestId) {
    if (this.#inbound.has(id)) throw new HarnessError("protocol", "Duplicate RPC request ID")
    const controller = new AbortController()
    this.#inbound.set(id, controller)
    const { signal } = controller
    try {
      let result: unknown
      try {
        const response = this.inbox.request(method, params, id, signal)
        if (response !== undefined) result = await response
      } catch (error) {
        if (!signal.aborted)
          this.#write({ id, error: { code: -32000, message: failure(error).message } })
        return
      }
      if (signal.aborted) return
      if (result === undefined)
        this.#write({ id, error: { code: -32601, message: "No handler for " + method } })
      else this.#write({ id, result })
    } finally {
      this.#inbound.delete(id)
    }
  }

  receive = (frame: Json) => {
    if (this.#closed) return
    try {
      if (this.jsonrpc && frame.jsonrpc !== "2.0")
        throw new HarnessError("protocol", "Invalid JSON-RPC version")
      const { id, method } = frame
      if (typeof method === "string") {
        const params = object(frame.params ?? {})
        if (id === undefined) {
          this.inbox.notify(method, params)
          return
        }
        if (typeof id !== "number" && typeof id !== "string")
          throw new HarnessError("protocol", "Invalid RPC request ID")
        void this.#answer(method, params, id).catch(this.fail)
        return
      }
      if (typeof id !== "number") throw new HarnessError("protocol", "Invalid RPC response ID")
      const call = this.#pending.get(id)
      if (!call) throw new HarnessError("protocol", "Unexpected RPC response")
      if ("error" in frame === "result" in frame)
        throw new HarnessError("protocol", "Invalid RPC response")
      if ("error" in frame) {
        const error = object(frame.error)
        call.reject(
          new HarnessError("agent", String(error.message ?? "Agent request failed"), {
            cause: error,
          }),
        )
      } else call.resolve(frame.result)
      this.#pending.delete(id)
    } catch (error) {
      this.fail(error)
    }
  }

  async request<T = unknown>(
    method: string,
    params?: unknown,
    timeoutMs: number | null = null,
  ): Promise<T> {
    if (this.#closed) throw this.#closed
    const id = ++this.#next
    const result = new Promise<unknown>((resolve, reject) => {
      this.#pending.set(id, { resolve, reject })
      this.#write(params === undefined ? { id, method } : { id, method, params })
    })
    try {
      return (await (timeoutMs === null
        ? result
        : deadline(result, timeoutMs, "Agent did not respond to " + method))) as T
    } catch (cause) {
      const error = failure(cause)
      if (error.code !== "agent") this.fail(error)
      throw error
    } finally {
      this.#pending.delete(id)
    }
  }

  notify(method: string, params?: unknown) {
    this.#write(params === undefined ? { method } : { method, params })
  }
}

export { Peer }
export type { Inbox }
