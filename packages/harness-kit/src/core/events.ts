import { HarnessError, type HarnessEvent } from "./index.js"

// A stalled UI cannot block another session or the reply to a permission request.
// Overflow is visible to the reader. The turn's final result is independent.
class Events implements AsyncIterable<HarnessEvent> {
  #queue: HarnessEvent[] = []
  #consumed = false
  #closed = false
  #failure: HarnessError | undefined
  #wake: (() => void) | undefined

  push(event: HarnessEvent): void {
    if (this.#closed) return
    if (this.#queue.length >= 2048) {
      this.#queue = []
      this.close(new HarnessError("overflow", "Turn event buffer exceeded 2048 unread events"))
      return
    }
    this.#queue.push(event)
    this.#wake?.()
  }

  close(error?: HarnessError): void {
    if (this.#closed) return
    this.#failure = error
    this.#closed = true
    this.#wake?.()
  }

  async *[Symbol.asyncIterator](): AsyncGenerator<HarnessEvent> {
    if (this.#consumed) throw new HarnessError("busy", "Turn events already have a reader")
    this.#consumed = true
    try {
      while (true) {
        const next = this.#queue.shift()
        if (next) yield next
        else if (this.#failure) throw this.#failure
        else if (this.#closed) return
        else {
          await new Promise<void>((wake) => {
            this.#wake = wake
          })
          this.#wake = undefined
        }
      }
    } finally {
      this.#closed = true
      this.#queue = []
    }
  }
}

export { Events }
