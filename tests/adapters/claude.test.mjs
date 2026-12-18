import assert from "node:assert/strict"
import { mkdtemp, rm, writeFile } from "node:fs/promises"
import { tmpdir } from "node:os"
import { join } from "node:path"
import { fileURLToPath } from "node:url"
import { setTimeout as delay } from "node:timers/promises"
import test from "node:test"
import { createClaudeCode, openClaudeCodeQuery } from "@lil-tech/harness-kit/claude-code"

const executable = fileURLToPath(new URL("./fake-claude.mjs", import.meta.url))
const run = (name, fn) => test(name, { timeout: 6500 }, fn)
async function setup(t, overrides = {}) {
  const cwd = await mkdtemp(join(tmpdir(), "kit-test-"))
  const pids = []
  const client = createClaudeCode({
    executable,
    env: { PATH: process.env.PATH, HOME: cwd, CLAUDE_CONFIG_DIR: cwd, ...overrides },
    onSpawn: (pid) => pids.push(pid),
  })
  t.after(async () => {
    try {
      await client.close()
    } finally {
      await rm(cwd, { recursive: true, force: true })
    }
  })
  return { cwd, client, pids }
}
const ok = (text) => ({ status: "completed", text })

run("a Claude snapshot may complete a streamed block and contain a second block", async (t) => {
  const { client, cwd } = await setup(t)
  const s = await client.start({ cwd })
  const current = s.prompt("suffix")
  assert.deepEqual(await current.result, ok("partial snapshot"))
  const events = await Array.fromAsync(current.events)
  assert.deepEqual(
    events.filter((e) => e.type === "text.delta").map((e) => e.text),
    ["part", "ial", " snapshot"],
  )
})

run("failed native resume never falls back to a fresh Claude session", async (t) => {
  const { client, cwd } = await setup(t, { NO_TRANSCRIPT: "1" })
  const saved = { agent: "claude-code", id: "00000000-0000-4000-8000-000000000001" }
  await assert.rejects(client.resume(saved, { cwd }), { code: "resume_failed" })
  const fresh = await client.start({ cwd })
  assert.notEqual(fresh.id, saved.id)
})

run("real SDK handles streaming, snapshots, tool calls and usage once per turn", async (t) => {
  const { cwd, client } = await setup(t)
  const session = await client.start({ cwd })
  assert.equal(session.ref, null)
  const current = session.prompt("events")
  assert.equal(current.steer, undefined)
  assert.deepEqual(await current.result, ok("firstsecond"))
  assert.deepEqual(await Array.fromAsync(current.events), [
    { type: "text.delta", text: "first" },
    { type: "tool.started", id: "tool", name: "read", input: { path: "a" } },
    { type: "tool.finished", id: "tool", outcome: "success", output: "data" },
    { type: "text.delta", text: "second" },
    { type: "usage", inputTokens: 2, outputTokens: 3 },
  ])
  assert.deepEqual(session.ref, { agent: "claude-code", id: session.id })
  assert.deepEqual(await session.prompt("error").result, {
    status: "failed",
    error: { code: "agent", message: "bad turn" },
  })
  assert.deepEqual(await session.prompt("lost").result, ok("lost"))
  assert.equal(session.ref, null)
})

run("Claude sessions own independent processes and resume the same session ID", async (t) => {
  const { cwd, client, pids } = await setup(t)
  const [a, b] = await Promise.all([client.start({ cwd }), client.start({ cwd })])
  assert.equal(new Set(pids).size, 2)
  assert.deepEqual(await a.prompt("resume").result, ok("--session-id"))
  const saved = a.ref
  await assert.rejects(client.resume(saved, { cwd }), { code: "busy" })
  await a.close()
  assert.deepEqual(await b.prompt("again").result, ok("again"))
  const next = await client.resume(saved, { cwd })
  assert.deepEqual(next.ref, saved)
  assert.deepEqual(await next.prompt("resume").result, ok("--resume"))
  await assert.rejects(client.resume({ agent: "claude-code", id: "garbage" }, { cwd }), {
    code: "resume_failed",
  })
  await client.close()
  for (const pid of pids) assert.throws(() => process.kill(pid, 0), { code: "ESRCH" })
})

run("SDK tool requests deny by default and are distinct from user questions", async (t) => {
  const { cwd, client } = await setup(t)
  const a = await client.start({ cwd })
  assert.deepEqual(await a.prompt("ask").result, ok("deny"))
  let request
  const b = await client.start({
    cwd,
    onPermission: async (r) => {
      request = r
      return "allow-once"
    },
  })
  assert.deepEqual(await b.prompt("question").result, ok("deny"))
  assert.equal(request, undefined)
  const turn = b.prompt("ask")
  assert.deepEqual(await turn.result, ok("allow"))
  assert.equal(request.turnId, turn.id)
  assert.equal(request.action, "tool")
  assert.equal(request.details.tool, "Bash")
  assert.deepEqual(request.details.input, { command: "ls" })
})

run("interrupt follows the queued UUID until a terminal frame arrives", async (t) => {
  const { cwd, client } = await setup(t)
  const session = await client.start({ cwd })
  const signal = new AbortController()
  const current = session.prompt("wait", { signal: signal.signal })
  const events = current.events[Symbol.asyncIterator]()
  assert.equal((await events.next()).value.text, "waiting")
  assert.equal((await session.prompt("busy").result).error.code, "busy")
  signal.abort()
  await current.cancel()
  assert.deepEqual(await current.result, { status: "cancelled" })
  assert.deepEqual(await session.prompt("next").result, ok("next"))
})

for (const [action, code] of [
  ["crash", "transport"],
  ["switch", "protocol"],
]) {
  run("SDK " + action + " ends the turn without replaying it", async (t) => {
    const { cwd, client, pids } = await setup(t)
    const s = await client.start({ cwd })
    assert.equal((await s.prompt(action).result).error.code, code)
    assert.equal((await s.prompt("again").result).error.code, code)
    assert.equal(pids.length, 1)
  })
}

run("Claude startup abort closes an unresponsive CLI", async (t) => {
  const { cwd, client } = await setup(t, { STALL: "1" })
  const controller = new AbortController()
  const opening = assert.rejects(client.start({ cwd, signal: controller.signal }), {
    code: "aborted",
  })
  await delay(100)
  controller.abort()
  await opening
  await client.close()
})

run("an immediate abort cannot overtake the SDK input or affect the next turn", async (t) => {
  const { cwd, client } = await setup(t)
  const s = await client.start({ cwd })
  const initial = s.prompt("wait")
  await initial.cancel()
  assert.deepEqual(await initial.result, { status: "cancelled" })
  assert.deepEqual(await s.prompt("next").result, ok("next"))
})

run("a managed query verifies the exact persisted input before continuing a turn", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "kit-history-"))
  t.after(() => rm(dir, { recursive: true, force: true }))
  const sessionId = "10101010-1234-4a00-b001-0123456789ab"
  const uuid = "20202020-1234-4a00-b001-0123456789ab"
  const path = join(dir, sessionId + ".jsonl")
  const handle = openClaudeCodeQuery({}, (_, record) => ({ close() {}, record }))
  t.after(() => handle.close())
  const verified = () => handle.hasUserMessage(sessionId, uuid)
  const user = { type: "user", sessionId, uuid, message: { role: "user", content: "test" } }
  const line = (fields = {}) => JSON.stringify({ ...user, ...fields }) + "\n"
  assert.equal(await verified(), false)
  handle.query.record({ session_id: sessionId, transcript_path: path })
  assert.equal(await verified(), false)
  await writeFile(
    path,
    [
      line({ uuid: sessionId }),
      line({ type: "assistant" }),
      line({ isSidechain: true }),
      line({ sessionId: uuid }),
      line({ message: { role: "assistant" } }),
      line().trim(),
    ].join(""),
  )
  assert.equal(await verified(), false)
  await writeFile(path, "broken\n" + line() + "incomplete")
  assert.equal(await verified(), true)
  assert.equal(await handle.hasUserMessage(uuid, uuid), false)
  handle.query.record({
    session_id: sessionId,
    transcript_path: join(dir, "subagent.jsonl"),
    agent_id: "sub",
  })
  assert.equal(await verified(), true)
  await writeFile(path, line() + "x".repeat(5 * 1024 * 1024))
  assert.equal(await verified(), false)
  await writeFile(path, "x".repeat(5 * 1024 * 1024) + "\n" + line())
  assert.equal(await verified(), true)
  handle.query.record({ session_id: sessionId, transcript_path: join(dir, "other.jsonl") })
  await writeFile(join(dir, "other.jsonl"), line())
  assert.equal(await verified(), false)
})
