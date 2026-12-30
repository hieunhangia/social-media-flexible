pub mod hls;
pub mod http;
pub mod remux;

pub use hls::{ManifestDownloadRequest, download_manifest_via_ffmpeg};
pub use http::{
    DownloadConfig, DownloadProgress, DownloadRequest, DownloadResult, ProgressCallback,
    SegmentedDownloader,
};
pub use remux::{RemuxRequest, remux_lossless};
