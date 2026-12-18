import { resolve } from "node:path"
import { checkSignal } from "../core/adapter.js"
import { HarnessError } from "../core/index.js"
import { ProviderConversation } from "./provider-session.js"
import { createPools } from "./pool.js"
import { Registry } from "./registry.js"
import type {
  OpenSession,
  ProviderManagerOptions,
  ProviderSessionManager,
  ProviderTypes,
} from "./provider-types.js"

function manageProviders<T extends ProviderTypes>(
  options: ProviderManagerOptions<T>,
): ProviderSessionManager<T> {
  const pools = createPools(options.providers, options.policies)
  const registry = new Registry<ProviderConversation<T>>()

  function open(request: OpenSession<T>) {
    const { agent, cwd, scope, bindingKey, id, forkFrom, context, onEvent } = request
    return registry.run(id, async () => {
      registry.check()
      if (!cwd?.trim() || !scope?.trim())
        throw new TypeError("A directory and an opaque scope are required")
      if (id !== undefined && (!id?.trim() || forkFrom !== undefined))
        throw new TypeError("Expected one session ID")
      if (forkFrom !== undefined && !forkFrom?.trim()) throw new TypeError("Expected a parent ID")
      const pool = pools.get(agent)
      if (!pool) throw new TypeError(`No adapter configured for ${agent}`)
      const directory = resolve(cwd)
      const connection = { context, onEvent }
      const signal = request.signal
        ? AbortSignal.any([registry.signal, request.signal])
        : registry.signal
      checkSignal(signal)
      const existing = id && registry.entries.get(id)
      if (existing) {
        if (
          existing.agent === agent &&
          existing.cwd === directory &&
          existing.scope === scope &&
          existing.bindingKey === bindingKey
        ) {
          await existing.attach(connection, signal)
          return existing.handle
        }
        await existing.dispose()
      }
      const session = new ProviderConversation(
        agent,
        directory,
        scope,
        bindingKey,
        connection,
        pool,
        registry,
        options,
      )
      await session.start(signal, id, forkFrom)
      try {
        checkSignal(signal)
        if (registry.entries.has(session.key.id))
          throw new HarnessError("busy", "Duplicate native session ID")
        registry.entries.set(session.key.id, session)
        return session.handle
      } catch (error) {
        await session.dispose()
        throw error
      }
    })
  }

  return {
    open,
    get: (id) => registry.entries.get(id)?.handle,
    *sessions() {
      for (const session of registry.entries.values()) yield session.handle
    },
    close: () => registry.close(),
  }
}

export { manageProviders }
