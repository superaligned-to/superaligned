import { Either, Schema } from "effect";
import { describe, expect, it } from "vitest";
import { layoutClusters } from "./cluster-layout.ts";
import { PALS, subColor } from "./galaxy-theme.ts";
import { GraphPayload } from "./payload.ts";

const payload = (subtype: string) => ({
  namespace: "team",
  version: "1",
  nodes: [
    { id: "m1", kind: "memory", importance: 0.5, category: "fact", created: "2026-03-01T00:00:00.000Z" },
    { id: "entity:module:auth", kind: "entity", subtype, importance: 0.5 },
  ],
  edges: [{ from: "m1", to: "entity:module:auth", kind: "about", weight: 0.7, confidence: 1 }],
});

describe("entity subtypes in the graph payload", () => {
  it("decodes a built-in subtype and a custom one", () => {
    expect(Either.isRight(Schema.decodeUnknownEither(GraphPayload)(payload("person")))).toBe(true);
    const custom = Schema.decodeUnknownSync(GraphPayload)(payload("module"));

    expect(custom.nodes[1]?.subtype).toBe("module");
  });

  it("still refuses a subtype that is not a string", () => {
    expect(Either.isLeft(Schema.decodeUnknownEither(GraphPayload)(payload(7 as unknown as string)))).toBe(true);
  });

  it("lays out a cluster for an entity with a custom subtype", () => {
    const layout = layoutClusters(Schema.decodeUnknownSync(GraphPayload)(payload("module")));

    expect(layout.clusters).toHaveLength(1);
    expect(layout.clusters[0]?.sub).toBe("module");
    expect(layout.pos.has("m1")).toBe(true);
  });

  it("gives a subtype a stable colour from the palette", () => {
    for (const pal of Object.values(PALS)) {
      const colour = subColor("module", pal);

      expect(pal.c).toContain(colour);
      expect(subColor("module", pal)).toBe(colour);
    }
  });
});
