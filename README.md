# social-media-flexible

Công cụ tải video và ảnh tốc độ cao từ Facebook, Instagram, TikTok và các luồng HLS/DASH để bạn tự chạy trên VPS Linux — **gói gọn trong duy nhất 1 container Docker**.

Toàn bộ máy chủ API được biên dịch thành **1 file chạy Rust duy nhất** (`axum`, `tokio`, `reqwest`, `rusqlite`, `crc32fast`, `rust-embed`), đi kèm `yt-dlp`, `deno`, `gallery-dl`, `ffmpeg`, giao diện web nhúng sẵn và tiện ích mở rộng (extension) cho trình duyệt nhân Chromium & Firefox.

## Kiến trúc tốc độ cao (1 container Docker duy nhất)

1. **HLS Pipe-to-FFmpeg (giảm mạnh Disk I/O & xóa độ trễ ở 100%):**
   - Tải song song **12 luồng** với cửa sổ trượt **48 phân đoạn** và giới hạn bộ đệm RAM backpressure (`96 MiB`), tái sử dụng HTTP connection pool dùng chung.
   - Hỗ trợ cả HLS VOD thường lẫn HLS tách riêng hình & tiếng (`#EXT-X-MEDIA:TYPE=AUDIO`, tải song song 8 luồng video + 4 luồng audio).
   - Các phân đoạn MPEG-TS (bao gồm cả segment ngụy trang PNG/JPEG/GIF) được tự động gỡ header giả và **pipe thẳng vào `ffmpeg -f mpegts -fflags +genpts -i pipe:0 -c copy`** song song ngay lúc đang tải — không tạo file `.segments.ts` trung gian.
   - **Không dùng `-movflags +faststart`** cho file tải về (`Content-Disposition: attachment`), loại bỏ hoàn toàn pass đọc/ghi lại toàn bộ file MP4 lần 2 của FFmpeg. Khi segment cuối cùng xong, hệ thống chuyển trạng thái ngay sang **Đang ghép** và hoàn tất trong ~0.1–0.5 giây.
2. **Lưu trữ nội bộ zero-copy ngay trong container (`/data`):**
   - Không còn SeaweedFS/S3, không còn bước `"Đang tải lên kho"`, không còn copy qua mạng nội bộ Docker hay băm SHA-256 SigV4.
   - `TEMP_DIR` (`/data/work`), `STORAGE_DIR` (`/data/files`) và `DB_PATH` (`/data/social_media_flexible.db`) dùng chung **1 filesystem / 1 volume duy nhất (`app_data:/data`)**.
   - Khi tải/ghép xong, file được chuyển sang kho lưu trữ tạm bằng syscall **`rename()` nguyên tử (< 1 ms, 0 byte đọc/ghi)** (tự động fallback copy + atomic rename nếu chạy cross-device).
   - **Lazy SIMD CRC32:** Tác vụ 1 file không đọc lại file từ đĩa để tính CRC32; chỉ album nhiều file (hoặc khi người dùng chủ động tải `.zip`) mới tính CRC32 bằng `crc32fast` (SIMD phần cứng, buffer 256 KiB trong `spawn_blocking`).
   - Phục vụ file trực tiếp bằng buffer stream **256 KiB**, hỗ trợ tua/tải tiếp (`HTTP Range 206 Partial Content`) và nén `.zip` stream trực tiếp.
3. **Tự động hết hạn 1 tiếng & dọn sạch 100% khi xóa container:**
   - Mọi link tải ký số HMAC-SHA256 (`/dl/file/...`, `/dl/archive/...`) tự động hết hạn tại `expires_at_ms` (mặc định `3600s` = 1 tiếng) và trả HTTP `410 Gone`.
   - Retention Sweeper chạy khi khởi động và định kỳ mỗi `CLEANUP_INTERVAL_SECONDS` (mặc định `60s`) để xóa file hết hạn, file mồ côi quá hạn, dọn thư mục rỗng và ép giới hạn dung lượng `MAX_STORAGE_MB`.
   - **Cách ly hoàn toàn:** Chạy qua `docker compose down -v` (hoặc `docker rm -f <container>` khi không gắn bind mount ngoài) sẽ xóa sạch toàn bộ dữ liệu, file tạm và SQLite.

## Biến môi trường

Xem file mẫu [`.env.example`](.env.example):

| Biến | Bắt buộc | Mặc định | Ý nghĩa |
| --- | --- | --- | --- |
| `API_TOKEN` | **Có** | *(trống)* | Mã bí mật bảo vệ API `/api/*` và làm gốc dẫn xuất khóa ký link tải tạm `/dl/*`. Tạo bằng `openssl rand -hex 32`. |
| `DATA_DIR` | Không | `/data` | Thư mục gốc chứa toàn bộ dữ liệu trong container. |
| `TEMP_DIR` | Không | `/data/work` | Thư mục đệm tải tạm (cùng filesystem với `STORAGE_DIR` để `rename()` tức thì). |
| `STORAGE_DIR` | Không | `/data/files` | Thư mục lưu file hoàn chỉnh chờ tải trong 1 tiếng. |
| `DB_PATH` | Không | `/data/social_media_flexible.db` | Đường dẫn SQLite. |
| `FILE_TTL_SECONDS` | Không | `3600` | Thời hạn giữ file và link tải (giây, `60..=604800`). Mặc định `3600` = 1 tiếng. |
| `CLEANUP_INTERVAL_SECONDS` | Không | `60` | Chu kỳ quét dọn file hết hạn (giây, tối thiểu `10`). |
| `MAX_STORAGE_MB` | Không | `20480` | Giới hạn dung lượng tối đa (MB); khi vượt sẽ xóa tác vụ cũ nhất trước. |
| `ALLOWED_ORIGINS` | Nên đặt | *(trống)* | Danh sách origin HTTPS được phép CORS (cách nhau dấu phẩy). |
| `PUBLIC_BASE_URL` | Không | *(trống)* | URL công khai của app để gắn vào link `/dl/*` (để trống = trả URL tương đối). |
| `HOST` / `PORT` | Không | `0.0.0.0` / `8787` | Địa chỉ và cổng lắng nghe trong container. |
| `RUST_LOG` | Không | `info` | Mức log (`info`, `debug`, `warn`...). |

> Hệ thống kiểm tra tự động khi khởi động: `TEMP_DIR` và `STORAGE_DIR` không được trùng hoặc lồng nhau, và `DB_PATH` không được nằm trong `TEMP_DIR` hay `STORAGE_DIR`.

## Triển khai bằng Docker Compose (hoặc Coolify)

Stack tại [`docker-compose.yml`](docker-compose.yml) chỉ gồm **1 service `app`** duy nhất gắn **1 volume `app_data:/data`**:

```bash
cp .env.example .env
# Điền API_TOKEN và ALLOWED_ORIGINS
docker compose up -d --build
```

Xóa sạch toàn bộ container và dữ liệu:

```bash
docker compose down -v
```

- **Coolify:** Tạo resource loại **Docker Compose** (hoặc **Dockerfile**), trỏ vào repo GitHub này, điền `API_TOKEN`, `ALLOWED_ORIGINS`, và trỏ domain HTTPS / Cloudflare Tunnel vào cổng `8787`.
- **Kiểm tra trạng thái:** Gọi `GET /api/system/status` (kèm `Authorization: Bearer <API_TOKEN>`) để kiểm tra 4 công cụ `yt_dlp`, `gallery_dl`, `ffmpeg`, `deno` và `storage.healthy: true` (`provider: "local"`).
- **Kiểm tra sức khỏe:** `GET /api/health` công khai trả `{"status":"ok"}`.

## Cài đặt tiện ích mở rộng (Extension)

- Tạo 2 bản build sạch cho từng trình duyệt (không lỗi/cảnh báo manifest, tự loại file `*.test.mjs`):
  ```bash
  node scripts/build-extension.mjs
  ```
- **Chrome / Edge / Brave / Chromium (MV3):** `chrome://extensions` → bật **Developer mode** → **Load unpacked** → chọn thư mục `dist/chromium/` (hoặc chọn trực tiếp `extension/` khi dev nhanh).
- **Firefox (128+):** `about:debugging#/runtime/this-firefox` → **Load Temporary Add-on...** → chọn `dist/firefox/manifest.json` (sau khi cài, vào `about:addons` → chọn tiện ích → tab **Permissions** → bật **Access your data for all websites**).
- Extension hoạt động **không cần cấu hình** theo cơ chế **IDM Media Sniffer 3 lớp trên mọi trang web (`http://*/*`, `https://*/*`)**:
  1. Bắt thụ động stream HLS (`.m3u8`), DASH (`.mpd`), video/audio trực tiếp (đọc dung lượng thật qua `Content-Range`) bằng `webRequest` mà không đọc `Cookie`/`Authorization`.
  2. Phân tích sâu JSON/GraphQL trên Facebook, Instagram, TikTok (ghép sẵn cặp DASH HD+AUDIO, album ảnh gốc).
  3. Hiển thị thanh nổi kiểu IDM trên `<video>` và danh sách gọn ở góc dưới phải (tự ẩn khi chưa bắt được media).
- Khi bấm tải từ thanh nổi, drawer, popup hoặc menu chuột phải, extension sẽ chuyển hướng sang `https://social-media-flexible.hieunhangia.dpdns.org/capture#payload=...` để xem trước đầy đủ thông tin media và bấm **Tải ngay** (dùng chung `API_TOKEN` lưu trên trình duyệt của trang web).

## Chạy kiểm thử

```bash
cargo test --offline --locked
cargo clippy --all-targets --offline --locked -- -D warnings
node --test extension/*.test.mjs
```
