import { Frames, encodeFrame, type Json } from "../core/frames.js"
import { HarnessError } from "../core/index.js"

type MessageId = number | string | null
type AcpMessage = { jsonrpc: "2.0" } & (
  | { method: string; params?: unknown; id?: MessageId }
  | { id: MessageId; result: unknown }
  | { id: MessageId; error: { code: number; message: string; data?: unknown } }
)

function message(frame: Json): AcpMessage {
  const { jsonrpc, id, method, error } = frame
  const validId = id === null || typeof id === "string" || typeof id === "number"
  if (jsonrpc === "2.0") {
    if (
      typeof method === "string" &&
      (id === undefined || validId) &&
      !("result" in frame) &&
      !("error" in frame)
    )
      return frame as AcpMessage
    if (validId && method === undefined) {
      if ("result" in frame && !("error" in frame)) return frame as AcpMessage
      if (
        error &&
        typeof error === "object" &&
        "code" in error &&
        typeof error.code === "number" &&
        "message" in error &&
        typeof error.message === "string" &&
        !("result" in frame)
      )
        return frame as AcpMessage
    }
  }
  throw new HarnessError("protocol", "Invalid ACP message")
}

/** Lossless ACP transport for a host that owns the client capabilities and method handlers. */
function acpStream(
  output: WritableStream<Uint8Array>,
  input: ReadableStream<Uint8Array>,
): {
  readable: ReadableStream<AcpMessage>
  writable: WritableStream<AcpMessage>
} {
  const frames = new Frames()
  const decoder = new TextDecoder()
  const encoder = new TextEncoder()
  const readable = input.pipeThrough(
    new TransformStream<Uint8Array, AcpMessage>({
      transform(chunk, controller) {
        frames.push(decoder.decode(chunk, { stream: true }), (frame) =>
          controller.enqueue(message(frame)),
        )
      },
      flush(controller) {
        frames.push(decoder.decode() + "\n", (frame) => controller.enqueue(message(frame)))
      },
    }),
  )
  const writable = new WritableStream<AcpMessage>({
    async write(frame) {
      const writer = output.getWriter()
      try {
        await writer.write(encoder.encode(encodeFrame(frame)))
      } finally {
        writer.releaseLock()
      }
    },
    close: () => output.close(),
    abort: (reason) => output.abort(reason),
  })
  return { readable, writable }
}

export { acpStream }
export type { AcpMessage }
