import { HarnessError } from "../core/index.js"

// Serialise attach, stop and detach for a single conversation. Never hold
// the queue for a whole turn: a permission reply or an interrupt must get in.
class Registry<T extends { close(): Promise<void> }> {
  readonly entries = new Map<string, T>()
  readonly #tails = new Map<string, Promise<void>>()
  readonly #pending = new Set<Promise<unknown>>()
  readonly #lifetime = new AbortController()
  #closing: Promise<void> | undefined

  get signal(): AbortSignal {
    return this.#lifetime.signal
  }

  check() {
    if (this.signal.aborted) throw new HarnessError("closed", "Session manager closed")
  }

  async run<R>(key: string | undefined, action: () => Promise<R>): Promise<R> {
    const previous = key ? this.#tails.get(key) : undefined
    const operation = Promise.resolve(previous).then(action)
    const tail = operation.then(
      () => {},
      () => {},
    )
    if (key) this.#tails.set(key, tail)
    this.#pending.add(tail)
    try {
      return await operation
    } finally {
      this.#pending.delete(tail)
      if (key && this.#tails.get(key) === tail) this.#tails.delete(key)
    }
  }

  close() {
    if (this.#closing) return this.#closing
    this.#lifetime.abort()
    const closing = Array.from(this.entries.values(), (item) => item.close())
    this.#closing = Promise.allSettled([...closing, ...this.#pending]).then((results) => {
      for (const result of results) if (result.status === "rejected") throw result.reason
    })
    return this.#closing
  }
}

export { Registry }
