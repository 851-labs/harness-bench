import assert from "node:assert/strict"
import test from "node:test"
import { ActiveTurn, SessionBase, createHarness } from "@lil-harness-kit/core/adapter"

function turn() {
  return new ActiveTurn(
    async () => {},
    () => {},
    undefined,
  )
}

test("an unread stream has a bounded backlog and an independent result", async () => {
  const current = turn()
  for (let i = 0; i < 2049; i++) current.emit({ type: "text.delta", text: "x" })
  current.finish({ status: "completed", text: current.text })
  current.fail(new Error("late disconnect"))
  assert.deepEqual(await current.result, { status: "completed", text: "x".repeat(2049) })
  await assert.rejects(Array.fromAsync(current.events), { code: "overflow" })
})

test("a reader can leave without interrupting the turn", async () => {
  const current = turn()
  current.emit({ type: "text.delta", text: "a" })
  for await (const e of current.events) {
    assert.equal(e.text, "a")
    break
  }
  current.emit({ type: "text.delta", text: "b" })
  assert.equal(current.signal.aborted, false)
  current.finish({ status: "completed", text: current.text })
  assert.equal((await current.result).text, "ab")
  await assert.rejects(Array.fromAsync(current.events), { code: "busy" })
})

test("a failed interrupt poisons only the owning session and does not fake cancellation", async () => {
  let disposed = 0
  class Broken extends SessionBase {
    id = "a"
    ref = null
    async send() {}
    async interrupt() {
      throw new Error("transport failed")
    }
    async dispose() {
      disposed++
    }
  }
  const client = createHarness("codex", async () => new Broken())
  const session = await client.start({ cwd: "." })
  const current = session.prompt("x")
  await Promise.all([current.cancel(), current.cancel()])
  const expected = { status: "failed", error: { code: "transport", message: "transport failed" } }
  assert.deepEqual(await current.result, expected)
  assert.deepEqual(await session.prompt("y").result, expected)
  await Promise.all([session.close(), session.close(), client.close()])
  assert.equal(disposed, 1)
})

test("closing the client releases a session that finishes opening late", async () => {
  const release = Promise.withResolvers()
  let closed = 0
  const client = createHarness("claude-code", async () => {
    await release.promise
    return {
      async close() {
        closed++
      },
    }
  })
  const opening = assert.rejects(client.start({ cwd: "." }), { code: "aborted" })
  const closing = client.close()
  release.resolve()
  await Promise.all([opening, closing])
  assert.equal(closed, 1)
  await assert.rejects(client.start({ cwd: "." }), { code: "closed" })
})
