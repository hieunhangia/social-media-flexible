pub mod hls;
pub mod http;
pub mod remux;

pub const DEFAULT_USER_AGENT: &str = "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/136.0.0.0 Safari/537.36";

pub use hls::{
    ManifestDownloadRequest, ManifestFormat, download_manifest, strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use remux::{RemuxRequest, remux_lossless};
