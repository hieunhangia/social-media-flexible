FROM rust:1-bookworm AS builder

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

FROM debian:bookworm-slim AS runtime

RUN apt-get update \
    && apt-get install -y --no-install-recommends \
        ca-certificates \
        curl \
        ffmpeg \
        python3 \
        tini \
    && rm -rf /var/lib/apt/lists/*

RUN groupadd --gid 10001 appuser \
    && useradd --uid 10001 --gid 10001 --home-dir /app --no-create-home --shell /usr/sbin/nologin appuser

RUN mkdir -p /app/bin /data/downloads \
    && curl -fsSL https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp -o /app/bin/yt-dlp \
    && chmod 755 /app/bin/yt-dlp \
    && /app/bin/yt-dlp --version \
    && ffmpeg -version

COPY --from=builder /build/target/release/flexible-social-dl /app/flexible-social-dl
RUN chmod 755 /app/flexible-social-dl \
    && chown -R appuser:appuser /app/bin /data

ENV HOST=0.0.0.0 \
    PORT=8787 \
    DOWNLOAD_DIR=/data/downloads \
    DB_PATH=/data/flexible_social_dl.db \
    YTDLP_PATH=/app/bin/yt-dlp \
    FFMPEG_PATH=ffmpeg \
    RUST_LOG=info

WORKDIR /app
USER appuser

VOLUME ["/data"]
EXPOSE 8787

HEALTHCHECK --interval=30s --timeout=5s --start-period=15s --retries=3 \
    CMD curl -fsS http://127.0.0.1:${PORT}/api/health || exit 1

ENTRYPOINT ["/usr/bin/tini", "--"]
CMD ["/app/flexible-social-dl"]
