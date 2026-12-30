pub mod hls;
pub mod http;
pub mod remux;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

pub use hls::{
    ManifestDownloadRequest, ManifestFormat, PhaseCallback, build_hls_client,
    build_manifest_ffmpeg_args, build_pipe_ffmpeg_args, download_manifest,
    download_manifest_with_client, strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use remux::{RemuxRequest, remux_lossless};
