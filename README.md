# eternAI

A persistent, dual-model AI companion. One conversation, two devices:

- **Desktop (high power):** a large local model (llama.cpp `llama-server`) with a
  full 200k context, running behind the **gateway** — a Rust/axum service that
  owns the canonical conversation store, the Journal, memory, tool execution,
  TLS, and phone pairing.
- **Phone (edge):** a small model running on-device (Android) with an 8k
  window. When the gateway is reachable, the phone's prompts are served by the
  desktop model over the network; when it isn't, the edge model takes over and
  everything is queued for sync. The edge context is kept within the latest
  ~6k tokens of the desktop conversation so the handoff is seamless.

Both models share one harness (`etern-core`) so the sync protocol, token
budgets, Journal rendering, and tool contract cannot diverge between devices.

## Repository layout

```
crates/
  etern-core     Shared harness: conversation store, token budgets, Journal,
                 sync protocol, sandboxed tool runtime (read/write/list/grep/
                 web_search/fetch_page/remember)
  etern-gateway  Desktop gateway: TLS server, engine proxy, pairing, sync,
                 journal, tool execution, SearXNG-backed web search, page
                 fetch, image upload/store, Stable Diffusion image generation
  etern-ffi      UniFFI bindings that run the harness + edge tools on Android
apps/
  desktop        Tauri (React/TS) desktop app: chat UI, tool loop, pairing QR,
                 and the embedded gateway (one process is the whole host)
  android        Android app (Kotlin + native llama.cpp): edge model + harness
PLAN.md          The full design document (architecture, budgets, decisions)
```

## Prerequisites

- Rust (stable) and Node.js (for the desktop frontend)
- llama.cpp `llama-server` serving the desktop model on `http://localhost:8080`
- (Optional) SearXNG for `web_search`, e.g. at `http://127.0.0.1:5678`
- (Optional) A Stable Diffusion web UI (A1111-style `/sdapi/v1/txt2img`) for
  `generate_image`, assumed at `http://127.0.0.1:7860` unless `--sd=` says otherwise
- The image generator's sampling steps, CFG scale, sampler, scheduler, and
  appended prompt suffix are configurable in **Settings → Image generator** on
  desktop or in the Android app's **Settings → Image generator** page. These
  settings are shared through the gateway; a fixed sampler/scheduler overrides
  the server's last-used values so output stays consistent.
- (Optional) Vision: if your `llama-server` was started with a multimodal
  projector (`--mmproj`), attached images are sent to it as picture content
- (Optional) Tailscale — the gateway auto-advertises its Tailscale IP so the
  phone can pair over the tailnet when off the home network
- Android: JDK 17+, Android SDK, NDK (for the native llama.cpp build)

## Features

- **Images both ways:** attach pictures to prompts (vision-aware when the engine
  has a projector); the model can generate pictures with the `generate_image`
  tool. Every image in a transcript has a **Save** control — a file dialog on
  desktop, the `Pictures/eternAI` gallery folder on Android.
- **Journal:** daily (and sync) summaries live as text files in `Journal/`.
  Browse, read, and delete them from the desktop **Journal** tab or the Android
  app's **Settings → Journal**. Every sync mirrors the whole journal into the
  phone's sandbox, so the edge model can `grep` and read digests offline.
- **Memory editor:** `memory/MEMORY.md` — the companion's long-term memory — is
  readable and editable in the desktop **Settings → Memory** section and the
  Android app's **Settings → Memory** page. Saves keep a dated backup.
- **Desktop context cap:** **Settings → Desktop context size** limits how much
  conversation the app resends per prompt (8k–256k), so a long session cannot
  outrun the server's window.

## Build & run (desktop)

The desktop app is the whole host: it embeds the gateway in-process
(same ports, same data files, same protocol), so there is no separate
gateway step.

```bat
:: Windows desktop app (dev mode) — runs the gateway itself
run-desktop.bat
```

Manually:

```bat
cd apps\desktop
npm install
npm run tauri dev
```

The app boots its gateway against `C:\Users\phoenix` by default
(`etern.db`, `Journal/`, `memory/`, `images/`, `tls/`); set
`ETERN_DATA_DIR` to move it. Optional endpoints come from the
environment: `ETERN_SEARXNG` (defaults to `http://127.0.0.1:5678`),
`ETERN_ENGINE`, `ETERN_SD`.

The standalone gateway (`start-gateway.bat`) still exists and behaves
identically — run at most one of the two, since they share the port —
and the app's connection settings still let you point it at a gateway
on another machine.

The desktop app shows a pairing QR code (choose Local Wi-Fi or Tailscale);
scan it once with the Android app to pair.

Closing the window hides it to the system tray — the companion and its
embedded gateway keep running there. Left-click the tray icon (or use
*Show window*) to bring it back; *Exit* from the tray menu stops the
gateway and quits. `ETERN_CLOSE_TO_TRAY=0` restores close-means-quit.

## Tests

```bat
cargo test
```

## Notes

- The gateway generates its own self-signed TLS certificate on first start
  (`apps/desktop/tls/`); the phone trusts it via the pairing pin.
- Runtime data (conversation store `etern.db`, `Journal/`, `memory/`,
  `inbox/`, TLS keys, logs) is intentionally **not** committed — see
  `.gitignore`.
