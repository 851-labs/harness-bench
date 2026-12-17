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
  for (const entry of ["core", "codex", "claude-code"]) {
    for (const ext of ["js", "d.ts"]) {
      const path = `dist/${entry}/index.${ext}`
      assert(
        archive.files.some((file) => file.path === path),
        `Missing ${path}`,
      )
    }
  }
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

  writeFileSync(
    join(dir, "check.ts"),
    `
      import { HarnessError } from "@lil-tech/harness-kit"
      import { HarnessError as CoreError, type Harness } from "@lil-tech/harness-kit/core"
      import { createCodex } from "@lil-tech/harness-kit/codex"
      if (HarnessError !== CoreError) throw new Error("Core entry points disagree")
      const client: Harness<"codex"> = createCodex({ env: {} })
      await client.close()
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
