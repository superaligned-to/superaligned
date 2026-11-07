import { createFileRoute } from "@tanstack/react-router";
import { OverviewPage } from "../features/overview/index.ts";

export const Route = createFileRoute("/")({
  component: function Overview() {
    const { namespace } = Route.useSearch();

    return <OverviewPage namespace={namespace} />;
  },
});
