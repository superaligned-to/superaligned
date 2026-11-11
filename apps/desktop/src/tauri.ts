export interface Status {
  state: "healthy" | "degraded" | "down";
  detail: string;
}

export interface Gpu {
  supported: boolean;
  adapter: string;
  agent: string;
  secure: boolean;
}

export interface Info {
  version: string;
  status: Status;
  api: string;
  dashboard: string;
  config_path: string;
  config_error: string | null;
  binary: string | null;
  shortcut: string;
  shortcut_error: string | null;
  gpu: Gpu | null;
}

export interface Hit {
  id: string;
  content: string;
}

export interface Recall {
  context: string;
  hits: Hit[];
  abstained: { similarity: number; floor: number } | null;
  searched: boolean;
}

interface GpuAdapter {
  info?: { vendor?: string; architecture?: string; description?: string };
}

interface GpuApi {
  requestAdapter(): Promise<GpuAdapter | null>;
}

declare global {
  interface Navigator {
    readonly gpu?: GpuApi;
  }

  interface Window {
    __TAURI__: {
      core: { invoke<T>(cmd: string, args?: Record<string, unknown>): Promise<T> };
      event: { listen(name: string, handler: () => void): Promise<() => void> };
    };
  }
}

export const invoke = <T>(cmd: string, args?: Record<string, unknown>): Promise<T> =>
  window.__TAURI__.core.invoke<T>(cmd, args);

export const listen = (name: string, handler: () => void): Promise<() => void> =>
  window.__TAURI__.event.listen(name, handler);

export const need = <T extends HTMLElement>(id: string, kind: new () => T): T => {
  const found = document.getElementById(id);

  if (found instanceof kind) {
    return found;
  }

  throw new Error(`missing #${id}`);
};

export const checkGpu = async (): Promise<Gpu> => {
  const base = { agent: navigator.userAgent, secure: window.isSecureContext };

  if (!navigator.gpu) {
    return { ...base, supported: false, adapter: "navigator.gpu is not defined" };
  }

  try {
    const adapter = await navigator.gpu.requestAdapter();

    if (!adapter) {
      return { ...base, supported: false, adapter: "no adapter" };
    }

    const info = adapter.info;
    const name = [info?.vendor, info?.architecture, info?.description].filter(Boolean).join(" ");

    return { ...base, supported: true, adapter: name || "adapter available" };
  } catch (error) {
    return { ...base, supported: false, adapter: error instanceof Error ? error.message : String(error) };
  }
};

export const errorText = (error: unknown): string => (error instanceof Error ? error.message : String(error));
