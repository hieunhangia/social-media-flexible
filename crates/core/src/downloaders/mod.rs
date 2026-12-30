pub mod checkpoint;
pub mod disk;
pub mod hls;
pub mod http;
pub mod remux;
pub mod speed;
pub mod transport;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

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
    ManifestDownloadRequest, ManifestFormat, PhaseCallback, build_manifest_ffmpeg_args,
    build_pipe_ffmpeg_args, download_manifest_with_transport, strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use remux::{RemuxRequest, remux_lossless};
pub use speed::SpeedEstimator;
pub use transport::{TransportConfig, TransportPool, parse_retry_after};
