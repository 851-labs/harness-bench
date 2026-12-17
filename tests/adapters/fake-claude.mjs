#!/usr/bin/env node
import { createInterface } from "node:readline"
import { randomUUID } from "node:crypto"
import assert from "node:assert/strict"

const args = process.argv.slice(2)
const index = args.findIndex((arg) => /^--(resume|session-id)(=|$)/.test(arg))
assert.notEqual(index, -1)
const [flag, session_id = args[index + 1]] = args[index].split("=")
assert(session_id && !session_id.startsWith("--"))
const write = (obj) => process.stdout.write(JSON.stringify(obj) + "\n")
const frame = (obj) => write({ session_id, uuid: randomUUID(), ...obj })
const result = (text, extra = {}) =>
  frame({
    type: "result",
    subtype: "success",
    is_error: false,
    result: text,
    usage: { input_tokens: 2, output_tokens: 3 },
    user_message_uuid: active,
    ...extra,
  })
const stream = (event) => frame({ type: "stream_event", parent_tool_use_id: null, event })
const text = (text) => ({ type: "text", text })
const assistant = (...content) =>
  frame({ type: "assistant", parent_tool_use_id: null, message: { role: "assistant", content } })
let active
let queued = false
for await (const line of createInterface({ input: process.stdin })) {
  const msg = JSON.parse(line)
  if (msg.type === "control_request") {
    const ok = (response) =>
      write({
        type: "control_response",
        response: { subtype: "success", request_id: msg.request_id, response },
      })
    if (msg.request.subtype === "initialize") {
      if (flag === "--resume" && process.env.NO_TRANSCRIPT) {
        result("No conversation found with session ID: " + session_id, { is_error: true })
        process.exitCode = 1
        process.stdin.destroy()
        break
      }
      if (!process.env.STALL)
        ok({
          commands: [],
          agents: [],
          models: [],
          account: {},
          output_style: "default",
          available_output_styles: ["default"],
        })
    } else if (msg.request.subtype === "interrupt") {
      if (queued) {
        queued = false
        ok({ still_queued: [active] })
      } else {
        ok({ still_queued: [] })
        result("", {
          is_error: true,
          subtype: "error_during_execution",
          terminal_reason: "aborted_streaming",
        })
      }
    } else ok({})
    continue
  }
  if (msg.type === "control_response") {
    if (msg.response.request_id === active) result(msg.response.response.behavior)
    continue
  }
  assert.equal(msg.type, "user")
  assert.equal(msg.session_id, session_id)
  active = msg.uuid
  switch (msg.message.content) {
    case "suffix":
      stream({ type: "content_block_delta", index: 0, delta: { type: "text_delta", text: "part" } })
      assistant(text("partial"), text(" snapshot"))
      result("partial snapshot")
      break
    case "events":
      frame({
        type: "assistant",
        parent_tool_use_id: "child",
        message: { role: "assistant", content: [text("child")] },
      })
      result("stale", { user_message_uuid: randomUUID() })
      stream({ type: "content_block_start", index: 0, content_block: text("") })
      stream({
        type: "content_block_delta",
        index: 0,
        delta: { type: "text_delta", text: "first" },
      })
      assistant(text("first"))
      assistant({ type: "tool_use", id: "tool", name: "read", input: { path: "a" } })
      frame({
        type: "user",
        parent_tool_use_id: null,
        message: {
          role: "user",
          content: [{ type: "tool_result", tool_use_id: "tool", content: "data" }],
        },
      })
      assistant(text("second"))
      result("second")
      break
    case "ask":
    case "question":
      write({
        type: "control_request",
        request_id: active,
        request: {
          subtype: "can_use_tool",
          tool_name: msg.message.content === "ask" ? "Bash" : "AskUserQuestion",
          input: { command: "ls" },
          tool_use_id: "tool",
          description: "list files",
        },
      })
      break
    case "wait":
      queued = true
      stream({
        type: "content_block_delta",
        index: 0,
        delta: { type: "text_delta", text: "waiting" },
      })
      break
    case "error":
      result("", { is_error: true, subtype: "error_during_execution", errors: ["bad turn"] })
      break
    case "switch":
      result("wrong", { session_id: randomUUID() })
      break
    case "crash":
      process.exit(1)
      break
    case "lost":
      frame({ type: "system", subtype: "session_writes_lost", lost: ["transcript"] })
      result("lost")
      break
    case "resume":
      result(flag)
      break
    default:
      result(msg.message.content)
  }
}
