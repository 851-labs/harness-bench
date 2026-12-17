import { randomUUID } from "node:crypto"
import { resolve } from "node:path"
import { Readable } from "node:stream"
import { setTimeout as delay } from "node:timers/promises"
import type { Options, Query, SDKUserMessage } from "@anthropic-ai/claude-agent-sdk"
import { openClaudeCodeQuery, type ClaudeCodeQuery } from "./query.js"
import { HarnessError, type Harness, type SessionOptions } from "../core/index.js"
import {
  type ActiveTurn,
  SessionBase,
  abortable,
  checkSignal,
  createHarness,
  deadline,
} from "../core/adapter.js"
import { ClaudeMessages } from "./messages.js"

interface ClaudeCodeOptions {
  executable?: string
  /** Replaces the child environment. Defaults to a snapshot of process.env. */
  env?: Record<string, string | undefined>
  model?: string
  systemPrompt?: string
  tools?: string[]
  bare?: boolean
  mcpServers?: Options["mcpServers"]
  allowedTools?: string[]
  strictMcpConfig?: boolean
  onSpawn?: (pid: number) => void
}

type Pending = { message: SDKUserMessage; turn: ActiveTurn; dispatched: () => void }

class ClaudeSession extends SessionBase<"claude-code"> {
  readonly #input = new Readable({ objectMode: true, read() {} })
  #dispatched?: Promise<void>
  #query?: Query
  #process?: ClaudeCodeQuery<Query>
  #messages?: ClaudeMessages
  #durable: boolean
  #lost = false
  #closing = false

  constructor(
    readonly id: string,
    private readonly resume: boolean,
    options: SessionOptions,
    private readonly detach: () => void,
  ) {
    super(options.onPermission)
    this.#durable = resume
  }

  get ref() {
    return this.#durable && !this.#lost ? { agent: "claude-code" as const, id: this.id } : null
  }

  async connect(config: ClaudeCodeOptions, cwd: string, signal: AbortSignal) {
    const opts: Options = {
      cwd,
      pathToClaudeCodeExecutable: config.executable ?? "claude",
      env: config.env ?? process.env,
      includePartialMessages: true,
      settingSources: [],
      ...(this.resume ? { resume: this.id } : { sessionId: this.id }),
      ...(config.model && { model: config.model }),
      ...(config.tools && { tools: config.tools }),
      ...(config.mcpServers && { mcpServers: config.mcpServers }),
      ...(config.allowedTools && { allowedTools: config.allowedTools }),
      ...(config.strictMcpConfig && { strictMcpConfig: true }),
      ...(config.systemPrompt !== undefined && { systemPrompt: config.systemPrompt }),
      ...(config.bare && { extraArgs: { bare: null } }),
      canUseTool: async (tool, input, request) => {
        const turn = this.active
        const allow =
          turn &&
          tool !== "AskUserQuestion" &&
          (await turn.allow(
            {
              requestId: request.requestId,
              action: "tool",
              description: request.description ?? request.displayName ?? tool,
              details: { tool, input: structuredClone(input), toolUseId: request.toolUseID },
            },
            request.signal,
          ))
        return allow && turn === this.active && !request.signal.aborted && !turn.signal.aborted
          ? { behavior: "allow", updatedInput: input }
          : { behavior: "deny", message: "Permission denied" }
      },
    }
    const { query } = await import("@anthropic-ai/claude-agent-sdk")
    checkSignal(signal)
    const processHandle = openClaudeCodeQuery(opts, (spawnClaudeCodeProcess) =>
      query({
        prompt: this.#requests(),
        options: { ...opts, spawnClaudeCodeProcess },
      }),
    )
    this.#process = processHandle
    const runtime = processHandle.query
    this.#query = runtime
    await deadline(
      abortable(runtime.initializationResult(), signal),
      30_000,
      "Claude Code initialization timed out",
    )
    checkSignal(signal)
    if (processHandle.pid) config.onSpawn?.(processHandle.pid)
    void this.#pump(runtime)
  }

  async #pump(runtime: Query) {
    try {
      for await (const message of runtime) {
        if (this.#closing) return
        if (message.session_id && message.session_id !== this.id) {
          throw new HarnessError("protocol", "Claude Code switched sessions")
        }
        if (
          message.type === "system" &&
          message.subtype === "session_writes_lost" &&
          message.lost.includes("transcript")
        ) {
          this.#lost = true
        }
        const turn = this.active
        if (!turn) continue
        if (
          "user_message_uuid" in message &&
          message.user_message_uuid &&
          message.user_message_uuid !== turn.id
        ) {
          if (!("user_message_uuids" in message && message.user_message_uuids?.includes(turn.id)))
            continue
        }
        if (message.type === "result" && message.subtype === "success" && !message.is_error)
          this.#durable = true
        this.#messages?.receive(turn, message)
      }
      if (!this.#closing)
        throw new HarnessError("transport", "Claude Code stream ended unexpectedly")
    } catch (error) {
      if (!this.#closing) {
        this.disconnected(error)
        runtime.close()
      }
    }
  }

  async *#requests(): AsyncGenerator<SDKUserMessage> {
    for await (const pending of this.#input as AsyncIterable<Pending>) {
      // Until the SDK pulls this entry, cancellation is entirely local.
      if (pending.turn.signal.aborted) pending.turn.finish({ status: "cancelled" })
      else yield pending.message
      pending.dispatched()
    }
  }

  protected async send(turn: ActiveTurn, text: string) {
    this.#messages = new ClaudeMessages()
    const message: SDKUserMessage = {
      type: "user",
      uuid: turn.id,
      session_id: this.id,
      parent_tool_use_id: null,
      message: { role: "user", content: text },
    }
    this.#dispatched = new Promise<void>((dispatched) => {
      this.#input.push({ message, turn, dispatched } satisfies Pending)
    })
  }

  protected async interrupt(turn: ActiveTurn) {
    // SDK control messages can overtake a still-buffered prompt. Wait for
    // the SDK to request its next input before sending an interrupt.
    await Promise.race([turn.result, this.#dispatched])
    while (turn === this.active) {
      const receipt = await this.#query?.interrupt()
      if (!receipt?.still_queued.includes(turn.id)) return
      await delay(25)
    }
  }

  protected async dispose() {
    this.#closing = true
    this.#input.push(null)
    try {
      await this.#process?.close()
    } finally {
      this.detach()
    }
  }
}

function createClaudeCode(options: ClaudeCodeOptions = {}): Harness<"claude-code"> {
  const config = { ...options, env: { ...(options.env ?? process.env) } }
  const live = new Set<string>()
  return createHarness("claude-code", async (open, existing) => {
    const id = existing ?? randomUUID()
    const cwd = resolve(open.cwd)
    if (live.has(id)) throw new HarnessError("busy", "Claude Code session is already open")
    live.add(id)
    const session = new ClaudeSession(id, !!existing, open, () => live.delete(id))
    try {
      if (existing && !/^[0-9a-f]{8}-(?:[0-9a-f]{4}-){3}[0-9a-f]{12}$/i.test(id)) {
        throw new HarnessError("resume_failed", "Invalid Claude Code session ID")
      }
      checkSignal(open.signal)
      await session.connect(config, cwd, open.signal)
      return session
    } catch (error) {
      await session.close()
      // Let the CLI read its own transcript store, including a custom HOME.
      // A rejected --resume arrives as an error result during initialization.
      if (
        existing &&
        error instanceof Error &&
        "errorClass" in error &&
        error.errorClass === "error_result"
      ) {
        throw new HarnessError("resume_failed", error.message, { cause: error })
      }
      throw error
    }
  })
}

export { createClaudeCode, openClaudeCodeQuery }
export type { ClaudeCodeOptions, ClaudeCodeQuery }
