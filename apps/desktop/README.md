# BFM desktop

A Tauri 2 client for BFM (macOS first). It is a menu-bar app: a status icon, the dashboard, a quick recall popup and a hook probe window. It does not install hooks or the daemon; that stays with the `memory` CLI (`memory install`, `memory service`).

## Build

Needs Rust (the repo toolchain), Node.js and pnpm. The app is its own Cargo project in `src-tauri` and is not in the root workspace.

```bash
pnpm install --frozen-lockfile
pnpm dlx @tauri-apps/cli@2 build --debug --bundles app
```

Run it from `apps/desktop`. `beforeBuildCommand` builds `apps/ui` and the desktop pages (`pnpm run build:desktop-ui`). The `.app` lands in `src-tauri/target/<profile>/bundle/macos/memory.app`.

`pnpm check:desktop` runs fmt, clippy and the unit tests. It is not part of `check:all`.

## Architecture

- The main window starts on a local offline page. A poll thread calls `GET /v1/health` every `poll_secs` and classifies the result as healthy, degraded or down. Not down routes the window to the dashboard; down routes it back to the offline page, which has Start memory and Settings.
- The dashboard is `apps/ui/dist`, bundled as a resource and served by an embedded loopback HTTP server on a random port. It allows only `GET`/`HEAD` on `/v1/*` plus `POST /v1/recalls`, proxied to the daemon, and rejects foreign `Host` headers.
- Tray menu: Open dashboard, Quick recall, Start/Restart daemon, Hook probe, Settings, Quit.
- Quick recall is a frameless popup. The Rust side calls `POST /v1/recalls`; if BFM abstains it falls back to a memory search.
- On macOS the Dock icon is shown unless `show_dock = false` (a tray-only app).

## Security

- CSP on the app pages and on the embedded server.
- IPC capabilities are granted to the app's own windows only (`main`, `recall`, `log`, `gpu`). The dashboard origin has none.
- The opener plugin is limited to loopback and the docs URL. There is no shell plugin.
- Daemon start runs only the discovered `bfm` binary with fixed arguments (`service restart`, then `start`). Discovery order: `memory_bin` from the config, `~/.local/bin/bfm` then `memory`, `PATH` (`bfm` then `memory`).
- `api` and `dashboard` must be loopback URLs.

## Config

`desktop.toml` in the app config dir (`~/Library/Application Support/to.superaligned.bfm/`). `bfm upgrade` moves the folder over from `to.superaligned.memory`, and the app reads that folder until then. Missing file means defaults.

```toml
api = "http://127.0.0.1:8787"
dashboard = ""
namespace = ""
start_daemon = false
shortcut = "CmdOrCtrl+Shift+M"
show_dock = true
poll_secs = 5
memory_bin = ""
```

Settings opens the file, writing a template first if it does not exist.

## WebGPU

A hidden window checks `navigator.gpu` and reports an adapter to the shell. Dashboard pages without WebGPU get an in-page banner instead of a blank view.

## Test hooks

- `memory-desktop --selftest [prompt]` prints the status and a recall as JSON and exits 0 or 1, without opening a window.
- `BFM_DESKTOP_DUMP=<path>` writes the window, status, shortcut and WebGPU state as JSON once the GPU check reports.
- `BFM_DESKTOP_CONFIG=<path>` reads the config from that file.

## Updater

`tauri-plugin-updater` is behind the `updater` cargo feature and off by default. To enable it:

1. `pnpm dlx @tauri-apps/cli@2 signer generate` and keep the private key out of the repo.
2. Add the public key and the endpoint under `plugins.updater` in `tauri.conf.json` and set `bundle.createUpdaterArtifacts`.
3. Build with `--features updater` and `TAURI_SIGNING_PRIVATE_KEY` in the environment.
