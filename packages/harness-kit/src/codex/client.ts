import { HarnessError } from "../core/index.js"
import { Peer } from "../core/peer.js"
import type { Json } from "../core/frames.js"

interface CodexTransport {
  send(frame: Json): void
  onMessage(listener: (frame: Json) => void): void
  onFailure(listener: (error: Error) => void): void
  onNotificationError?(method: string, error: unknown): void
  close(): void
}

interface CodexClient {
  request<T = unknown>(method: string, params?: unknown): Promise<T>
  notify(method: string, params?: unknown): void
  onRequest(
    handler: (method: string, params: unknown, signal: AbortSignal) => Promise<unknown>,
  ): void
  onNotification(handler: (method: string, params: unknown) => void): void
  onClose(handler: (error: Error) => void): void
  close(): void
  closeAndWait?(): Promise<void>
  /** Returns undefined if another lease still needs the process. */
  killAndWait?(): Promise<void> | undefined
  authRejected?(): boolean
}

/** Attach to a framed app-server transport, leaving initialization and session policy to the host. */
function createCodexClient(transport: CodexTransport): CodexClient {
  let request: Parameters<CodexClient["onRequest"]>[0] | undefined
  let notify: Parameters<CodexClient["onNotification"]>[0] | undefined
  let failure: Error | undefined
  const listeners = new Set<Parameters<CodexClient["onClose"]>[0]>()
  let closed = false
  function close() {
    if (closed) return
    closed = true
    peer.close(new HarnessError("closed", "codex client closed"))
    listeners.clear()
    transport.close()
  }
  const peer = new Peer((frame) => transport.send(frame), {
    notify(method, params) {
      try {
        notify?.(method, params)
      } catch (error) {
        if (!transport.onNotificationError) throw error
        transport.onNotificationError(method, error)
      }
    },
    request(method, params, _id, signal) {
      return request?.(method, params, signal)
    },
    disconnected(error) {
      failure = error
      const callbacks = [...listeners]
      close()
      for (const callback of callbacks) callback(error)
    },
  })
  transport.onMessage(peer.receive)
  transport.onFailure(peer.fail)
  return {
    request: (method, params) =>
      closed
        ? Promise.reject(
            new HarnessError("closed", "codex app-server connection is closed", { cause: failure }),
          )
        : peer.request(method, params),
    notify(method, params) {
      if (!closed) peer.notify(method, params)
    },
    onNotification(handler) {
      notify = handler
    },
    onRequest(handler) {
      request = handler
    },
    onClose(handler) {
      if (failure) handler(failure)
      else if (!closed) listeners.add(handler)
    },
    close,
  }
}

export { createCodexClient }
export type { CodexClient, CodexTransport }
