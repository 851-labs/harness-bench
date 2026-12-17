import { createRootRoute, Outlet } from "@tanstack/react-router";
import style from "../style.css?url";
import inter from "@fontsource-variable/inter/files/inter-latin-wght-normal.woff2?url";

// Each comparison is a complete document. Navigation and disclosure controls
// work without hydrating React or fetching the full snapshot in the browser.
function Document() {
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <title>harness-bench</title>
        <meta name="description" content="Time and memory benchmarks for Codex, Claude Code and OpenCode with local replay." />
        <link rel="icon" type="image/svg+xml" href="/mark.svg" />
        <link rel="preload" href={inter} as="font" type="font/woff2" crossOrigin="anonymous" />
        <link rel="stylesheet" href={style} />
        <script src="/copy.js" defer />
      </head>
      <body>
        <main>
          <h1>harness-bench</h1>
          <p className="muted">Coding agent benchmarks with deterministic local replies.</p>
          <Outlet />
        </main>
      </body>
    </html>
  );
}

const Route = createRootRoute({ component: Document });
export { Route };
