import type { SessionKey, SessionPolicy } from "./types.js"

/** Keep an existing application's rich prompt, event and control types end to end. */
interface ProviderTypes {
  context: unknown
  metadata: unknown
  input: unknown
  result: unknown
  event: unknown
  controls: unknown
}

interface StopResult {
  readonly runtimeState: "reusable" | "retire"
  readonly resumesInterruptedTurn?: boolean
}

/** A single live conversation. The manager owns this handle and its worker lease. */
interface ProviderSession<T extends ProviderTypes> {
  readonly id: string
  readonly metadata: T["metadata"]
  readonly controls: T["controls"]
  readonly resumable?: boolean
  exited?(): boolean
  /** Veto idle eviction, e.g. for an outstanding approval or background task. */
  canRelease?(): boolean
  prompt(input: T["input"]): Promise<T["result"]>
  cancel(): Promise<StopResult>
  pauseForRestart?(): Promise<StopResult>
  close(): Promise<void>
}

interface ProviderRequest<T extends ProviderTypes> {
  readonly agent: string
  readonly cwd: string
  readonly context: T["context"]
  readonly signal: AbortSignal
  /** State from the last binding when the same handle reopens after release or exit. */
  readonly previous?: T["metadata"]
  /** Wait for a bounded, cancellable recovery attempt on the current turn.
   * The driver may continue its own protocol but must never resend the input. */
  waitForRecovery(): Promise<boolean>
  emit(event: T["event"]): Promise<void>
}

/** One instance per worker slot. Use a dedicated policy for single-chat protocols. */
interface SessionProvider<T extends ProviderTypes> {
  start(request: ProviderRequest<T>): Promise<ProviderSession<T>>
  resume(id: string, request: ProviderRequest<T>): Promise<ProviderSession<T>>
  fork?(parent: string, request: ProviderRequest<T>): Promise<ProviderSession<T>>
  close?(): Promise<void>
}

interface OpenSession<T extends ProviderTypes> {
  readonly agent: string
  readonly cwd: string
  /** Opaque launch identity. Include the account and any trust boundary. */
  readonly scope: string
  /** Opaque identity of chat-specific resources such as a tool endpoint.
   * Changing it replaces this binding without splitting the worker pool. */
  readonly bindingKey?: string
  readonly context: T["context"]
  /** Omit to start. Only an explicit fork can allocate another ID from a saved chat. */
  readonly id?: string
  readonly forkFrom?: string
  readonly signal?: AbortSignal
  onEvent(metadata: T["metadata"], event: T["event"]): Promise<void> | void
}

interface ManagedProviderSession<T extends ProviderTypes> {
  readonly key: SessionKey
  readonly metadata: T["metadata"]
  readonly loaded: boolean
  readonly resumable: boolean
  prompt(input: T["input"], options?: { signal?: AbortSignal }): Promise<T["result"]>
  /** Pin the worker for the duration of a native operation, including permission replies. */
  control<R>(action: (controls: T["controls"]) => Promise<R>): Promise<R>
  cancel(): Promise<StopResult>
  pauseForRestart(): Promise<StopResult>
  release(): Promise<void>
  close(): Promise<void>
}

type SessionActivity =
  | "start"
  | "fork"
  | "resume"
  | "attach"
  | "prompt"
  | "cancel"
  | "pause"
  | "recover"
  | "release"
  | "close"

type ProviderPolicy = SessionPolicy & {
  /** Backoff per interrupted stream. Defaults to [1000, 2000] for Claude Code, [] otherwise. */
  recoveryDelaysMs?: readonly number[]
}

interface ProviderManagerOptions<T extends ProviderTypes> {
  providers: Readonly<Record<string, () => SessionProvider<T>>>
  policies?: Readonly<Record<string, ProviderPolicy>>
  onError?: (error: unknown, key: SessionKey) => void
  onActivity?: (activity: SessionActivity, key: SessionKey) => void
}

interface ProviderSessionManager<T extends ProviderTypes> {
  /** Existing native IDs are unique within the manager. A fresh attachment replaces its listener. */
  open(request: OpenSession<T>): Promise<ManagedProviderSession<T>>
  get(id: string): ManagedProviderSession<T> | undefined
  sessions(): IterableIterator<ManagedProviderSession<T>>
  close(): Promise<void>
}

export type {
  ManagedProviderSession,
  OpenSession,
  ProviderManagerOptions,
  ProviderPolicy,
  ProviderRequest,
  ProviderSession,
  ProviderSessionManager,
  ProviderTypes,
  SessionActivity,
  SessionProvider,
  StopResult,
}
