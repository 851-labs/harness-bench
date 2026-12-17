import { HarnessError } from "../core/index.js"
import { identifier, object, type Json } from "../core/rpc.js"

interface AcpInfo {
  readonly protocolVersion: 1
  readonly name?: string
  readonly version?: string
  readonly authMethods: readonly string[]
  readonly resume: "session/resume" | "session/load" | null
  readonly close: boolean
  readonly mcp: Readonly<{ http: boolean; sse: boolean }>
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

interface AcpHandshake<Response extends object> {
  initialize(): Promise<Response>
  authentication?: {
    methodId: string
    authenticate(methodId: string): Promise<unknown>
  }
  requiredTransports?: readonly ("http" | "sse")[]
}

/** Negotiate a typed client connection while preserving vendor capabilities and metadata. */
async function initializeAcp<Response extends object>({
  initialize,
  authentication,
  requiredTransports,
}: AcpHandshake<Response>): Promise<{ response: Response; info: AcpInfo }> {
  const response = await initialize()
  const info = negotiate(object(response))
  for (const transport of requiredTransports ?? []) {
    if (!info.mcp[transport])
      throw new HarnessError("protocol", "Unsupported MCP transport: " + transport)
  }
  if (authentication) {
    const { methodId, authenticate } = authentication
    if (!info.authMethods.includes(methodId))
      throw new HarnessError("agent", "Unsupported authentication method: " + methodId)
    await authenticate(methodId)
  }
  return { response, info }
}

export { initializeAcp }
export type { AcpHandshake, AcpInfo }
