FROM denoland/deno:bin AS deno-bin

FROM rust:1-trixie AS builder

WORKDIR /build
ENV CARGO_BUILD_JOBS=2

COPY Cargo.toml Cargo.lock ./
RUN mkdir -p src \
    && printf 'fn main() {}\n' > src/main.rs \
    && : > src/lib.rs \
    && cargo build --release --locked

COPY src ./src
COPY web ./web
RUN touch src/main.rs src/lib.rs \
    && cargo build --release --locked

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
    mkdir -p /app/bin /app/.cache/deno /app/.cache/yt-dlp /data /tmp/smf-work; \
    curl -fsSL "${ytdlp_url}" -o /app/bin/yt-dlp; \
    chmod 755 /app/bin/yt-dlp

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
    && chown -R appuser:appuser /app/bin /app/venv /app/.cache /data /tmp/smf-work

ENV HOME=/app \
    XDG_CACHE_HOME=/app/.cache \
    DENO_DIR=/app/.cache/deno \
    HOST=0.0.0.0 \
    PORT=8787 \
    TEMP_DIR=/tmp/smf-work \
    DB_PATH=/data/social_media_flexible.db \
    S3_BUCKET=smf-temp-downloads \
    S3_REGION=us-east-1 \
    S3_FORCE_PATH_STYLE=true \
    S3_KEY_PREFIX=jobs \
    YTDLP_PATH=/app/bin/yt-dlp \
    GALLERY_DL_PATH=/app/bin/gallery-dl \
    FFMPEG_PATH=ffmpeg \
    DENO_PATH=deno \
    FILE_TTL_SECONDS=3600 \
    CLEANUP_INTERVAL_SECONDS=60 \
    MAX_STORAGE_MB=20480 \
    RUST_LOG=info

WORKDIR /app
USER appuser

VOLUME ["/data"]
EXPOSE 8787

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${PORT}/api/health || exit 1

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/app/social-media-flexible"]
