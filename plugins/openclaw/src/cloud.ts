import { execFile } from "node:child_process";
import { existsSync } from "node:fs";
import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

const REFRESH_LEEWAY_MS = 300_000;
const REFRESH_TIMEOUT_MS = 30_000;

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
    return new URL(cloud.url).origin === new URL(url).origin ? cloud : undefined;
  } catch {
    return undefined;
  }
};

let refreshing: Promise<void> | undefined;

const refreshCloud = (url: string): Promise<void> => {
  const local = join(homedir(), ".local", "bin", "superaligned");
  refreshing ??= new Promise((resolve) => {
    execFile(
      existsSync(local) ? local : "superaligned",
      ["status", "--url", url],
      { timeout: REFRESH_TIMEOUT_MS, windowsHide: true },
      () => {
        refreshing = undefined;
        resolve();
      },
    );
  });
  return refreshing;
};

const cloudToken = async (url: string, rejected?: string): Promise<string | undefined> => {
  const cloud = await readCloud(url);
  if (cloud?.refresh_token === undefined) {
    return cloud?.token;
  }
  const stale = (cloud.expires_at ?? Number.POSITIVE_INFINITY) * 1000 <= Date.now() + REFRESH_LEEWAY_MS;
  if (cloud.token !== rejected && !stale) {
    return cloud.token;
  }
  await refreshCloud(cloud.url);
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
    const token = await cloudToken(url);
    const res = await send(token);
    if (res.status !== 401 || token === undefined) {
      return res;
    }
    const next = await cloudToken(url, token);
    return next === undefined || next === token ? res : send(next);
  };
