# social-media-flexible

Công cụ tải video và ảnh từ Facebook, Instagram, TikTok để bạn tự chạy trên VPS Linux của mình.

Toàn bộ phần máy chủ được gói gọn trong **1 file chạy Rust duy nhất** (dùng `axum`, `tokio`, `reqwest`, `rusqlite`, `rust-embed`), đi kèm sẵn các công cụ hỗ trợ tải media (`yt-dlp` có `curl_cffi`, `deno`, `gallery-dl`, `ffmpeg`), có sẵn giao diện web và tiện ích mở rộng (extension) cho cả trình duyệt nhân Chromium lẫn Firefox.

Dự án được thiết kế để triển khai nhanh bằng **Coolify** (Docker) trên VPS ARM64 (`aarch64`) hoặc AMD64 (`x86_64`), kết hợp với **Cloudflare Tunnel** để truy cập qua HTTPS an toàn.

## Cách hoạt động

- **Gọn nhẹ trong một file chạy:** Ứng dụng Rust nhúng sẵn giao diện web (từ thư mục `web/`) và lưu trạng thái các lượt tải vào cơ sở dữ liệu SQLite đặt tại `/data`.
- **Hai chế độ tải linh hoạt:**
  - *Tải trực tiếp (Direct lane):* Tải nhanh nhiều luồng với các link media trực tiếp, và có thể ghép hình/tiếng bằng `ffmpeg` mà không làm giảm chất lượng.
  - *Tải qua công cụ máy chủ (Server lane):* Dùng `yt-dlp` (có sẵn `curl_cffi` giả lập trình duyệt và `deno` chạy JavaScript) cùng `gallery-dl` (cài trong môi trường Python riêng tại `/app/venv`) để xử lý link bài viết, reels và album ảnh.
- **Tải file mượt, không tốn ổ cứng gấp đôi:** Hỗ trợ tải tiếp/tua video (HTTP Range) cho từng file lẻ, còn với album nhiều file sẽ được gom thành file `.zip` vừa nén vừa gửi thẳng về trình duyệt.
- **Tự động dọn dẹp:** Ứng dụng chạy định kỳ để xóa file hết hạn (`FILE_TTL_HOURS`) hoặc khi dung lượng vượt mức giới hạn (`MAX_STORAGE_MB`). Khi khởi động lại hoặc tắt server (`SIGTERM`), các tác vụ đang chạy dở sẽ được hủy gọn gàng và dọn sạch file tạm.
- **An toàn khi chạy:** Chạy trên nền Debian Trixie (`debian:trixie-slim`) thông qua `tini` với tài khoản không phải root (`appuser`, UID/GID `10001`). Không có khóa bí mật nào bị ghi cứng vào Docker image.

## Biến môi trường

Bạn cấu hình các biến này trong Coolify (xem thêm file mẫu [`.env.example`](.env.example)):

| Biến | Bắt buộc | Mặc định | Ý nghĩa |
| --- | --- | --- | --- |
| `API_TOKEN` | **Có** | *(không có)* | Mã bí mật để bảo vệ các API `/api/*`. Máy chủ sẽ không khởi động nếu để trống. Nên tạo bằng lệnh `openssl rand -hex 32`. |
| `ALLOWED_ORIGINS` | Nên đặt | *(trống)* | Danh sách các địa chỉ HTTPS được phép gọi API (cách nhau bằng dấu phẩy, ví dụ: `https://dl.example.com`). |
| `HOST` | Không | `0.0.0.0` | Địa chỉ mạng mà server lắng nghe bên trong container. |
| `PORT` | Không | `8787` | Cổng HTTP của server bên trong container. |
| `DOWNLOAD_DIR` | Không | `/data/downloads` | Thư mục lưu video/ảnh đã tải về. |
| `DB_PATH` | Không | `/data/social_media_flexible.db` | Đường dẫn tới file cơ sở dữ liệu SQLite. |
| `YTDLP_PATH` | Không | `/app/bin/yt-dlp` | Đường dẫn tới file chạy `yt-dlp`. |
| `GALLERY_DL_PATH` | Không | `/app/bin/gallery-dl` | Đường dẫn tới `gallery-dl` (liên kết từ `/app/venv/bin/gallery-dl`). |
| `FFMPEG_PATH` | Không | `ffmpeg` | Tên lệnh hoặc đường dẫn tới `ffmpeg`. |
| `DENO_PATH` | Không | `deno` | Tên lệnh hoặc đường dẫn tới `deno`. |
| `FILE_TTL_HOURS` | Không | `24` | Số giờ giữ lại file đã tải; quá thời gian này file sẽ tự động bị xóa. |
| `MAX_STORAGE_MB` | Không | `20480` | Giới hạn dung lượng (MB) cho thư mục `/data/downloads`; khi đầy sẽ ưu tiên xóa file cũ nhất. |
| `RUST_LOG` | Không | `info` | Mức độ ghi log (`info`, `debug`, `warn`...). |

## Triển khai trên Coolify

File `Dockerfile` hỗ trợ build sẵn cho cả `linux/arm64` (ví dụ Oracle Cloud Always Free Ampere A1) và `linux/amd64`.

1. **Tạo ứng dụng mới:** Trong Coolify, thêm resource mới và trỏ tới repository GitHub này.
2. **Chọn cách build:** Chọn **Dockerfile** (dùng file `Dockerfile` ở thư mục gốc; build nhiều tầng `rust:1-trixie` → `debian:trixie-slim` với `CARGO_BUILD_JOBS=2` để tiết kiệm RAM).
3. **Điền biến môi trường:** Thiết lập `API_TOKEN` (tạo bằng `openssl rand -hex 32`) và `ALLOWED_ORIGINS=https://<tên-miền-của-bạn>`. Các đường dẫn khác có thể giữ mặc định.
4. **Gắn ổ đĩa lưu dữ liệu:** Tạo một **Named Volume** gắn vào đường dẫn `/data` để giữ lại dữ liệu và file tải về sau mỗi lần cập nhật/deploy lại. Nếu bạn gắn thư mục trực tiếp từ máy chủ (bind mount), hãy cấp quyền ghi cho UID/GID `10001` (`appuser`).
5. **Cổng mạng & kiểm tra sức khỏe:**
   - Cổng mở (Exposed Port): `8787`
   - Đường dẫn kiểm tra (Healthcheck Path): `/api/health` (công khai, không cần `API_TOKEN`)
   - Lưu ý: Docker image đã cấu hình sẵn `HEALTHCHECK` tự động gọi `/api/health` mỗi 30 giây.
6. **Chạy và kiểm tra:** Sau khi deploy xong, mở giao diện web tại `https://<tên-miền-của-bạn>` hoặc gọi `GET /api/system/status` (kèm header `Authorization: Bearer <API_TOKEN>`) để chắc chắn cả 4 công cụ `yt_dlp`, `gallery_dl`, `ffmpeg`, `deno` đều báo `available: true`.
7. **Cập nhật công cụ tải:** Vì `/app/bin` và `/app/venv` thuộc quyền sở hữu của `appuser`, bạn có thể gọi `POST /api/system/update-ytdlp` để chạy `yt-dlp -U` ngay trong container đang chạy (lưu ý: nếu build lại image thì sẽ quay về bản đi kèm image).

## Thiết lập Cloudflare Tunnel

1. Mở phần quản lý tunnel trong **Cloudflare Zero Trust → Networks → Tunnels**.
2. Thêm một **Public Hostname** (ví dụ: `dl.example.com`), chọn kiểu dịch vụ **HTTP**, và trỏ tới reverse proxy của Coolify (hoặc địa chỉ nội bộ container ở cổng `8787`).
3. Đảm bảo đã bật **WebSockets** trên domain Cloudflare (mặc định có sẵn) để thanh tiến trình tải cập nhật trực tiếp qua `wss://<tên-miền-của-bạn>`.
4. Cloudflare sẽ tự lo HTTPS (TLS) và giữ nguyên hỗ trợ HTTP Range giúp tải file, tua video mượt mà.

> **Lưu ý bảo mật:** Luôn giữ bí mật `API_TOKEN` và tuyệt đối không đẩy file `.env` lên Git. Nếu muốn thêm một lớp bảo vệ cho tên miền công khai, bạn có thể bật Cloudflare Access cho giao diện web (lưu ý: cần cho phép các request API từ extension hoặc dùng service token nếu bật Access).

## Cài đặt tiện ích mở rộng (Extension)

Tiện ích mở rộng nằm trong thư mục `extension/`, giúp bạn bắt link media ngay khi lướt web và gửi về VPS để tải.

- **Chrome / Edge / Brave:** Mở `chrome://extensions` → bật **Chế độ dành cho nhà phát triển (Developer mode)** → bấm **Load unpacked** → chọn thư mục `extension/`.
- **Firefox (128+):** Mở `about:debugging#/runtime/this-firefox` → bấm **Load Temporary Add-on...** → chọn file `extension/manifest.json`.
- **Thiết lập lần đầu:**
  1. Bấm vào biểu tượng extension, điền **Server URL** là `https://<tên-miền-của-bạn>`.
  2. Dán `API_TOKEN` của bạn vào.
  3. Tùy chọn: bật **Tự động tải về thiết bị (Auto-download to device)** nếu muốn trình duyệt tự kéo file về thư mục Downloads ngay khi VPS tải xong.
  4. Cấp quyền truy cập cho `https://<tên-miền-của-bạn>/*` và các mạng xã hội được hỗ trợ khi trình duyệt hỏi.
