import process from "node:process";
import { defineConfig, loadEnv } from "vite";
import type { ProxyOptions } from "vite";
import react from "@vitejs/plugin-react";
import tailwindcss from "@tailwindcss/vite";

import { proxyTarget, sameSite } from "./src/dev-proxy";

export default defineConfig(({ mode }) => {
  const env = loadEnv(mode, process.cwd(), "");
  const target = proxyTarget(env);
  const proxy: Record<string, ProxyOptions> = {
    "/v1": {
      target,
      changeOrigin: true,
      bypass: (req) => sameSite(req.headers),
    },
  };
  return {
    plugins: [react(), tailwindcss()],
    server: { host: "127.0.0.1", port: 5273, proxy, allowedHosts: ["memory.test"] },
    preview: { host: "127.0.0.1", port: 5273, proxy, allowedHosts: ["memory.test"] },
  };
});
