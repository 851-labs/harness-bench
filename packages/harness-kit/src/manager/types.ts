import type {
  Agent,
  Harness,
  HarnessError,
  HarnessEvent,
  SessionOptions,
  SessionModels,
  SessionRef,
  Turn,
} from "../core/index.js"

/** The built-in names are reserved. Other keys name independently configured ACP agents. */
type AdapterName = string
type NativeAgent<K extends AdapterName> = string extends K
  ? Agent
  : K extends "claude" | "claude-code"
    ? "claude-code"
    : K extends "codex"
      ? "codex"
      : "acp"

/** An application's identity for a conversation. Scope the store to one account. */
type SessionKey<K extends AdapterName = AdapterName> = Readonly<{
  agent: K
  id: string
  cwd: string
}>

type MaybePromise<T> = T | Promise<T>

interface SessionStore {
  load(key: SessionKey): MaybePromise<SessionRef | null>
  save(key: SessionKey, ref: SessionRef): MaybePromise<void>
  /** Invalidate a reference if the agent reports loss of the transcript. */
  delete(key: SessionKey): MaybePromise<void>
}

type SessionPolicy<K extends AdapterName = AdapterName> = {
  /** Maximum retained inactive sessions. Zero releases after each turn. */
  maxIdleSessions?: number
  /** Time since the last settled turn. Null disables the timer. */
  idleTimeoutMs?: number | null
} & (K extends "claude" | "claude-code"
  ? { strategy?: "per-session"; poolSize?: never }
  : | { strategy?: "shared" | "per-workspace" | "per-session"; poolSize?: never }
    | { strategy: "bounded-pool"; poolSize: number })

type SessionListener = (event: HarnessEvent, turnId: string) => void

interface SessionManagerOptions<K extends AdapterName> {
  /** Factories must return fresh harnesses. Native processes start on demand. */
  adapters: { [Name in K]: () => Harness<NativeAgent<Name>> }
  policies?: { [Name in NoInfer<K>]?: SessionPolicy<Name> }
  store?: SessionStore
  /** Subscriber, background cleanup and persistence errors. */
  onError?: (error: HarnessError, key: SessionKey) => void
}

type ManagedSessionOptions<K extends AdapterName = AdapterName> = SessionKey<K> &
  Pick<SessionOptions, "onPermission" | "onQuestion">

interface ManagedSession<K extends AdapterName = AdapterName> {
  /** Stable application ID, independent of the provider's session ID. */
  readonly id: string
  readonly key: SessionKey<K>
  readonly ref: SessionRef<NativeAgent<K>> | null
  /** Only present while a supporting native session is loaded. */
  readonly models?: SessionModels | undefined
  readonly persistenceError: HarnessError | null
  prompt(text: string, options?: { signal?: AbortSignal }): Turn
  /** Future events across turns. Unsubscribing leaves the turn running. */
  subscribe(listener: SessionListener): () => void
  /** Release idle native resources while keeping this handle usable. */
  release(): Promise<void>
  /** Cancel in-flight work and retire the handle. Saved history is retained. */
  close(): Promise<void>
}

interface SessionManager<K extends AdapterName = AdapterName> {
  session<Name extends K>(options: ManagedSessionOptions<Name>): ManagedSession<Name>
  close(): Promise<void>
}

export type {
  AdapterName,
  ManagedSession,
  ManagedSessionOptions,
  NativeAgent,
  SessionKey,
  SessionListener,
  SessionManager,
  SessionManagerOptions,
  SessionPolicy,
  SessionStore,
}
