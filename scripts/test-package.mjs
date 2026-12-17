// @ts-check
import { $ } from "bun"
import assert from "node:assert/strict"
import { mkdtempSync, rmSync } from "node:fs"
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
      import { createSessionManager, HarnessError, type Harness } from "@lil-tech/harness-kit"
      import { acp } from "@lil-tech/harness-kit/acp"
      import { createCodex } from "@lil-tech/harness-kit/codex"
      if (typeof HarnessError !== "function") throw new Error("Missing HarnessError")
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
  console.log(`${name}@${version} passed the isolated install check`)
} finally {
  rmSync(dir, { recursive: true, force: true })
}
