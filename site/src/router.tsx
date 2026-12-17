import { createRouter } from "@tanstack/react-router";
import { routeTree } from "./routeTree.gen";

function getRouter() {
  return createRouter({ routeTree, trailingSlash: "always" });
}

declare module "@tanstack/react-router" {
  interface Register {
    router: ReturnType<typeof getRouter>;
  }
}

export { getRouter };
