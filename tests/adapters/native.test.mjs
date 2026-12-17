import assert from "node:assert/strict"
import { randomUUID } from "node:crypto"
import { getEventListeners } from "node:events"
import test from "node:test"
import { fileURLToPath } from "node:url"
import { query } from "@anthropic-ai/claude-agent-sdk"
import { acpStream, initializeAcp } from "@lil-tech/harness-kit/acp"
import { openClaudeCodeQuery } from "@lil-tech/harness-kit/claude-code"
import { createCodexClient } from "@lil-tech/harness-kit/codex"

function framed(t) {
  const wire = {
    sent: [],
    errors: [],
    closed: 0,
    send(frame) {
      this.sent.push(frame)
    },
    onMessage(cb) {
      this.receive = cb
    },
    onFailure(cb) {
      this.fail = cb
    },
    onNotificationError(method, error) {
      this.errors.push({ method, error })
    },
    close() {
      this.closed++
    },
  }
  const client = createCodexClient(wire)
  t.after(() => client.close())
  return { wire, client }
}

test("native Codex keeps decisions and outgoing calls independent, even with matching IDs", async (t) => {
  const { wire, client } = framed(t)
  const first = client.request("thread/start")
  const second = client.request("thread/list", { cursor: "next" })
  const [a, b] = wire.sent
  const decision = Promise.withResolvers()
  client.onRequest(async (_, params) =>
    params.input === "ask" ? decision.promise : { decision: "decline" },
  )
  for (const [id, input] of [
    [a.id, "ask"],
    [String(a.id), "no"],
  ]) {
    wire.receive({ id, method: "approval", params: { input } })
  }
  wire.receive({ id: b.id, result: ["history"] })
  assert.deepEqual(await second, ["history"])
  wire.receive({ id: a.id, result: { id: "new" } })
  assert.deepEqual(await first, { id: "new" })
  assert.deepEqual(wire.sent.at(-1), { id: String(a.id), result: { decision: "decline" } })
  const replied = Promise.withResolvers()
  wire.send = replied.resolve
  decision.resolve({ decision: "accept" })
  assert.deepEqual(await replied.promise, { id: a.id, result: { decision: "accept" } })
})

test("native Codex isolates handler errors and suppresses late replies", async (t) => {
  const { wire, client } = framed(t)
  const thrown = new Error("bad handler")
  const seen = []
  client.onNotification((method) => {
    if (method === "bad") throw thrown
    seen.push(method)
  })
  wire.receive({ method: "bad" })
  wire.receive({ method: "ok" })
  assert.deepEqual(seen, ["ok"])
  assert.deepEqual(wire.errors, [{ method: "bad", error: thrown }])
  const decision = Promise.withResolvers()
  let signal
  client.onRequest((_method, _params, active) => {
    signal = active
    return decision.promise
  })
  wire.receive({ id: 5, method: "request" })
  const pending = client.request("turn/start")
  const failures = []
  client.onClose((error) => failures.push(error.message))
  wire.fail(new Error("gone"))
  wire.fail(new Error("again"))
  client.close()
  decision.resolve("too late")
  await assert.rejects(pending, /gone/)
  client.notify("late")
  await assert.rejects(
    client.request("thread/read"),
    (error) => error.code === "closed" && error.cause?.message === "gone",
  )
  assert.deepEqual(failures, ["gone"])
  assert.equal(signal.aborted, true)
  assert.equal(wire.closed, 1)
  assert.equal(wire.sent.length, 1)
})

test("native Codex returns protocol errors for missing and rejecting handlers", async (t) => {
  const { wire, client } = framed(t)
  for (const code of [-32601, -32000]) {
    const reply = Promise.withResolvers()
    wire.send = reply.resolve
    if (code === -32000)
      client.onRequest(() => {
        throw new Error("declined")
      })
    wire.receive({ id: code, method: "test" })
    const message = await reply.promise
    assert.equal(message.error.code, code)
    assert.equal(message.id, code)
  }
  assert.equal(wire.closed, 0)
})

function transport(text) {
  let output = ""
  let closed = false
  const input = new ReadableStream({
    start(controller) {
      for (const byte of new TextEncoder().encode(text)) controller.enqueue(Uint8Array.of(byte))
      controller.close()
    },
  })
  const stream = acpStream(
    new WritableStream({
      write(chunk) {
        output += new TextDecoder().decode(chunk)
      },
      close() {
        closed = true
      },
    }),
    input,
  )
  return { ...stream, result: () => ({ output, closed }) }
}

test("ACP preserves split UTF-8, vendor metadata, empty lines and the final unterminated frame", async () => {
  const messages = [
    {
      jsonrpc: "2.0",
      method: "session/update",
      params: { content: "☀️", _meta: { focus: "résumé" } },
    },
    { jsonrpc: "2.0", id: "x", result: null },
    { jsonrpc: "2.0", id: 1, error: { code: -1, message: "no", data: { retries: 3 } } },
  ]
  const lines = messages.map((m) => JSON.stringify(m))
  const { readable, writable, result } = transport(lines.join("\r\n\n"))
  assert.deepEqual(await Array.fromAsync(readable), messages)
  const writer = writable.getWriter()
  for (const msg of messages) await writer.write(msg)
  await writer.close()
  assert.deepEqual(result(), { output: lines.join("\n") + "\n", closed: true })
})

test("ACP rejects malformed and ambiguous envelopes", async () => {
  for (const envelope of [
    { jsonrpc: "1.0", method: "x" },
    { jsonrpc: "2.0", id: 0, method: "x", result: "x" },
    { jsonrpc: "2.0", id: "abc", result: 0, error: { code: 1, message: "bad" } },
    { jsonrpc: "2.0", id: {}, result: "x" },
    { jsonrpc: "2.0", id: 1, error: "x" },
  ]) {
    await assert.rejects(Array.fromAsync(transport(JSON.stringify(envelope)).readable), {
      code: "protocol",
    })
  }
})

test("ACP authenticates only advertised methods and returns the complete initialize result", async () => {
  const response = {
    protocolVersion: 1,
    _meta: { custom: true },
    authMethods: [{ id: "api-key", type: "agent" }],
    agentCapabilities: {
      sessionCapabilities: { resume: {}, close: null },
      mcpCapabilities: { http: true },
    },
  }
  const calls = []
  const handshake = {
    initialize: async () => response,
    authentication: { methodId: "api-key", authenticate: async (id) => calls.push(id) },
  }
  const result = await initializeAcp({ ...handshake, requiredTransports: ["http"] })
  assert.equal(result.response, response)
  assert.equal(result.info.resume, "session/resume")
  assert.equal(result.info.close, false)
  await assert.rejects(initializeAcp({ ...handshake, requiredTransports: ["sse"] }), {
    code: "protocol",
  })
  await assert.rejects(
    initializeAcp({ ...handshake, initialize: async () => ({ protocolVersion: 1 }) }),
    { code: "agent" },
  )
  await assert.rejects(
    initializeAcp({ ...handshake, initialize: async () => ({ protocolVersion: 2 }) }),
    { code: "protocol" },
  )
  assert.deepEqual(calls, ["api-key"])
})

for (const exit of ["abort", "close", "exit"]) {
  test(
    "native Claude Code releases its child and owned abort listener on " + exit,
    { timeout: 7000 },
    async (t) => {
      const abortController = new AbortController()
      const prompt = new ReadableStream()
      const runtime = openClaudeCodeQuery({ abortController }, (spawnClaudeCodeProcess) =>
        query({
          prompt,
          options: {
            spawnClaudeCodeProcess,
            pathToClaudeCodeExecutable: fileURLToPath(
              new URL("./fake-claude.mjs", import.meta.url),
            ),
            sessionId: randomUUID(),
            env: { PATH: process.env.PATH },
            abortController,
          },
        }),
      )
      t.after(() => runtime.close())
      const listeners = () => getEventListeners(abortController.signal, "abort")
      await runtime.query.initializationResult()
      const pid = runtime.pid
      assert.ok(pid > 0)
      const owned = listeners().find((fn) => fn.name === "onAbort")
      assert.ok(owned)
      if (exit === "abort") abortController.abort()
      if (exit === "exit") {
        process.kill(pid, "SIGTERM")
        await assert.rejects(runtime.query.next())
        await new Promise((resolve) => setImmediate(resolve))
      }
      const closing = runtime.close()
      assert.equal(closing, runtime.close())
      await closing
      assert.ok(!listeners().includes(owned))
      assert.throws(() => process.kill(pid, 0), { code: "ESRCH" })
    },
  )
}
