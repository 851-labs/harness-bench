import { createFileRoute, notFound } from "@tanstack/react-router";
import { Comparison } from "../comparison";
import { groups } from "../benchmarks";

function Result() {
  const path = Route.useParams()._splat?.replace(/\/$/, "");
  for (const group of groups) {
    const metric = group.metrics.find((key) => group.slug + "/" + key === path);
    if (metric) return <Comparison group={group} metric={metric} />;
  }
  throw notFound();
}

const Route = createFileRoute("/$")({ component: Result });
export { Route };
