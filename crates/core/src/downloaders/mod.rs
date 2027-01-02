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
    let authority = without_scheme
        .split(['/', '?', '#'])
        .next()
        .unwrap_or("unknown");
    // Strip optional userinfo (`user:pass@`) so credentials never reach logs or telemetry keys.
    authority
        .rsplit_once('@')
        .map(|(_, host)| host)
        .unwrap_or(authority)
}

pub use dash::{ResolvedDashPreview, parse_dash_mpd_for_preview};
pub use dns::{CachedMultiIpResolver, DEFAULT_DNS_CACHE_TTL};
pub use hls::{
    ManifestDownloadRequest, ManifestFormat, SplitManifestDownloadRequest,
    build_manifest_ffmpeg_args, build_pipe_ffmpeg_args, download_manifest,
    download_split_manifests, parse_master_playlist_for_preview, parse_media_playlist,
    parse_media_playlist_for_preview, strip_disguised_ts_prefix,
};
pub use http::{
    DownloadConfig, DownloadMirror, DownloadProgress, DownloadRequest, DownloadResult,
    ProgressCallback, SegmentedDownloader,
};
pub use http3::{AltSvcDirective, Http3Pool, parse_alt_svc_h3};
pub use manifest_runner::{
    Aes128KeySpec, ByteRangeSpec, ManifestRunnerConfig, PhaseCallback, SegmentSpec, TrackPlan,
};
pub use remux::{
    RemuxRequest, build_ffmpeg_args, build_mp3_ffmpeg_args,
    build_strip_audio_ffmpeg_args, convert_to_mp3, convert_to_mp4, is_hevc_codec,
    is_mp4_compatible_acodec, is_mp4_compatible_vcodec, remux_lossless, remux_to_mp4,
};
pub use speed::SpeedEstimator;
pub use transport::{TransportConfig, TransportPool, parse_retry_after};

#[cfg(test)]
mod tests {
    use super::safe_url_host;

    #[test]
    fn safe_url_host_strips_userinfo_and_path() {
        assert_eq!(
            safe_url_host("https://user:secret@cdn.example.com:8443/path?tok=1"),
            "cdn.example.com:8443"
        );
        assert_eq!(safe_url_host("https://cdn.example.com/a"), "cdn.example.com");
    }
}
