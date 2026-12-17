import { randomUUID } from "node:crypto"
import { Events } from "./events.js"
import {
  HarnessError,
  type Agent,
  type Harness,
  type HarnessEvent,
  type PermissionRequest,
  type Session,
  type SessionOptions,
  type SessionRef,
  type Turn,
  type TurnResult,
} from "./index.js"

function failure(error: unknown): HarnessError {
  return error instanceof HarnessError
    ? error
    : new HarnessError("transport", error instanceof Error ? error.message : String(error), {
        cause: error,
      })
}

function checkSignal(signal: AbortSignal): void {
  if (signal.aborted) throw new HarnessError("aborted", "Opening the session was cancelled")
}

async function abortable<T>(
  operation: Promise<T>,
  signal: AbortSignal,
  reason?: () => Error,
): Promise<T> {
  let abort!: () => void
  const interrupted = new Promise<never>((_, reject) => {
    abort = () => reject(reason?.() ?? new HarnessError("aborted", "Operation cancelled"))
    if (signal.aborted) abort()
    else signal.addEventListener("abort", abort, { once: true })
  })
  try {
    return await Promise.race([operation, interrupted])
  } finally {
    signal.removeEventListener("abort", abort)
  }
}

async function deadline<T>(operation: Promise<T>, ms: number, message: string): Promise<T> {
  let timer: ReturnType<typeof setTimeout> | undefined
  const expired = new Promise<never>((_, reject) => {
    timer = setTimeout(() => reject(new HarnessError("transport", message)), ms)
  })
  try {
    return await Promise.race([operation, expired])
  } finally {
    clearTimeout(timer)
  }
}

class ActiveTurn implements Turn {
  readonly id = randomUUID()
  readonly events = new Events()
  readonly result: Promise<TurnResult>
  readonly steer?: NonNullable<Turn["steer"]>
  readonly #lifetime = new AbortController()
  #resolve!: (result: TurnResult) => void
  #cancelling?: Promise<void>
  #finished = false
  #text = ""

  constructor(
    private readonly interrupt: () => Promise<void>,
    private readonly release: () => void,
    private readonly permission: SessionOptions["onPermission"],
    steer?: Turn["steer"],
  ) {
    this.result = new Promise((resolve) => {
      this.#resolve = resolve
    })
    if (steer)
      this.steer = (text) => (this.signal.aborted ? Promise.resolve("too-late") : steer(text))
  }

  get signal(): AbortSignal {
    return this.#lifetime.signal
  }
  get text(): string {
    return this.#text
  }

  emit(event: HarnessEvent): void {
    if (this.#finished) return
    if (event.type === "text.delta") this.#text += event.text
    this.events.push(event)
  }

  async allow(request: Omit<PermissionRequest, "turnId">, signal?: AbortSignal): Promise<boolean> {
    const valid = signal ? AbortSignal.any([signal, this.signal]) : this.signal
    if (!this.permission || valid.aborted) return false
    try {
      const answer = await abortable(this.permission({ ...request, turnId: this.id }, valid), valid)
      return !valid.aborted && answer === "allow-once"
    } catch {
      return false
    }
  }

  cancel(): Promise<void> {
    if (this.#finished) return Promise.resolve()
    if (!this.#cancelling) {
      this.#cancelling = Promise.resolve()
        .then(async () => {
          if (!this.#finished) await this.interrupt()
        })
        .catch((error: unknown) => this.fail(error))
      this.#lifetime.abort()
    }
    return this.#cancelling
  }

  finish(result: TurnResult): void {
    if (this.#finished) return
    this.#finished = true
    this.release()
    this.#lifetime.abort()
    this.events.close()
    this.#resolve(result)
  }

  fail(reason: unknown): void {
    const { code, message } = failure(reason)
    this.finish({ status: "failed", error: { code, message } })
  }
}

abstract class SessionBase<A extends Agent> implements Session<A> {
  abstract readonly id: string
  abstract get ref(): SessionRef<A> | null
  protected active: ActiveTurn | undefined
  protected abstract send(turn: ActiveTurn, text: string): Promise<void>
  protected abstract interrupt(turn: ActiveTurn): Promise<void>
  protected abstract dispose(): Promise<void>
  protected steer?(turn: ActiveTurn, text: string): Promise<"accepted" | "too-late">
  #closing?: Promise<void>
  #error?: HarnessError

  constructor(private readonly onPermission: SessionOptions["onPermission"]) {}

  get isClosed() {
    return this.#error !== undefined || this.#closing !== undefined
  }

  protected disconnected(error: unknown): void {
    this.#error ??= failure(error)
    this.active?.fail(this.#error)
  }

  prompt(text: string, { signal }: { signal?: AbortSignal } = {}): Turn {
    const stop = () => {
      void turn.cancel()
    }
    const turn: ActiveTurn = new ActiveTurn(
      async () => {
        if (this.active !== turn) return
        try {
          await deadline(this.interrupt(turn), 10_000, "Agent did not acknowledge cancellation")
          void deadline(turn.result, 10_000, "Agent did not confirm cancellation").catch(
            (error: unknown) => {
              if (this.active === turn) this.disconnected(error)
            },
          )
        } catch (error) {
          if (this.active === turn) this.disconnected(error)
        }
      },
      () => {
        signal?.removeEventListener("abort", stop)
        if (this.active === turn) this.active = undefined
      },
      this.onPermission,
      this.steer ? (input) => this.steer!(turn, input) : undefined,
    )
    if (this.#error) turn.fail(this.#error)
    else if (this.#closing) turn.fail(new HarnessError("closed", "Session closed"))
    else if (this.active) turn.fail(new HarnessError("busy", "A turn is already in progress"))
    else if (signal?.aborted) turn.finish({ status: "cancelled" })
    else {
      this.active = turn
      signal?.addEventListener("abort", stop, { once: true })
      void this.send(turn, text).catch((error: unknown) => turn.fail(error))
    }
    return {
      id: turn.id,
      events: turn.events,
      result: turn.result,
      cancel: () => turn.cancel(),
      ...(turn.steer && { steer: turn.steer }),
    }
  }

  close(): Promise<void> {
    return (this.#closing ??= Promise.resolve().then(async () => {
      const turn = this.active
      await turn?.cancel()
      await turn?.result
      await this.dispose()
    }))
  }
}

type Connect<A extends Agent> = (
  options: SessionOptions & { signal: AbortSignal },
  id?: string,
) => Promise<Session<A>>

// The host owns its live sessions, including ones whose open has not yet resolved.
function createHarness<A extends Agent>(
  agent: A,
  connect: Connect<A>,
  shutdown?: () => Promise<void>,
): Harness<A> {
  const lifetime = new AbortController()
  const sessions = new Set<Session<A>>()
  const opening = new Set<Promise<Session<A>>>()
  let closing: Promise<void> | undefined

  async function acquire(options: SessionOptions, id?: string): Promise<Session<A>> {
    if (closing || lifetime.signal.aborted) throw new HarnessError("closed", "Harness closed")
    const signal = options.signal
      ? AbortSignal.any([options.signal, lifetime.signal])
      : lifetime.signal
    checkSignal(signal)
    try {
      const session = await connect({ ...options, signal }, id)
      if (signal.aborted) {
        await session.close()
        checkSignal(signal)
      }
      sessions.add(session)
      return {
        id: session.id,
        get isClosed() {
          return session.isClosed ?? false
        },
        get ref() {
          return session.ref
        },
        get models() {
          return session.models
        },
        prompt: (text, opts) => session.prompt(text, opts),
        async close() {
          try {
            await session.close()
          } finally {
            sessions.delete(session)
          }
        },
      }
    } catch (error) {
      throw failure(error)
    }
  }

  async function open(options: SessionOptions, id?: string): Promise<Session<A>> {
    const pending = acquire(options, id)
    opening.add(pending)
    try {
      return await pending
    } finally {
      opening.delete(pending)
    }
  }

  return {
    agent,
    start: (options) => open(options),
    async resume(ref, options) {
      if (ref?.agent !== agent || typeof ref.id !== "string" || !ref.id.trim()) {
        throw new HarnessError("resume_failed", "Invalid " + agent + " session reference")
      }
      return open(options, ref.id)
    },
    close() {
      if (closing) return closing
      // Mark every live session as closing before returning. A caller can
      // otherwise submit a prompt in the same tick as harness.close().
      lifetime.abort()
      const finished = Promise.allSettled(Array.from(sessions, (s) => s.close()))
      closing = Promise.allSettled(opening).then(async () => {
        const results = await finished
        sessions.clear()
        await shutdown?.()
        for (const result of results) if (result.status === "rejected") throw failure(result.reason)
      })
      return closing
    },
  }
}

export { ActiveTurn, SessionBase, abortable, checkSignal, createHarness, deadline, failure }
export type { Connect }
