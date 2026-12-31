# social-media-flexible

Công cụ tải video và ảnh tốc độ cao từ YouTube, Facebook, Instagram, TikTok và các luồng HLS/DASH. Mã nguồn được tổ chức thành **Cargo workspace 3 crate dùng chung 100% engine tải lõi**:

- **`crates/core` (`smf-core`)**: Toàn bộ engine dùng chung — HLS 12-luồng pipe trực tiếp vào `ffmpeg` (không `.segments.ts`, không pass 2 `+faststart`), bộ tải đa luồng 8 kết nối, trình trích xuất `yt-dlp` / `gallery-dl` / `deno`, giải mã mã `smf1:...` từ extension, SQLite, và `LocalFileStorage` atomic `rename()`. Không chứa mã xác thực, HTTP server hay GUI.
- **`crates/server` (`smf-server`, bin `social-media-flexible`)**: Bản triển khai Docker Compose / VPS (1 container duy nhất), có xác thực `API_TOKEN`, CORS, link tải ký số HMAC hết hạn 1 giờ, nhúng sẵn SPA React/TypeScript (`web/dist/`).
- **`crates/desktop` (`smf-desktop`, bin `social-media-flexible`)**: Ứng dụng cửa sổ native siêu nhẹ cho **Linux (Wayland & X11)** và **Windows**, dựng bằng `iced 0.14` (`tiny-skia` software renderer, không cần GPU driver / WebView nặng). **Không có logic API key hay bảo mật** — mở file là dùng ngay (portable hoàn toàn), lưu toàn bộ dữ liệu vào thư mục `data/` cạnh file chạy và tải trực tiếp từ CDN (0 độ trễ chặng VPS).

## Ứng dụng Desktop native (`social-media-flexible` — Wayland / X11 / Windows)

- **Portable hoàn toàn, không cần API token:** Toàn bộ dữ liệu của ứng dụng nằm gọn trong một thư mục **`data/` cạnh file chạy**: `data/settings.json` (cấu hình), `data/desktop_jobs.db` (lịch sử tải), `data/downloads/` (thư mục tải mặc định, file được giữ vĩnh viễn và tự đổi tên `video (2).mp4` nếu trùng tên; có thể đổi trong Cài đặt), và `data/tools/` (các công cụ phụ thuộc).
- **Nhận mọi dạng link & mã từ extension:** Dán URL Facebook / Instagram / TikTok / web (qua `yt-dlp`/`gallery-dl`), link `.m3u8`/`.mpd` (pipe thẳng vào `ffmpeg` đa luồng), link file trực tiếp `.mp4`/`.jpg`/... (8 kết nối), hoặc mã `smf1:...` sao chép từ nút **Copy mã để tải tại app trên máy** trên extension.
- **Bắt buộc tự kiểm tra & tải phụ thuộc vào thư mục `data/tools/`:** Ứng dụng Desktop chỉ đọc trực tiếp `ffmpeg`, `yt-dlp`, `gallery-dl`, `deno`, `bgutil-pot` (đuôi `.exe` trên Windows) và plugin trong thư mục **`data/tools/` cạnh file chạy**. Khi khởi chạy mà thiếu bất kỳ công cụ bắt buộc nào, app sẽ hiện màn hình thiết lập bắt buộc để tải và giải nén trực tiếp vào `<thư_mục_chứa_binary>/data/tools/` trước khi mở giao diện chính. Trên Windows không hiện cửa sổ console đen (`CREATE_NO_WINDOW`).

### Build binary Desktop

```bash
# Linux (Wayland + X11 native)
cargo build --release --offline --locked -p smf-desktop
./target/release/social-media-flexible

# Cross-compile Windows (.exe) từ Linux bằng cargo-xwin
cargo xwin build --release --offline --locked -p smf-desktop --target x86_64-pc-windows-msvc
# Output: target/x86_64-pc-windows-msvc/release/social-media-flexible.exe
```

> Lưu ý: Cả `smf-server` và `smf-desktop` đều xuất file binary tên `social-media-flexible` (hoặc `social-media-flexible.exe` trên Windows). Khi build trực tiếp cùng lúc cả hai trên cùng 1 máy, hãy tách lệnh `-p smf-server` / `-p smf-desktop` hoặc đặt `CARGO_TARGET_DIR` riêng để tránh ghi đè lẫn nhau trong `target/release/`.

## Kiến trúc Server (1 container Docker duy nhất)

1. **HLS Pipe-to-FFmpeg (giảm mạnh Disk I/O & xóa độ trễ ở 100%):**
   - Tải song song **12 luồng** với cửa sổ trượt **48 phân đoạn** và giới hạn bộ đệm RAM backpressure (`96 MiB`), tái sử dụng HTTP connection pool dùng chung.
   - Hỗ trợ cả HLS VOD thường lẫn HLS tách riêng hình & tiếng (`#EXT-X-MEDIA:TYPE=AUDIO`, tải song song 8 luồng video + 4 luồng audio).
   - Các phân đoạn MPEG-TS (bao gồm cả segment ngụy trang PNG/JPEG/GIF) được tự động gỡ header giả và **pipe thẳng vào `ffmpeg -f mpegts -fflags +genpts -i pipe:0 -c copy`** song song ngay lúc đang tải — không tạo file `.segments.ts` trung gian.
   - **Không dùng `-movflags +faststart`** cho file tải về, loại bỏ hoàn toàn pass đọc/ghi lại toàn bộ file MP4 lần 2 của FFmpeg.
2. **Lưu trữ nội bộ zero-copy ngay trong container (`/data`), không lưu lịch sử trên server:**
   - `TEMP_DIR` (`/data/work`) và `STORAGE_DIR` (`/data/files`) dùng chung **1 volume duy nhất (`app_data:/data`)** để chuyển file bằng syscall `rename()` nguyên tử (`< 1 ms`).
   - **Tách biệt hoàn toàn lịch sử tải:** `smf-server` không dùng SQLite; trạng thái tác vụ đang chạy chỉ nằm tạm trong RAM và tự động giải phóng sau khi hết hạn. Toàn bộ lịch sử tải được lưu hoàn toàn ở `localStorage` phía trình duyệt. Mỗi khi server khởi động lại, `/data/work` và `/data/files` được dọn sạch tự động.
   - **Lazy SIMD CRC32 (`crc32fast`)**: Tác vụ 1 file và chế độ Desktop không đọc lại file từ đĩa để tính CRC32.
   - Phục vụ file bằng stream `256 KiB`, hỗ trợ HTTP Range `206` và nén `.zip` stream trực tiếp.
3. **Tự động hết hạn 1 tiếng & dọn sạch 100% khi xóa container:**
   - Mọi link tải ký số HMAC-SHA256 (`/dl/file/...`, `/dl/archive/...`) hết hạn sau `FILE_TTL_SECONDS` (mặc định `3600s`) và trả HTTP `410 Gone`.
   - `docker compose down -v` xóa sạch toàn bộ container và dữ liệu.

## Triển khai Server bằng Docker Compose (hoặc Coolify)

```bash
cp .env.example .env
# Điền API_TOKEN và ALLOWED_ORIGINS
docker compose up -d --build
```

Xóa sạch toàn bộ container và dữ liệu:

```bash
docker compose down -v
```

Biến môi trường chính (xem [`.env.example`](.env.example)):

| Biến | Bắt buộc | Mặc định | Ý nghĩa |
| --- | --- | --- | --- |
| `API_TOKEN` | **Có** | *(trống)* | Mã bí mật bảo vệ API `/api/*` và ký link tải `/dl/*`. |
| `DATA_DIR` | Không | `/data` | Thư mục gốc chứa dữ liệu tạm trong container. |
| `TEMP_DIR` | Không | `/data/work` | Thư mục đệm tải tạm. |
| `STORAGE_DIR` | Không | `/data/files` | Thư mục lưu file hoàn chỉnh chờ tải trong 1 tiếng. |
| `FILE_TTL_SECONDS` | Không | `3600` | Thời hạn giữ file và link tải (giây). |
| `CLEANUP_INTERVAL_SECONDS` | Không | `60` | Chu kỳ quét dọn file hết hạn (giây). |
| `MAX_STORAGE_MB` | Không | `20480` | Giới hạn dung lượng tối đa (MB). |
| `ALLOWED_ORIGINS` | Nên đặt | *(trống)* | Danh sách origin HTTPS được phép CORS. |
| `PUBLIC_BASE_URL` | Không | *(trống)* | URL công khai của app cho link `/dl/*`. |

## Tải video YouTube ổn định (Desktop & VPS)

- **Chờ `available_at` & đồng bộ IPv4 (fix lỗi `403 Forbidden`):** YouTube thường gắn thời gian chờ quảng cáo trước khi phát (`available_at`) và khóa URL `googlevideo.com` theo IP. Engine tự động dùng `--force-ipv4` (tự fallback nếu mạng chỉ có IPv6), đợi tới `available_at + 1s`, hỗ trợ ghép luồng HLS tách hình/tiếng (`visionos`/`web_safari`) và tự động chuyển sang tải bằng `yt-dlp` gốc nếu CDN vẫn trả `403`.
- **Server / VPS (PO Token sidecar):** `docker-compose.yml` tích hợp sẵn container `bgutil-provider` (`brainicism/bgutil-ytdlp-pot-provider`) nội bộ (không mở port ra ngoài) cùng plugin trong `/etc/yt-dlp/plugins/bgutil-ytdlp-pot-provider.zip`. `smf-server` luôn kết nối cố định tới `http://bgutil-provider:4416`.
- **Cookie khi gặp video cần đăng nhập (Server & Desktop):**
  - **Server / VPS:** Khi gặp lỗi video cần đăng nhập (hoặc xác minh không phải bot), Web UI mở hộp thoại yêu cầu dán chuỗi `smfc1:...` sao chép từ extension. Cookie được **lưu lâu dài ở `localStorage` phía trình duyệt** (có thể xem/cập nhật/xóa trong mục **Cài đặt**) và tự động gửi kèm các lần kiểm tra/tải/thử lại tiếp theo. Phía máy chủ **không lưu trữ cookie** và chỉ dùng tạm trong bộ nhớ cho từng request (không ghi vào cache kiểm tra link dùng chung).
  - **Ứng dụng Desktop:** Phần cấu hình cookie trong **Cài đặt** chỉ còn 1 ô duy nhất để dán chuỗi `smfc1:...` xuất ra từ nút **Copy cookie tải video** trên extension (chỉ cần nhấn 1 lần để gom đầy đủ cookie tải video của YouTube, Facebook, Instagram, TikTok và trang hiện tại nếu có).

## Cài đặt tiện ích mở rộng (Extension)

```bash
node scripts/build-extension.mjs
```

- **Chrome / Edge / Brave / Chromium (MV3):** `chrome://extensions` → **Developer mode** → **Load unpacked** → `dist/chromium/`.
- **Firefox (128+):** `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on...** → `dist/firefox/manifest.json`.

## Phát triển Web UI (React + TypeScript + Vite)

```bash
npm --prefix web ci
npm --prefix web run dev        # Chạy dev server (proxy /api, /api/ws, /dl -> http://127.0.0.1:8787)
npm --prefix web run typecheck  # Kiểm tra TypeScript strict
npm --prefix web run test       # Chạy Vitest unit & component tests
npm --prefix web run build      # Build production vào web/dist/ (bắt buộc trước khi build smf-server)
```

## Chạy kiểm thử

```bash
npm --prefix web run typecheck
npm --prefix web run test
npm --prefix web run build
cargo test --offline --locked -p smf-core -p smf-server
cargo test --offline --locked -p smf-desktop
cargo clippy --all-targets --offline --locked -p smf-core -p smf-server -p smf-desktop -- -D warnings
node --test extension/*.test.mjs
```
