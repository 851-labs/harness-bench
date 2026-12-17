import { createServerEntry, createStartHandler, StartServer } from "@tanstack/react-start/server";
import { renderToStaticMarkup } from "react-dom/server";

// TanStack Start uses this handler at build time. Static documents need no
// router state or hydration scripts on the client.
const fetch = createStartHandler(async ({ router, responseHeaders }) => {
  const html = renderToStaticMarkup(<StartServer router={router} />);
  return new Response("<!doctype html>" + html, { headers: responseHeaders });
});

export default createServerEntry({ fetch });
