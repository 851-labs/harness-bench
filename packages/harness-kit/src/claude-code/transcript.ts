import { constants } from "node:fs"
import { open } from "node:fs/promises"
import { basename, isAbsolute } from "node:path"

type Transcript = {
  session_id: string
  transcript_path: string
  agent_id?: string | undefined
}

const maxTail = 4 * 1024 * 1024

/** Fail closed when the local CLI hasn't flushed this prompt or the record is ambiguous. */
async function hasUserMessage(transcript: Transcript | undefined, sessionId: string, uuid: string) {
  if (!transcript || sessionId !== transcript.session_id || !sessionId || !uuid) return false
  const path = transcript.transcript_path
  if (!isAbsolute(path) || basename(path) !== sessionId + ".jsonl") return false
  try {
    const file = await open(path, constants.O_RDONLY | constants.O_NOFOLLOW | constants.O_NONBLOCK)
    try {
      const stat = await file.stat()
      if (!stat.isFile()) return false
      const size = Math.min(stat.size, maxTail)
      const buffer = Buffer.alloc(size)
      const { bytesRead } = await file.read(buffer, 0, size, stat.size - size)
      const lines = buffer.toString("utf8", 0, bytesRead).split("\n")
      // Ignore both an unfinished write and any partial record at the beginning of a large tail.
      for (let i = lines.length - 2; i >= (size === stat.size ? 0 : 1); i--) {
        const line = lines[i]
        if (!line?.includes(uuid)) continue
        try {
          const item = JSON.parse(line)
          if (
            item?.type === "user" &&
            item.uuid === uuid &&
            item.sessionId === sessionId &&
            !item.isSidechain &&
            item.message?.role === "user"
          )
            return true
        } catch {}
      }
    } finally {
      await file.close()
    }
  } catch {}
  return false
}

export { hasUserMessage }
export type { Transcript }
