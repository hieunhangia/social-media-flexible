FROM node:22-slim AS web-builder

WORKDIR /web
COPY web/package.json web/package-lock.json ./
RUN npm ci
COPY web/ ./
RUN npm run build

FROM denoland/deno:bin AS deno-bin

FROM rust:1-trixie AS builder

WORKDIR /build
ENV CARGO_BUILD_JOBS=2

COPY Cargo.toml Cargo.lock ./
COPY crates/core/Cargo.toml crates/core/Cargo.toml
COPY crates/server/Cargo.toml crates/server/Cargo.toml
COPY crates/desktop/Cargo.toml crates/desktop/Cargo.toml
RUN mkdir -p crates/core/src crates/server/src crates/desktop/src \
    && : > crates/core/src/lib.rs \
    && : > crates/server/src/lib.rs \
    && printf 'fn main() {}\n' > crates/server/src/main.rs \
    && printf 'fn main() {}\n' > crates/desktop/src/main.rs \
    && cargo build --release --locked -p smf-server

COPY crates/core ./crates/core
COPY crates/server ./crates/server
COPY --from=web-builder /web/dist ./web/dist
RUN touch crates/core/src/lib.rs crates/server/src/lib.rs crates/server/src/main.rs \
    && cargo build --release --locked -p smf-server

FROM debian:trixie-slim AS runtime

ARG TARGETARCH

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        ffmpeg \
        python3 \
        python3-venv \
        tini \
    && rm -rf /var/lib/apt/lists/*

COPY --from=deno-bin /deno /usr/local/bin/deno
RUN chmod 755 /usr/local/bin/deno

RUN groupadd --gid 10001 appuser \
    && useradd --uid 10001 --gid 10001 --home-dir /app --no-create-home --shell /usr/sbin/nologin appuser

RUN set -eu; \
    arch="${TARGETARCH:-$(dpkg --print-architecture)}"; \
    case "${arch}" in \
        arm64) ytdlp_url="https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64" ;; \
        amd64) ytdlp_url="https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux" ;; \
        *) echo "Unsupported TARGETARCH: ${arch}" >&2; exit 1 ;; \
    esac; \
    mkdir -p /app/bin /app/.cache/deno /app/.cache/yt-dlp /etc/yt-dlp/plugins /data/work /data/files; \
    curl -fsSL "${ytdlp_url}" -o /app/bin/yt-dlp; \
    chmod 755 /app/bin/yt-dlp; \
    curl -fsSL "https://github.com/Brainicism/bgutil-ytdlp-pot-provider/releases/latest/download/bgutil-ytdlp-pot-provider.zip" \
        -o /etc/yt-dlp/plugins/bgutil-ytdlp-pot-provider.zip; \
    python3 -c "import zipfile, sys; z = zipfile.ZipFile('/etc/yt-dlp/plugins/bgutil-ytdlp-pot-provider.zip'); names = z.namelist(); assert any(n.startswith('yt_dlp_plugins/') for n in names), f'Invalid plugin zip: {names[:10]}'"

RUN python3 -m venv /app/venv \
    && /app/venv/bin/pip install --no-cache-dir --upgrade gallery-dl \
    && ln -sf /app/venv/bin/gallery-dl /app/bin/gallery-dl

RUN /app/bin/yt-dlp --version \
    && /app/bin/yt-dlp --list-impersonate-targets \
    && /app/bin/gallery-dl --version \
    && ffmpeg -version \
    && deno --version

COPY --from=builder /build/target/release/social-media-flexible /app/social-media-flexible
RUN chmod 755 /app/social-media-flexible \
    && chown -R appuser:appuser /app/bin /app/venv /app/.cache /data

ENV HOME=/app \
    XDG_CACHE_HOME=/app/.cache \
    DENO_DIR=/app/.cache/deno \
    HOST=0.0.0.0 \
    PORT=8787 \
    DATA_DIR=/data \
    TEMP_DIR=/data/work \
    STORAGE_DIR=/data/files \
    DB_PATH=/data/social_media_flexible.db \
    YTDLP_PATH=/app/bin/yt-dlp \
    GALLERY_DL_PATH=/app/bin/gallery-dl \
    FFMPEG_PATH=ffmpeg \
    DENO_PATH=deno \
    YTDLP_POT_PROVIDER_URL="" \
    YOUTUBE_PLAYER_CLIENTS="" \
    FILE_TTL_SECONDS=3600 \
    CLEANUP_INTERVAL_SECONDS=60 \
    MAX_STORAGE_MB=20480 \
    RUST_LOG=info

WORKDIR /app
USER appuser

EXPOSE 8787

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${PORT}/api/health || exit 1

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/app/social-media-flexible"]
