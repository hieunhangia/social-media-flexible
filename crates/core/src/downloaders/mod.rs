pub mod aes128;
pub mod checkpoint;
pub mod dash;
pub mod disk;
pub mod dns;
pub mod hls;
pub mod http;
pub mod http3;
pub mod manifest_runner;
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

pub use dns::{CachedMultiIpResolver, DEFAULT_DNS_CACHE_TTL};
pub use hls::{
    ManifestDownloadRequest, ManifestFormat, build_manifest_ffmpeg_args, build_pipe_ffmpeg_args,
    download_manifest_with_config, download_manifest_with_transport, parse_media_playlist,
    strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use http3::{AltSvcDirective, Http3Pool, parse_alt_svc_h3};
pub use manifest_runner::{
    Aes128KeySpec, ByteRangeSpec, ManifestRunnerConfig, PhaseCallback, SegmentSpec, TrackPlan,
};
pub use remux::{RemuxRequest, remux_lossless};
pub use speed::SpeedEstimator;
pub use transport::{TransportConfig, TransportPool, parse_retry_after};
