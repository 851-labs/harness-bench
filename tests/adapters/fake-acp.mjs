import { createInterface } from "node:readline"
import { appendFileSync, existsSync, readFileSync, writeFileSync } from "node:fs"
import { setTimeout as delay } from "node:timers/promises"
import { randomUUID } from "node:crypto"
import assert from "node:assert/strict"

const behavior = process.argv[2]
const write = (frame) => process.stdout.write(JSON.stringify({ jsonrpc: "2.0", ...frame }) + "\n")
const prompts = new Map()
const decisions = new Map()
const sessions = new Set()
function state(currentValue = "small") {
  if (behavior === "legacy")
    return {
      models: {
        currentModelId: currentValue,
        availableModels: [{ modelId: "large", name: "Large" }],
      },
    }
  return {
    configOptions: [
      {
        type: "select",
        id: "engine",
        category: "model",
        currentValue,
        options: [
          {
            group: "local",
            name: "Local",
            options: [
              { value: "small", name: "Small" },
              { value: "large", name: "Large" },
            ],
          },
        ],
      },
    ],
  }
}

function update(sessionId, sessionUpdate, data) {
  write({ method: "session/update", params: { sessionId, update: { sessionUpdate, ...data } } })
}

function say(sessionId, text) {
  update(sessionId, "agent_message_chunk", { content: { type: "text", text } })
}

function finish(sessionId, text, stopReason = "end_turn") {
  const id = prompts.get(sessionId)
  if (id == null) return
  prompts.delete(sessionId)
  if (text) say(sessionId, text)
  write({ id, result: { stopReason, usage: { inputTokens: 7, outputTokens: 3 } } })
}

function handle({ jsonrpc, id, method, params, result, error }) {
  assert.equal(jsonrpc, "2.0")
  if (process.env.RECORD)
    appendFileSync(process.env.RECORD, JSON.stringify({ id, method, params, result, error }) + "\n")
  if (!method) {
    const sessionId = decisions.get(id)
    assert(sessionId)
    decisions.delete(id)
    finish(sessionId, JSON.stringify(result ?? error))
    return
  }
  const reply = (result) => write({ id, result })
  const fail = (message) => write({ id, error: { code: -32001, message } })
  const { sessionId } = params
  switch (method) {
    case "initialize":
      assert.equal(params.protocolVersion, 1)
      assert.deepEqual(params.clientCapabilities, { elicitation: { form: {} } })
      reply({
        protocolVersion: behavior === "bad-version" ? 2 : 1,
        agentInfo: { name: "test", version: "1" },
        authMethods: [{ id: "key", name: "Key" }],
        agentCapabilities: {
          loadSession: behavior !== "ephemeral",
          mcpCapabilities: { http: true },
          sessionCapabilities:
            behavior === "ephemeral"
              ? {}
              : behavior === "invalid-capabilities"
                ? { close: [], resume: "unsupported" }
                : { close: {}, ...(behavior !== "legacy" && { resume: {} }) },
        },
      })
      return
    case "authenticate":
      assert.equal(params.methodId, "key")
      reply(null)
      return
    case "session/resume":
    case "session/load":
      if (sessionId === "missing") return fail("missing")
      if (sessionId === "wrong") return reply({ sessionId: "different" })
      if (method === "session/load") say(sessionId, "past transcript")
      sessions.add(sessionId)
      reply(state())
      return
    case "session/new": {
      const next = randomUUID()
      sessions.add(next)
      const send = () => reply({ sessionId: next, ...state() })
      if (behavior === "slow") setTimeout(send, 100)
      else send()
      return
    }
    case "session/close":
      sessions.delete(sessionId)
      reply({})
      return
    case "session/set_model":
      assert.equal(behavior, "legacy")
      reply({})
      return
    case "session/set_config_option":
      assert.equal(params.configId, "engine")
      reply(state(params.value))
      return
    case "session/cancel":
      assert.equal(id, undefined)
      finish(sessionId, null, "cancelled")
      return
    case "session/prompt":
      break
    default:
      return fail("unknown method")
  }
  assert(sessions.has(sessionId))
  assert(!prompts.has(sessionId))
  prompts.set(sessionId, id)
  const input = params.prompt[0].text
  const ask = (method, data) => {
    const id = randomUUID()
    decisions.set(id, sessionId)
    write({ id, method, params: { sessionId, ...data } })
  }
  switch (input) {
    case "wait":
      return say(sessionId, "waiting")
    case "crash":
      return process.exit(42)
    case "malformed":
      return process.stdout.write('{"id":1}\n')
    case "error":
      prompts.delete(sessionId)
      return fail("rejected")
    case "limited":
      return finish(sessionId, "partial", "max_tokens")
    case "slow":
      return setTimeout(() => finish(sessionId, "slow"), 60)
    case "edit": {
      const tool = { toolCallId: "t1", title: "Apply patch", name: "edit", kind: "edit" }
      update(sessionId, "agent_thought_chunk", { content: { type: "text", text: "thinking" } })
      update(sessionId, "tool_call", { ...tool, status: "pending", rawInput: {} })
      const diff = { type: "diff", path: "file.txt", oldText: null, newText: "hello" }
      update(sessionId, "tool_call_update", {
        toolCallId: "t1",
        status: "in_progress",
        rawInput: { path: "file.txt" },
        content: [diff],
      })
      update(sessionId, "tool_call_update", {
        ...tool,
        status: "completed",
        rawOutput: { metadata: {} },
        content: [diff, { type: "content", content: { type: "text", text: "ok" } }],
      })
      update(sessionId, "config_option_update", state("large"))
      say(sessionId, "ok")
      return finish(sessionId, "!")
    }
    case "approve":
    case "ambiguous":
    case "two-grants":
    case "permanent":
      return ask("session/request_permission", {
        toolCall: { toolCallId: "t", kind: "execute", title: "Run build" },
        options: [
          { kind: "allow_always", optionId: "always" },
          { kind: "reject_once", optionId: "no" },
          ...(input === "approve" ? [{ kind: "allow_once", optionId: "once" }] : []),
          ...(input === "ambiguous" ? [{ kind: "allow_once", optionId: "always" }] : []),
          ...(input === "two-grants"
            ? [
                { kind: "allow_once", optionId: "first" },
                { kind: "allow_once", optionId: "second" },
              ]
            : []),
        ],
      })
    case "question":
      return ask("elicitation/create", {
        mode: "form",
        message: "Branch?",
        requestedSchema: { type: "object", properties: { branch: { type: "string" } } },
      })
    case "url":
      return ask("elicitation/create", { mode: "url", url: "https://example.com" })
    case "unsupported":
      return ask("terminal/create", {})
    default:
      return finish(sessionId, input)
  }
}
// Model a CLI whose first process must finish migrating a shared home.
if (behavior === "migrate") {
  const path = process.env.SCHEMA
  if (existsSync(path)) assert.equal(readFileSync(path, "utf8"), "ready")
  else {
    writeFileSync(path, "creating", { flag: "wx" })
    await delay(80)
    writeFileSync(path, "ready")
  }
}
for await (const line of createInterface({ input: process.stdin })) handle(JSON.parse(line))
