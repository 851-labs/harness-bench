import { resolve } from "node:path"
import { HarnessError, type Harness } from "../core/index.js"
import { abortable, checkSignal, createHarness, type Connect } from "../core/adapter.js"
import { Rpc, clientInfo, identifier, object, type Inbox, type Json } from "../core/rpc.js"
import { AcpSession, cancelled } from "./session.js"

type AcpMcpServer =
  | {
      name: string
      command: string
      args?: readonly string[]
      env?: Readonly<Record<string, string>>
    }
  | { name: string; type: "http" | "sse"; url: string; headers?: Readonly<Record<string, string>> }

interface AcpOptions {
  command: string
  args?: readonly string[]
  /** Child process directory. Session workspaces are sent separately. */
  cwd?: string
  /** Replaces the child environment. Defaults to a snapshot of process.env. */
  env?: Record<string, string | undefined>
  /** Explicitly select an advertised authentication method after initialize. */
  authMethod?: string
  /** Select on every new or restored session. */
  model?: string
  mcpServers?: readonly AcpMcpServer[]
  onSpawn?: (pid: number) => void
}

interface AcpInfo {
  readonly protocolVersion: 1
  readonly name?: string
  readonly version?: string
  readonly authMethods: readonly string[]
  readonly resume: "session/resume" | "session/load" | null
  readonly close: boolean
  readonly mcp: Readonly<{ http: boolean; sse: boolean }>
}

interface AcpHarness extends Harness<"acp"> {
  prewarm(): Promise<void>
  readonly info: AcpInfo | null
}

// Optional capability records may be absent or null. An unrelated truthy
// value is not an advertisement for a method.
function advertised(value: unknown) {
  return value !== null && typeof value === "object" && !Array.isArray(value)
}

function negotiate(init: Json): AcpInfo {
  if (init.protocolVersion !== 1)
    throw new HarnessError("protocol", "Unsupported ACP version: " + init.protocolVersion)
  const agent = object(init.agentInfo ?? {})
  const capabilities = object(init.agentCapabilities ?? {})
  const sessions = object(capabilities.sessionCapabilities ?? {})
  const mcp = object(capabilities.mcpCapabilities ?? {})
  const authMethods = Array.isArray(init.authMethods)
    ? init.authMethods.map((method: unknown) => identifier(object(method).id))
    : []
  return Object.freeze({
    protocolVersion: 1,
    ...(typeof agent.name === "string" && { name: agent.name }),
    ...(typeof agent.version === "string" && { version: agent.version }),
    authMethods: Object.freeze(authMethods),
    resume: advertised(sessions.resume)
      ? "session/resume"
      : capabilities.loadSession === true
        ? "session/load"
        : null,
    close: advertised(sessions.close),
    mcp: Object.freeze({ http: mcp.http === true, sse: mcp.sse === true }),
  })
}

function pairs(values?: Readonly<Record<string, string>>) {
  return Object.entries(values ?? {}).map(([name, value]) => ({ name, value }))
}

function mcpServer(server: AcpMcpServer) {
  return "command" in server
    ? {
        name: server.name,
        command: server.command,
        args: [...(server.args ?? [])],
        env: pairs(server.env),
      }
    : { name: server.name, type: server.type, url: server.url, headers: pairs(server.headers) }
}

/** Bind one ACP command. Each invocation of the factory owns a fresh, lazy process. */
function acp(options: AcpOptions) {
  if (!options.command.trim()) throw new TypeError("ACP command is required")
  const { command, cwd, authMethod, model, onSpawn: observe } = options
  const env = { ...(options.env ?? process.env) }
  const args = [...(options.args ?? [])]
  const mcpServers = options.mcpServers?.map(mcpServer) ?? []
  // A fresh CLI home may need a one-time migration (e.g. OpenCode's SQLite
  // schema). Only the first handshake is exclusive. Never serialize prompts,
  // share a process between harnesses, or retry a failed request.
  let ready = false
  let initializing: Promise<void> | undefined

  return function createAcp({ onSpawn = observe }: Pick<AcpOptions, "onSpawn"> = {}): AcpHarness {
    let closed = false
    let server: Rpc | undefined
    let info: AcpInfo | null = null
    let connection: ReturnType<typeof launch> | undefined

    async function launch() {
      while (initializing) await initializing
      if (closed) throw new HarnessError("closed", "ACP harness closed")
      if (ready) return start()
      const first = start()
      initializing = first
        .then(
          () => {
            ready = true
          },
          () => {
            /* The next worker may initialize its own connection. */
          },
        )
        .finally(() => {
          initializing = undefined
        })
      return first
    }

    async function start() {
      // Keep routing scoped to this process. A replacement server can reuse
      // native session IDs while dead handles are still being released.
      const sessions = new Map<string, AcpSession>()
      const opening = new Set<string>()
      const inbox: Inbox = {
        notify(method, params) {
          if (method !== "session/update") return
          const session = sessions.get(identifier(params.sessionId))
          // session/load replays history before its response. Only turn output
          // for already open sessions may reach the application.
          session?.update(object(params.update))
        },
        async request(method, params, id) {
          const session =
            typeof params.sessionId === "string" ? sessions.get(params.sessionId) : undefined
          if (method === "session/request_permission")
            return session?.permission(params, id) ?? cancelled
          if (method === "elicitation/create")
            return session?.question(params, id) ?? { action: "decline" }
          return undefined
        },
        disconnected(error) {
          if (server === rpc) {
            connection = undefined
            info = null
          }
          for (const session of sessions.values()) session.closed(error)
          sessions.clear()
        },
      }
      const rpc = new Rpc({ command, args, env, ...(cwd && { cwd }), jsonrpc: true }, inbox)
      server = rpc
      try {
        const capabilities = negotiate(
          await rpc.call("initialize", {
            protocolVersion: 1,
            clientInfo,
            clientCapabilities: { elicitation: { form: {} } },
          }),
        )
        for (const entry of mcpServers) {
          if ("type" in entry && !capabilities.mcp[entry.type])
            throw new HarnessError("protocol", "Unsupported MCP transport: " + entry.type)
        }
        if (authMethod !== undefined) {
          if (!capabilities.authMethods.includes(authMethod))
            throw new HarnessError("agent", "Unsupported authentication method: " + authMethod)
          await rpc.call("authenticate", { methodId: authMethod })
        }
        if (rpc.closed || closed) throw new HarnessError("closed", "ACP connection closed")
        if (rpc.pid) onSpawn?.(rpc.pid)
        info = capabilities
        return { rpc, sessions, opening, capabilities }
      } catch (error) {
        await rpc.close()
        throw error
      }
    }

    async function getServer() {
      if (closed) throw new HarnessError("closed", "ACP harness closed")
      const pending = (connection ??= launch())
      try {
        return await pending
      } catch (error) {
        if (pending === connection) connection = undefined
        throw error
      }
    }

    const connect: Connect<"acp"> = async (opts, id) => {
      const { rpc, sessions, opening, capabilities } = await abortable(getServer(), opts.signal)
      checkSignal(opts.signal)
      if (id && (sessions.has(id) || opening.has(id)))
        throw new HarnessError("busy", "ACP session is already open")
      const method = id ? capabilities.resume : "session/new"
      if (!method)
        throw new HarnessError("resume_failed", "This agent cannot restore an ACP session")
      if (id) opening.add(id)
      try {
        const state = await rpc
          .call(method, {
            cwd: resolve(opts.cwd),
            mcpServers,
            ...(id && { sessionId: id }),
          })
          .catch((cause: unknown) => {
            if (id && cause instanceof HarnessError && cause.code === "agent")
              throw new HarnessError("resume_failed", cause.message, { cause })
            throw cause
          })
        if (rpc.closed || closed)
          throw new HarnessError("closed", "ACP connection closed during open")
        const native = identifier(state.sessionId ?? id)
        if (sessions.has(native)) throw new HarnessError("busy", "Duplicate ACP session ID")
        const detach = async () => {
          try {
            if (!rpc.closed && !closed && capabilities.close)
              await rpc.call("session/close", { sessionId: native })
          } finally {
            sessions.delete(native)
          }
        }
        try {
          if (id && native !== id)
            throw new HarnessError("resume_failed", "Agent restored a different ACP session")
          const session = new AcpSession(rpc, native, opts, state, !!capabilities.resume, detach)
          sessions.set(native, session)
          checkSignal(opts.signal)
          if (model !== undefined) {
            if (!session.models)
              throw new HarnessError("agent", "Agent did not advertise model selection")
            await session.models.select(model)
          }
          checkSignal(opts.signal)
          return session
        } catch (error) {
          await detach().catch(() => {})
          throw error
        }
      } finally {
        if (id) opening.delete(id)
      }
    }

    const harness = createHarness(
      "acp",
      (opts, id) => abortable(connect(opts, id), opts.signal),
      async () => {
        await server?.close()
      },
    )
    return {
      ...harness,
      get info() {
        return info
      },
      async prewarm() {
        await getServer()
      },
      close() {
        closed = true
        info = null
        return harness.close()
      },
    }
  }
}

export { acp }
export type { AcpHarness, AcpInfo, AcpMcpServer, AcpOptions }
