# social-media-flexible

Công cụ tải video và ảnh tốc độ cao từ YouTube, Facebook, Instagram, TikTok và các luồng HLS/DASH. Mã nguồn được tổ chức thành **Cargo workspace 3 crate dùng chung 100% engine tải lõi**:

- **`crates/core` (`smf-core`)**: Toàn bộ engine dùng chung — HLS 12-luồng pipe trực tiếp vào `ffmpeg` (không `.segments.ts`, không pass 2 `+faststart`), bộ tải đa luồng 8 kết nối, trình trích xuất `yt-dlp` / `gallery-dl` / `deno`, SQLite (cho bản desktop), và `LocalFileStorage` atomic `rename()`. Không chứa mã xác thực, HTTP server hay GUI.
- **`crates/server` (`smf-server`, bin `social-media-flexible`)**: Bản triển khai Docker Compose / VPS với **đăng nhập Google OAuth 2.0 (PKCE)**, phiên `HttpOnly` cookie lưu trong **PostgreSQL**, phân quyền theo **Email Whitelist** & biến môi trường **`ADMIN_EMAILS`**, lịch sử tải và cookie mã hóa lưu theo từng tài khoản (không dùng `localStorage`), link tải ký số HMAC hết hạn 1 giờ, nhúng sẵn SPA React/TypeScript (`web/dist/`).
- **`crates/desktop` (`smf-desktop`, bin `social-media-flexible`)**: Ứng dụng cửa sổ native siêu nhẹ cho **Linux (Wayland & X11)** và **Windows**, dựng bằng `iced 0.14` (`tiny-skia` software renderer, không cần GPU driver / WebView nặng). **Không có logic đăng nhập hay bảo mật** — mở file là dùng ngay (portable hoàn toàn), lưu toàn bộ dữ liệu vào thư mục `data/` cạnh file chạy và tải trực tiếp từ CDN (0 độ trễ chặng VPS).

## Ứng dụng Desktop native (`social-media-flexible` — Wayland / X11 / Windows)

- **Portable hoàn toàn, không cần đăng nhập:** Dữ liệu ứng dụng nằm gọn trong thư mục **`data/` cạnh file chạy**: `data/settings.json` (cấu hình), `data/desktop_jobs.db` (lịch sử tải), và `data/tools/` (các công cụ phụ thuộc). Media được lưu mặc định vào thư mục **`downloads/` cạnh file chạy** (file được giữ vĩnh viễn và tự đổi tên `video (2).mp4` nếu trùng tên; có thể đổi trong Cài đặt).
- **Nhận mọi dạng link từ extension:** Dán URL Facebook / Instagram / TikTok / web (qua `yt-dlp`/`gallery-dl`), link `.m3u8`/`.mpd` (pipe thẳng vào `ffmpeg` đa luồng), hoặc link file trực tiếp `.mp4`/`.jpg`/... (8 kết nối) sao chép từ nút **Copy link tải trên máy** trên extension.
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

## Kiến trúc Server (Google OAuth + Whitelist + PostgreSQL)

1. **Xác thực thuần Google OAuth 2.0 (Authorization Code + PKCE):**
   - Guest chưa đăng nhập truy cập bất kỳ trang nào sẽ được chuyển hướng ngay tới `/login` với nút **Đăng nhập với Google**.
   - Phiên đăng nhập sử dụng cookie `smf_session` (`HttpOnly`, `SameSite=Lax`, `Secure` trên HTTPS) và chỉ lưu bản băm SHA-256 trong PostgreSQL.
   - Chỉ email Google đã xác minh nằm trong biến môi trường `ADMIN_EMAILS` hoặc bảng `whitelisted_emails` mới được truy cập. Nếu không nằm trong danh sách, hệ thống từ chối ngay và chỉ báo `"Không có quyền truy cập."`.
   - Tài khoản có email trong `ADMIN_EMAILS` sẽ thấy menu **Quản lý → Whitelist Email** dẫn tới `/admin/white-list-email` để thêm/xóa email. Xóa một email không phải admin sẽ thu hồi ngay mọi phiên đăng nhập đang hoạt động của email đó.
2. **Lưu trữ theo tài khoản bằng PostgreSQL (không dùng `localStorage`):**
   - Toàn bộ lịch sử tải (`jobs`) và cookie tải media (`user_cookies`, mã hóa AES-256-CBC + HMAC-SHA256 từ `SESSION_SECRET`) được lưu trong PostgreSQL theo `user_id` của tài khoản đăng nhập.
   - Mọi API và sự kiện WebSocket (`/api/ws`) đều cô lập nghiêm ngặt theo tài khoản.
   - Khi tệp media tạm thời trên đĩa hết hạn (`FILE_TTL_SECONDS`, mặc định `3600s`), server xóa tệp và xóa danh sách `output_files` nhưng **vẫn giữ lại bản ghi lịch sử tải** của tài khoản.
3. **HLS Pipe-to-FFmpeg & Lưu trữ nội bộ zero-copy (`/data`):**
   - Tải song song **12 luồng** với cửa sổ trượt **48 phân đoạn** và giới hạn bộ đệm RAM backpressure (`96 MiB`), pipe thẳng vào `ffmpeg -f mpegts -fflags +genpts -i pipe:0 -c copy` (không `.segments.ts`, không `-movflags +faststart`).
   - `TEMP_DIR` (`/data/work`) và `STORAGE_DIR` (`/data/files`) dùng chung volume `app_data:/data` để chuyển file bằng syscall `rename()` nguyên tử.
   - Mọi link tải ký số HMAC-SHA256 (`/dl/file/...`, `/dl/archive/...`) ký bằng `SESSION_SECRET`, hết hạn sau `FILE_TTL_SECONDS` và trả HTTP `410 Gone`.

## Triển khai Server bằng Docker Compose (hoặc Coolify)

```bash
cp .env.example .env
# Điền SESSION_SECRET, GOOGLE_CLIENT_ID, GOOGLE_CLIENT_SECRET, ADMIN_EMAILS, ALLOWED_ORIGINS
docker compose up -d --build
```

> `postgres` (`postgres:17-alpine`, không mở port ra ngoài) luôn được tích hợp sẵn trong `docker-compose.yml` giống `bgutil-provider`; `smf-server` tự động kết nối cố định tới `postgres://smf:smf@postgres:5432/smf`.

Trong Google Cloud Console, cấu hình Authorized redirect URI:

```text
https://<your-domain>/api/auth/google/callback
```

Biến môi trường chính (xem [`.env.example`](.env.example)):

| Biến | Bắt buộc | Mặc định | Ý nghĩa |
| --- | --- | --- | --- |
| `SESSION_SECRET` | **Có** | *(trống)* | Khóa bí mật (tối thiểu 16 ký tự) ký OAuth state, link tải `/dl/*` và mã hóa cookie tài khoản. |
| `GOOGLE_CLIENT_ID` | **Có** | *(trống)* | OAuth 2.0 Client ID của Google. |
| `GOOGLE_CLIENT_SECRET` | **Có** | *(trống)* | OAuth 2.0 Client Secret của Google. |
| `GOOGLE_REDIRECT_URI` | Không | *(tự suy ra)* | Redirect URI callback cố định (tự dùng `PUBLIC_BASE_URL` hoặc host request nếu để trống). |
| `ADMIN_EMAILS` | Nên đặt | *(trống)* | Danh sách email admin ngăn cách bằng dấu phẩy. |
| `SESSION_TTL_SECONDS` | Không | `2592000` | Thời hạn phiên đăng nhập (giây, mặc định 30 ngày). |
| `DATA_DIR` | Không | `/data` | Thư mục gốc chứa dữ liệu tạm trong container. |
| `TEMP_DIR` | Không | `/data/work` | Thư mục đệm tải tạm. |
| `STORAGE_DIR` | Không | `/data/files` | Thư mục lưu file hoàn chỉnh chờ tải trong 1 tiếng. |
| `FILE_TTL_SECONDS` | Không | `3600` | Thời hạn giữ file và link tải (giây). |
| `CLEANUP_INTERVAL_SECONDS` | Không | `60` | Chu kỳ quét dọn file và phiên hết hạn (giây). |
| `MAX_STORAGE_MB` | Không | `20480` | Giới hạn dung lượng tối đa (MB). |
| `ALLOWED_ORIGINS` | Nên đặt | *(trống)* | Danh sách origin HTTPS được phép CORS. |
| `PUBLIC_BASE_URL` | Không | *(trống)* | URL công khai của app cho link `/dl/*` và OAuth callback. |

## Tải video YouTube ổn định (Desktop & VPS)

- **Chờ `available_at` & đồng bộ IPv4 (fix lỗi `403 Forbidden`):** Engine tự động dùng `--force-ipv4` (tự fallback nếu mạng chỉ có IPv6), đợi tới `available_at + 1s`, hỗ trợ ghép luồng HLS tách hình/tiếng và tự động chuyển sang tải bằng `yt-dlp` gốc nếu CDN vẫn trả `403`.
- **Server / VPS (PO Token sidecar):** `docker-compose.yml` tích hợp sẵn container `bgutil-provider` (`brainicism/bgutil-ytdlp-pot-provider`) nội bộ cùng plugin trong `/etc/yt-dlp/plugins/bgutil-ytdlp-pot-provider.zip`.
- **Cookie khi gặp video cần đăng nhập (Server & Desktop):**
  - **Server / VPS:** Khi gặp lỗi cần đăng nhập (hoặc xác minh không phải bot), Web UI mở hộp thoại yêu cầu dán chuỗi `smfc1:...` sao chép từ extension. Cookie được **mã hóa và lưu theo tài khoản đăng nhập trong PostgreSQL** (có thể cập nhật/xóa trong mục **Cài đặt**) và tự động áp dụng cho mọi lần kiểm tra/tải/thử lại của tài khoản đó.
  - **Ứng dụng Desktop:** Phần cấu hình cookie trong **Cài đặt** nhận chuỗi `smfc1:...` xuất ra từ nút **Copy cookie tải video** trên extension.

## Cài đặt tiện ích mở rộng (Extension)

- **Chrome (MV3):** `chrome://extensions` → **Developer mode** → **Load unpacked** → `chromium-extension/`.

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
node --test chromium-extension/*.test.mjs
```
