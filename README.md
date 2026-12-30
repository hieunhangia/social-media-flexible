# flexible-social-dl

Single-binary local high-speed social media downloader (Facebook, Instagram, TikTok) built with Rust (`axum` + `tokio` + `reqwest` + `rusqlite` + `rust-embed`), sidecars (`yt-dlp`, `ffmpeg`), an embedded vanilla HTML/CSS/JS Web UI, and a cross-browser MV3 extension (Chromium & Firefox).

## Architecture
- **Core server:** Single Rust binary embedding the Web UI via `rust-embed`, storing job history in SQLite (`rusqlite` bundled), and streaming media with segmented HTTP downloads and lossless `ffmpeg` remuxing.
- **Sidecars:** `yt-dlp` (metadata/extraction fallback) and `ffmpeg` (lossless audio/video remux).
- **Clients:** Embedded Web UI served at `/` and an MV3 browser extension under `extension/` for Chromium & Firefox.

## Sidecar Binaries
Place `yt-dlp` and `ffmpeg` (or `yt-dlp.exe` and `ffmpeg.exe` on Windows) either:
1. Inside a `bin/` folder next to the `flexible-social-dl` executable (auto-discovered at startup), or
2. Anywhere on your system `PATH`.

To override auto-discovery, set explicit paths with `YTDLP_PATH` and `FFMPEG_PATH` in `.env`.

## Run Locally & Configuration
Copy `.env.example` to `.env` and adjust as needed:
- `API_TOKEN` — bearer token protecting `/api/*` endpoints (default: `change-me-local-token`).
- `DOWNLOAD_DIR` — directory where downloaded media files are saved (default: `downloads`).
- `PORT` — HTTP listening port (default: `8787`).

Start the server:
```bash
cargo run
```
Open `http://127.0.0.1:8787`. On startup and graceful shutdown (`Ctrl+C` / `SIGTERM`), active jobs are canceled cleanly and leftover temporary files (`.part`, `.remuxing.`, split-track temps) are removed.

## Install Browser Extension
- **Chrome / Edge / Brave:** Open `chrome://extensions` -> enable **Developer mode** -> **Load unpacked** -> select `extension/`.
- **Firefox (128+):** Open `about:debugging#/runtime/this-firefox` -> **Load Temporary Add-on...** -> select `extension/manifest.json`.
- **Permissions:** After installing, grant the extension host permissions for your local server (`http://127.0.0.1:8787/*`) and supported social sites when prompted (or in the browser's extension permissions settings). Configure the server URL and `API_TOKEN` in the extension popup/options.

## Package Releases
Use the packaging script to build release archives in `dist/` (excludes `extension/*.test.mjs`):
```bash
bash scripts/package-release.sh [linux|windows|all]
```
- `linux` (default): builds `target/release/flexible-social-dl` and creates `dist/flexible-social-dl-<version>-linux-x86_64.tar.gz`.
- `windows`: requires `cargo-xwin`, cross-compiles `x86_64-pc-windows-msvc`, and creates `dist/flexible-social-dl-<version>-windows-x86_64.zip` (via `zip` or `python3 -m zipfile`).
- `all`: builds and packages both targets.
