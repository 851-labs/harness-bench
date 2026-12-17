import assert from "node:assert/strict"
import { execFileSync } from "node:child_process"
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs"
import { tmpdir } from "node:os"
import { join, resolve } from "node:path"

// Workspace dev dependencies can mask accidental imports in published declarations.
const dir = mkdtempSync(join(tmpdir(), "lil-harness-consumer-"))
const npm = (cwd, ...args) =>
  execFileSync(process.execPath, [process.env.npm_execpath, ...args], { cwd, encoding: "utf8" })

try {
  const [archive] = JSON.parse(
    npm(
      process.cwd(),
      "pack",
      "--workspace",
      "@lil-tech/harness-kit",
      "--json",
      "--pack-destination",
      dir,
    ),
  )
  writeFileSync(join(dir, "package.json"), '{"private":true,"type":"module"}')
  npm(
    dir,
    "install",
    "--offline",
    "--ignore-scripts",
    "--no-audit",
    "--no-fund",
    join(dir, archive.filename),
  )
  const { packages } = JSON.parse(readFileSync(join(dir, "package-lock.json"), "utf8"))
  assert.deepEqual(Object.keys(packages).sort(), ["", "node_modules/@lil-tech/harness-kit"])
  const manifest = join(dir, "node_modules/@lil-tech/harness-kit/package.json")
  const { exports } = JSON.parse(readFileSync(manifest, "utf8"))
  assert.deepEqual(Object.keys(exports).sort(), [".", "./claude-code", "./codex"])
  const files = new Set(archive.files.map((file) => `./${file.path}`))
  for (const entry of Object.values(exports)) {
    assert(files.has(entry.types), `Missing ${entry.types}`)
    assert(files.has(entry.import), `Missing ${entry.import}`)
  }

  writeFileSync(
    join(dir, "check.ts"),
    `
      import { createSessionManager, HarnessError, type Harness } from "@lil-tech/harness-kit"
      import { createCodex } from "@lil-tech/harness-kit/codex"
      if (typeof HarnessError !== "function") throw new Error("Missing HarnessError")
      const client: Harness<"codex"> = createCodex({ env: {} })
      await client.close()
      const manager = createSessionManager({ adapters: {
        codex: () => createCodex({ executable: ${JSON.stringify(resolve("tests/adapters/fake-codex.mjs"))} }),
      } })
      const session = manager.session({ agent: "codex", cwd: ".", id: "example" })
      try {
        const result = await session.prompt("hello").result
        if (result.status !== "completed" || result.text !== "hello") throw new Error("Managed turn failed")
      } finally {
        await manager.close()
      }
    `,
  )
  const tsc = resolve("node_modules/typescript/bin/tsc")
  const options = { cwd: dir, stdio: "inherit" }
  execFileSync(
    process.execPath,
    [
      tsc,
      "--strict",
      "--target",
      "es2022",
      "--module",
      "nodenext",
      "--skipLibCheck",
      "false",
      "check.ts",
    ],
    options,
  )
  execFileSync(process.execPath, ["check.js"], options)
  console.log(`${archive.id} passed the isolated install check`)
} finally {
  rmSync(dir, { recursive: true, force: true })
}
