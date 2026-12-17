import { createFileRoute } from "@tanstack/react-router";
import { Comparison } from "../comparison";
import { groups } from "../benchmarks";

const Route = createFileRoute("/")({
  component: () => <Comparison group={groups[0]} metric={groups[0].metrics[0]} />,
});

export { Route };
