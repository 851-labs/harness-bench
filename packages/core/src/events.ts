import { HarnessError, type HarnessEvent } from "./index.js"

// A stalled UI cannot block another session or the reply to a permission request.
// Overflow is visible to the reader. The turn's final result is independent.
class Events implements AsyncIterable<HarnessEvent> {
  #queue: HarnessEvent[] = []
  #consumed = false
  #closed = false
  #overflow = false
  #wake: (() => void) | undefined

  push(event: HarnessEvent): void {
    if (this.#closed) return
    if (this.#queue.length >= 2048) {
      this.#overflow = true
      this.#queue = []
      this.close()
      return
    }
    this.#queue.push(event)
    this.#wake?.()
  }

  close(): void {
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
        else if (this.#overflow)
          throw new HarnessError("overflow", "Turn event buffer exceeded 2048 unread events")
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
