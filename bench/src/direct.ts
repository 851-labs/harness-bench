// CLI control for the SDK comparison only. This adapter knows the fixed,
// tool-restricted replay fixture and is never exported from a package.
import assert from "node:assert/strict"
import { spawn } from "node:child_process"
import { randomUUID } from "node:crypto"
import { createInterface } from "node:readline"
import { HarnessError } from "@lil-harness-kit/core"
import { type ActiveTurn, SessionBase, createHarness } from "@lil-harness-kit/core/adapter"

class Direct extends SessionBase<"claude-code"> {
  readonly child
  readonly #exit
  readonly #lines
  #interrupted = false

  constructor(
    readonly id: string,
    executable: string,
    args: string[],
    cwd: string,
    resume: boolean,
  ) {
    super(undefined)
    this.child = spawn(
      executable,
      [
        ...args,
        "--bare",
        "--print",
        "--verbose",
        "--input-format",
        "stream-json",
        "--output-format",
        "stream-json",
        "--include-partial-messages",
        "--strict-mcp-config",
        "--tools",
        "",
        "--system-prompt",
        "Reply with benchmark text.",
        resume ? "--resume" : "--session-id",
        id,
      ],
      { cwd, stdio: ["pipe", "pipe", "inherit"] },
    )
    this.#exit = new Promise<number | null>((resolve) => {
      this.child.once("close", resolve)
    })
    this.child.on("error", (error) => this.disconnected(error))
    this.child.stdin.on("error", (error) => this.disconnected(error))
    this.#lines = createInterface({ input: this.child.stdout, crlfDelay: Infinity })[
      Symbol.asyncIterator
    ]()
  }

  get ref() {
    return { agent: "claude-code" as const, id: this.id }
  }

  async #next() {
    const line = await this.#lines.next()
    if (line.done) throw new HarnessError("transport", "Claude CLI exited")
    return JSON.parse(line.value)
  }

  #control(id: string, subtype: string) {
    this.child.stdin.write(
      JSON.stringify({ type: "control_request", request_id: id, request: { subtype } }) + "\n",
    )
  }

  async initialize() {
    this.#control("boot", "initialize")
    for (;;) {
      const msg = await this.#next()
      if (msg.type === "system") continue
      assert(
        msg.type === "control_response" &&
          msg.response.request_id === "boot" &&
          msg.response.subtype === "success",
      )
      return
    }
  }

  protected async send(turn: ActiveTurn, text: string) {
    this.child.stdin.write(
      JSON.stringify({
        type: "user",
        uuid: turn.id,
        session_id: this.id,
        parent_tool_use_id: null,
        message: { role: "user", content: text },
      }) + "\n",
    )
    let acknowledged = false
    let stopped = false
    for (;;) {
      const msg = await this.#next()
      if (msg.type === "system") continue
      if (msg.type === "control_response") {
        assert(
          turn.signal.aborted &&
            msg.response.request_id === turn.id &&
            msg.response.subtype === "success",
        )
        acknowledged = true
        continue
      }
      assert.equal(msg.session_id, this.id)
      assert(msg.type !== "control_request", "unexpected CLI request in replay")
      if (
        msg.type === "stream_event" &&
        msg.event.type === "content_block_delta" &&
        msg.event.delta.type === "text_delta"
      ) {
        turn.emit({ type: "text.delta", text: msg.event.delta.text })
      }
      if (msg.type === "assistant") {
        for (const item of msg.message.content)
          if (item.type === "tool_use")
            turn.emit({ type: "tool.started", id: item.id, name: item.name, input: item.input })
      }
      if (msg.type === "user") {
        for (const item of msg.message.content) {
          if (item.type === "tool_result")
            turn.emit({
              type: "tool.finished",
              id: item.tool_use_id,
              outcome: item.is_error ? "error" : "success",
              output: item.content,
            })
          if (item.text === "[Request interrupted by user]") stopped = true
        }
      }
      if (msg.type === "result") {
        if (acknowledged && stopped && msg.is_error && msg.subtype === "error_during_execution") {
          this.#interrupted = true
          turn.finish({ status: "cancelled" })
        } else {
          assert(msg.subtype === "success" && !msg.is_error && msg.stop_reason === "end_turn")
          assert.equal(msg.result, turn.text)
          turn.finish({ status: "completed", text: turn.text })
        }
        return
      }
    }
  }

  protected async interrupt(turn: ActiveTurn) {
    this.#control(turn.id, "interrupt")
  }

  protected async dispose() {
    this.child.stdin.end()
    const code = await this.#exit
    assert(code === 0 || (this.#interrupted && code === 1), "Claude CLI did not stop cleanly")
  }
}

function createDirect(executable: string, args: string[], onSpawn: (pid: number) => void) {
  return createHarness("claude-code", async ({ cwd }, existing) => {
    const session = new Direct(existing ?? randomUUID(), executable, args, cwd, !!existing)
    try {
      await session.initialize()
      assert(session.child.pid)
      onSpawn(session.child.pid)
      return session
    } catch (error) {
      await session.close()
      throw error
    }
  })
}

export { createDirect }
