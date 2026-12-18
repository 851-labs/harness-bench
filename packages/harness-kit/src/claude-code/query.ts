import { spawn, type ChildProcessWithoutNullStreams } from "node:child_process"
import { hasUserMessage, type Transcript } from "./transcript.js"
import { deadline } from "../core/adapter.js"

interface ClaudeCodeQuery<Q> {
  readonly query: Q
  readonly pid: number | undefined
  /** Confirm this input was saved before sending a recovery message after a crash. */
  hasUserMessage(sessionId: string, uuid: string): Promise<boolean>
  /** Wait for the local process, escalating only if graceful shutdown fails. */
  close(): Promise<void>
}

type SpawnClaude = (input: {
  command: string
  args: string[]
  cwd?: string | undefined
  env: NodeJS.ProcessEnv
  signal?: AbortSignal | undefined
}) => ChildProcessWithoutNullStreams

type Controls = {
  abortController?: AbortController | undefined
  stderr?: ((data: string) => void) | undefined
}

/** The caller supplies its native SDK query and keeps all controls and message types. */
function openClaudeCodeQuery<Q extends { close(): void }>(
  options: Controls,
  open: (spawnClaudeCodeProcess: SpawnClaude, recordTranscript: (input: Transcript) => void) => Q,
): ClaudeCodeQuery<Q> {
  let transcript: Transcript | undefined
  let child: ChildProcessWithoutNullStreams | undefined
  let exited: Promise<void> | undefined
  let closing: Promise<void> | undefined
  const signal = options.abortController?.signal
  const onAbort = () => void close().catch(() => {})
  const unsubscribe = () => signal?.removeEventListener("abort", onAbort)
  const start: SpawnClaude = ({ command, args, cwd, env, signal: forwarded }) => {
    if (child || closing) throw new TypeError("Expected one Claude Code process per query")
    const process = spawn(command, args, {
      cwd,
      env,
      signal: forwarded,
      stdio: ["pipe", "pipe", "pipe"],
      windowsHide: true,
    })
    if (options.stderr) process.stderr.setEncoding("utf8").on("data", options.stderr)
    else process.stderr.resume()
    child = process
    exited = new Promise((resolve) =>
      process.once("close", () => {
        unsubscribe()
        resolve()
      }),
    )
    return process
  }
  let runtime: Q
  try {
    runtime = open(start, ({ session_id, transcript_path, agent_id }) => {
      if (!agent_id) transcript = { session_id, transcript_path }
    })
  } catch (error) {
    child?.once("error", () => {})
    child?.kill("SIGKILL")
    throw error
  }
  function close() {
    return (closing ??= Promise.resolve().then(shutdown))
  }
  async function shutdown() {
    unsubscribe()
    try {
      runtime.close()
    } finally {
      if (exited) {
        try {
          await deadline(exited, 3000, "Claude Code shutdown timed out")
        } catch {
          child?.kill("SIGKILL")
          await exited
        }
      }
    }
  }
  if (signal?.aborted) onAbort()
  else signal?.addEventListener("abort", onAbort, { once: true })
  return {
    query: runtime,
    hasUserMessage: (sessionId, uuid) => hasUserMessage(transcript, sessionId, uuid),
    get pid() {
      return child?.pid
    },
    close,
  }
}

export { openClaudeCodeQuery }
export type { ClaudeCodeQuery }
