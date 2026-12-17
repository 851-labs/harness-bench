import { spawn, type ChildProcessByStdio } from "node:child_process"
import type { Readable, Writable } from "node:stream"
import { HarnessError } from "./index.js"
import { deadline, failure } from "./adapter.js"

const clientInfo = { name: "lil-harness-kit", title: "lil-harness-kit", version: "0.8.0" }

type ProcessOptions = {
  command: string
  args: readonly string[]
  env: NodeJS.ProcessEnv
  cwd?: string
  jsonrpc?: boolean
}

type Json = Record<string, unknown>
type RequestId = string | number
type Inbox = {
  notify(method: string, params: Json): void
  request(method: string, params: Json, id: RequestId): Promise<Json | undefined>
  disconnected(error: HarnessError): void
}

function object(value: unknown): Json {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new HarnessError("protocol", "Expected a JSON object")
  }
  return value as Json
}

function identifier(value: unknown): string {
  if (typeof value !== "string" || !value)
    throw new HarnessError("protocol", "Missing RPC identifier")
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
    private readonly options: ProcessOptions,
    private readonly inbox: Inbox,
  ) {
    const child = spawn(options.command, options.args, {
      env: options.env,
      cwd: options.cwd,
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    })
    this.#child = child
    this.#exit = new Promise((resolve) => {
      child.once("close", (code, signal) => {
        this.#fail(new HarnessError("transport", "Agent exited (" + (signal ?? code) + ")"))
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
        this.#fail(new HarnessError("protocol", "Invalid RPC frame", { cause: error }))
      }
    })
    child.stdout.once("end", () => this.#fail(new HarnessError("transport", "Agent closed stdout")))
  }

  get pid() {
    return this.#child.pid
  }
  get closed() {
    return !!this.#closed
  }

  #checkSize() {
    if (this.#line.length > maxFrame) throw new HarnessError("protocol", "Oversized RPC frame")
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
    const frame = this.options.jsonrpc ? { jsonrpc: "2.0", ...message } : message
    this.#child.stdin.write(JSON.stringify(frame) + "\n")
  }

  #receive(frame: Json) {
    if (this.options.jsonrpc && frame.jsonrpc !== "2.0")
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
    if (!call) throw new HarnessError("protocol", "Unexpected RPC response")
    if ("error" in frame === "result" in frame)
      throw new HarnessError("protocol", "Invalid RPC response")
    if (frame.error) {
      const error = object(frame.error)
      call.reject(new HarnessError("agent", String(error.message ?? "Agent request failed")))
    } else call.resolve(this.options.jsonrpc && frame.result === null ? {} : object(frame.result))
    this.#pending.delete(id as number)
  }

  async call(method: string, params: Json, timeoutMs: number | null = 30_000): Promise<Json> {
    const id = ++this.#next
    const result = new Promise<Json>((resolve, reject) => {
      this.#pending.set(id, { resolve, reject })
      this.#write({ id, method, params })
    })
    try {
      if (timeoutMs === null) return await result
      return await deadline(result, timeoutMs, "Agent did not respond to " + method)
    } catch (cause) {
      const error = failure(cause)
      if (error.code !== "agent") this.#fail(error)
      throw error
    } finally {
      this.#pending.delete(id)
    }
  }

  notify(method: string, params?: Json) {
    this.#write({ method, params })
  }

  async close() {
    if (!this.#closed) {
      this.#closed = new HarnessError("closed", "Agent connection closed")
      for (const call of this.#pending.values()) call.reject(this.#closed)
      this.#pending.clear()
      this.#child.stdin.end()
    }
    try {
      await deadline(this.#exit, 2000, "Agent shutdown timed out")
    } catch {
      this.#child.kill("SIGKILL")
      await this.#exit
    }
  }
}

export { Rpc, clientInfo, identifier, object }
export type { Inbox, Json, RequestId }
