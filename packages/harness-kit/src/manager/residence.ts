import type { Pool, Resource } from "./pool.js"

type Retention = Pick<Pool<Resource>, "park" | "activate" | "timeout" | "retainsIdle">

// Handles outlive their native resources. A replacement must wait for its
// predecessor to unsubscribe, flush events and relinquish its worker lease.
class Residence<T> {
  current: T | undefined
  draining: Promise<void> | undefined
  #timer: ReturnType<typeof setTimeout> | undefined

  constructor(
    private readonly pool: Retention,
    private readonly release: (value: T) => Promise<void>,
    private readonly report: (error: unknown) => void,
    private readonly eligible: (value: T) => boolean = () => true,
  ) {}

  activate() {
    clearTimeout(this.#timer)
    this.#timer = undefined
    this.pool.activate(this.#expire)
  }

  #expire = async () => {
    this.activate()
    if (this.current && this.eligible(this.current)) await this.drop().catch(this.report)
  }

  park({ afterOpen = false } = {}) {
    this.activate()
    if (!this.current || !this.eligible(this.current)) return
    // Give an immediate prompt the binding just opened to read its metadata.
    if (afterOpen && !this.pool.retainsIdle) {
      this.#timer = setTimeout(this.#expire, 0)
      this.#timer.unref()
      return
    }
    if (this.pool.timeout !== null && this.pool.timeout > 0) {
      this.#timer = setTimeout(this.#expire, this.pool.timeout)
      this.#timer.unref()
    }
    return this.pool.park(this.#expire)
  }

  drop() {
    this.activate()
    if (this.draining) return this.draining
    const value = this.current
    if (!value) return Promise.resolve()
    this.current = undefined
    this.draining = Promise.resolve()
      .then(() => this.release(value))
      .finally(() => {
        this.draining = undefined
      })
    return this.draining
  }
}

export { Residence }
