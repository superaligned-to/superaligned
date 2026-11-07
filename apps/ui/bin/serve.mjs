import { createReadStream } from "node:fs";
import { stat } from "node:fs/promises";
import { createServer, request as httpRequest } from "node:http";
import { request as httpsRequest } from "node:https";
import { extname, join, normalize, resolve, sep } from "node:path";

const READ_PATHS = new Set([
  "/v1/overview",
  "/v1/health",
  "/v1/count",
  "/v1/alerts",
  "/v1/diagnostics",
  "/v1/settings",
  "/v1/namespaces",
  "/v1/memories",
  "/v1/get",
  "/v1/graph",
  "/v1/activity",
  "/v1/recall-journal",
  "/v1/ingest-health",
  "/v1/ingest-journal",
  "/v1/janitor/runs",
  "/v1/janitor/run",
  "/v1/rule-proposals",
  "/v1/changes",
]);

const READ_POSTS = new Set(["/v1/search", "/v1/recall"]);

const FORWARDED_HEADERS = ["accept", "content-type", "content-length"];

const MAX_BODY = 1_000_000;

const MIME = {
  ".html": "text/html; charset=utf-8",
  ".js": "text/javascript; charset=utf-8",
  ".css": "text/css; charset=utf-8",
  ".json": "application/json; charset=utf-8",
  ".svg": "image/svg+xml",
  ".png": "image/png",
  ".woff2": "font/woff2",
  ".woff": "font/woff",
  ".ico": "image/x-icon",
  ".txt": "text/plain; charset=utf-8",
  ".map": "application/json; charset=utf-8",
};

export function isReadRoute(method, pathname) {
  if (method === "GET" || method === "HEAD") {
    return READ_PATHS.has(pathname);
  }

  return method === "POST" && READ_POSTS.has(pathname);
}

function sendJson(res, status, body) {
  const text = JSON.stringify(body);

  res.writeHead(status, {
    "content-type": "application/json; charset=utf-8",
    "content-length": Buffer.byteLength(text),
  });
  res.end(text);
}

function forward(req, res, url, target) {
  if (!isReadRoute(req.method, url.pathname)) {
    sendJson(res, 405, { error: `memory-ui is read-only: ${req.method} ${url.pathname} is not forwarded` });
    return;
  }

  const headers = { host: target.host };

  for (const name of FORWARDED_HEADERS) {
    const value = req.headers[name];

    if (typeof value === "string") {
      headers[name] = value;
    }
  }

  const declared = Number(req.headers["content-length"] ?? 0);

  if (declared > MAX_BODY) {
    sendJson(res, 413, { error: "request body too large" });
    return;
  }

  const send = target.protocol === "https:" ? httpsRequest : httpRequest;

  const upstream = send(
    {
      protocol: target.protocol,
      hostname: target.hostname,
      port: target.port,
      method: req.method,
      path: `${url.pathname}${url.search}`,
      headers,
    },
    (answer) => {
      const out = {};

      for (const [name, value] of Object.entries(answer.headers)) {
        if (name !== "set-cookie" && value !== undefined) {
          out[name] = value;
        }
      }

      res.writeHead(answer.statusCode ?? 502, out);
      answer.pipe(res);
    },
  );

  upstream.on("error", (error) => {
    if (!res.headersSent) {
      sendJson(res, 502, { error: `memory server unreachable at ${target.origin}: ${error.message}` });
    } else {
      res.destroy(error);
    }
  });

  res.on("close", () => {
    if (!res.writableFinished) {
      upstream.destroy();
    }
  });

  let received = 0;

  req.on("data", (chunk) => {
    received += chunk.length;

    if (received > MAX_BODY) {
      upstream.destroy();
      sendJson(res, 413, { error: "request body too large" });
      req.destroy();
      return;
    }

    upstream.write(chunk);
  });

  req.on("end", () => upstream.end());
}

async function fileOf(root, pathname) {
  let decoded;

  try {
    decoded = decodeURIComponent(pathname);
  } catch {
    return undefined;
  }

  if (decoded.includes("\0")) {
    return undefined;
  }

  const candidate = resolve(root, `.${normalize(`/${decoded}`)}`);

  if (candidate !== root && !candidate.startsWith(`${root}${sep}`)) {
    return undefined;
  }

  const info = await stat(candidate).catch(() => undefined);

  return info?.isFile() ? { path: candidate, size: info.size } : undefined;
}

async function serveStatic(req, res, url, root) {
  if (req.method !== "GET" && req.method !== "HEAD") {
    sendJson(res, 405, { error: "memory-ui serves files with GET and HEAD only" });
    return;
  }

  const asset = await fileOf(root, url.pathname);

  const fallback = asset === undefined && extname(url.pathname) === "";

  const file = asset ?? (fallback ? await fileOf(root, "/index.html") : undefined);

  if (file === undefined) {
    sendJson(res, 404, { error: `not found: ${url.pathname}` });
    return;
  }

  const immutable = file.path.startsWith(join(root, "assets") + sep);

  res.writeHead(200, {
    "content-type": MIME[extname(file.path)] ?? "application/octet-stream",
    "content-length": file.size,
    "cache-control": immutable ? "public, max-age=31536000, immutable" : "no-cache",
    "x-content-type-options": "nosniff",
  });

  if (req.method === "HEAD") {
    res.end();
    return;
  }

  createReadStream(file.path).pipe(res);
}

export function createUiServer({ dist, target }) {
  const root = resolve(dist);

  const upstream = new URL(target);

  return createServer((req, res) => {
    const url = new URL(req.url ?? "/", "http://memory-ui.local");

    if (url.pathname === "/v1" || url.pathname.startsWith("/v1/")) {
      forward(req, res, url, upstream);
      return;
    }

    serveStatic(req, res, url, root).catch((error) => {
      if (!res.headersSent) {
        sendJson(res, 500, { error: error instanceof Error ? error.message : "static file failure" });
      } else {
        res.destroy();
      }
    });
  });
}
