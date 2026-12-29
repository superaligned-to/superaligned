import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

const REFRESH_LEEWAY_MS = 300_000;
const CLOUD_ORIGINS = new Set(["https://platform.superaligned.to", "https://app.superaligned.to"]);

const sameCloudOrigin = (left: string, right: string): boolean => {
  const a = new URL(left).origin;
  const b = new URL(right).origin;
  return a === b || (CLOUD_ORIGINS.has(a) && CLOUD_ORIGINS.has(b));
};

interface CloudSession {
  readonly url: string;
  readonly token?: string;
  readonly refresh_token?: string;
  readonly expires_at?: number;
}

export type FetchLike = (input: string | URL | Request, init?: RequestInit) => Promise<Response>;

const readCloud = async (url: string): Promise<CloudSession | undefined> => {
  try {
    const raw = await readFile(join(homedir(), ".superaligned", "cloud.json"), "utf8");
    const cloud = JSON.parse(raw) as CloudSession;
    return sameCloudOrigin(cloud.url, url) ? cloud : undefined;
  } catch {
    return undefined;
  }
};

let refreshing: Promise<void> | undefined;

const refreshCloud = (url: string): Promise<void> => {
  const local = join(homedir(), ".local", "bin", "superaligned");
  refreshing ??= new Promise((resolve) => {
    execFile(existsSync(local) ? local : "superaligned", ["status", "--url", url], { windowsHide: true }, () => {
      refreshing = undefined;
      resolve();
    });
  });
  return refreshing;
};

const untilAborted = async (work: Promise<void>, signal: AbortSignal): Promise<void> => {
  signal.throwIfAborted();
  const aborted = Promise.withResolvers<never>();
  const abort = (): void => aborted.reject(signal.reason);
  signal.addEventListener("abort", abort);
  try {
    await Promise.race([work, aborted.promise]);
  } finally {
    signal.removeEventListener("abort", abort);
  }
};

const cloudToken = async (
  url: string,
  signal: AbortSignal | null | undefined,
  rejected?: string,
): Promise<string | undefined> => {
  const cloud = await readCloud(url);
  if (cloud?.refresh_token === undefined) {
    return cloud?.token;
  }
  const left = (cloud.expires_at ?? Number.POSITIVE_INFINITY) * 1000 - Date.now();
  const due = cloud.token === rejected || left <= REFRESH_LEEWAY_MS;
  if (!due) {
    return cloud.token;
  }
  const refreshed = refreshCloud(cloud.url);
  if (cloud.token !== rejected && left > 0) {
    return cloud.token;
  }
  await (signal ? untilAborted(refreshed, signal) : refreshed);
  return (await readCloud(url))?.token;
};

export const withCloudToken =
  (fetchImpl: FetchLike): FetchLike =>
  async (input, init) => {
    const url = String(input instanceof Request ? input.url : input);
    const send = (token: string | undefined): Promise<Response> => {
      const headers = new Headers(init?.headers);
      if (token !== undefined) {
        headers.set("authorization", `Bearer ${token}`);
      }
      return fetchImpl(input, { ...init, headers });
    };
    const signal = init?.signal ?? (input instanceof Request ? input.signal : undefined);
    const token = await cloudToken(url, signal);
    const res = await send(token);
    if (res.status !== 401 || token === undefined) {
      return res;
    }
    const next = await cloudToken(url, signal, token);
    return next === undefined || next === token ? res : send(next);
  };
