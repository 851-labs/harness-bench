import { HarnessError, type Agent, type Session, type SessionRef } from "../core/index.js"
import { abortable } from "../core/adapter.js"
import type { SessionKey, SessionStore } from "./types.js"

function identity(key: SessionKey) {
  return JSON.stringify([key.agent, key.cwd, key.id])
}

function memoryStore(): SessionStore {
  const records = new Map<string, SessionRef>()
  return {
    load: (key) => records.get(identity(key)) ?? null,
    save(key, ref) {
      records.set(identity(key), ref)
    },
    delete(key) {
      records.delete(identity(key))
    },
  }
}

class References {
  #loaded = false
  #loss: HarnessError | null = null
  #ref: SessionRef | null = null
  #error: HarnessError | null = null

  constructor(
    private readonly key: SessionKey,
    private readonly agent: Agent,
    private readonly store: SessionStore,
  ) {}

  get ref() {
    return this.#ref
  }
  get error() {
    return this.#error ?? this.#loss
  }

  async load(signal: AbortSignal) {
    if (this.#loss)
      throw new HarnessError("resume_failed", this.#loss.message, { cause: this.#loss })
    if (!this.#loaded) {
      let ref
      try {
        ref = await abortable(Promise.resolve(this.store.load(this.key)), signal)
      } catch (cause) {
        if (signal.aborted) throw cause
        throw new HarnessError("persistence", "Could not load the session reference", { cause })
      }
      if (ref !== null) {
        if (!ref || ref.agent !== this.agent || typeof ref.id !== "string" || !ref.id.trim())
          throw new HarnessError("resume_failed", "Stored session reference is invalid")
        this.#ref = Object.freeze({ agent: ref.agent, id: ref.id })
      }
      this.#loaded = true
    }
    return this.#ref
  }

  // Never substitute a new conversation for one whose transcript was lost.
  // Keep the in-memory reference even if its write fails. A successful agent
  // response must not look like a prompt that is safe to send again.
  async sync(session?: Session, completed = false) {
    let loss: HarnessError | undefined
    if (session) {
      const ref = session.ref
      if (
        ref &&
        (ref.agent !== this.agent ||
          ref.id !== session.id ||
          (this.#ref && ref.id !== this.#ref.id))
      )
        throw new HarnessError("protocol", "Native session reference changed")
      if (!ref && (this.#ref || completed) && !this.#loss) {
        this.#loss = new HarnessError("persistence", "The agent lost the conversation transcript")
        loss = this.#loss
      }
      if (ref?.id === this.#ref?.id && !this.#error) {
        if (loss) throw loss
        return
      }
      this.#ref = ref ? Object.freeze({ agent: ref.agent, id: ref.id }) : null
    } else if (!this.#error) return
    try {
      if (this.#ref) await this.store.save(this.key, this.#ref)
      else await this.store.delete(this.key)
      this.#error = null
    } catch (cause) {
      this.#error = new HarnessError("persistence", "Could not persist the session reference", {
        cause,
      })
      throw this.#error
    }
    if (loss) throw loss
  }
}

export { References, identity, memoryStore }
