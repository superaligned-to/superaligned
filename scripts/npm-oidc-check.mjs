#!/usr/bin/env node
import { readFileSync } from "node:fs";

export const REGISTRY = "https://registry.npmjs.org";

export const exchangeUrl = (name, registry = REGISTRY) =>
  new URL(`/-/npm/v1/oidc/token/exchange/package/${name.replace("/", "%2f")}`, registry).href;

const claimsOf = (jwt) => {
  try {
    return JSON.parse(Buffer.from(jwt.split(".")[1] ?? "", "base64url").toString("utf8"));
  } catch {
    return {};
  }
};

const expected = (claims, env) => {
  const repo = claims.repository ?? env.GITHUB_REPOSITORY ?? "";
  const [org = "?", name = "?"] = repo.split("/");
  const ref = claims.workflow_ref ?? env.GITHUB_WORKFLOW_REF ?? "";
  const workflow = ref.split("@")[0].split("/").pop() || "?";
  const environment = claims.environment ?? env.NPM_ENVIRONMENT ?? "?";
  return `organization=${org} repository=${name} workflow=${workflow} environment=${environment}`;
};

export const diagnose = async ({ name, env, fetch, registry = REGISTRY }) => {
  const lines = [];
  if (!env.ACTIONS_ID_TOKEN_REQUEST_URL || !env.ACTIONS_ID_TOKEN_REQUEST_TOKEN) {
    lines.push("::error::No GitHub OIDC token available: the job needs permissions id-token: write");
    return { code: 1, lines };
  }
  const audience = `npm:${new URL(registry).hostname}`;
  const idUrl = new URL(env.ACTIONS_ID_TOKEN_REQUEST_URL);
  idUrl.searchParams.append("audience", audience);
  const idRes = await fetch(idUrl.href, {
    headers: { Accept: "application/json", Authorization: `Bearer ${env.ACTIONS_ID_TOKEN_REQUEST_TOKEN}` },
  });
  const idToken = idRes.ok ? (await idRes.json())?.value : undefined;
  if (!idToken) {
    lines.push(`::error::GitHub OIDC token request failed with HTTP ${idRes.status}`);
    return { code: 1, lines };
  }
  const claims = claimsOf(idToken);
  const want = expected(claims, env);
  lines.push(
    `OIDC claims: repository=${claims.repository} workflow_ref=${claims.workflow_ref} environment=${claims.environment}`,
  );
  const res = await fetch(exchangeUrl(name, registry), {
    method: "POST",
    headers: { Accept: "application/json", Authorization: `Bearer ${idToken}` },
  });
  const text = await res.text();
  let msg = text.trim();
  try {
    const body = JSON.parse(text);
    msg = body.message ?? body.error ?? (body.token ? "token issued" : msg);
  } catch {}
  lines.push(`npm OIDC exchange for ${name}: HTTP ${res.status} ${msg}`);
  if (res.ok) {
    return { code: 0, lines };
  }
  if (res.status === 404) {
    lines.push(
      `::error::npm has no trusted publisher for ${name} matching this run (${msg}). Expected trusted publisher: ${want}`,
    );
  } else if (res.status === 401) {
    lines.push(`::error::npm rejected the OIDC token for ${name} (${msg}). Expected trusted publisher: ${want}`);
  } else {
    lines.push(`::error::npm OIDC exchange for ${name} failed with HTTP ${res.status} (${msg})`);
  }
  return { code: 1, lines };
};

if (import.meta.url === `file://${process.argv[1]}`) {
  const { name } = JSON.parse(readFileSync("package.json", "utf8"));
  const { code, lines } = await diagnose({ name, env: process.env, fetch: globalThis.fetch });
  for (const line of lines) console.log(line);
  process.exit(code);
}
