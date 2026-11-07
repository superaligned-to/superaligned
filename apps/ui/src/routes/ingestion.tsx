import { createFileRoute } from "@tanstack/react-router";
import { IngestionPage } from "../features/ingestion/index.ts";

export const Route = createFileRoute("/ingestion")({
  component: function Ingestion() {
    const { namespace } = Route.useSearch();

    return <IngestionPage namespace={namespace} />;
  },
});
