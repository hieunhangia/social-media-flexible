# flexible-social-dl

Single-binary local high-speed social media downloader (Facebook, Instagram, TikTok) built with Rust (`axum` + `tokio` + `reqwest` + `rusqlite` + `rust-embed`), sidecars (`yt-dlp`, `ffmpeg`), vanilla HTML/CSS/JS Web UI, and cross-browser MV3 Extension (Chromium & Firefox).

## Run Locally
```bash
cargo run
```
Open `http://127.0.0.1:8787`.

## Build Release Binaries
- **Linux:**
  ```bash
  cargo build --release
  ```
- **Windows (from Linux via `cargo-xwin`):**
  ```bash
  cargo xwin build --release --target x86_64-pc-windows-msvc
  ```

## Load Browser Extension
- **Chrome / Edge / Brave:** Open `chrome://extensions` -> Enable **Developer mode** -> **Load unpacked** -> select `extension/`.
- **Firefox (128+):** Open `about:debugging#/runtime/this-firefox` -> **Load Temporary Add-on...** -> select `extension/manifest.json`.
