import { spawn, type ChildProcessByStdio } from "node:child_process"
import type { Readable, Writable } from "node:stream"
import { deadline } from "./adapter.js"
import { Frames, encodeFrame, object, type Json, type RequestId } from "./frames.js"
import { HarnessError } from "./index.js"
import { Peer, type Inbox } from "./peer.js"

const clientInfo = { name: "lil-harness-kit", title: "lil-harness-kit", version: "0.8.0" }

type ProcessOptions = {
  command: string
  args: readonly string[]
  env: NodeJS.ProcessEnv
  cwd?: string
  jsonrpc?: boolean
}

function identifier(value: unknown): string {
  if (typeof value !== "string" || !value)
    throw new HarnessError("protocol", "Missing RPC identifier")
  return value
}

class Rpc {
  readonly #child: ChildProcessByStdio<Writable, Readable, null>
  readonly #exit: Promise<void>
  readonly #peer: Peer

  constructor(
    private readonly options: ProcessOptions,
    inbox: Inbox,
  ) {
    const child = spawn(options.command, options.args, {
      env: options.env,
      cwd: options.cwd,
      stdio: ["pipe", "pipe", "ignore"],
      windowsHide: true,
    })
    this.#child = child
    const peer = new Peer(
      (frame) => child.stdin.write(encodeFrame(frame)),
      {
        ...inbox,
        disconnected(error) {
          if (child.exitCode === null && child.signalCode === null) child.kill("SIGKILL")
          inbox.disconnected(error)
        },
      },
      options.jsonrpc,
    )
    this.#peer = peer
    this.#exit = new Promise((resolve) => {
      child.once("close", (code, signal) => {
        peer.fail(new HarnessError("transport", "Agent exited (" + (signal ?? code) + ")"))
        resolve()
      })
    })
    child.on("error", peer.fail)
    child.stdin.on("error", peer.fail)
    child.stdout.on("error", peer.fail)
    const frames = new Frames()
    child.stdout.setEncoding("utf8").on("data", (chunk: string) => {
      try {
        frames.push(chunk, peer.receive)
      } catch (error) {
        peer.fail(new HarnessError("protocol", "Invalid RPC frame", { cause: error }))
      }
    })
    child.stdout.once("end", () => peer.fail(new HarnessError("transport", "Agent closed stdout")))
  }

  get pid() {
    return this.#child.pid
  }
  get closed() {
    return this.#peer.closed
  }

  async call(method: string, params: Json, timeoutMs: number | null = 30_000): Promise<Json> {
    const result = await this.#peer.request(method, params, timeoutMs)
    try {
      return this.options.jsonrpc && result === null ? {} : object(result)
    } catch (error) {
      this.#peer.fail(error)
      throw error
    }
  }

  notify(method: string, params?: Json) {
    this.#peer.notify(method, params)
  }

  async close() {
    if (!this.#peer.closed) {
      this.#peer.close()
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
