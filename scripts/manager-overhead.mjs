// Isolate per-turn forwarding cost from OS scheduling and real CLI latency.
// Keep the actual low-level turn, cancellation machinery and event queue on
// both sides. Only the native transport is replaced.
import assert from "node:assert/strict"
import { SessionBase, createHarness } from "#harness-internals"
import { createSessionManager } from "@lil-tech/harness-kit"

async function overhead(chunks, count, rounds) {
  const text = "x".repeat(64)
  const answer = text.repeat(chunks)
  class Echo extends SessionBase {
    id = "echo"
    get ref() {
      return { agent: "codex", id: this.id }
    }
    async send(turn) {
      for (let i = 0; i < chunks; i++) turn.emit({ type: "text.delta", text })
      turn.finish({ status: "completed", text: turn.text })
    }
    async dispose() {}
  }
  const create = () => createHarness("codex", async () => new Echo())
  const client = create()
  const manager = createSessionManager({ adapters: { codex: create } })
  try {
    const handles = {
      primitives: await client.start({ cwd: "." }),
      manager: manager.session({ id: "test", agent: "codex", cwd: "." }),
    }
    async function measure(session) {
      let received = 0
      const start = performance.now()
      for (let i = 0; i < count; i++) {
        const turn = session.prompt("test")
        for await (const event of turn.events) received += event.text.length
        const result = await turn.result
        assert.equal(result.text, answer)
      }
      const turn_us = ((performance.now() - start) * 1000) / count
      assert.equal(received, count * answer.length)
      return { turn_us }
    }
    const pairs = []
    // Warm the handles and let the JS engine optimize each path.
    for (let i = -2; i < rounds; i++) {
      const order = i % 2 ? ["manager", "primitives"] : ["primitives", "manager"]
      const pair = { first: order[0] }
      for (const driver of order) {
        await new Promise((resolve) => setImmediate(resolve))
        pair[driver] = await measure(handles[driver])
      }
      if (i >= 0) pairs.push(pair)
    }
    return { chunks, bytes: answer.length, turns_per_batch: count, node: process.version, pairs }
  } finally {
    await Promise.all([manager.close(), client.close()])
  }
}

const results = []
for (const chunks of [2, 64]) results.push(await overhead(chunks, 2000, Number(process.argv[2])))
console.log(JSON.stringify(results))
