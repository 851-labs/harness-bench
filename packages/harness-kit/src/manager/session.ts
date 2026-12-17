import { randomUUID } from "node:crypto"
import { abortable, checkSignal, failure } from "../core/adapter.js"
import { Events } from "../core/events.js"
import {
  HarnessError,
  type HarnessEvent,
  type Session,
  type SessionOptions,
  type Turn,
  type TurnResult,
} from "../core/index.js"
import type { Lease, Pool } from "./pool.js"
import { References } from "./references.js"
import type { ManagedSession, SessionKey, SessionListener, SessionStore } from "./types.js"

function failed({ code, message }: HarnessError): TurnResult {
  return { status: "failed", error: { code, message } }
}

type Live = { session: Session; lease: Lease }

// The application handle outlives a native session. Only this object consumes
// the native event iterator, including while the application has no listeners.
class Conversation {
  readonly handle: ManagedSession
  readonly #refs: References
  readonly #listeners = new Set<SessionListener>()
  #live: Live | undefined
  #active: Turn | undefined
  #timer: ReturnType<typeof setTimeout> | undefined
  #draining: Promise<void> | undefined
  #closing: Promise<void> | undefined

  constructor(
    readonly key: SessionKey,
    readonly permission: SessionOptions["onPermission"],
    readonly question: SessionOptions["onQuestion"],
    private readonly pool: Pool,
    store: SessionStore,
    private readonly report: (error: HarnessError) => void,
    private readonly detach: () => void,
  ) {
    this.#refs = new References(key, pool.agent, store)
    const conversation = this
    this.handle = Object.freeze({
      id: key.id,
      key,
      get ref() {
        return conversation.ref
      },
      get models() {
        return conversation.#live?.session.models
      },
      get persistenceError() {
        return conversation.#refs.error
      },
      prompt: this.prompt.bind(this),
      subscribe: this.subscribe.bind(this),
      release: this.release.bind(this),
      close: this.close.bind(this),
    })
  }

  get ref() {
    return this.#live ? this.#live.session.ref : this.#refs.ref
  }
  get closing() {
    return this.#closing !== undefined
  }

  subscribe(listener: SessionListener) {
    if (this.closing) throw new HarnessError("closed", "Session closed")
    this.#listeners.add(listener)
    return () => {
      this.#listeners.delete(listener)
    }
  }

  #notify(event: HarnessEvent, turnId: string) {
    if (!this.#listeners.size) return
    for (const listener of [...this.#listeners]) {
      try {
        const result = listener(event, turnId)
        Promise.resolve(result).catch(this.#reportError)
      } catch (error) {
        this.#reportError(error)
      }
    }
  }

  #reportError = (error: unknown) => this.report(failure(error))

  #activate() {
    clearTimeout(this.#timer)
    this.#timer = undefined
    this.pool.activate(this.#expire)
  }

  #expire = () => this.#drop().catch(this.#reportError)

  #drop(): Promise<void> {
    this.#activate()
    if (this.#draining) return this.#draining
    const live = this.#live
    if (!live) return Promise.resolve()
    this.#live = undefined
    this.#draining = Promise.resolve()
      .then(async () => {
        try {
          await this.#refs.sync(live.session)
        } finally {
          await live.lease.release(live.session)
        }
      })
      .finally(() => {
        this.#draining = undefined
      })
    return this.#draining
  }

  async #open(signal: AbortSignal): Promise<Session> {
    if (this.#draining) await abortable(this.#draining, signal)
    checkSignal(signal)
    if (this.#live?.session.isClosed) await this.#drop()
    if (this.#live) return this.#live.session

    const ref = await this.#refs.load(signal)
    checkSignal(signal)
    const lease = await this.pool.acquire(this.key.cwd, signal)
    const options: SessionOptions = { cwd: this.key.cwd, signal }
    const permission = this.permission
    if (permission) {
      options.onPermission = async (request, valid) => {
        const turn = this.#active
        if (!turn || valid.aborted) return "deny"
        return permission({ ...request, turnId: turn.id }, valid)
      }
    }
    const question = this.question
    if (question) {
      options.onQuestion = async (request, valid) => {
        const turn = this.#active
        if (!turn || valid.aborted) return null
        return question({ ...request, turnId: turn.id }, valid)
      }
    }
    let session
    try {
      checkSignal(signal)
      session = ref ? await lease.harness.resume(ref, options) : await lease.harness.start(options)
      if (ref && ref.id !== session.id)
        throw new HarnessError("resume_failed", "Agent resumed a different conversation")
      checkSignal(signal)
      this.#live = { lease, session }
      return session
    } catch (error) {
      await lease.release(session).catch(this.#reportError)
      throw error
    }
  }

  prompt(text: string, { signal }: { signal?: AbortSignal } = {}): Turn {
    const id = randomUUID()
    const events = new Events()
    if (this.closing || this.#active || signal?.aborted) {
      events.close()
      const result: TurnResult = this.closing
        ? failed(new HarnessError("closed", "Session closed"))
        : this.#active
          ? failed(new HarnessError("busy", "A turn is already in progress"))
          : { status: "cancelled" }
      return { id, events, result: Promise.resolve(result), cancel: async () => {} }
    }

    this.#activate()
    const controller = new AbortController()
    const lifetime = signal ? AbortSignal.any([signal, controller.signal]) : controller.signal
    let native: Turn | undefined
    const started = Promise.resolve().then(async () => {
      const session = await this.#open(lifetime)
      checkSignal(lifetime)
      native = session.prompt(text, { signal: lifetime })
      return native
    })
    const turn: Turn = {
      id,
      events,
      result: this.#run(started, events, id, lifetime),
      cancel: async () => {
        if (this.#active !== turn) return
        controller.abort()
        await native?.cancel()
      },
    }
    if (this.pool.agent === "codex") {
      turn.steer = async (input) => {
        const current = await started.catch(() => undefined)
        if (lifetime.aborted || this.#active !== turn || !current?.steer) return "too-late"
        return current.steer(input)
      }
    }
    this.#active = turn
    return turn
  }

  async #run(
    started: Promise<Turn>,
    events: Events,
    id: string,
    signal: AbortSignal,
  ): Promise<TurnResult> {
    let result: TurnResult
    try {
      const turn = await started
      try {
        for await (const event of turn.events) {
          events.push(event)
          this.#notify(event, id)
        }
      } catch (cause) {
        const error = failure(cause)
        events.close(error)
        this.report(error)
      }
      result = await turn.result
      await this.#refs
        .sync(this.#live?.session, result.status === "completed")
        .catch(this.#reportError)
    } catch (cause) {
      const error = failure(cause)
      result = signal.aborted && error.code === "aborted" ? { status: "cancelled" } : failed(error)
    }
    events.close()
    if (this.#live && !this.closing) {
      if (
        this.#live.session.isClosed ||
        (result.status === "failed" &&
          ["transport", "protocol", "closed"].includes(result.error.code))
      ) {
        await this.#expire()
      } else {
        if (this.pool.timeout !== null && this.pool.timeout > 0) {
          this.#timer = setTimeout(this.#expire, this.pool.timeout)
          this.#timer.unref()
        }
        await this.pool.park(this.#expire)
      }
    }
    this.#active = undefined
    return result
  }

  async release(): Promise<void> {
    if (this.#active) throw new HarnessError("busy", "Cannot release an active session")
    if (this.#live || this.#draining) await this.#drop()
    else await this.#refs.sync()
  }

  close(): Promise<void> {
    return (this.#closing ??= Promise.resolve().then(async () => {
      this.#activate()
      this.#listeners.clear()
      try {
        const active = this.#active
        if (active) {
          await active.cancel().catch(this.#reportError)
          await active.result
        }
        if (this.#live || this.#draining) await this.#drop()
        else await this.#refs.sync()
      } finally {
        this.detach()
      }
    }))
  }
}

export { Conversation }
