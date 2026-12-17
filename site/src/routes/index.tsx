import { createFileRoute } from "@tanstack/react-router";
import { Report } from "../report";

const Route = createFileRoute("/")({
  component: Report,
});

export { Route };
