export interface Scope {
  readonly kind: "project" | "session" | "user" | "organization";
  readonly id: string;
}

export interface Manifest {
  readonly server: { readonly id: string; readonly name: string };
  readonly transport: {
    readonly type: "stdio";
    readonly command: string;
    readonly args: readonly string[];
  };
}

export interface Grants {
  readonly events: readonly string[];
  readonly inputFields: readonly string[];
  readonly scopes: readonly Scope[];
}

export interface ContextItem {
  readonly id: string;
  readonly content: string;
  readonly scope: Scope;
}

export interface TokenizerIdentity {
  readonly id: string;
  readonly revision: string;
}

export interface ModelTarget {
  readonly id: string;
  readonly tokenizer: TokenizerIdentity;
}

export interface ProviderBlock {
  readonly installationId: string;
  readonly items: readonly ContextItem[];
  readonly text: string;
}

export interface FrozenModelInput {
  readonly requestId: string;
  readonly target: ModelTarget;
  readonly rendererRevision: string;
  readonly baseline: readonly string[];
  readonly blocks: readonly ProviderBlock[];
  readonly context: string;
  readonly payload: string;
}

export interface Measurement {
  readonly snapshot: FrozenModelInput;
  readonly tokenizer: TokenizerIdentity;
  readonly rendererRevision: string;
  readonly fullInputTokens: number;
  readonly contextContainerTokens: number;
  readonly providerBlockTokens: Readonly<Record<string, number>>;
}

export type DispatchDisposition =
  | { readonly kind: "submitted"; readonly submission: string }
  | { readonly kind: "not_submitted" | "unknown"; readonly reason: string };

export interface ModelAdapter {
  readonly exactAccounting: boolean;
  readonly residency: "removable" | "append_only" | "unknown";
  readonly rendererRevision: string;
  render(
    requestId: string,
    target: ModelTarget,
    baseline: readonly string[],
    blocks: readonly { installationId: string; items: readonly ContextItem[] }[],
  ): FrozenModelInput;
  count(input: FrozenModelInput): Promise<Measurement>;
  handoff(input: FrozenModelInput): { readonly disposition: Promise<DispatchDisposition> };
}

export type HostEvent =
  | {
      readonly sessionId: string;
      readonly sequence: number;
      readonly eventId: string;
      readonly type: "message.received";
      readonly data: { readonly messageText: string };
      readonly truncations: readonly { readonly field: string; readonly reason: string }[];
    }
  | {
      readonly sessionId: string;
      readonly sequence: number;
      readonly eventId: string;
      readonly type: "session.ended";
      readonly data: Record<string, never>;
      readonly truncations: readonly { readonly field: string; readonly reason: string }[];
    };

export interface NegotiatedConnection {
  readonly connectionId: string;
  readonly profiles: readonly string[];
  readonly grants: Grants;
}

export interface ContextClient {
  readonly negotiated: NegotiatedConnection;
  readonly state: "ready" | "closing" | "closed";
  onClosed(listener: (closure: { connectionId: string; reason: string }) => void): () => void;
  close(opts?: { drainTimeoutMs?: number }): Promise<void>;
}

export interface AttemptResult {
  readonly kind: "submitted" | "not_submitted" | "unknown";
  readonly modelRequestId: string;
}

export interface HostSession {
  readonly sessionId: string;
  notify(event: HostEvent): void;
  dispatch(
    input: {
      readonly target: ModelTarget;
      readonly baseline: readonly string[];
      readonly currentInput: { readonly currentTask?: string };
      readonly causeEventIds: readonly string[];
      readonly inputLimit: number;
      readonly contextLimit: number;
      readonly reservedOutputTokens: number;
    },
    opts: { readonly signal?: AbortSignal; readonly deadlineMs: number },
  ): Promise<AttemptResult>;
  end(): Promise<void>;
}

export interface ContextHost {
  openSession(binding: { readonly sessionId: string; readonly scope: Scope }): HostSession;
  close(opts?: { drainTimeoutMs?: number }): Promise<void>;
}

export interface MessageTransport {
  close(): Promise<void>;
}

export declare class ConfigurationError extends Error {
  readonly code: string;
}

export declare function createContextHost(opts: {
  readonly providers: readonly {
    readonly installationId: string;
    readonly client: ContextClient;
    readonly order: number;
    readonly maxTokens: number;
    readonly maxItems: number;
    readonly maxBytes: number;
    readonly timeoutMs: number;
    readonly required: boolean;
  }[];
  readonly adapter: ModelAdapter;
  readonly limits?: { readonly maxSessions?: number; readonly dispositionTimeoutMs?: number };
}): ContextHost;

export declare function connectProcess(opts: {
  readonly command: string;
  readonly args: readonly string[];
  readonly cwd: string;
  readonly env: Readonly<Record<string, string>>;
  readonly killTimeoutMs?: number;
  readonly maxStderrBytes?: number;
  readonly stderr?: (chunk: Uint8Array) => void;
}): Promise<MessageTransport>;

export declare function connectClient(
  manifest: Manifest,
  transport: MessageTransport,
  offer: {
    readonly versions: readonly string[];
    readonly installationId: string;
    readonly host: { readonly name: string; readonly version: string };
    readonly capabilities: {
      readonly boundaries: readonly string[];
      readonly profiles: readonly string[];
      readonly residency: "removable" | "append_only";
    };
    readonly grants: Grants;
    readonly limits: { readonly maxFrameBytes: number; readonly maxInflightResolves: number };
  },
  opts?: { readonly initializeTimeoutMs?: number },
): Promise<ContextClient>;

export declare const manifestMapping: { fromWire(raw: unknown): Manifest };
export declare const grantsMapping: { fromWire(raw: unknown): Grants };
