# social-media-flexible

Công cụ tải video và ảnh từ Facebook, Instagram, TikTok để bạn tự chạy trên VPS Linux.

Toàn bộ máy chủ API được gói gọn trong **1 file chạy Rust duy nhất** (`axum`, `tokio`, `reqwest`, `aws-sdk-s3`, `rusqlite`, `rust-embed`), đi kèm `yt-dlp`, `deno`, `gallery-dl`, `ffmpeg`, giao diện web nhúng sẵn và tiện ích mở rộng (extension) cho trình duyệt nhân Chromium & Firefox.

Toàn bộ file media sau khi tải được đẩy thẳng lên **Object Storage chuẩn S3** — mặc định đi kèm container **SeaweedFS (`chrislusf/seaweedfs`)** ổn định, Apache 2.0, hỗ trợ multi-arch (`linux/amd64`, `linux/arm64`) và **TTL gốc theo giờ/phút** (`60m`). Mọi file và liên kết tải đều **tự động hết hạn sau đúng 1 tiếng (3600 giây)** và bị xóa tự động khỏi hệ thống.

> **Vì sao chọn SeaweedFS thay vì MinIO?** Phiên bản cộng đồng `minio/minio` đã ngừng bảo trì và bị gỡ khỏi Docker Hub. SeaweedFS có hơn 10 năm thực chiến, image Docker đa kiến trúc gọn nhẹ (`weed mini`), hỗ trợ S3 SigV4 đầy đủ, và đặc biệt hỗ trợ native TTL theo phút/giờ (`60m` / `1h`) trực tiếp ở tầng lưu trữ. Ngoài ra vì app giao tiếp qua chuẩn S3 (`aws-sdk-s3`), bạn có thể đổi sang bất kỳ kho S3 nào khác (RustFS, Garage, Cloudflare R2, AWS S3) chỉ bằng biến môi trường.

## Kiến trúc lưu trữ tạm 1 tiếng (3 lớp tự động)

1. **Vùng đệm tải tạm (`TEMP_DIR`, mặc định `/tmp/smf-work`):** Chỉ dùng trong lúc đang tải hoặc ghép hình/tiếng bằng `ffmpeg`. Ngay khi upload từng file lên Object Storage (stream `PutObject` với file `< 16 MiB`, Multipart Upload với file `≥ 16 MiB`), file tạm trên ổ đĩa cục bộ bị xóa ngay lập tức. Thư mục `/data` của container app chỉ chứa cơ sở dữ liệu SQLite (`social_media_flexible.db`).
2. **Liên kết tải tạm 1 tiếng (không lộ `API_TOKEN`):**
   - Mỗi tác vụ hoàn thành ghi nhận `expires_at_ms = completed_at_ms + FILE_TTL_SECONDS * 1000` (mặc định 1 tiếng).
   - **Chế độ 1 tên miền (mặc định, SeaweedFS nội bộ):** `/api/jobs/{id}/files/{index}/link` và `/api/jobs/{id}/archive/link` trả về link ký số HMAC-SHA256 (`/dl/file/...`, `/dl/archive/...`) có hạn đúng bằng thời gian còn lại. Hỗ trợ tua/tải tiếp (HTTP Range `206`) và nén `.zip` stream trực tiếp từ Object Storage.
   - **Chế độ 2 tên miền (có `S3_PUBLIC_ENDPOINT`):** App sinh trực tiếp **S3 SigV4 Presigned GET URL** với `X-Amz-Expires` bị khóa theo `expires_at_ms` để trình duyệt tải thẳng từ Object Storage.
   - Truy cập sau khi hết hạn sẽ nhận ngay HTTP `410 Gone`.
3. **3 lớp xóa tự động:**
   - **Lớp 1 — API & Link:** Mọi link ký số/presigned đều hết hạn tại `expires_at_ms` (`410 Gone`).
   - **Lớp 2 — Retention Sweeper trong app:** Chạy khi khởi động và định kỳ mỗi `CLEANUP_INTERVAL_SECONDS` (mặc định `60s`) để xóa object hết hạn, object mồ côi quá hạn, dọn multipart upload dở dang quá hạn, và ép giới hạn dung lượng `MAX_STORAGE_MB`. Nếu kho S3 tạm lỗi mạng, app **không xóa bản ghi SQLite** để tự thử lại ở chu kỳ sau.
   - **Lớp 3 — SeaweedFS Native TTL:** Container `seaweedfs-init` áp quy tắc `fs.configure -locationPrefix=/buckets/${S3_BUCKET}/ -ttl=${SEAWEEDFS_TTL_MINUTES}m -apply` (mặc định `60m`) để tự hủy object và thu hồi dung lượng ngay cả khi container app đang dừng.

## Biến môi trường

Xem file mẫu [`.env.example`](.env.example):

| Biến | Bắt buộc | Mặc định | Ý nghĩa |
| --- | --- | --- | --- |
| `API_TOKEN` | **Có** | *(trống)* | Mã bí mật bảo vệ API `/api/*` và làm gốc dẫn xuất khóa ký link tải tạm `/dl/*`. Tạo bằng `openssl rand -hex 32`. |
| `S3_ENDPOINT` | **Có** | *(trống)* | Địa chỉ nội bộ S3 API (khi dùng Compose: `http://seaweedfs:8333`). |
| `S3_ACCESS_KEY_ID` | **Có** | *(trống)* | Access Key cho Object Storage. |
| `S3_SECRET_ACCESS_KEY` | **Có** | *(trống)* | Secret Key cho Object Storage. |
| `S3_PUBLIC_ENDPOINT` | Không | *(trống)* | Địa chỉ HTTPS công khai của S3 để trả trực tiếp Presigned GET URL. Để trống nếu giữ SeaweedFS kín trong mạng Docker. |
| `S3_BUCKET` | Không | `smf-temp-downloads` | Tên bucket lưu file tạm. |
| `S3_REGION` | Không | `us-east-1` | Region ký chữ ký SigV4. |
| `S3_FORCE_PATH_STYLE` | Không | `true` | Dùng path-style URL (`endpoint/bucket/key`). |
| `S3_KEY_PREFIX` | Không | `jobs` | Tiền tố object key dùng cho lưu trữ và quét dọn. |
| `FILE_TTL_SECONDS` | Không | `3600` | Thời hạn giữ file và link tải (giây, `60..=604800`). Mặc định `3600` = 1 tiếng. |
| `CLEANUP_INTERVAL_SECONDS` | Không | `60` | Chu kỳ quét dọn object hết hạn của app (giây, tối thiểu `10`). |
| `SEAWEEDFS_TTL_MINUTES` | Không | `60` | TTL gốc của SeaweedFS cho bucket (phút), nên khớp với `FILE_TTL_SECONDS / 60`. |
| `MAX_STORAGE_MB` | Không | `20480` | Giới hạn dung lượng tối đa (MB); khi vượt sẽ xóa tác vụ cũ nhất trước. |
| `TEMP_DIR` | Không | `/tmp/smf-work` | Thư mục đệm tải tạm trước khi upload lên S3. |
| `DB_PATH` | Không | `/data/social_media_flexible.db` | Đường dẫn SQLite. |
| `ALLOWED_ORIGINS` | Nên đặt | *(trống)* | Danh sách origin HTTPS được phép CORS (cách nhau dấu phẩy). |
| `PUBLIC_BASE_URL` | Không | *(trống)* | URL công khai của app để gắn vào link `/dl/*` (để trống = trả URL tương đối). |
| `HOST` / `PORT` | Không | `0.0.0.0` / `8787` | Địa chỉ và cổng lắng nghe trong container. |
| `RUST_LOG` | Không | `info` | Mức log (`info`, `debug`, `warn`...). |

## Triển khai bằng Docker Compose (hoặc Coolify)

Stack đi kèm tại [`docker-compose.yml`](docker-compose.yml) gồm 3 service: `seaweedfs`, `seaweedfs-init` (cấu hình TTL `60m`), và `app`.

```bash
cp .env.example .env
# Điền API_TOKEN, S3_ACCESS_KEY_ID, S3_SECRET_ACCESS_KEY và ALLOWED_ORIGINS
docker compose up -d --build
```

- **Coolify:** Tạo resource loại **Docker Compose**, trỏ vào repo GitHub này, điền các biến bắt buộc (`API_TOKEN`, `S3_ACCESS_KEY_ID`, `S3_SECRET_ACCESS_KEY`, `ALLOWED_ORIGINS`), và trỏ domain HTTPS / Cloudflare Tunnel vào cổng `8787` của service `app`.
- **Bảo mật mạng:** Service `seaweedfs` không mở port ra host — chỉ kết nối nội bộ qua mạng Docker `smf-net`. Nếu muốn browser tải thẳng từ SeaweedFS qua presigned URL, hãy tạo thêm 1 hostname HTTPS trỏ tới `seaweedfs:8333` rồi điền vào `S3_PUBLIC_ENDPOINT`.
- **Kiểm tra trạng thái:** Gọi `GET /api/system/status` (kèm `Authorization: Bearer <API_TOKEN>`) để kiểm tra 4 công cụ `yt_dlp`, `gallery_dl`, `ffmpeg`, `deno` và `storage.healthy: true`.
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
# Unit & integration test offline (dùng InMemoryObjectStorage)
cargo test --offline
cargo clippy --all-targets --offline -- -D warnings
node --test extension/*.test.mjs

# Kiểm thử tích hợp trực tiếp với SeaweedFS thật
TEST_S3_ENDPOINT=http://127.0.0.1:8333 \
TEST_S3_BUCKET=smf-temp-downloads \
TEST_S3_ACCESS_KEY_ID=... \
TEST_S3_SECRET_ACCESS_KEY=... \
cargo test --test s3_integration -- --nocapture
```
