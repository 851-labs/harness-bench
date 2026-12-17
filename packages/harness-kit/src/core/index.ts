type Agent = "codex" | "claude-code" | "acp"

type SessionRef<A extends Agent = Agent> = Readonly<{ agent: A; id: string }>

type ErrorCode =
  | "busy"
  | "closed"
  | "aborted"
  | "resume_failed"
  | "overflow"
  | "transport"
  | "protocol"
  | "agent"
  | "persistence"

class HarnessError extends Error {
  constructor(
    readonly code: ErrorCode,
    message: string,
    options?: ErrorOptions,
  ) {
    super(message, options)
    this.name = "HarnessError"
  }
}

type HarnessEvent =
  | { type: "text.delta"; text: string }
  | { type: "reasoning.delta"; text: string }
  | { type: "file.change"; id: string; path: string; oldText: string | null; newText: string }
  | { type: "tool.started"; id: string; name: string; input: unknown }
  | {
      type: "tool.finished"
      id: string
      outcome: "success" | "error" | "cancelled"
      output?: unknown
    }
  | { type: "usage"; inputTokens: number; outputTokens: number }

type TurnResult =
  | { status: "completed"; text: string }
  | { status: "cancelled" }
  | { status: "failed"; error: { code: ErrorCode; message: string } }

interface PermissionRequest {
  readonly requestId: string
  readonly turnId: string
  readonly action: "command" | "file-change" | "tool" | "other"
  readonly description: string
  readonly details: unknown
}

interface QuestionRequest {
  readonly requestId: string
  readonly turnId: string
  readonly message: string
  /** ACP form schema. Render and review it with the user before answering. */
  readonly schema: Readonly<Record<string, unknown>>
}

type QuestionAnswer = Readonly<Record<string, string | number | boolean | readonly string[]>>

interface SessionModels {
  readonly current: string | null
  readonly available: readonly { readonly id: string; readonly name: string }[]
  /** Change the live session's model between turns. */
  select(id: string): Promise<void>
}

interface SessionOptions {
  cwd: string
  /** Aborts opening the session only. */
  signal?: AbortSignal
  /** Answer a session-scoped ACP form. Return null to decline. */
  onQuestion?: (request: QuestionRequest, signal: AbortSignal) => Promise<QuestionAnswer | null>
  /** Handles native permission prompts. Missing or failed handlers deny the request. */
  onPermission?: (request: PermissionRequest, signal: AbortSignal) => Promise<"allow-once" | "deny">
}

interface Turn {
  readonly id: string
  /** Single reader. The provider keeps running if the consumer stops iterating. */
  readonly events: AsyncIterable<HarnessEvent>
  /** Settles exactly once, even when no one reads events. */
  readonly result: Promise<TurnResult>
  /** Requests cancellation. Await result for the actual outcome. */
  cancel(): Promise<void>
  /** Only available if the agent supports steering this exact turn. */
  steer?(text: string): Promise<"accepted" | "too-late">
}

interface Session<A extends Agent = Agent> {
  /** Native identity. It can exist before any transcript is saved. */
  readonly id: string
  /** Null before the native agent establishes a resumable conversation. */
  readonly ref: SessionRef<A> | null
  /** Advertised model choices, when the provider supports them. */
  readonly models?: SessionModels | undefined
  /** A native connection can fail between prompts. */
  readonly isClosed?: boolean
  prompt(text: string, options?: { signal?: AbortSignal }): Turn
  /** Release the live session and retain its history. */
  close(): Promise<void>
}

interface Harness<A extends Agent = Agent> {
  readonly agent: A
  start(options: SessionOptions): Promise<Session<A>>
  resume(ref: SessionRef<A>, options: SessionOptions): Promise<Session<A>>
  /** Release all sessions and processes owned by this instance. */
  close(): Promise<void>
}

export { HarnessError }
export type {
  Agent,
  ErrorCode,
  Harness,
  HarnessEvent,
  PermissionRequest,
  QuestionRequest,
  QuestionAnswer,
  SessionModels,
  Session,
  SessionOptions,
  SessionRef,
  Turn,
  TurnResult,
}
