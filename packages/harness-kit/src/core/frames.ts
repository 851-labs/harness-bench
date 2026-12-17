import { HarnessError } from "./index.js"

type Json = Record<string, unknown>
type RequestId = string | number

function object(value: unknown): Json {
  if (typeof value !== "object" || value === null || Array.isArray(value)) {
    throw new HarnessError("protocol", "Expected a JSON object")
  }
  return value as Json
}

const maxFrame = 16 * 1024 * 1024

/** Input must already be decoded with a streaming UTF-8 decoder. */
class Frames {
  #line = ""

  push(chunk: string, receive: (frame: Json) => void) {
    let start = 0
    for (;;) {
      const end = chunk.indexOf("\n", start)
      const length = (end === -1 ? chunk.length : end) - start
      if (this.#line.length + length > maxFrame)
        throw new HarnessError("protocol", "Oversized RPC frame")
      this.#line += chunk.slice(start, start + length)
      if (end === -1) return
      const line = this.#line
      this.#line = ""
      if (line.trim()) receive(object(JSON.parse(line)))
      start = end + 1
    }
  }
}

function encodeFrame(message: unknown) {
  return JSON.stringify(message) + "\n"
}

export { Frames, encodeFrame, object }
export type { Json, RequestId }
