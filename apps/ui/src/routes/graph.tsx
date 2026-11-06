import { createFileRoute } from "@tanstack/react-router";
import { GraphExplorer } from "../features/graph-explorer/index.ts";

export const Route = createFileRoute("/graph")({ component: GraphExplorer });
