import { resolve } from "node:path"
import { HarnessError } from "../core/index.js"
import { Pool } from "./pool.js"
import { identity, memoryStore } from "./references.js"
import { Conversation } from "./session.js"
import type {
  AdapterName,
  ManagedSession,
  ManagedSessionOptions,
  SessionManager,
  SessionManagerOptions,
} from "./types.js"

/** Create one manager per account and trust boundary. Agents are started lazily. */
function createSessionManager<K extends AdapterName>(
  options: SessionManagerOptions<K>,
): SessionManager<K> {
  const { adapters, policies, onError } = options
  const pools = new Map<AdapterName, Pool>()
  for (const name of Object.keys(adapters) as K[]) {
    if (!name.trim() || typeof adapters[name] !== "function")
      throw new TypeError(`Invalid adapter: ${name}`)
    pools.set(name, new Pool(name, adapters[name], policies?.[name]))
  }
  if (!pools.size) throw new TypeError("At least one adapter is required")
  for (const name of Object.keys(policies ?? {})) {
    if (!pools.has(name as K)) throw new TypeError(`No adapter for policy: ${name}`)
  }

  const store = options.store ?? memoryStore()
  const conversations = new Map<string, Conversation>()
  let closing: Promise<void> | undefined

  function session<Name extends K>(options: ManagedSessionOptions<Name>): ManagedSession<Name>
  function session({
    agent,
    id,
    cwd,
    onPermission,
    onQuestion,
  }: ManagedSessionOptions<K>): ManagedSession {
    if (closing) throw new HarnessError("closed", "Session manager closed")
    const pool = pools.get(agent)
    if (!pool) throw new TypeError(`No adapter configured for ${agent}`)
    if (typeof id !== "string" || !id.trim() || typeof cwd !== "string" || !cwd.trim())
      throw new TypeError("A session ID and working directory are required")
    const key = Object.freeze({ agent, id, cwd: resolve(cwd) })
    const index = identity(key)
    let conversation = conversations.get(index)
    if (conversation) {
      if (conversation.closing) throw new HarnessError("busy", "Session is closing")
      if (conversation.permission !== onPermission)
        throw new HarnessError("busy", "Session already has a different permission handler")
      if (conversation.question !== onQuestion)
        throw new HarnessError("busy", "Session already has a different question handler")
    } else {
      const report = (error: HarnessError) => {
        // User callbacks cannot break cancellation or native cleanup.
        try {
          void Promise.resolve(onError?.(error, key)).catch(() => {})
        } catch {}
      }
      conversation = new Conversation(key, onPermission, onQuestion, pool, store, report, () =>
        conversations.delete(index),
      )
      conversations.set(index, conversation)
    }
    return conversation.handle
  }

  function close(): Promise<void> {
    return (closing ??= Promise.allSettled(
      Array.from(conversations.values(), (handle) => handle.close()),
    ).then((results) => {
      for (const result of results) if (result.status === "rejected") throw result.reason
    }))
  }

  return { session, close }
}

export { createSessionManager }
