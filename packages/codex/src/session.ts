import { HarnessError, type SessionOptions } from "@lil-harness-kit/core"
import { type ActiveTurn, SessionBase, deadline, failure } from "@lil-harness-kit/core/adapter"
import { type Json, type RequestId, type Rpc, object, identifier } from "./rpc.js"

function input(text: string) {
  return [{ type: "text", text }]
}

function tool(turn: ActiveTurn, item: Json, started: boolean) {
  const kind = item.type
  if (
    kind !== "commandExecution" &&
    kind !== "fileChange" &&
    kind !== "mcpToolCall" &&
    kind !== "dynamicToolCall"
  )
    return
  const id = identifier(item.id)
  if (started) {
    const name = kind === "mcpToolCall" || kind === "dynamicToolCall" ? identifier(item.tool) : kind
    turn.emit({
      type: "tool.started",
      id,
      name,
      input: item.arguments ?? item.command ?? item.changes,
    })
  } else {
    const outcome =
      item.status === "declined"
        ? "cancelled"
        : item.status === "completed" && item.success !== false && !item.error
          ? "success"
          : "error"
    turn.emit({
      type: "tool.finished",
      id,
      outcome,
      output:
        item.error ?? item.result ?? item.aggregatedOutput ?? item.contentItems ?? item.changes,
    })
  }
}

class CodexSession extends SessionBase<"codex"> {
  #durable: boolean
  readonly #streamed = new Map<string, string>()
  readonly #pending = new Map<RequestId, AbortController>()
  #started: Promise<string> | undefined
  #closed = false
  #confirm?: () => void

  constructor(
    private readonly rpc: Rpc,
    readonly id: string,
    options: SessionOptions,
    private readonly detach: () => void,
    private readonly lifecycle: {
      resumed: boolean
      waitForClose: boolean
      shuttingDown: () => boolean
    },
  ) {
    super(options.onPermission)
    this.#durable = lifecycle.resumed
  }

  get ref() {
    return this.#durable ? { agent: "codex" as const, id: this.id } : null
  }

  protected async send(_turn: ActiveTurn, text: string) {
    this.#streamed.clear()
    this.#started = this.rpc
      .call("turn/start", {
        threadId: this.id,
        input: input(text),
      })
      .then((response) => identifier(object(response.turn).id))
    await this.#started
  }

  // Codex may send notifications before the turn/start response. Bind them
  // to both the local turn and its eventual native ID before delivering.
  async #match(turnId: unknown): Promise<ActiveTurn | undefined> {
    const turn = this.active
    if (!turn || !this.#started) return
    const id = await this.#started
    if (this.active === turn && id === turnId) return turn
  }

  protected async interrupt(turn: ActiveTurn) {
    const turnId = await this.#started
    if (turn === this.active) await this.rpc.call("turn/interrupt", { threadId: this.id, turnId })
  }

  protected override async steer(turn: ActiveTurn, text: string): Promise<"accepted" | "too-late"> {
    const expectedTurnId = await this.#started
    if (turn !== this.active || turn.signal.aborted) return "too-late"
    try {
      const response = await this.rpc.call("turn/steer", {
        threadId: this.id,
        expectedTurnId,
        input: input(text),
      })
      if (response.turnId !== expectedTurnId)
        throw new HarnessError("protocol", "Codex steered a different turn")
      return "accepted"
    } catch (cause) {
      if (this.active !== turn && failure(cause).code === "agent") return "too-late"
      throw cause
    }
  }

  async allow(
    params: Json,
    requestId: RequestId,
    action: "command" | "file-change",
  ): Promise<boolean> {
    if (this.#pending.has(requestId)) return false
    const request = new AbortController()
    this.#pending.set(requestId, request)
    try {
      const turn = await this.#match(params.turnId)
      if (!turn || request.signal.aborted) return false
      const description = String(params.command ?? params.reason ?? params.grantRoot ?? action)
      return await turn.allow(
        { requestId: String(requestId), action, description, details: structuredClone(params) },
        request.signal,
      )
    } finally {
      this.#pending.delete(requestId)
    }
  }

  notify(method: string, params: Json) {
    if (method === "thread/closed") this.closed(new HarnessError("closed", "Codex thread closed"))
    else if (method === "serverRequest/resolved")
      this.#pending.get(params.requestId as RequestId)?.abort()
    else if (this.active) {
      void this.#update(method, params).catch((cause: unknown) => this.disconnected(cause))
    }
  }

  async #update(method: string, params: Json) {
    const completed = method === "turn/completed" ? object(params.turn) : undefined
    const turn = await this.#match(completed ? identifier(completed.id) : params.turnId)
    if (!turn || turn !== this.active) return
    switch (method) {
      case "item/agentMessage/delta":
        if (typeof params.delta !== "string")
          throw new HarnessError("protocol", "Invalid Codex text delta")
        if (params.delta) {
          const id = identifier(params.itemId)
          this.#streamed.set(id, (this.#streamed.get(id) ?? "") + params.delta)
          turn.emit({ type: "text.delta", text: params.delta })
        }
        break
      case "item/started":
      case "item/completed": {
        const item = object(params.item)
        if (
          method === "item/completed" &&
          item.type === "agentMessage" &&
          typeof item.text === "string" &&
          item.text
        ) {
          const id = identifier(item.id)
          const received = this.#streamed.get(id) ?? ""
          if (item.text.startsWith(received) && item.text.length > received.length) {
            turn.emit({ type: "text.delta", text: item.text.slice(received.length) })
          }
          this.#streamed.delete(id)
        }
        tool(turn, item, method === "item/started")
        break
      }
      case "thread/tokenUsage/updated": {
        if (params.tokenUsage == null) break
        const usage = object(object(params.tokenUsage).last)
        if (typeof usage.inputTokens === "number" && typeof usage.outputTokens === "number") {
          turn.emit({
            type: "usage",
            inputTokens: usage.inputTokens,
            outputTokens: usage.outputTokens,
          })
        }
        break
      }
      case "turn/completed":
        if (completed?.status === "completed") {
          this.#durable = true
          turn.finish({ status: "completed", text: turn.text })
        } else if (completed?.status === "interrupted") turn.finish({ status: "cancelled" })
        else if (completed?.status === "failed") {
          const message = object(completed.error ?? {}).message
          turn.fail(new HarnessError("agent", String(message ?? "Codex turn failed")))
        } else throw new HarnessError("protocol", "Invalid Codex terminal status")
        break
    }
  }

  closed(error: HarnessError) {
    this.#closed = true
    this.#confirm?.()
    this.disconnected(error)
    this.detach()
  }

  protected async dispose() {
    if (this.#closed || this.rpc.closed || this.lifecycle.shuttingDown()) {
      this.detach()
      return
    }
    const closed = new Promise<void>((resolve) => {
      this.#confirm = resolve
    })
    try {
      const response = await this.rpc.call("thread/unsubscribe", { threadId: this.id })
      if (response.status === "unsubscribed") {
        if (this.lifecycle.waitForClose)
          await deadline(closed, 10_000, "Codex did not confirm thread unload")
      } else if (response.status !== "notLoaded" && response.status !== "notSubscribed") {
        throw new HarnessError("protocol", "Invalid Codex unsubscribe response")
      }
    } finally {
      this.detach()
    }
  }
}

export { CodexSession }
