import { resolve } from "node:path"
import { HarnessError, type Harness } from "../core/index.js"
import { abortable, checkSignal, createHarness, type Connect } from "../core/adapter.js"
import { Rpc, type Inbox, identifier, object, clientInfo } from "../core/rpc.js"
import { CodexSession } from "./session.js"

interface CodexOptions {
  executable?: string
  /** Replaces the child environment. Defaults to a snapshot of process.env. */
  env?: Record<string, string | undefined>
  model?: string
  modelProvider?: string
  sandbox?: "read-only" | "workspace-write"
  approvalPolicy?: "on-request" | "untrusted" | "never"
  waitForThreadClosed?: boolean
  onSpawn?: (pid: number) => void
}

interface CodexHarness extends Harness<"codex"> {
  /** Start this instance's app-server without opening a thread. */
  prewarm(): Promise<void>
}

function createCodex(options: CodexOptions = {}): CodexHarness {
  const config = { ...options, env: { ...(options.env ?? process.env) } }
  const threads = new Map<string, CodexSession>()
  const resuming = new Set<string>()
  let connection: Promise<Rpc> | undefined
  let server: Rpc | undefined
  let closed = false

  const inbox: Inbox = {
    notify(method, params) {
      if (typeof params.threadId === "string") threads.get(params.threadId)?.notify(method, params)
    },
    async request(method, params, id) {
      const session = typeof params.threadId === "string" ? threads.get(params.threadId) : undefined
      switch (method) {
        case "item/commandExecution/requestApproval":
        case "item/fileChange/requestApproval": {
          const action =
            method === "item/commandExecution/requestApproval" ? "command" : "file-change"
          const choices = params.availableDecisions
          const once = choices == null || (Array.isArray(choices) && choices.includes("accept"))
          const accept = once && (await session?.allow(params, id, action))
          return { decision: accept ? "accept" : "decline" }
        }
        // The narrowest grant on this method lasts for a whole turn. The
        // public callback can consent to one operation only.
        case "item/permissions/requestApproval":
          return { permissions: {}, scope: "turn" }
        case "item/tool/requestUserInput":
          return { answers: {} }
        case "mcpServer/elicitation/request":
          return { action: "decline", content: null, _meta: null }
        case "item/tool/call":
          return { success: false, contentItems: [] }
        default:
          return undefined
      }
    },
    disconnected(error) {
      connection = undefined
      for (const session of threads.values()) session.closed(error)
    },
  }

  async function launch() {
    const rpc = new Rpc(
      { command: config.executable ?? "codex", args: ["app-server"], env: config.env },
      inbox,
    )
    server = rpc
    try {
      await rpc.call("initialize", { clientInfo, capabilities: { experimentalApi: true } })
      rpc.notify("initialized")
      if (rpc.pid) config.onSpawn?.(rpc.pid)
      return rpc
    } catch (error) {
      await rpc.close()
      throw error
    }
  }

  async function getServer() {
    if (closed) throw new HarnessError("closed", "Codex harness closed")
    const pending = (connection ??= launch())
    try {
      return await pending
    } catch (error) {
      if (pending === connection) connection = undefined
      throw error
    }
  }

  const connect: Connect<"codex"> = async (options, id) => {
    if (id && (threads.has(id) || resuming.has(id)))
      throw new HarnessError("busy", "Codex thread is already open")
    if (id) resuming.add(id)
    try {
      const rpc = await abortable(getServer(), options.signal)
      checkSignal(options.signal)
      const params = {
        cwd: resolve(options.cwd),
        model: config.model,
        modelProvider: config.modelProvider,
        approvalPolicy: config.approvalPolicy ?? "on-request",
        sandbox: config.sandbox ?? "read-only",
      }
      const pending = id
        ? rpc.call("thread/resume", { ...params, threadId: id })
        : rpc.call("thread/start", {
            ...params,
            useSearchMcp: false,
            allowProviderModelFallback: false,
          })
      const response = await pending.catch((cause: unknown) => {
        if (id && cause instanceof HarnessError && cause.code === "agent") {
          throw new HarnessError("resume_failed", cause.message, { cause })
        }
        throw cause
      })
      if (rpc.closed || closed) throw new HarnessError("closed", "Codex server closed during open")
      const nativeId = identifier(object(response.thread).id)
      if (threads.has(nativeId)) throw new HarnessError("busy", "Duplicate native thread ID")
      const session = new CodexSession(
        rpc,
        nativeId,
        options,
        () => {
          if (threads.get(nativeId) === session) threads.delete(nativeId)
        },
        {
          resumed: !!id,
          waitForClose: config.waitForThreadClosed ?? false,
          shuttingDown: () => closed,
        },
      )
      threads.set(nativeId, session)
      if (options.signal.aborted) {
        await session.close()
        checkSignal(options.signal)
      }
      if (
        (id && id !== nativeId) ||
        (config.modelProvider && response.modelProvider !== config.modelProvider)
      ) {
        await session.close()
        throw new HarnessError(
          id ? "resume_failed" : "protocol",
          "Codex returned a different thread or model provider",
        )
      }
      return session
    } finally {
      if (id) resuming.delete(id)
    }
  }
  // Aborting an open must not interrupt another thread on the same connection.
  // A late response is still consumed and its new subscription released above.
  const harness = createHarness(
    "codex",
    (options, id) => abortable(connect(options, id), options.signal),
    async () => {
      await server?.close()
    },
  )
  return {
    ...harness,
    async prewarm() {
      await getServer()
    },
    close() {
      closed = true
      return harness.close()
    },
  }
}

export { createCodex }
export type { CodexHarness, CodexOptions }
export { createCodexClient } from "./client.js"
export type { CodexClient, CodexTransport } from "./client.js"
export { createCodexPool } from "./pool.js"
export type { CodexPool } from "./pool.js"
