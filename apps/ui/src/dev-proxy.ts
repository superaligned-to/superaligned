type Headers = Record<string, string | string[] | undefined>;

/** Reject cross-site browser requests instead of turning the dev server into a proxy. */
export const sameSite = (headers: Headers): false | undefined => {
  const site = headers["sec-fetch-site"];
  return site === undefined || site === "same-origin" || site === "none" ? undefined : false;
};

export const proxyTarget = (env: Record<string, string | undefined>): string =>
  env.BFM_URL ?? env.MEMORY_URL ?? "http://127.0.0.1:8787";
