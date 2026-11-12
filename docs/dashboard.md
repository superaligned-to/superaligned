# Dashboard and desktop app

A read-only dashboard over the HTTP API: overview, memories, activity, ingestion and the 3D graph.

```bash
pnpm install --frozen-lockfile
pnpm --filter bfm-ui build
pnpm --filter bfm-ui start -- --url http://127.0.0.1:8787
```

Open <http://127.0.0.1:8790>. The macOS app in `apps/desktop` wraps it with a menu-bar icon and a quick recall shortcut.
