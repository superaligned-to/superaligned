// @vitest-environment node
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer } from "node:http";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { afterAll, beforeAll, describe, expect, test } from "vitest";
import { createUiServer, isReadRoute } from "./serve.mjs";

const listen = (server) =>
  new Promise((done) => {
    server.listen(0, "127.0.0.1", () => done(`http://127.0.0.1:${server.address().port}`));
  });

const close = (server) =>
  new Promise((done) => {
    server.closeAllConnections();
    server.close(() => done());
  });

let dist;

let upstream;

let ui;

let uiUrl;

const seen = [];

beforeAll(async () => {
  dist = mkdtempSync(join(tmpdir(), "memory-ui-dist-"));
  mkdirSync(join(dist, "assets"));
  writeFileSync(join(dist, "index.html"), "<!doctype html><title>memory</title>");
  writeFileSync(join(dist, "assets", "app-abc.js"), "console.log(1)");
  writeFileSync(join(tmpdir(), "memory-ui-secret.txt"), "secret");

  upstream = createServer((req, res) => {
    let body = "";

    req.on("data", (chunk) => {
      body += chunk;
    });

    req.on("end", () => {
      seen.push({ method: req.method, url: req.url, headers: req.headers, body });
      res.writeHead(200, { "content-type": "application/json", "set-cookie": "sid=1", "x-next-cursor": "c2" });
      res.end(JSON.stringify({ ok: true, url: req.url }));
    });
  });

  const target = await listen(upstream);

  ui = createUiServer({ dist, target });
  uiUrl = await listen(ui);
});

afterAll(async () => {
  await close(ui);
  await close(upstream);
  rmSync(dist, { recursive: true, force: true });
  rmSync(join(tmpdir(), "memory-ui-secret.txt"), { force: true });
});

describe("the read-only forwarder", () => {
  test("forwards a read with its query and response headers, without cookies or credentials", async () => {
    const res = await fetch(`${uiUrl}/v1/memories?limit=5&search=rust`, {
      headers: { cookie: "a=b", authorization: "Bearer x", origin: "http://evil.test" },
    });

    expect(res.status).toBe(200);
    expect(res.headers.get("x-next-cursor")).toBe("c2");
    expect(res.headers.get("set-cookie")).toBeNull();
    expect(await res.json()).toEqual({ ok: true, url: "/v1/memories?limit=5&search=rust" });

    const last = seen.at(-1);

    expect(last?.headers.cookie).toBeUndefined();
    expect(last?.headers.authorization).toBeUndefined();
    expect(last?.headers.origin).toBeUndefined();
  });

  test("forwards search and recall bodies as reads", async () => {
    for (const path of ["/v1/search", "/v1/recall"]) {
      const res = await fetch(`${uiUrl}${path}`, {
        method: "POST",
        headers: { "content-type": "application/json" },
        body: JSON.stringify({ text: "postgres" }),
      });

      expect(res.status).toBe(200);
      expect(seen.at(-1)?.body).toBe('{"text":"postgres"}');
      expect(seen.at(-1)?.headers["content-type"]).toBe("application/json");
    }
  });

  test("refuses every write, admin route and unknown route with 405 and never reaches the server", async () => {
    const before = seen.length;

    for (const [method, path] of [
      ["POST", "/v1/write"],
      ["POST", "/v1/forget"],
      ["POST", "/v1/observe"],
      ["PUT", "/v1/settings"],
      ["POST", "/v1/janitor/apply"],
      ["POST", "/v1/purge"],
      ["POST", "/v1/maintain"],
      ["DELETE", "/v1/memories"],
      ["GET", "/v1/unknown"],
    ]) {
      const res = await fetch(`${uiUrl}${path}`, { method });

      expect(res.status, `${method} ${path}`).toBe(405);
      expect((await res.json()).error).toMatch(/read-only/);
    }

    expect((await fetch(`${uiUrl}/mcp`, { method: "POST" })).status).toBe(405);
    expect(seen.length).toBe(before);
  });

  test("names the route table it allows", () => {
    expect(isReadRoute("GET", "/v1/overview")).toBe(true);
    expect(isReadRoute("HEAD", "/v1/graph")).toBe(true);
    expect(isReadRoute("POST", "/v1/recall")).toBe(true);
    expect(isReadRoute("POST", "/v1/memories")).toBe(false);
    expect(isReadRoute("GET", "/v1/recall")).toBe(false);
  });

  test("reports an unreachable memory server as 502", async () => {
    const dead = createServer();

    const deadUrl = await listen(dead);

    await close(dead);

    const lonely = createUiServer({ dist, target: deadUrl });

    const lonelyUrl = await listen(lonely);

    const res = await fetch(`${lonelyUrl}/v1/overview`);

    expect(res.status).toBe(502);
    expect((await res.json()).error).toMatch(/unreachable/);

    await close(lonely);
  });
});

describe("the static dashboard", () => {
  test("serves built assets with their type and long caching", async () => {
    const res = await fetch(`${uiUrl}/assets/app-abc.js`);

    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toMatch(/text\/javascript/);
    expect(res.headers.get("cache-control")).toMatch(/immutable/);
    expect(await res.text()).toBe("console.log(1)");
  });

  test("falls back to index.html for app routes", async () => {
    const res = await fetch(`${uiUrl}/memories`);

    expect(res.status).toBe(200);
    expect(res.headers.get("content-type")).toMatch(/text\/html/);
    expect(res.headers.get("cache-control")).toBe("no-cache");
  });

  test("never serves files outside the build", async () => {
    for (const path of [
      "/../memory-ui-secret.txt",
      "/%2e%2e/memory-ui-secret.txt",
      "/assets/..%2f..%2fmemory-ui-secret.txt",
    ]) {
      const res = await fetch(`${uiUrl}${path}`);

      expect(await res.text(), path).not.toBe("secret");
    }
  });

  test("answers a missing asset with 404 rather than the app", async () => {
    const res = await fetch(`${uiUrl}/assets/missing.js`);

    expect(res.status).toBe(404);
  });

  test("refuses non-read methods on files", async () => {
    const res = await fetch(`${uiUrl}/index.html`, { method: "POST" });

    expect(res.status).toBe(405);
  });
});
