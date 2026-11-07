import { createFileRoute } from "@tanstack/react-router";
import { ActivityPage } from "../features/activity/index.ts";

export const Route = createFileRoute("/activity")({
  component: function Activity() {
    const { namespace } = Route.useSearch();

    return <ActivityPage namespace={namespace} />;
  },
});
