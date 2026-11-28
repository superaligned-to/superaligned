export interface Ref {
  readonly providerId: string;
  readonly id: string;
  readonly revision?: string;
}

export interface Audience {
  readonly kind: "owner-private" | "conversation";
  readonly agentId: string;
}

export type Authority =
  | { readonly kind: "operator" }
  | { readonly kind: "host" }
  | { readonly kind: "session"; readonly audience?: Audience };

export interface Caller {
  readonly authority: Authority;
  readonly signal?: AbortSignal;
  assertCurrent(): void;
}

export interface SearchRequest {
  readonly query: string;
  readonly maxResults?: number;
  readonly minScore?: number;
}

export interface GetRequest {
  readonly reference: Ref;
  readonly from?: number;
  readonly lines?: number;
}

interface Cite {
  readonly label: string;
  readonly reference: Ref;
}

export interface Hit {
  readonly reference: Ref;
  readonly excerpt: string;
  readonly source: "memory";
  readonly citations: readonly Cite[];
}

export interface SearchOut {
  readonly hits: readonly Hit[];
  readonly coverage?: "complete";
  readonly warning?: string;
}

export type GetOut =
  | { readonly status: "not_found" }
  | {
      readonly status: "ok";
      readonly reference: Ref;
      readonly citations: readonly Cite[];
      readonly text: string;
      readonly from: number;
      readonly lines: number;
      readonly truncated: boolean;
      readonly nextFrom?: number;
    };

export interface Health {
  readonly status: "ready" | "degraded" | "unavailable";
  readonly message?: string;
  readonly details?: Record<string, unknown>;
}

export interface Provider {
  readonly capabilities: {
    readonly sources: readonly ["memory"];
    readonly pagination: false;
    readonly candidates: readonly [];
    readonly projectFilter: false;
  };
  search(req: SearchRequest): Promise<SearchOut>;
  get(req: GetRequest): Promise<GetOut>;
  health(): Promise<Health>;
  close(): Promise<void>;
}

export interface ProviderRuntime {
  open(params: {
    readonly agentId?: string;
    readonly context: Caller;
  }): Promise<{ readonly provider: Provider | null; readonly error?: string }>;
}

export interface Deps {
  readonly apiUrl: string | undefined;
  readonly timeoutMs: number;
  readonly fetch?: typeof fetch;
  readonly warn: (msg: string) => void;
}

export const PROVIDER_ID = "memory";

const MEMORY_ID = /^mem-[0-9a-f]+$/u;
const DEFAULT_RESULTS = 5;
const MAX_RESULTS = 50;
const MAX_EXCERPT = 4000;

const norm = (id: string | undefined): string => (id ?? "").trim().toLowerCase();

export function denial(authority: Authority, agentId: string): string | undefined {
  if (authority.kind === "operator") return undefined;
  if (authority.kind === "host") return "host operations cannot read stored memories";
  const a = authority.audience;
  if (a?.kind !== "owner-private") return "this session has no owner-private memory audience";
  if (norm(a.agentId) !== norm(agentId)) return "the memory audience belongs to another agent";
  return undefined;
}

export function apiUrlFor(aclpUrl: string): string | undefined {
  try {
    const u = new URL(aclpUrl);
    const loop = u.hostname === "127.0.0.1" || u.hostname === "localhost" || u.hostname === "[::1]";
    const port = Number(u.port);
    if (!loop || !Number.isInteger(port) || port < 2) return undefined;
    return `${u.protocol}//${u.hostname}:${port - 1}`;
  } catch {
    return undefined;
  }
}

export function slice(text: string, from: number | undefined, lines: number | undefined) {
  const all = text.split("\n");
  const start = Math.max(1, Math.floor(from ?? 1));
  const count = lines === undefined ? all.length : Math.max(1, Math.floor(lines));
  const picked = all.slice(start - 1, start - 1 + count);
  const end = start - 1 + picked.length;
  const truncated = end < all.length;
  return {
    text: picked.join("\n"),
    from: start,
    lines: picked.length,
    truncated,
    ...(truncated ? { nextFrom: end + 1 } : {}),
  };
}

const cut = (text: string): string => (text.length > MAX_EXCERPT ? `${text.slice(0, MAX_EXCERPT)}…` : text);

const message = (err: unknown): string => (err instanceof Error ? err.message : String(err));

export function createRuntime(deps: Deps): ProviderRuntime {
  const doFetch = deps.fetch ?? fetch;
  const ref = (id: string): Ref => ({ providerId: PROVIDER_ID, id });
  const cite = (id: string): Cite => ({ label: `memory:${id}`, reference: ref(id) });

  const call = async (path: string, ctx: Caller, init?: RequestInit): Promise<Response> => {
    if (!deps.apiUrl) throw new Error("bfm: no REST endpoint is configured for search");
    const timeout = AbortSignal.timeout(deps.timeoutMs);
    const signal = ctx.signal ? AbortSignal.any([ctx.signal, timeout]) : timeout;
    const headers: Record<string, string> = { accept: "application/json" };
    if (init?.body !== undefined) headers["content-type"] = "application/json";
    return doFetch(`${deps.apiUrl}${path}`, {
      ...init,
      signal,
      headers: { ...headers, ...(init?.headers as Record<string, string> | undefined) },
    });
  };

  return {
    async open({ agentId, context }) {
      const id = norm(agentId);
      const deny = denial(context.authority, id);
      const live = (): void => {
        context.assertCurrent();
        context.signal?.throwIfAborted();
      };
      const allowed = (): void => {
        if (deny) throw new Error(`bfm: access denied: ${deny}`);
        live();
      };

      const provider: Provider = {
        capabilities: { sources: ["memory"], pagination: false, candidates: [], projectFilter: false },

        async search(req) {
          live();
          if (deny) return { hits: [], warning: `bfm: stored memories were not searched: ${deny}` };
          const q = req.query.trim();
          if (!q) return { hits: [], coverage: "complete" };
          const n = Math.min(MAX_RESULTS, Math.max(1, Math.floor(req.maxResults ?? DEFAULT_RESULTS)));
          const res = await call("/v1/graphs/default/search/lexical", context, {
            method: "POST",
            body: JSON.stringify({ text: q, limit: n }),
          });
          if (!res.ok) throw new Error(`bfm: search answered ${res.status}`);
          const body: unknown = await res.json();
          live();
          const rawHits =
            body && typeof body === "object" && "hits" in body && Array.isArray(body.hits) ? body.hits : [];
          const hits = rawHits.flatMap((it: unknown): Hit[] => {
            if (!it || typeof it !== "object") return [];
            const node = "node" in it && it.node && typeof it.node === "object" ? it.node : it;
            const hid = "id" in node ? node.id : undefined;
            const content = "content" in node ? node.content : undefined;
            if (typeof hid !== "string" || typeof content !== "string") return [];
            return [{ reference: ref(hid), excerpt: cut(content), source: "memory", citations: [cite(hid)] }];
          });
          const warning = req.minScore ? "memory ranks results without scores, so minScore was not applied" : undefined;
          return { hits: hits.slice(0, n), coverage: "complete", ...(warning ? { warning } : {}) };
        },

        async get(req) {
          allowed();
          const { id: rid, revision, providerId } = req.reference;
          if (providerId !== PROVIDER_ID || revision !== undefined || !MEMORY_ID.test(rid)) {
            return { status: "not_found" };
          }
          const res = await call(`/v1/graphs/default/nodes/${rid}`, context);
          if (res.status === 404) return { status: "not_found" };
          if (!res.ok) throw new Error(`bfm: get answered ${res.status}`);
          const body: unknown = await res.json();
          live();
          const content =
            body && typeof body === "object" && "content" in body && typeof body.content === "string"
              ? body.content
              : undefined;
          if (content === undefined) return { status: "not_found" };
          return { status: "ok", reference: ref(rid), citations: [cite(rid)], ...slice(content, req.from, req.lines) };
        },

        async health() {
          live();
          if (!deps.apiUrl) {
            return {
              status: "unavailable",
              message: "memory has no REST endpoint configured",
              details: { backend: "memory" },
            };
          }
          try {
            const res = await call("/v1/health", context);
            if (!res.ok) {
              return {
                status: "unavailable",
                message: `BFM answered ${res.status}`,
                details: { backend: "memory" },
              };
            }
            return { status: "ready", details: { backend: "memory" } };
          } catch (err) {
            deps.warn(`bfm: health check failed (${message(err)})`);
            return { status: "unavailable", message: "BFM could not be reached", details: { backend: "memory" } };
          }
        },

        async close() {},
      };
      return { provider };
    },
  };
}
