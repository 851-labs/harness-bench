import { setTimeout as wait } from "node:timers/promises"
import { checkSignal } from "../core/adapter.js"
import { HarnessError } from "../core/index.js"
import type { Pool, Lease } from "./pool.js"
import type { Registry } from "./registry.js"
import { Residence } from "./residence.js"
import type { SessionKey } from "./types.js"
import type {
  ManagedProviderSession,
  OpenSession,
  ProviderManagerOptions,
  ProviderSession,
  ProviderTypes,
  SessionActivity,
  SessionProvider,
  StopResult,
} from "./provider-types.js"

type Live<T extends ProviderTypes> = {
  binding: ProviderSession<T>
  lease: Lease<SessionProvider<T>>
}
type Connection<T extends ProviderTypes> = Pick<OpenSession<T>, "context" | "onEvent">
type Turn = { controller: AbortController; dispatched: boolean; retries: number; waiting: boolean }

class ProviderConversation<T extends ProviderTypes> {
  readonly handle: ManagedProviderSession<T>
  readonly #resident: Residence<Live<T>>
  readonly #lifetime = new AbortController()
  #source: object | undefined
  #delivery: Promise<void> = Promise.resolve()
  #opening: Promise<ProviderSession<T>> | undefined
  #closing: Promise<void> | undefined
  #turn: Turn | undefined
  #controls = 0
  #stopping = false
  #hasHistory = false
  #key!: SessionKey
  #metadata!: T["metadata"]
  #resumable = true
  #connection: Connection<T>

  constructor(
    readonly agent: string,
    readonly cwd: string,
    readonly scope: string,
    readonly bindingKey: string | undefined,
    connection: Connection<T>,
    private readonly pool: Pool<SessionProvider<T>>,
    private readonly registry: Registry<ProviderConversation<T>>,
    private readonly options: ProviderManagerOptions<T>,
  ) {
    const self = this
    // The application gets the public controls, never the registry, worker
    // factory, scope or credentials held in the connection context.
    this.handle = Object.freeze<ManagedProviderSession<T>>({
      get key() {
        return self.key
      },
      get metadata() {
        return self.metadata
      },
      get loaded() {
        return self.loaded
      },
      get resumable() {
        return self.resumable
      },
      prompt: (input, settings) => this.prompt(input, settings),
      control: (action) => this.control(action),
      cancel: () => this.cancel(),
      pauseForRestart: () => this.pauseForRestart(),
      release: () => this.release(),
      close: () => this.close(),
    })
    this.#connection = connection
    this.#resident = new Residence(
      pool,
      (live) => this.#release(live),
      this.#report,
      ({ binding }) =>
        this.#hasHistory && this.#idle && this.resumable && this.#canRelease(binding),
    )
  }

  #canRelease(binding: ProviderSession<T>) {
    try {
      return binding.canRelease?.() !== false
    } catch (error) {
      this.#report(error)
      return false
    }
  }

  get key() {
    return this.#key
  }
  get metadata() {
    return this.#metadata
  }
  get resumable() {
    return this.#resumable
  }
  get loaded() {
    const live = this.#resident.current
    return !!live && !live.binding.exited?.()
  }
  get #idle() {
    return !this.#turn && !this.#controls && !this.#stopping && !this.#closing
  }

  #report = (error: unknown) => {
    if (!this.#key) return
    try {
      Promise.resolve(this.options.onError?.(error, this.key)).catch(() => {})
    } catch {}
  }

  #activity(activity: SessionActivity) {
    if (!this.options.onActivity) return
    try {
      Promise.resolve(this.options.onActivity(activity, this.key)).catch(this.#report)
    } catch (error) {
      this.#report(error)
    }
  }

  #emit(source: object, event: T["event"]) {
    if (source !== this.#source) return Promise.resolve()
    const { onEvent } = this.#connection
    const metadata = this.metadata
    this.#delivery = this.#delivery.then(() => onEvent(metadata, event)).catch(this.#report)
    // A background task may have finished after the foreground turn.
    // Schedule eviction outside the delivery chain that release must drain.
    if (this.#idle && this.#resident.current) {
      void this.#delivery
        .then(() => {
          if (source === this.#source && this.#idle) return this.#resident.park()
        })
        .catch(this.#report)
    }
    return this.#delivery
  }

  async #release({ binding, lease }: Live<T>) {
    try {
      await binding.close()
    } finally {
      this.#source = undefined
      await this.#delivery
      await lease.release()
      this.#activity("release")
    }
  }

  async #waitForRecovery(source: object) {
    const turn = this.#turn
    if (
      source !== this.#source ||
      !turn?.dispatched ||
      this.#stopping ||
      this.#closing ||
      turn.waiting
    )
      return false
    const delay = this.pool.recoveryDelays[turn.retries]
    if (delay === undefined || turn.controller.signal.aborted) return false
    turn.retries++
    turn.waiting = true
    try {
      if (delay) await wait(delay, undefined, { signal: turn.controller.signal })
      if (
        this.#turn !== turn ||
        source !== this.#source ||
        this.#stopping ||
        this.#closing ||
        turn.controller.signal.aborted
      )
        return false
      this.#activity("recover")
      return true
    } catch (error) {
      if (turn.controller.signal.aborted) return false
      throw error
    } finally {
      turn.waiting = false
    }
  }

  async #connect(signal: AbortSignal, id?: string, parent?: string) {
    const lease = await this.pool.acquire(this.cwd, signal, this.scope)
    const source = {}
    const request = {
      agent: this.agent,
      cwd: this.cwd,
      context: this.#connection.context,
      signal,
      ...(this.#key && { previous: this.#metadata }),
      waitForRecovery: () => this.#waitForRecovery(source),
      emit: (event: T["event"]) => this.#emit(source, event),
    }
    let binding: ProviderSession<T> | undefined
    try {
      checkSignal(signal)
      const worker = lease.harness
      if (id !== undefined) {
        binding = await worker.resume(id, request)
      } else if (parent !== undefined) {
        if (!worker.fork) throw new HarnessError("protocol", "Provider does not support forks")
        binding = await worker.fork(parent, request)
      } else {
        binding = await worker.start(request)
      }
      checkSignal(signal)
      if (!binding.id?.trim() || binding.id === parent)
        throw new HarnessError("protocol", "Expected a distinct native session ID")
      if (id !== undefined && binding.id !== id)
        throw new HarnessError("resume_failed", "Agent resumed a different conversation")
      const other = this.registry.entries.get(binding.id)
      if (other && other !== this)
        throw new HarnessError("busy", "Native session ID is already in use")
      this.#key ??= Object.freeze({ agent: this.agent, cwd: this.cwd, id: binding.id })
      this.#metadata = binding.metadata
      this.#resumable = binding.resumable !== false
      this.#resident.current = { binding, lease }
      this.#source = source
      this.#activity(id !== undefined ? "resume" : parent !== undefined ? "fork" : "start")
      return binding
    } catch (cause) {
      if (binding) await binding.close().catch(this.#report)
      await lease.release().catch(this.#report)
      throw cause
    }
  }

  async start(signal: AbortSignal, id?: string, parent?: string) {
    await this.#connect(signal, id, parent)
    // A previously saved chat can be parked even when opened only for display.
    // A brand new ID may have no history to resume until its first turn.
    if (id !== undefined) {
      this.#hasHistory = true
      await this.#resident.park({ afterOpen: true })
    }
  }

  async attach(connection: Connection<T>, signal: AbortSignal) {
    checkSignal(signal)
    this.#connection = connection
    this.#resident.activate()
    try {
      // Merely viewing a saved chat must not wake an evicted worker.
      // A dead binding, however, needs to be validated on an explicit load.
      if (this.#resident.current || this.#opening) await this.#ensure(signal)
      this.#activity("attach")
    } finally {
      await this.#resident.park()
    }
  }

  #ensure(signal?: AbortSignal) {
    this.registry.check()
    if (this.#closing) throw new HarnessError("closed", "Session closed")
    if (signal) checkSignal(signal)
    this.#resident.activate()
    if (this.#opening) return this.#opening
    const live = this.#resident.current
    // Only the active turn can recover its stream. A reconnect or control
    // during that window must not tear down the driver underneath it.
    if (live && (this.#turn?.dispatched || !live.binding.exited?.()))
      return Promise.resolve(live.binding)
    if (live && !this.resumable)
      throw new HarnessError("resume_failed", "Exited session cannot be resumed")
    const signals = [this.#lifetime.signal, this.registry.signal]
    if (signal) signals.push(signal)
    const opening = AbortSignal.any(signals)
    this.#opening = this.#resident
      .drop()
      .then(() => this.#connect(opening, this.key.id))
      .finally(() => {
        this.#opening = undefined
      })
    return this.#opening
  }

  async prompt(input: T["input"], options: { signal?: AbortSignal } = {}): Promise<T["result"]> {
    if (this.#turn || this.#stopping)
      throw new HarnessError("busy", "A turn is already in progress")
    const turn = {
      controller: new AbortController(),
      dispatched: false,
      retries: 0,
      waiting: false,
    }
    const signal = options.signal
    if (signal) checkSignal(signal)
    this.#turn = turn
    const abort = () => {
      if (this.#turn !== turn) return
      if (!turn.dispatched) turn.controller.abort()
      else void this.#stop(false, turn).catch(this.#report)
    }
    signal?.addEventListener("abort", abort, { once: true })
    try {
      const binding = await this.#ensure(turn.controller.signal)
      checkSignal(turn.controller.signal)
      this.registry.check()
      if (this.#closing || binding !== this.#resident.current?.binding)
        throw new HarnessError("closed", "Session closed")
      turn.dispatched = true
      this.#activity("prompt")
      const output = await binding.prompt(input)
      this.#hasHistory = true
      return output
    } finally {
      signal?.removeEventListener("abort", abort)
      if (turn.waiting) turn.controller.abort()
      turn.dispatched = false
      await this.#delivery
      this.#turn = undefined
      await this.#resident.park()
    }
  }

  async control<R>(action: (controls: T["controls"]) => Promise<R>) {
    this.#controls++
    try {
      const binding = await this.#ensure()
      if (this.#closing || binding !== this.#resident.current?.binding)
        throw new HarnessError("closed", "Session closed")
      return await action(binding.controls)
    } finally {
      this.#controls--
      await this.#resident.park()
    }
  }

  #stop(pause: boolean, turn = this.#turn): Promise<StopResult> {
    return this.registry.run(this.key.id, async () => {
      const idle = { runtimeState: "reusable" as const }
      if (this.#closing || turn !== this.#turn) return idle
      this.#stopping = true
      this.#resident.activate()
      try {
        this.#activity(pause ? "pause" : "cancel")
        turn?.controller.abort()
        if (turn && !turn.dispatched) return idle
        const binding = this.#resident.current?.binding
        if (!binding) return idle
        const result =
          pause && binding.pauseForRestart
            ? await binding.pauseForRestart()
            : await binding.cancel()
        await this.#delivery
        if (result.runtimeState === "retire") await this.dispose()
        return result
      } finally {
        this.#stopping = false
        await this.#resident.park()
      }
    })
  }

  cancel() {
    return this.#stop(false)
  }
  pauseForRestart() {
    return this.#stop(true)
  }

  release() {
    return this.registry.run(this.key.id, async () => {
      if (!this.#idle || this.#opening || this.#resident.current?.binding.canRelease?.() === false)
        throw new HarnessError("busy", "Cannot release an active session")
      if (!this.resumable) throw new HarnessError("resume_failed", "Session cannot be resumed")
      await this.#resident.drop()
    })
  }

  close() {
    return this.registry.run(this.key.id, () => this.dispose())
  }

  dispose() {
    if (this.#closing) return this.#closing
    this.#lifetime.abort()
    this.#turn?.controller.abort()
    this.#closing = Promise.resolve().then(async () => {
      try {
        await this.#opening?.catch(() => {})
        await this.#resident.drop()
      } finally {
        if (this.registry.entries.get(this.key.id) === this)
          this.registry.entries.delete(this.key.id)
        this.#activity("close")
      }
    })
    return this.#closing
  }
}

export { ProviderConversation }
