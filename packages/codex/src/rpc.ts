import { spawn, type ChildProcessByStdio } from "node:child_process"
import type { Readable, Writable } from "node:stream"
import { HarnessError } from "@lil-harness-kit/core"
import { deadline, failure } from "@lil-harness-kit/core/adapter"

type Json = Record<string, unknown>
type RequestId = string | number
type Inbox = {
  notify(method: string, params: Json): void
  request(method: string, params: Json, id: RequestId): Promise<Json | undefined>
  disconnected(error: HarnessError): void
}

function object(value: unknown): Json {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new HarnessError("protocol", "Expected a Codex JSON object")
  }
  return value as Json
}

function identifier(value: unknown): string {
  if (typeof value !== "string" || !value)
    throw new HarnessError("protocol", "Missing Codex identifier")
  return value
}

const maxFrame = 16 * 1024 * 1024

// A single pump reads responses, notifications and server requests. UI decisions
// run independently of it, including when another thread shares the connection.
class Rpc {
  readonly #child: ChildProcessByStdio<Writable, Readable, null>
  readonly #exit: Promise<void>
  readonly #pending = new Map<
    number,
    { resolve(value: Json): void; reject(error: HarnessError): void }
  >()
  #next = 0
  #line = ""
  #closed: HarnessError | undefined

  constructor(
    executable: string,
    env: NodeJS.ProcessEnv,
    private readonly inbox: Inbox,
  ) {
    const child = spawn(executable, ["app-server"], {
      env,
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    })
    this.#child = child
    this.#exit = new Promise((resolve) => {
      child.once("close", (code, signal) => {
        this.#fail(new HarnessError("transport", "Codex exited (" + (signal ?? code) + ")"))
        resolve()
      })
    })
    const failed = (cause: Error) => this.#fail(failure(cause))
    child.on("error", failed)
    child.stdin.on("error", failed)
    child.stdout.on("error", failed)
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
      try {
        const lines = chunk.split("\n")
        this.#line += lines[0]
        for (let i = 1; i < lines.length; i++) {
          this.#checkSize()
          if (this.#line.trim() && !this.#closed) this.#receive(object(JSON.parse(this.#line)))
          this.#line = lines[i]!
        }
        this.#checkSize()
      } catch (error) {
        this.#fail(new HarnessError("protocol", "Invalid Codex frame", { cause: error }))
      }
    })
    child.stdout.once("end", () => this.#fail(new HarnessError("transport", "Codex closed stdout")))
  }

  get pid() {
    return this.#child.pid
  }
  get closed() {
    return !!this.#closed
  }

  #checkSize() {
    if (this.#line.length > maxFrame) throw new HarnessError("protocol", "Oversized Codex frame")
  }

  #fail(error: HarnessError) {
    if (this.#closed) return
    this.#closed = error
    for (const call of this.#pending.values()) call.reject(error)
    this.#pending.clear()
    this.inbox.disconnected(error)
    if (this.#child.exitCode === null && this.#child.signalCode === null)
      this.#child.kill("SIGKILL")
  }

  #write(message: Json) {
    if (this.#closed) throw this.#closed
    this.#child.stdin.write(JSON.stringify(message) + "\n")
  }

  #receive(frame: Json) {
    const { id, method } = frame
    if (typeof method === "string") {
      const params = object(frame.params ?? {})
      if (id === undefined) {
        this.inbox.notify(method, params)
        return
      }
      if (typeof id !== "number" && typeof id !== "string")
        throw new HarnessError("protocol", "Invalid Codex request ID")
      void this.inbox
        .request(method, params, id)
        .then((result) => {
          if (this.#closed) return
          if (result) this.#write({ id, result })
          else this.#write({ id, error: { code: -32601, message: "Unsupported client request" } })
        })
        .catch((error: unknown) => this.#fail(failure(error)))
      return
    }
    const call = typeof id === "number" ? this.#pending.get(id) : undefined
    if (!call) throw new HarnessError("protocol", "Unexpected Codex RPC response")
    if (frame.error) {
      const error = object(frame.error)
      call.reject(new HarnessError("agent", String(error.message ?? "Codex request failed")))
    } else call.resolve(object(frame.result))
    this.#pending.delete(id as number)
  }

  async call(method: string, params: Json): Promise<Json> {
    const id = ++this.#next
    const result = new Promise<Json>((resolve, reject) => {
      this.#pending.set(id, { resolve, reject })
      this.#write({ id, method, params })
    })
    try {
      return await deadline(result, 30_000, "Codex did not respond to " + method)
    } catch (cause) {
      const error = failure(cause)
      if (error.code !== "agent") this.#fail(error)
      throw error
    } finally {
      this.#pending.delete(id)
    }
  }

  async initialize() {
    await this.call("initialize", {
      clientInfo: { name: "lil-harness-kit", title: "lil-harness-kit", version: "0.6.0" },
      capabilities: { experimentalApi: true },
    })
    this.#write({ method: "initialized" })
  }

  async close() {
    if (!this.#closed) {
      this.#closed = new HarnessError("closed", "Codex connection closed")
      for (const call of this.#pending.values()) call.reject(this.#closed)
      this.#pending.clear()
      this.#child.stdin.end()
    }
    try {
      await deadline(this.#exit, 2000, "Codex shutdown timed out")
    } catch {
      this.#child.kill("SIGKILL")
      await this.#exit
    }
  }
}

export { Rpc, identifier, object }
export type { Inbox, Json, RequestId }
