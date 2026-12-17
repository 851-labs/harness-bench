import { SessionBase, abortable, type ActiveTurn } from "../core/adapter.js"
import { HarnessError, type SessionOptions } from "../core/index.js"
import { identifier, object, type Json, type RequestId, type Rpc } from "../core/rpc.js"
import { Models } from "./models.js"

const cancelled = { outcome: { outcome: "cancelled" } }

class AcpSession extends SessionBase<"acp"> {
  readonly #models: Models
  readonly #tools = new Map<string, "started" | "finished">()
  readonly #pending = new Map<string, Json>()
  readonly #changes = new Map<string, string>()
  #sent: ActiveTurn | undefined

  constructor(
    private readonly rpc: Rpc,
    readonly id: string,
    private readonly options: SessionOptions,
    state: Json,
    private readonly resumable: boolean,
    private readonly detach: () => Promise<void>,
  ) {
    super(options.onPermission)
    this.#models = new Models(rpc, id, () => {
      if (this.isClosed) throw new HarnessError("closed", "ACP session closed")
      if (this.active) throw new HarnessError("busy", "Cannot change model during a turn")
    })
    this.#models.update(state)
  }

  get ref() {
    return this.resumable ? { agent: "acp" as const, id: this.id } : null
  }

  get models() {
    return this.#models.catalog
  }

  closed(error: unknown) {
    this.disconnected(error)
  }

  protected async send(turn: ActiveTurn, text: string) {
    if (this.#models.selecting) await this.#models.selecting
    if (turn.signal.aborted) {
      turn.finish({ status: "cancelled" })
      return
    }
    this.#sent = turn
    let response: Json
    try {
      // A prompt stays pending while the user answers questions or tools run.
      // Cancellation has its own bounded acknowledgement in SessionBase.
      response = await this.rpc.call(
        "session/prompt",
        { sessionId: this.id, prompt: [{ type: "text", text }] },
        null,
      )
    } finally {
      this.#sent = undefined
      this.#tools.clear()
      this.#changes.clear()
      this.#pending.clear()
    }
    if (response.usage) {
      const { inputTokens, outputTokens } = object(response.usage)
      if (typeof inputTokens === "number" && typeof outputTokens === "number")
        turn.emit({ type: "usage", inputTokens, outputTokens })
    }
    if (response.stopReason === "cancelled") turn.finish({ status: "cancelled" })
    else if (response.stopReason === "end_turn")
      turn.finish({ status: "completed", text: turn.text })
    else if (["max_tokens", "max_turn_requests", "refusal"].includes(String(response.stopReason)))
      throw new HarnessError("agent", "ACP turn stopped: " + response.stopReason)
    else throw new HarnessError("protocol", "Unknown ACP stop reason")
  }

  protected async interrupt(turn: ActiveTurn) {
    if (this.#sent === turn) this.rpc.notify("session/cancel", { sessionId: this.id })
  }

  protected async dispose() {
    await this.#models.selecting?.catch(() => {})
    await this.detach()
  }

  update(change: Json) {
    if (change.sessionUpdate === "config_option_update") this.#models.update(change)
    const turn = this.active
    if (!turn || turn !== this.#sent) return
    switch (change.sessionUpdate) {
      case "agent_message_chunk":
      case "agent_thought_chunk": {
        const content = object(change.content)
        if (content.type !== "text") break
        if (typeof content.text !== "string") throw new HarnessError("protocol", "Invalid ACP text")
        turn.emit({
          type: change.sessionUpdate === "agent_message_chunk" ? "text.delta" : "reasoning.delta",
          text: content.text,
        })
        break
      }
      case "tool_call":
      case "tool_call_update":
        this.#tool(turn, change)
        break
    }
  }

  #tool(turn: ActiveTurn, change: Json) {
    const id = identifier(change.toolCallId)
    if (this.#tools.get(id) === "finished") return
    if (!this.#tools.has(id)) {
      // A pending announcement can precede the tool arguments. Preserve its
      // name and emit one start when the call becomes actionable.
      const pending = this.#pending.get(id)
      if (pending) change = { ...pending, ...change }
      if (
        change.status === "pending" &&
        (!change.rawInput ||
          (typeof change.rawInput === "object" && Object.keys(change.rawInput).length === 0))
      ) {
        this.#pending.set(id, change)
        return
      }
      this.#pending.delete(id)
      this.#tools.set(id, "started")
      turn.emit({
        type: "tool.started",
        id,
        name: identifier(change.name ?? change.title ?? change.kind ?? "tool"),
        input: change.rawInput,
      })
    }
    const output: unknown[] = []
    if (Array.isArray(change.content)) {
      for (const part of change.content) {
        if (part.type === "content") output.push(part.content)
        else if (part.type === "diff" && typeof part.newText === "string") {
          const path = identifier(part.path)
          const key = JSON.stringify([id, path])
          if (this.#changes.get(key) === part.newText) continue
          this.#changes.set(key, part.newText)
          turn.emit({
            type: "file.change",
            id,
            path,
            oldText: typeof part.oldText === "string" ? part.oldText : null,
            newText: part.newText,
          })
        }
      }
    }
    if (
      change.status === "completed" ||
      change.status === "failed" ||
      change.status === "cancelled"
    ) {
      this.#tools.set(id, "finished")
      turn.emit({
        type: "tool.finished",
        id,
        outcome:
          change.status === "completed"
            ? "success"
            : change.status === "failed"
              ? "error"
              : "cancelled",
        output: output.length ? output : change.rawOutput,
      })
    }
  }

  async permission(params: Json, id: RequestId) {
    const turn = this.active
    const options = params.options
    if (!turn || turn !== this.#sent || turn.signal.aborted || !Array.isArray(options))
      return cancelled
    const ids = new Set<string>()
    let once: string | undefined
    let reject: string | undefined
    for (const option of options) {
      const key = option?.optionId
      if (typeof key !== "string" || !key || ids.has(key)) return cancelled
      ids.add(key)
      if (option.kind === "allow_once") {
        if (once) return cancelled
        once = key
      }
      if (option.kind === "reject_once") reject = key
    }
    const tool = object(params.toolCall)
    const allow =
      once &&
      (await turn.allow({
        requestId: String(id),
        action:
          tool.kind === "execute"
            ? "command"
            : ["edit", "delete", "move"].includes(String(tool.kind))
              ? "file-change"
              : "tool",
        description: String(tool.title ?? tool.name ?? "ACP tool request"),
        details: params,
      }))
    const optionId = allow ? once : reject
    return turn.signal.aborted || !optionId
      ? cancelled
      : { outcome: { outcome: "selected", optionId } }
  }

  async question(params: Json, id: RequestId) {
    const turn = this.active
    if (!turn || turn !== this.#sent || turn.signal.aborted) return { action: "cancel" }
    if (!this.options.onQuestion || params.mode !== "form" || typeof params.message !== "string")
      return { action: "decline" }
    try {
      const schema = object(params.requestedSchema)
      const content = await abortable(
        this.options.onQuestion(
          {
            requestId: String(id),
            turnId: turn.id,
            message: params.message,
            schema,
          },
          turn.signal,
        ),
        turn.signal,
      )
      if (turn.signal.aborted) return { action: "cancel" }
      if (content) return { action: "accept", content }
    } catch {
      if (turn.signal.aborted) return { action: "cancel" }
    }
    return { action: "decline" }
  }
}

export { AcpSession, cancelled }
