// @ts-check
import { $ } from "bun"
import assert from "node:assert/strict"
import { mkdirSync, mkdtempSync, rmSync, symlinkSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"

// Check a real tarball outside the workspace so local dependencies can't mask missing files.
const dir = mkdtempSync(join(tmpdir(), "lil-harness-consumer-"))
try {
  const archive = join(dir, "kit.tgz")
  await $`bun pm pack --filename ${archive} --quiet`.cwd("packages/harness-kit").quiet()
  assert(!(await Bun.file("packages/harness-kit/README.md").exists()), "README left after packing")
  await Bun.write(join(dir, "package.json"), '{"private":true,"type":"module"}')
  await $`bun add --offline --ignore-scripts ./kit.tgz`.cwd(dir).quiet()

  const lock = Bun.JSONC.parse(await Bun.file(join(dir, "bun.lock")).text())
  assert(lock && typeof lock === "object" && "packages" in lock && lock.packages)
  assert.deepEqual(Object.keys(lock.packages), ["@lil-tech/harness-kit"])
  const kit = join(dir, "node_modules/@lil-tech/harness-kit")
  // A renamed source must not leave an obsolete module in the tarball.
  const sources = [...new Bun.Glob("**/*.ts").scanSync("packages/harness-kit/src")]
  const modules = sources.flatMap((file) => [
    file.replace(/\.ts$/, ".js"),
    file.replace(/\.ts$/, ".d.ts"),
  ])
  const files = [...new Bun.Glob("**/*").scanSync(join(kit, "dist"))]
  assert.deepEqual(files.sort(), modules.sort(), "Tarball modules must match sources")
  const manifest = await Bun.file(join(kit, "package.json")).text()
  assert.doesNotMatch(manifest, /"(catalog|workspace):/, "Packed dependencies must work with npm")
  const { name, version, exports, peerDependencies, peerDependenciesMeta } = JSON.parse(manifest)
  assert.deepEqual(Object.keys(exports).sort(), [".", "./acp", "./claude-code", "./codex"])
  for (const entry of Object.values(exports)) {
    for (const path of [entry.types, entry.import]) {
      assert(await Bun.file(join(kit, path)).exists(), "Missing " + path)
    }
  }
  const { workspaces } = await Bun.file("package.json").json()
  assert.deepEqual(peerDependencies, workspaces.catalogs.peers)
  assert.equal(peerDependenciesMeta["@anthropic-ai/claude-agent-sdk"].optional, true)
  assert.equal(await Bun.file(join(kit, "README.md")).text(), await Bun.file("README.md").text())

  await Bun.write(
    join(dir, "check.ts"),
    `
      import { createSessionManager, createWorkerPool, HarnessError, type Harness, type SessionProvider } from "@lil-tech/harness-kit"
      import { acp, acpStream, initializeAcp } from "@lil-tech/harness-kit/acp"
      import { createCodex, createCodexClient, createCodexPool } from "@lil-tech/harness-kit/codex"
      const pool = createCodexPool()
      let closed = false
      const lease = await pool.acquire("test", async () => createCodexClient({
        send() {}, onMessage() {}, onFailure() {}, close() { closed = true }
      }))
      await lease.closeAndWait?.()
      if (!closed) throw new Error("Missing transport shutdown")
      const init = await initializeAcp({ initialize: async () => ({ protocolVersion: 1, custom: true }) })
      if (!init.response.custom || init.info.protocolVersion !== 1) throw new Error("ACP negotiation failed")
      if (typeof acpStream !== "function") throw new Error("Missing ACP stream")
      if (typeof HarnessError !== "function") throw new Error("Missing HarnessError")
      interface Native {
        context: null
        metadata: string
        controls: { inspect(): Promise<string> }
        input: { text: string }
        result: string
        event: string
      }
      let stopped = 0
      const servers = createWorkerPool<string>(async () => { stopped++ })
      const driver: SessionProvider<Native> = {
        async start(request) {
          const lease = await servers.acquire("server", async () => "local")
          return {
            id: "native",
            metadata: lease.worker,
            controls: { inspect: async () => lease.worker },
            prompt: async (input) => { await request.emit(input.text); return input.text },
            cancel: async () => ({ runtimeState: "reusable" }),
            close: lease.release,
          }
        },
        async resume() { throw new Error("Unexpected resume") }
      }
      const rich = createSessionManager<Native>({ providers: { cli: () => driver } })
      const incoming: string[] = []
      try {
        const handle = await rich.open({
          agent: "cli", cwd: ".", scope: "account", context: null,
          onEvent(_meta, event) { incoming.push(event) }
        })
        if (await handle.control((c) => c.inspect()) !== "local") throw new Error("Control failed")
        await handle.prompt({ text: "ok" })
        if (incoming.join("") !== "ok") throw new Error("Event delivery failed")
      } finally {
        await rich.close()
      }
      if (stopped !== 1) throw new Error("Server not drained")
      const client: Harness<"codex"> = createCodex({ env: {} })
      await client.close()
      const manager = createSessionManager({ adapters: {
        example: acp({ command: "node", args: [${JSON.stringify(resolve("tests/adapters/fake-acp.mjs"))}] }),
        codex: () => createCodex({ executable: ${JSON.stringify(resolve("tests/adapters/fake-codex.mjs"))} }),
      } })
      const session = manager.session({ agent: "codex", cwd: ".", id: "example" })
      try {
        const custom = manager.session({ agent: "example", cwd: ".", id: "example" })
        const native = await custom.prompt("hello").result
        if (native.status !== "completed" || native.text !== "hello") throw new Error("ACP turn failed")
        const result = await session.prompt("hello").result
        if (result.status !== "completed" || result.text !== "hello") throw new Error("Managed turn failed")
      } finally {
        await manager.close()
      }
    `,
  )
  await $`bun check --strict --target es2022 --lib es2022,dom --module nodenext --moduleResolution nodenext --skipLibCheck false check.ts`.cwd(
    dir,
  )
  await $`bun check.ts`.cwd(dir)
  await $`node --experimental-strip-types check.ts`.cwd(dir)
  for (const [scope, packageName] of [
    ["@anthropic-ai", "claude-agent-sdk"],
    ["@types", "node"],
  ]) {
    const dest = join(dir, "node_modules", scope)
    mkdirSync(dest, { recursive: true })
    symlinkSync(resolve("node_modules", scope, packageName), join(dest, packageName), "junction")
  }
  await Bun.write(
    join(dir, "claude.ts"),
    `
      import { query, type Options } from "@anthropic-ai/claude-agent-sdk"
      import { openClaudeCodeQuery } from "@lil-tech/harness-kit/claude-code"
      import { randomUUID } from "node:crypto"
      const options: Options = {
        abortController: new AbortController(),
        env: { PATH: process.env.PATH },
        sessionId: randomUUID(),
        pathToClaudeCodeExecutable: ${JSON.stringify(resolve("tests/adapters/fake-claude.mjs"))},
      }
      const handle = openClaudeCodeQuery(options, spawnClaudeCodeProcess =>
        query({ prompt: new ReadableStream(), options: { ...options, spawnClaudeCodeProcess } }))
      try {
        await handle.query.initializationResult()
        if (!handle.pid) throw new Error("Missing Claude child")
      } finally {
        await handle.close()
      }
    `,
  )
  await $`bun check --strict --target es2022 --lib es2022,dom --types node --module nodenext --moduleResolution nodenext --skipLibCheck false claude.ts`.cwd(
    dir,
  )
  await $`node --experimental-strip-types claude.ts`.cwd(dir)
  console.log(`${name}@${version} passed the isolated install check`)
} finally {
  rmSync(dir, { recursive: true, force: true })
}
