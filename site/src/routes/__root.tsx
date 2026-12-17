import { createRootRoute, Outlet, useLocation } from "@tanstack/react-router";
import style from "../style.css?url";
import inter from "@fontsource-variable/inter/files/inter-latin-wght-normal.woff2?url";

// The report and the individual comparisons work without hydration or a data request.
function Document() {
  const pathname = useLocation({ select: (location) => location.pathname });
  return (
    <html lang="en">
      <head>
        <meta charSet="utf-8" />
        <meta name="color-scheme" content="light dark" />
        <meta name="theme-color" media="(prefers-color-scheme: light)" content="#ffffff" />
        <meta name="theme-color" media="(prefers-color-scheme: dark)" content="#121315" />
        <meta name="viewport" content="width=device-width, initial-scale=1" />
        <meta
          name="description"
          content="Time and memory benchmarks for Codex, Claude Code and OpenCode with local replay."
        />
        <link rel="canonical" href={"https://harness-kit.lil.tech" + pathname} />
        <link rel="icon" type="image/svg+xml" href="/mark.svg" />
        <link rel="preload" href={inter} as="font" type="font/woff2" crossOrigin="anonymous" />
        <link rel="stylesheet" href={style} />
        <script src="/site.js" defer />
      </head>
      <body>
        <Outlet />
      </body>
    </html>
  );
}

const Route = createRootRoute({ component: Document });
export { Route };
