import { resolve } from "node:path"
import { HarnessError, type Harness } from "../core/index.js"
import { createPools } from "./pool.js"
import { manageProviders } from "./providers.js"
import type {
  ProviderManagerOptions,
  ProviderSessionManager,
  ProviderTypes,
} from "./provider-types.js"
import { identity, memoryStore } from "./references.js"
import { Registry } from "./registry.js"
import { Conversation } from "./session.js"
import type {
  AdapterName,
  ManagedSession,
  ManagedSessionOptions,
  SessionManager,
  SessionManagerOptions,
} from "./types.js"

/** Preserve rich input and native controls when embedding existing protocol drivers. */
function createSessionManager<T extends ProviderTypes>(
  options: ProviderManagerOptions<T>,
): ProviderSessionManager<T>
/** Create one manager per account and trust boundary. Agents are started lazily. */
function createSessionManager<K extends AdapterName>(
  options: SessionManagerOptions<K>,
): SessionManager<K>
function createSessionManager<T extends ProviderTypes>(
  options: SessionManagerOptions<AdapterName> | ProviderManagerOptions<T>,
): SessionManager<AdapterName> | ProviderSessionManager<T> {
  if ("providers" in options) return manageProviders(options)
  const { adapters, policies, onError } = options
  const pools = createPools<Harness>(adapters, policies)

  const store = options.store ?? memoryStore()
  const registry = new Registry<Conversation>()
  const conversations = registry.entries

  function session<Name extends AdapterName>(
    options: ManagedSessionOptions<Name>,
  ): ManagedSession<Name>
  function session({
    agent,
    id,
    cwd,
    onPermission,
    onQuestion,
  }: ManagedSessionOptions<AdapterName>): ManagedSession {
    registry.check()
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

  return { session, close: () => registry.close() }
}

export { createSessionManager }
