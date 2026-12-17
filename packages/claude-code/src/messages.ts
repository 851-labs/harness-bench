import type { SDKMessage } from "@anthropic-ai/claude-agent-sdk"
import { HarnessError } from "@lil-harness-kit/core"
import type { ActiveTurn } from "@lil-harness-kit/core/adapter"

// The SDK emits incremental events and a snapshot for the same content block.
class ClaudeMessages {
  #streamed = ""
  #interrupted = false

  receive(turn: ActiveTurn, message: SDKMessage) {
    switch (message.type) {
      case "stream_event": {
        if (message.parent_tool_use_id) return
        const { event } = message
        if (event.type === "message_start") this.#streamed = ""
        if (
          event.type === "content_block_delta" &&
          event.delta.type === "text_delta" &&
          event.delta.text
        ) {
          this.#streamed += event.delta.text
          turn.emit({ type: "text.delta", text: event.delta.text })
        }
        break
      }
      case "assistant":
        if (message.parent_tool_use_id) return
        for (const block of message.message.content) {
          if (block.type === "text" && block.text) {
            // A snapshot may cover several blocks, or finish a block whose
            // last few characters were absent from the incremental events.
            if (this.#streamed.startsWith(block.text)) {
              this.#streamed = this.#streamed.slice(block.text.length)
            } else {
              const text = block.text.startsWith(this.#streamed)
                ? block.text.slice(this.#streamed.length)
                : block.text
              this.#streamed = ""
              turn.emit({ type: "text.delta", text })
            }
          }
          if (block.type === "tool_use") {
            turn.emit({ type: "tool.started", id: block.id, name: block.name, input: block.input })
          }
        }
        break
      case "user": {
        const content = message.message.content
        if (typeof content === "string" || message.parent_tool_use_id) break
        for (const block of content) {
          if (block.type === "tool_result") {
            turn.emit({
              type: "tool.finished",
              id: block.tool_use_id,
              outcome: block.is_error ? "error" : "success",
              output: block.content,
            })
          } else if (block.type === "text" && block.text === "[Request interrupted by user]") {
            this.#interrupted = true
          }
        }
        break
      }
      case "result": {
        if (message.usage) {
          turn.emit({
            type: "usage",
            inputTokens: message.usage.input_tokens,
            outputTokens: message.usage.output_tokens,
          })
        }
        if (
          message.terminal_reason === "aborted_streaming" ||
          message.terminal_reason === "aborted_tools" ||
          (this.#interrupted && message.is_error)
        ) {
          turn.finish({ status: "cancelled" })
        } else if (message.subtype === "success" && !message.is_error) {
          if (!turn.text && message.result) turn.emit({ type: "text.delta", text: message.result })
          turn.finish({ status: "completed", text: turn.text })
        } else {
          const reason = message.subtype === "success" ? message.result : message.errors?.join("; ")
          turn.fail(new HarnessError("agent", reason || message.terminal_reason || message.subtype))
        }
        break
      }
    }
  }
}

export { ClaudeMessages }
