use std::time::Duration;

use crate::core::error::AppError;

pub mod hls;
pub mod http;
pub mod remux;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

pub(crate) const HTTP_POOL_IDLE_TIMEOUT: Duration = Duration::from_secs(30);
pub(crate) const HTTP_TCP_KEEPALIVE: Duration = Duration::from_secs(30);
pub(crate) const HTTP2_KEEP_ALIVE_INTERVAL: Duration = Duration::from_secs(15);
pub(crate) const HTTP2_KEEP_ALIVE_TIMEOUT: Duration = Duration::from_secs(10);

pub(crate) fn build_tuned_http_client(
    connect_timeout: Duration,
    read_timeout: Duration,
    pool_max_idle_per_host: usize,
    http1_only: bool,
) -> Result<reqwest::Client, AppError> {
    let mut builder = reqwest::Client::builder()
        .connect_timeout(connect_timeout)
        .read_timeout(read_timeout)
        .pool_idle_timeout(HTTP_POOL_IDLE_TIMEOUT)
        .pool_max_idle_per_host(pool_max_idle_per_host)
        .tcp_keepalive(HTTP_TCP_KEEPALIVE)
        .redirect(reqwest::redirect::Policy::limited(10));

    if http1_only {
        builder = builder.http1_only();
    } else {
        builder = builder
            .http2_adaptive_window(true)
            .http2_keep_alive_interval(HTTP2_KEEP_ALIVE_INTERVAL)
            .http2_keep_alive_timeout(HTTP2_KEEP_ALIVE_TIMEOUT);
    }

    builder.build().map_err(|err| {
        let proto = if http1_only { "HTTP/1.1" } else { "HTTP" };
        AppError::Internal(format!("failed to build {proto} client: {err}"))
    })
}

pub(crate) fn safe_url_host(url: &str) -> &str {
    let without_scheme = url
        .split_once("://")
        .map(|(_, rest)| rest)
        .unwrap_or(url);
    without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("unknown")
}

pub use hls::{
    ManifestDownloadRequest, ManifestFormat, PhaseCallback, build_hls_client,
    build_hls_http1_client, build_manifest_ffmpeg_args, build_pipe_ffmpeg_args, download_manifest,
    download_manifest_with_client, strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use remux::{RemuxRequest, remux_lossless};
