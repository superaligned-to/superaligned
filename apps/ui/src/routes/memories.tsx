import { createFileRoute } from "@tanstack/react-router";
import { MemoriesPage } from "../features/memories/index.ts";
import { memoriesSearch, withNamespace } from "../shell/search.ts";

export const Route = createFileRoute("/memories")({
  validateSearch: memoriesSearch,
  component: function Memories() {
    const { namespace, id } = Route.useSearch();

    const navigate = Route.useNavigate();

    return (
      <MemoriesPage
        namespace={namespace}
        selected={id}
        onSelect={(next) =>
          void navigate({ search: (prev) => (next === undefined ? withNamespace(prev) : { ...prev, id: next }) })
        }
      />
    );
  },
});
