import { abortable, checkSignal } from "../core/adapter.js"
import { HarnessError } from "../core/index.js"

type Key = string | symbol
type Entry<W> = { value: W; users: number; closing?: Promise<void> }
type Claim<W> = { worker: W; release(onShared?: () => Promise<void>): Promise<void> }

// A claim counts even during startup. The last release drains the slot before
// another process with the same identity can start.
class WorkerSlots<W> {
  readonly #entries = new Map<Key, Entry<W>>()
  constructor(private readonly stop: (value: W) => Promise<void> | void) {}

  get(key: Key) {
    return this.#entries.get(key)
  }

  async acquire(choose: () => Key, start: () => W, signal?: AbortSignal): Promise<Claim<W>> {
    if (signal) checkSignal(signal)
    const key = choose()
    let entry = this.#entries.get(key)
    if (entry?.closing) {
      if (signal) await abortable(entry.closing, signal)
      else await entry.closing
      return this.acquire(choose, start, signal)
    }
    if (!entry) {
      entry = { value: start(), users: 0 }
      this.#entries.set(key, entry)
    }
    entry.users++
    const owner = entry
    let closing: Promise<void> | undefined
    const release = async (onShared?: () => Promise<void>) => {
      if (--owner.users === 0) {
        owner.closing = Promise.resolve()
          .then(() => this.stop(owner.value))
          .finally(() => {
            if (this.#entries.get(key) === owner) this.#entries.delete(key)
          })
        await owner.closing
      } else await onShared?.()
    }
    return { worker: entry.value, release: (onShared) => (closing ??= release(onShared)) }
  }

  invalidate(key: Key, value: W) {
    if (this.#entries.get(key)?.value === value) this.#entries.delete(key)
  }
}

interface WorkerLease<W> {
  readonly worker: W
  release(): Promise<void>
}
interface WorkerPool<W> {
  acquire(scope: string, start: () => Promise<W>): Promise<WorkerLease<W>>
}

/** Share a protocol server only while its sessions hold leases. The session
 * manager already accounts for idle time. There is no second idle timer. */
function createWorkerPool<W>(
  stop: (worker: W) => Promise<void>,
  exited?: (worker: W) => boolean,
): WorkerPool<W> {
  const slots = new WorkerSlots<Promise<W>>((pending) => pending.then(stop, () => {}))
  async function acquire(scope: string, start: () => Promise<W>): Promise<WorkerLease<W>> {
    if (!scope?.trim()) throw new TypeError("A non-empty worker scope is required")
    let created = false
    const lease = await slots.acquire(
      () => scope,
      () => {
        created = true
        return Promise.resolve().then(start)
      },
    )
    try {
      const worker = await lease.worker
      if (exited?.(worker)) {
        slots.invalidate(scope, lease.worker)
        if (created) throw new HarnessError("transport", "Worker exited during startup")
        await lease.release()
        return acquire(scope, start)
      }
      return { worker, release: () => lease.release() }
    } catch (error) {
      slots.invalidate(scope, lease.worker)
      await lease.release().catch(() => {})
      throw error
    }
  }
  return { acquire }
}

export { createWorkerPool, WorkerSlots }
export type { WorkerPool, WorkerLease }
