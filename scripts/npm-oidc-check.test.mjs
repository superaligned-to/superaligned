import assert from "node:assert/strict";
import test from "node:test";
import { diagnose, exchangeUrl } from "./npm-oidc-check.mjs";

const b64 = (v) => Buffer.from(JSON.stringify(v)).toString("base64url");
const idToken = `${b64({ alg: "RS256" })}.${b64({
  repository: "superaligned-to/superaligned",
  workflow_ref: "superaligned-to/superaligned/.github/workflows/sdk-release-typescript.yml@refs/heads/main",
  environment: "npm",
})}.c2ln`;
const env = {
  ACTIONS_ID_TOKEN_REQUEST_URL: "https://gh.example/token?api-version=2.0",
  ACTIONS_ID_TOKEN_REQUEST_TOKEN: "gh-request-secret",
};

const mock = (status, body) => {
  const calls = [];
  const fetch = async (url, init) => {
    calls.push({ url, init });
    if (url.startsWith("https://gh.example/")) {
      return new Response(JSON.stringify({ value: idToken }), { status: 200 });
    }
    return new Response(JSON.stringify(body), { status });
  };
  return { calls, fetch };
};

test("the exchange endpoint matches the npm CLI", () => {
  assert.equal(
    exchangeUrl("@superaligned/sdk"),
    "https://registry.npmjs.org/-/npm/v1/oidc/token/exchange/package/@superaligned%2fsdk",
  );
});

test("a missing trusted publisher fails with the expected fields", async () => {
  const { calls, fetch } = mock(404, { message: "No trusted publisher configured" });
  const { code, lines } = await diagnose({ name: "@superaligned/sdk", env, fetch });
  assert.equal(code, 1);
  assert.match(calls[0].url, /audience=npm%3Aregistry\.npmjs\.org/);
  assert.equal(calls[1].url, exchangeUrl("@superaligned/sdk"));
  assert.equal(calls[1].init.method, "POST");
  assert.equal(calls[1].init.headers.Authorization, `Bearer ${idToken}`);
  assert.ok(lines.includes("npm OIDC exchange for @superaligned/sdk: HTTP 404 No trusted publisher configured"));
  const err = lines.filter((l) => l.startsWith("::error::"));
  assert.equal(err.length, 1);
  assert.match(err[0], /No trusted publisher configured/);
  assert.match(
    err[0],
    /organization=superaligned-to repository=superaligned workflow=sdk-release-typescript\.yml environment=npm/,
  );
  assert.ok(lines.every((l) => !l.includes(idToken) && !l.includes("gh-request-secret")));
});

test("a rejected token fails and a successful exchange never prints the npm token", async () => {
  const denied = await diagnose({
    name: "@superaligned/sdk",
    env,
    fetch: mock(401, { message: "claims mismatch" }).fetch,
  });
  assert.equal(denied.code, 1);
  assert.match(denied.lines.at(-1), /^::error::npm rejected the OIDC token .*claims mismatch.*environment=npm/);

  const ok = await diagnose({ name: "@superaligned/sdk", env, fetch: mock(200, { token: "npm_secret" }).fetch });
  assert.equal(ok.code, 0);
  assert.ok(ok.lines.every((l) => !l.includes("npm_secret") && !l.includes(idToken)));
});

test("a job without id-token permission fails clearly", async () => {
  const { code, lines } = await diagnose({ name: "@superaligned/sdk", env: {}, fetch: mock(200, {}).fetch });
  assert.equal(code, 1);
  assert.match(lines[0], /id-token: write/);
});
