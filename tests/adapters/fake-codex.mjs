#!/usr/bin/env node
import assert from "node:assert/strict"
import { createInterface } from "node:readline"

// Deterministic app-server peer. A default prompt is echoed, which also lets
// Rust's integration test verify rejection of a well-formed but wrong answer.
if (process.argv.includes("--version")) {
  console.log("codex-cli 0.178.0")
  process.exit(0)
}
assert.equal(process.argv[2], "app-server")
const write = (obj) => process.stdout.write(JSON.stringify(obj) + "\n")
const active = new Map()
const approvals = new Map()
let serial = 0
function notify(method, params) {
  write({ method, params })
}
function complete(key, status = "completed") {
  active.delete(key.threadId)
  notify("turn/completed", {
    threadId: key.threadId,
    turn: { id: key.turnId, status, error: status === "failed" ? { message: "denied" } : null },
  })
}
function reply(key, text) {
  notify("item/agentMessage/delta", { ...key, itemId: "piece", delta: text })
  notify("item/completed", { ...key, item: { type: "agentMessage", id: "piece", text } })
  complete(key)
}
for await (const line of createInterface({ input: process.stdin })) {
  const { id, method, params, result } = JSON.parse(line)
  const ok = (result = {}) => write({ id, result })
  const fail = () => write({ id, error: { code: -1, message: "unknown thread" } })
  if (!method) {
    const key = approvals.get(id)
    approvals.delete(id)
    if (active.get(key.threadId)?.turnId === key.turnId) reply(key, JSON.stringify(result))
    continue
  }
  if (method === "initialize") {
    assert.equal(params.capabilities.experimentalApi, true)
    if (process.env.STALL !== "boot") ok()
  } else if (method === "thread/start" || method === "thread/resume") {
    if (params.threadId === "missing") {
      fail()
      continue
    }
    if (params.threadId === "stalled") continue
    const tid =
      params.threadId === "other" ? "different" : (params.threadId ?? "thread-" + ++serial)
    ok({ thread: { id: tid }, modelProvider: params.modelProvider })
  } else if (method === "thread/unsubscribe") {
    ok({ status: "unsubscribed" })
    notify("thread/closed", params)
  } else if (method === "turn/start") {
    const text = params.input[0].text
    const key = { threadId: params.threadId, turnId: "native-" + ++serial }
    assert(!active.has(key.threadId))
    active.set(key.threadId, key)
    const started = () => ok({ turn: { id: key.turnId } })
    if (text === "early") {
      notify("item/agentMessage/delta", { ...key, itemId: "piece", turnId: "old", delta: "wrong" })
      notify("turn/completed", { threadId: key.threadId, turn: { id: "old", status: "completed" } })
      reply(key, "🚀")
      started()
      continue
    }
    started()
    if (text === "wait") {
      notify("item/agentMessage/delta", { ...key, itemId: "piece", delta: "waiting" })
    } else if (text === "suffix") {
      notify("item/agentMessage/delta", { ...key, itemId: "piece", delta: "part" })
      notify("item/completed", {
        ...key,
        item: { id: "piece", type: "agentMessage", text: "partial" },
      })
      complete(key)
    } else if (text === "bad-terminal") {
      notify("turn/completed", { threadId: key.threadId, turn: { status: "completed" } })
    } else if (text === "malformed") process.stdout.write("{bad}\n")
    else if (text === "crash") process.exit(2)
    else if (text === "error") complete(key, "failed")
    else if (text === "snapshot") {
      const item = { id: "call", type: "mcpToolCall", tool: "test", arguments: { arg: 1 } }
      notify("item/started", { ...key, item })
      notify("item/completed", {
        ...key,
        item: { ...item, status: "completed", result: { value: 2 } },
      })
      notify("thread/tokenUsage/updated", {
        ...key,
        tokenUsage: { last: { inputTokens: 3, outputTokens: 5 } },
      })
      notify("item/completed", {
        ...key,
        item: { type: "agentMessage", id: "m", text: "snapshot" },
      })
      complete(key)
    } else if (text.startsWith("ask")) {
      const requestId = "approval-" + ++serial
      approvals.set(requestId, key)
      const kind =
        text === "ask-file"
          ? "fileChange"
          : text === "ask-broad"
            ? "permissions"
            : "commandExecution"
      const availableDecisions =
        text === "ask-session" ? ["acceptForSession", "decline"] : ["accept", "decline"]
      write({
        id: requestId,
        method: "item/" + kind + "/requestApproval",
        params: {
          ...key,
          command: "ls",
          availableDecisions,
          permissions: { network: { enabled: true } },
        },
      })
      if (text === "ask-resolved") notify("serverRequest/resolved", { ...key, requestId })
    } else reply(key, text)
  } else if (method === "turn/interrupt") {
    const key = active.get(params.threadId)
    assert.equal(key.turnId, params.turnId)
    ok()
    complete(key, "interrupted")
  } else if (method === "turn/steer") {
    const key = active.get(params.threadId)
    assert.equal(key.turnId, params.expectedTurnId)
    ok({ turnId: key.turnId })
    reply(key, params.input[0].text)
  } else assert.equal(method, "initialized")
}
