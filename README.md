# flexible-social-dl

Self-hosted Linux VPS social media downloader (Facebook, Instagram, TikTok) built as a single Rust binary (`axum` + `tokio` + `reqwest` + `rusqlite` + `rust-embed`) with bundled media sidecars (`yt-dlp` with `curl_cffi`, `deno`, `gallery-dl`, `ffmpeg`), an embedded Web UI, and a cross-browser MV3 extension (Chromium & Firefox).

Designed to deploy directly via **Coolify** (Docker) on ARM64 (`aarch64`) or AMD64 (`x86_64`) servers behind a **Cloudflare Tunnel**.

## Architecture
- **Single-binary core:** Rust (`axum 0.8`, `tokio`, `reqwest 0.12` rustls) embeds the Web UI from `web/` via `rust-embed` and persists job state in SQLite (`rusqlite` bundled, stored under `/data`).
- **Dual-lane download engine:**
  - *Direct lane:* High-speed segmented HTTP downloads for direct media URLs with optional lossless `ffmpeg` remuxing.
  - *Server lane:* Sidecar extraction via standalone `yt-dlp` (with bundled `curl_cffi` TLS impersonation and `deno` JS runtime) and `gallery-dl` (installed in an isolated Python venv at `/app/venv`) for posts, reels, and image albums.
- **Delivery & streaming:** Serves individual outputs with HTTP Range support and streams multi-file album outputs as uncompressed `.zip` archives on the fly (no double-buffering on disk).
- **Retention & cleanup:** Background retention enforces `FILE_TTL_HOURS` and `MAX_STORAGE_MB`. On startup and graceful shutdown (`SIGTERM`), active jobs are canceled cleanly and temporary artifacts are removed.
- **Runtime security:** Runs on Debian Trixie (`debian:trixie-slim`) under `tini` as non-root `appuser` (UID/GID `10001`). No secrets are baked into the image.

## Environment Variables

Configure these in Coolify (see `.env.example` for a reference template):

| Variable | Required | Default | Description |
| --- | --- | --- | --- |
| `API_TOKEN` | **Yes** | *(none)* | Strong secret bearer token protecting `/api/*` endpoints. Server refuses to start if empty. Generate with `openssl rand -hex 32`. |
| `ALLOWED_ORIGINS` | Recommended | *(empty)* | Comma-separated HTTPS origins allowed by CORS (e.g. `https://dl.example.com`). |
| `HOST` | No | `0.0.0.0` | Interface address to bind inside the container. |
| `PORT` | No | `8787` | HTTP listening port inside the container. |
| `DOWNLOAD_DIR` | No | `/data/downloads` | Directory for downloaded media files. |
| `DB_PATH` | No | `/data/flexible_social_dl.db` | Path to the SQLite database file. |
| `YTDLP_PATH` | No | `/app/bin/yt-dlp` | Path to the standalone `yt-dlp` binary. |
| `GALLERY_DL_PATH` | No | `/app/bin/gallery-dl` | Path to the `gallery-dl` executable (symlinked from `/app/venv/bin/gallery-dl`). |
| `FFMPEG_PATH` | No | `ffmpeg` | Path or command name for `ffmpeg`. |
| `DENO_PATH` | No | `deno` | Path or command name for the `deno` JS runtime. |
| `FILE_TTL_HOURS` | No | `24` | Delete downloaded files older than this many hours. |
| `MAX_STORAGE_MB` | No | `20480` | Soft storage quota (MB) for `/data/downloads`; oldest files are evicted when exceeded. |
| `RUST_LOG` | No | `info` | `tracing` log filter (e.g. `info`, `debug`, `warn`). |

## Deploy on Coolify

The multi-stage `Dockerfile` builds natively for both `linux/arm64` (e.g. Oracle Cloud Always Free Ampere A1) and `linux/amd64`.

1. **Create Resource:** Add a new application in Coolify pointing to the GitHub repository.
2. **Build Pack:** Select **Dockerfile** (uses the root `Dockerfile`, multi-stage `rust:1-trixie` -> `debian:trixie-slim` with `CARGO_BUILD_JOBS=2`).
3. **Environment Variables:** Set `API_TOKEN` (generated with `openssl rand -hex 32`) and `ALLOWED_ORIGINS=https://<your-domain>`. Leave path variables at their defaults unless customizing mounts.
4. **Persistent Storage:** Add a **Named Volume** mounted at `/data`. This persists both the SQLite database and downloaded files across redeploys. If using a host bind mount instead, ensure it is writable by UID/GID `10001` (`appuser`).
5. **Networking & Healthcheck:**
   - Exposed Port: `8787`
   - Healthcheck Path: `/api/health` (public endpoint; does not require `API_TOKEN`)
   - Note: The image already declares a `HEALTHCHECK` polling `/api/health` every 30s.
6. **Deploy & Verify:** After deployment, authenticate to the Web UI at `https://<your-domain>` or query `GET /api/system/status` (with `Authorization: Bearer <API_TOKEN>`) to confirm `yt_dlp`, `gallery_dl`, `ffmpeg`, and `deno` all report `available: true`.
7. **Sidecar Updates:** `/app/bin` and `/app/venv` are owned by `appuser`, so `POST /api/system/update-ytdlp` runs `yt-dlp -U` inside the running container (reverts to the image's bundled version on rebuild).

## Cloudflare Tunnel Setup

1. Create or open your tunnel in **Cloudflare Zero Trust -> Networks -> Tunnels**.
2. Add a **Public Hostname** (e.g. `dl.example.com`) with service type **HTTP** pointing to your Coolify reverse proxy (or internal container network address on port `8787`).
3. Ensure **WebSockets** are enabled in your Cloudflare zone (default) so real-time job progress streams over `wss://<your-domain>`.
4. Cloudflare automatically terminates TLS and passes HTTP Range requests through for smooth browser downloads and media seeking.

> **Security:** Keep `API_TOKEN` secret and never commit `.env` files. For additional protection on a public hostname, you can optionally layer Cloudflare Access in front of the Web UI (note that browser extension API requests must be allowed or use a service token if Access is enabled).

## Install Browser Extension

The cross-browser MV3 extension lives under `extension/` and submits captured media links to your VPS server.

- **Chrome / Edge / Brave:** Open `chrome://extensions` -> enable **Developer mode** -> **Load unpacked** -> select `extension/`.
- **Firefox (128+):** Open `about:debugging#/runtime/this-firefox` -> **Load Temporary Add-on...** -> select `extension/manifest.json`.
- **Configure:**
  1. Open the extension popup/options and set **Server URL** to `https://<your-domain>`.
  2. Paste your `API_TOKEN`.
  3. Optionally enable **Auto-download to device** so completed VPS jobs are pulled automatically into your browser's Downloads folder.
  4. Grant host permissions for `https://<your-domain>/*` and supported social sites when prompted.
