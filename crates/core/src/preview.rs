use std::collections::HashMap;
use std::net::IpAddr;
use std::path::Path;
use std::path::PathBuf;
use std::process::Stdio;
use std::sync::Arc;
use std::sync::atomic::AtomicUsize;
use std::sync::atomic::Ordering;
use std::time::Duration;

use reqwest::StatusCode;
use reqwest::Url;
use reqwest::header::ACCEPT;
use reqwest::header::CONTENT_RANGE;
use reqwest::header::COOKIE;
use reqwest::header::HeaderMap;
use reqwest::header::HeaderName;
use reqwest::header::HeaderValue;
use reqwest::header::LOCATION;
use reqwest::header::RANGE;
use reqwest::header::USER_AGENT;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio::net::TcpListener;
use tokio::net::TcpStream;
use tokio::sync::Mutex as AsyncMutex;
use uuid::Uuid;

use crate::core::error::AppError;
use crate::downloaders::DEFAULT_USER_AGENT;
use crate::downloaders::aes128::decrypt_aes128_cbc_in_place;
use crate::downloaders::aes128::iv_from_media_sequence;
use crate::downloaders::dash::ResolvedDashPreview;
use crate::downloaders::dash::parse_dash_mpd_for_preview;
use crate::downloaders::hls::parse_master_playlist_for_preview;
use crate::downloaders::hls::parse_media_playlist_for_preview;
use crate::downloaders::manifest_runner::SegmentSpec;
use crate::downloaders::manifest_runner::TrackPlan;
use crate::downloaders::manifest_runner::strip_disguised_ts_prefix;
use crate::extractors::PreviewSourceKind;
use crate::extractors::types::strip_query_and_fragment;

pub const DEFAULT_PREVIEW_MAX_BYTES: usize = 10 * 1024 * 1024;
pub const DEFAULT_PREVIEW_TIMEOUT: Duration = Duration::from_secs(12);
pub const DEFAULT_VIDEO_PREVIEW_TIMEOUT: Duration = Duration::from_secs(15);
const MAX_PREVIEW_REDIRECTS: usize = 5;
const MAX_MASTER_DEPTH: usize = 3;
const FFMPEG_TRANSCODE_TIMEOUT: Duration = Duration::from_secs(10);
const FFMPEG_FRAME_TIMEOUT: Duration = Duration::from_secs(8);
const MAX_MANIFEST_PREVIEW_BYTES: usize = 4 * 1024 * 1024;
const MAX_SEGMENT_PREVIEW_BYTES: usize = 8 * 1024 * 1024;
const MAX_INIT_SEGMENT_BYTES: usize = 2 * 1024 * 1024;
const MAX_AES_KEY_BYTES: usize = 1024;
const DIRECT_VIDEO_PREFIX_BYTES: usize = 2 * 1024 * 1024;
const DIRECT_VIDEO_FULL_FALLBACK_MAX: u64 = 8 * 1024 * 1024;
const RANGE_BRIDGE_MAX_BUDGET_BYTES: usize = 6 * 1024 * 1024;
const RANGE_BRIDGE_MAX_REQUESTS: usize = 8;
const RANGE_BRIDGE_CHUNK_BYTES: u64 = 1024 * 1024;
const DEFAULT_PREVIEW_ACCEPT: &str = "image/webp,image/apng,image/jpeg,image/png,image/*,*/*;q=0.8";
const VIDEO_PREVIEW_ACCEPT: &str = "*/*";
const VIDEO_SCALE_FILTER: &str =
    "scale=w='min(960,iw)':h='min(720,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:flags=fast_bilinear,format=yuvj420p";
const VIDEO_THUMBNAIL_FILTER: &str =
    "thumbnail=n=24,scale=w='min(960,iw)':h='min(720,ih)':force_original_aspect_ratio=decrease:force_divisible_by=2:flags=fast_bilinear,format=yuvj420p";

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum PreviewImageFormat {
    Jpeg,
    Png,
    Gif,
    Webp,
    Avif,
    Heic,
}

impl PreviewImageFormat {
    pub fn content_type(self) -> &'static str {
        match self {
            Self::Jpeg => "image/jpeg",
            Self::Png => "image/png",
            Self::Gif => "image/gif",
            Self::Webp => "image/webp",
            Self::Avif => "image/avif",
            Self::Heic => "image/heic",
        }
    }
}

#[derive(Debug, Clone)]
pub struct PreviewImage {
    pub bytes: Vec<u8>,
    pub content_type: &'static str,
}

#[derive(Debug, Clone)]
pub struct PreviewFetchOptions {
    pub allow_private_ips: bool,
    pub max_bytes: usize,
    pub timeout: Duration,
    pub ffmpeg_path: Option<String>,
    pub temp_dir: Option<PathBuf>,
    pub transcode_avif_to_jpeg: bool,
}

impl Default for PreviewFetchOptions {
    fn default() -> Self {
        Self {
            allow_private_ips: false,
            max_bytes: DEFAULT_PREVIEW_MAX_BYTES,
            timeout: DEFAULT_PREVIEW_TIMEOUT,
            ffmpeg_path: None,
            temp_dir: None,
            transcode_avif_to_jpeg: false,
        }
    }
}

pub fn is_globally_routable_ip(ip: IpAddr) -> bool {
    match ip {
        IpAddr::V4(v4) => {
            let octets = v4.octets();
            let is_cgnat = octets[0] == 100 && (octets[1] & 0b1100_0000) == 64;
            let is_benchmark = octets[0] == 198 && (octets[1] == 18 || octets[1] == 19);
            let is_this_network = octets[0] == 0;
            let is_reserved = octets[0] >= 240;

            !v4.is_private()
                && !v4.is_loopback()
                && !v4.is_link_local()
                && !v4.is_broadcast()
                && !v4.is_documentation()
                && !v4.is_unspecified()
                && !v4.is_multicast()
                && !is_cgnat
                && !is_benchmark
                && !is_this_network
                && !is_reserved
        }
        IpAddr::V6(v6) => {
            if let Some(mapped_v4) = v6.to_ipv4_mapped() {
                return is_globally_routable_ip(IpAddr::V4(mapped_v4));
            }
            let seg0 = v6.segments()[0];
            let seg1 = v6.segments()[1];
            let is_ula = (seg0 & 0xfe00) == 0xfc00;
            let is_link_local = (seg0 & 0xffc0) == 0xfe80;
            let is_site_local = (seg0 & 0xffc0) == 0xfec0;
            let is_documentation = seg0 == 0x2001 && seg1 == 0x0db8;

            !v6.is_loopback()
                && !v6.is_unspecified()
                && !v6.is_multicast()
                && !is_ula
                && !is_link_local
                && !is_site_local
                && !is_documentation
        }
    }
}

pub fn detect_image_format(bytes: &[u8]) -> Option<PreviewImageFormat> {
    if bytes.len() >= 3 && bytes[..3] == [0xff, 0xd8, 0xff] {
        return Some(PreviewImageFormat::Jpeg);
    }
    if bytes.len() >= 8 && bytes[..8] == [0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a] {
        return Some(PreviewImageFormat::Png);
    }
    if bytes.len() >= 6 && (&bytes[..6] == b"GIF87a" || &bytes[..6] == b"GIF89a") {
        return Some(PreviewImageFormat::Gif);
    }
    if bytes.len() >= 12 && &bytes[..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        return Some(PreviewImageFormat::Webp);
    }
    if bytes.len() >= 12 && &bytes[4..8] == b"ftyp" {
        let declared_size = u32::from_be_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]) as usize;
        let box_end = declared_size.max(12).min(bytes.len()).min(512);
        let mut saw_heic = false;
        let mut check_brand = |brand: &[u8]| -> Option<PreviewImageFormat> {
            match brand {
                b"avif" | b"avis" => Some(PreviewImageFormat::Avif),
                b"heic" | b"heix" | b"hevc" | b"hevx" | b"mif1" | b"msf1" | b"heim"
                | b"heis" => {
                    saw_heic = true;
                    None
                }
                _ => None,
            }
        };

        if let Some(fmt) = check_brand(&bytes[8..12]) {
            return Some(fmt);
        }
        let mut offset = 16usize;
        while offset + 4 <= box_end {
            if let Some(fmt) = check_brand(&bytes[offset..offset + 4]) {
                return Some(fmt);
            }
            offset += 4;
        }
        if saw_heic {
            return Some(PreviewImageFormat::Heic);
        }
    }
    None
}

pub fn build_preview_request_headers(raw: &HashMap<String, String>) -> HeaderMap {
    build_preview_request_headers_with_accept(raw, DEFAULT_PREVIEW_ACCEPT)
}

fn build_preview_request_headers_with_accept(
    raw: &HashMap<String, String>,
    accept_value: &'static str,
) -> HeaderMap {
    let mut map = HeaderMap::new();
    for (k, v) in raw {
        let lower = k.trim().to_ascii_lowercase();
        if !matches!(
            lower.as_str(),
            "user-agent" | "referer" | "origin" | "accept-language" | "cookie"
        ) {
            continue;
        }
        let Ok(name) = HeaderName::from_bytes(lower.as_bytes()) else {
            continue;
        };
        let Ok(value) = HeaderValue::from_str(v.trim()) else {
            continue;
        };
        map.insert(name, value);
    }
    if !map.contains_key(USER_AGENT) {
        map.insert(USER_AGENT, HeaderValue::from_static(DEFAULT_USER_AGENT));
    }
    map.insert(ACCEPT, HeaderValue::from_static(accept_value));
    map
}

pub async fn fetch_preview(
    kind: PreviewSourceKind,
    primary_url: &str,
    fallback_urls: &[String],
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    match kind {
        PreviewSourceKind::Image => {
            fetch_preview_image_with_fallbacks(primary_url, fallback_urls, headers, opts).await
        }
        PreviewSourceKind::VideoStream => fetch_video_stream_preview(primary_url, headers, opts).await,
    }
}

pub async fn fetch_preview_image(
    url: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let timeout = if opts.timeout.is_zero() {
        DEFAULT_PREVIEW_TIMEOUT
    } else {
        opts.timeout
    };
    tokio::time::timeout(timeout, fetch_preview_image_inner(url, headers, opts))
        .await
        .map_err(|_| AppError::ExternalTool("preview image request timed out".to_owned()))?
}

pub async fn fetch_video_stream_preview(
    url: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let timeout = if opts.timeout.is_zero() || opts.timeout == DEFAULT_PREVIEW_TIMEOUT {
        DEFAULT_VIDEO_PREVIEW_TIMEOUT
    } else {
        opts.timeout
    };
    let mut effective_opts = opts.clone();
    effective_opts.timeout = timeout;
    tokio::time::timeout(
        timeout,
        fetch_video_stream_preview_inner(url, headers, &effective_opts),
    )
    .await
    .map_err(|_| AppError::ExternalTool("video preview extraction timed out".to_owned()))?
}

pub async fn fetch_preview_image_with_fallbacks(
    primary_url: &str,
    fallback_urls: &[String],
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let mut seen: Vec<&str> = Vec::with_capacity(3);
    let mut candidates: Vec<&str> = Vec::with_capacity(3);
    candidates.push(primary_url.trim());
    for url in fallback_urls {
        let trimmed = url.trim();
        if !trimmed.is_empty() && !candidates.contains(&trimmed) {
            candidates.push(trimmed);
            if candidates.len() >= 3 {
                break;
            }
        }
    }

    let mut last_err = AppError::BadRequest("preview image URL is empty".to_owned());
    for candidate in candidates {
        if candidate.is_empty() || seen.contains(&candidate) {
            continue;
        }
        seen.push(candidate);
        match fetch_preview_image(candidate, headers, opts).await {
            Ok(img) => return Ok(img),
            Err(err) => last_err = err,
        }
    }
    Err(last_err)
}

struct FetchedBytes {
    bytes: Vec<u8>,
    status: StatusCode,
    total_size: Option<u64>,
    final_url: String,
}

async fn fetch_bytes_safe(
    raw_url: &str,
    headers: &HashMap<String, String>,
    accept_value: &'static str,
    byte_range: Option<(u64, u64)>,
    max_bytes: usize,
    stop_at_limit: bool,
    opts: &PreviewFetchOptions,
) -> Result<FetchedBytes, AppError> {
    let max_bytes = max_bytes.max(1);
    let mut current_url = parse_preview_url(raw_url)?;
    let mut request_headers = build_preview_request_headers_with_accept(headers, accept_value);
    if let Some((start, end)) = byte_range {
        let range_val = format!("bytes={start}-{end}");
        if let Ok(hv) = HeaderValue::from_str(&range_val) {
            request_headers.insert(RANGE, hv);
        }
    }

    for redirect_idx in 0..=MAX_PREVIEW_REDIRECTS {
        let host = current_url
            .host_str()
            .ok_or_else(|| AppError::BadRequest("preview URL is missing host".to_owned()))?
            .to_owned();
        let port = current_url
            .port_or_known_default()
            .ok_or_else(|| AppError::BadRequest("preview URL is missing valid port".to_owned()))?;

        let addrs = resolve_and_validate_host(&host, port, opts.allow_private_ips).await?;
        let domain_key = normalize_ip_host(&host);
        let client = build_hop_client(&domain_key, &addrs, opts.timeout)?;

        let resp = client
            .get(current_url.clone())
            .headers(request_headers.clone())
            .send()
            .await
            .map_err(|err| AppError::ExternalTool(format!("failed to fetch preview resource: {err}")))?;

        let status = resp.status();
        if status.is_redirection() {
            if redirect_idx >= MAX_PREVIEW_REDIRECTS {
                return Err(AppError::ExternalTool(
                    "preview request exceeded maximum redirects".to_owned(),
                ));
            }
            let location = resp
                .headers()
                .get(LOCATION)
                .and_then(|v| v.to_str().ok())
                .ok_or_else(|| {
                    AppError::ExternalTool("preview redirect missing Location header".to_owned())
                })?;
            let next_url = current_url
                .join(location)
                .map_err(|err| AppError::BadRequest(format!("invalid preview redirect URL: {err}")))?;
            let next_url = parse_preview_url(next_url.as_str())?;
            if url_origin(&current_url) != url_origin(&next_url) {
                request_headers.remove(COOKIE);
            }
            current_url = next_url;
            continue;
        }

        if !status.is_success() {
            return Err(AppError::ExternalTool(format!(
                "preview upstream returned HTTP {}",
                status.as_u16()
            )));
        }

        let total_size = if status == StatusCode::PARTIAL_CONTENT {
            resp.headers()
                .get(CONTENT_RANGE)
                .and_then(|v| v.to_str().ok())
                .and_then(parse_content_range_total)
        } else {
            resp.content_length()
        };

        if !stop_at_limit
            && let Some(content_len) = resp.content_length()
            && content_len > max_bytes as u64
        {
            return Err(AppError::ExternalTool(format!(
                "preview response exceeds maximum size ({max_bytes} bytes)"
            )));
        }

        let bytes = read_body_with_limit(resp, max_bytes, stop_at_limit).await?;
        return Ok(FetchedBytes {
            bytes,
            status,
            total_size,
            final_url: current_url.to_string(),
        });
    }

    Err(AppError::ExternalTool(
        "preview request exceeded maximum redirects".to_owned(),
    ))
}

fn parse_content_range_total(header_val: &str) -> Option<u64> {
    let (_, total_str) = header_val.trim().rsplit_once('/')?;
    let trimmed = total_str.trim();
    if trimmed == "*" {
        return None;
    }
    trimmed.parse::<u64>().ok()
}

async fn fetch_preview_image_inner(
    raw_url: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let max_bytes = opts.max_bytes.max(1);
    let fetched = fetch_bytes_safe(
        raw_url,
        headers,
        DEFAULT_PREVIEW_ACCEPT,
        None,
        max_bytes,
        false,
        opts,
    )
    .await?;
    let format = detect_image_format(&fetched.bytes).ok_or_else(|| {
        AppError::ExternalTool("preview response is not a supported raster image".to_owned())
    })?;

    let needs_transcode = matches!(format, PreviewImageFormat::Heic)
        || (opts.transcode_avif_to_jpeg && matches!(format, PreviewImageFormat::Avif));

    if needs_transcode {
        let ffmpeg_path = opts.ffmpeg_path.as_deref().ok_or_else(|| {
            AppError::ExternalTool(
                "preview image requires ffmpeg transcoding which is unavailable".to_owned(),
            )
        })?;
        let jpeg_bytes =
            transcode_still_to_jpeg(&fetched.bytes, ffmpeg_path, opts.temp_dir.as_deref()).await?;
        return Ok(PreviewImage {
            bytes: jpeg_bytes,
            content_type: "image/jpeg",
        });
    }

    Ok(PreviewImage {
        bytes: fetched.bytes,
        content_type: format.content_type(),
    })
}

async fn fetch_video_stream_preview_inner(
    raw_url: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let clean = strip_query_and_fragment(raw_url.trim()).to_ascii_lowercase();
    if clean.ends_with(".m3u8") || clean.ends_with(".mpd") {
        let fetched = fetch_bytes_safe(
            raw_url,
            headers,
            VIDEO_PREVIEW_ACCEPT,
            None,
            MAX_MANIFEST_PREVIEW_BYTES,
            false,
            opts,
        )
        .await?;
        return extract_frame_from_manifest_or_direct(fetched, headers, opts).await;
    }

    extract_frame_from_direct_video(raw_url, headers, opts).await
}

async fn extract_frame_from_manifest_or_direct(
    fetched: FetchedBytes,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    if let Ok(text) = std::str::from_utf8(&fetched.bytes) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with('<') || trimmed.contains("<MPD") {
            return extract_frame_from_dash_mpd(&fetched.final_url, trimmed, headers, opts).await;
        }
        if trimmed.starts_with("#EXTM3U") {
            return extract_frame_from_hls_playlist(&fetched.final_url, trimmed, headers, opts, 0)
                .await;
        }
    }

    if let Some(fmt) = detect_image_format(&fetched.bytes) {
        return Ok(PreviewImage {
            bytes: fetched.bytes,
            content_type: fmt.content_type(),
        });
    }

    // URL had a manifest extension but returned raw video bytes.
    extract_frame_from_prefix_bytes(&fetched, headers, opts).await
}

async fn extract_frame_from_dash_mpd(
    base_url: &str,
    xml_text: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let resolved = parse_dash_mpd_for_preview(base_url, xml_text).ok_or_else(|| {
        AppError::ExternalTool("DASH manifest has no previewable video track".to_owned())
    })?;
    match resolved {
        ResolvedDashPreview::Segments(plan) => {
            extract_frame_from_track_plan(&plan, headers, opts, false).await
        }
        ResolvedDashPreview::DirectVideoUrl(video_url) => {
            extract_frame_from_direct_video(&video_url, headers, opts).await
        }
    }
}

async fn extract_frame_from_hls_playlist(
    base_url: &str,
    text: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
    depth: usize,
) -> Result<PreviewImage, AppError> {
    let variants = parse_master_playlist_for_preview(base_url, text);
    if !variants.is_empty() {
        if depth >= MAX_MASTER_DEPTH {
            return Err(AppError::ExternalTool(
                "HLS master playlist exceeded maximum nesting depth".to_owned(),
            ));
        }
        let mut last_err =
            AppError::ExternalTool("HLS master playlist had no previewable variant".to_owned());
        for variant_url in variants {
            let fetched = match fetch_bytes_safe(
                &variant_url,
                headers,
                VIDEO_PREVIEW_ACCEPT,
                None,
                MAX_MANIFEST_PREVIEW_BYTES,
                false,
                opts,
            )
            .await
            {
                Ok(f) => f,
                Err(err) => {
                    last_err = err;
                    continue;
                }
            };
            let Ok(v_text) = std::str::from_utf8(&fetched.bytes) else {
                last_err = AppError::ExternalTool("HLS variant playlist was not UTF-8".to_owned());
                continue;
            };
            let v_trimmed = v_text.trim_start_matches('\u{feff}').trim_start();
            match Box::pin(extract_frame_from_hls_playlist(
                &fetched.final_url,
                v_trimmed,
                headers,
                opts,
                depth + 1,
            ))
            .await
            {
                Ok(img) => return Ok(img),
                Err(err) => last_err = err,
            }
        }
        return Err(last_err);
    }

    let plan = parse_media_playlist_for_preview(base_url, text).ok_or_else(|| {
        AppError::ExternalTool("HLS media playlist has no previewable segments".to_owned())
    })?;
    extract_frame_from_track_plan(&plan, headers, opts, true).await
}

async fn extract_frame_from_track_plan(
    plan: &TrackPlan,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
    allow_disguised_ts: bool,
) -> Result<PreviewImage, AppError> {
    let ffmpeg_path = opts.ffmpeg_path.as_deref().ok_or_else(|| {
        AppError::ExternalTool("video preview requires ffmpeg which is unavailable".to_owned())
    })?;
    if plan.segments.is_empty() {
        return Err(AppError::ExternalTool(
            "video preview playlist contained no segments".to_owned(),
        ));
    }

    let preferred_idx = if plan.segments.len() >= 6 {
        2
    } else if plan.segments.len() >= 2 {
        1
    } else {
        0
    };
    let mut indices = vec![preferred_idx];
    if preferred_idx != 0 {
        indices.push(0);
    }

    let mut key_cache: HashMap<String, [u8; 16]> = HashMap::new();
    let init_bytes: Option<Vec<u8>> = if let Some(ref init_spec) = plan.init_segment {
        Some(
            fetch_and_decrypt_segment(
                init_spec,
                headers,
                MAX_INIT_SEGMENT_BYTES,
                &mut key_cache,
                opts,
            )
            .await?,
        )
    } else {
        None
    };

    let mut last_err = AppError::ExternalTool("failed to extract preview frame".to_owned());
    for idx in indices {
        let seg_spec = &plan.segments[idx];
        let seg_bytes = match fetch_and_decrypt_segment(
            seg_spec,
            headers,
            MAX_SEGMENT_PREVIEW_BYTES,
            &mut key_cache,
            opts,
        )
        .await
        {
            Ok(b) => b,
            Err(err) => {
                last_err = err;
                continue;
            }
        };

        let ext = if init_bytes.is_some() { "mp4" } else { "ts" };
        let temp_path = make_preview_temp_path(opts.temp_dir.as_deref(), ext).await?;
        let _guard = TempFileGuard {
            path: temp_path.clone(),
        };

        let payload: &[u8] = if init_bytes.is_none() && allow_disguised_ts {
            strip_disguised_ts_prefix(&seg_bytes)
        } else {
            &seg_bytes
        };

        let write_res = async {
            let mut file = tokio::fs::File::create(&temp_path).await?;
            if let Some(ref init) = init_bytes {
                file.write_all(init).await?;
            }
            file.write_all(payload).await?;
            file.flush().await
        }
        .await;
        if let Err(err) = write_res {
            last_err =
                AppError::ExternalTool(format!("failed to write preview segment temp file: {err}"));
            continue;
        }

        match extract_jpeg_frame_from_file(&temp_path, ffmpeg_path).await {
            Ok(jpeg) => {
                return Ok(PreviewImage {
                    bytes: jpeg,
                    content_type: "image/jpeg",
                });
            }
            Err(err) => last_err = err,
        }
    }

    Err(last_err)
}

async fn fetch_and_decrypt_segment(
    spec: &SegmentSpec,
    headers: &HashMap<String, String>,
    max_bytes: usize,
    key_cache: &mut HashMap<String, [u8; 16]>,
    opts: &PreviewFetchOptions,
) -> Result<Vec<u8>, AppError> {
    let byte_range = spec
        .byte_range
        .map(|br| (br.offset, br.offset.saturating_add(br.length.saturating_sub(1))));
    let mut fetched = fetch_bytes_safe(
        &spec.url,
        headers,
        VIDEO_PREVIEW_ACCEPT,
        byte_range,
        max_bytes,
        false,
        opts,
    )
    .await?;

    if let Some(ref enc) = spec.encryption {
        let key = if let Some(&cached) = key_cache.get(&enc.uri) {
            cached
        } else {
            let key_fetched = fetch_bytes_safe(
                &enc.uri,
                headers,
                VIDEO_PREVIEW_ACCEPT,
                None,
                MAX_AES_KEY_BYTES,
                false,
                opts,
            )
            .await?;
            let key_arr: [u8; 16] = key_fetched.bytes.try_into().map_err(|v: Vec<u8>| {
                AppError::ExternalTool(format!(
                    "invalid AES-128 key length for preview: expected 16 bytes, got {}",
                    v.len()
                ))
            })?;
            key_cache.insert(enc.uri.clone(), key_arr);
            key_arr
        };
        let iv = enc
            .iv
            .unwrap_or_else(|| iv_from_media_sequence(spec.sequence));
        decrypt_aes128_cbc_in_place(&key, &iv, &mut fetched.bytes)?;
    }

    Ok(fetched.bytes)
}

async fn extract_frame_from_direct_video(
    raw_url: &str,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let prefix = fetch_bytes_safe(
        raw_url,
        headers,
        VIDEO_PREVIEW_ACCEPT,
        Some((0, (DIRECT_VIDEO_PREFIX_BYTES - 1) as u64)),
        DIRECT_VIDEO_PREFIX_BYTES,
        true,
        opts,
    )
    .await?;

    if let Ok(text) = std::str::from_utf8(&prefix.bytes) {
        let trimmed = text.trim_start_matches('\u{feff}').trim_start();
        if trimmed.starts_with("#EXTM3U") || trimmed.starts_with('<') && trimmed.contains("<MPD") {
            return Box::pin(extract_frame_from_manifest_or_direct(prefix, headers, opts)).await;
        }
    }
    if let Some(fmt) = detect_image_format(&prefix.bytes) {
        return Ok(PreviewImage {
            bytes: prefix.bytes,
            content_type: fmt.content_type(),
        });
    }

    extract_frame_from_prefix_bytes(&prefix, headers, opts).await
}

async fn extract_frame_from_prefix_bytes(
    prefix: &FetchedBytes,
    headers: &HashMap<String, String>,
    opts: &PreviewFetchOptions,
) -> Result<PreviewImage, AppError> {
    let ffmpeg_path = opts.ffmpeg_path.as_deref().ok_or_else(|| {
        AppError::ExternalTool("video preview requires ffmpeg which is unavailable".to_owned())
    })?;

    let ext = infer_video_temp_ext(&prefix.final_url);
    let temp_path = make_preview_temp_path(opts.temp_dir.as_deref(), ext).await?;
    let _guard = TempFileGuard {
        path: temp_path.clone(),
    };
    tokio::fs::write(&temp_path, &prefix.bytes)
        .await
        .map_err(|err| AppError::ExternalTool(format!("failed to write preview video temp file: {err}")))?;

    let first_err = match extract_jpeg_frame_from_file(&temp_path, ffmpeg_path).await {
        Ok(jpeg) => {
            return Ok(PreviewImage {
                bytes: jpeg,
                content_type: "image/jpeg",
            });
        }
        Err(err) => err,
    };

    if prefix.status == StatusCode::PARTIAL_CONTENT
        && let Some(total_size) = prefix.total_size
        && total_size > prefix.bytes.len() as u64
    {
        if total_size <= DIRECT_VIDEO_FULL_FALLBACK_MAX {
            let start = prefix.bytes.len() as u64;
            let rest = fetch_bytes_safe(
                &prefix.final_url,
                headers,
                VIDEO_PREVIEW_ACCEPT,
                Some((start, total_size - 1)),
                (total_size - start) as usize,
                false,
                opts,
            )
            .await?;
            let append_res = async {
                let mut file = tokio::fs::OpenOptions::new()
                    .append(true)
                    .open(&temp_path)
                    .await?;
                file.write_all(&rest.bytes).await?;
                file.flush().await
            }
            .await;
            if append_res.is_ok() {
                let jpeg = extract_jpeg_frame_from_file(&temp_path, ffmpeg_path).await?;
                return Ok(PreviewImage {
                    bytes: jpeg,
                    content_type: "image/jpeg",
                });
            }
        } else {
            let jpeg = extract_jpeg_frame_via_range_bridge(
                prefix.final_url.clone(),
                prefix.bytes.clone(),
                total_size,
                headers.clone(),
                opts.clone(),
                ffmpeg_path,
                ext,
            )
            .await?;
            return Ok(PreviewImage {
                bytes: jpeg,
                content_type: "image/jpeg",
            });
        }
    }

    Err(first_err)
}

fn infer_video_temp_ext(url: &str) -> &'static str {
    let clean = strip_query_and_fragment(url).to_ascii_lowercase();
    for ext in ["webm", "mkv", "mov", "m4v", "ts", "mp4"] {
        if clean.ends_with(&format!(".{ext}")) {
            return ext;
        }
    }
    "mp4"
}

struct RangeBridgeState {
    upstream_url: String,
    prefix: Arc<Vec<u8>>,
    total_size: u64,
    headers: HashMap<String, String>,
    opts: PreviewFetchOptions,
    route_path: String,
    used_bytes: AtomicUsize,
    used_requests: AtomicUsize,
    serial: AsyncMutex<()>,
}

async fn extract_jpeg_frame_via_range_bridge(
    upstream_url: String,
    prefix: Vec<u8>,
    total_size: u64,
    headers: HashMap<String, String>,
    opts: PreviewFetchOptions,
    ffmpeg_path: &str,
    ext: &str,
) -> Result<Vec<u8>, AppError> {
    let listener = TcpListener::bind("127.0.0.1:0").await.map_err(|err| {
        AppError::ExternalTool(format!("failed to bind preview range bridge: {err}"))
    })?;
    let addr = listener.local_addr().map_err(|err| {
        AppError::ExternalTool(format!("failed to read preview range bridge addr: {err}"))
    })?;
    let route_path = format!("/{}.{}", Uuid::new_v4().simple(), ext);
    let bridge_url = format!("http://{addr}{route_path}");

    let state = Arc::new(RangeBridgeState {
        upstream_url,
        prefix: Arc::new(prefix),
        total_size,
        headers,
        opts,
        route_path,
        used_bytes: AtomicUsize::new(0),
        used_requests: AtomicUsize::new(0),
        serial: AsyncMutex::new(()),
    });

    let server_state = Arc::clone(&state);
    let bridge_task = tokio::spawn(async move {
        while let Ok((stream, _)) = listener.accept().await {
            let st = Arc::clone(&server_state);
            tokio::spawn(async move {
                let _ = serve_range_bridge_conn(stream, st).await;
            });
        }
    });

    let res = extract_jpeg_frame_from_loopback_url(&bridge_url, ffmpeg_path).await;
    bridge_task.abort();
    res
}

async fn serve_range_bridge_conn(
    mut stream: TcpStream,
    state: Arc<RangeBridgeState>,
) -> std::io::Result<()> {
    let mut req_buf = vec![0u8; 8192];
    let mut filled = 0usize;
    loop {
        if filled >= req_buf.len() {
            return Ok(());
        }
        let n = stream.read(&mut req_buf[filled..]).await?;
        if n == 0 {
            return Ok(());
        }
        filled += n;
        if req_buf[..filled].windows(4).any(|w| w == b"\r\n\r\n") {
            break;
        }
    }

    let req_text = String::from_utf8_lossy(&req_buf[..filled]);
    let mut lines = req_text.lines();
    let Some(request_line) = lines.next() else {
        return Ok(());
    };
    let mut parts = request_line.split_whitespace();
    let method = parts.next().unwrap_or("");
    let path = parts.next().unwrap_or("");
    if path != state.route_path || (method != "GET" && method != "HEAD") {
        let _ = stream
            .write_all(b"HTTP/1.1 404 Not Found\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    let mut range_header: Option<String> = None;
    for line in lines {
        if line.is_empty() {
            break;
        }
        if let Some((k, v)) = line.split_once(':')
            && k.trim().eq_ignore_ascii_case("range")
        {
            range_header = Some(v.trim().to_owned());
        }
    }

    let total = state.total_size;
    let (start, end) = match range_header.as_deref() {
        Some(raw) => match parse_http_range_for_total(raw, total) {
            Some(r) => r,
            None => {
                let hdr = format!(
                    "HTTP/1.1 416 Range Not Satisfiable\r\nContent-Range: bytes */{total}\r\nContent-Length: 0\r\nConnection: close\r\n\r\n"
                );
                let _ = stream.write_all(hdr.as_bytes()).await;
                return Ok(());
            }
        },
        None => (0, total.saturating_sub(1)),
    };

    if method == "HEAD" {
        let hdr = format!(
            "HTTP/1.1 200 OK\r\nAccept-Ranges: bytes\r\nContent-Length: {total}\r\nConnection: close\r\n\r\n"
        );
        let _ = stream.write_all(hdr.as_bytes()).await;
        return Ok(());
    }

    let prefix_len = state.prefix.len() as u64;
    if start < prefix_len {
        let slice_end = end.min(prefix_len.saturating_sub(1));
        let body = &state.prefix[start as usize..=slice_end as usize];
        let hdr = format!(
            "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{slice_end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
            body.len()
        );
        stream.write_all(hdr.as_bytes()).await?;
        stream.write_all(body).await?;
        return stream.flush().await;
    }

    let _guard = state.serial.lock().await;
    let req_idx = state.used_requests.fetch_add(1, Ordering::Relaxed);
    if req_idx >= RANGE_BRIDGE_MAX_REQUESTS {
        let _ = stream
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    let used = state.used_bytes.load(Ordering::Relaxed);
    if used >= RANGE_BRIDGE_MAX_BUDGET_BYTES {
        let _ = stream
            .write_all(b"HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
            .await;
        return Ok(());
    }

    let remaining_budget = (RANGE_BRIDGE_MAX_BUDGET_BYTES - used) as u64;
    let clamped_len = end
        .saturating_sub(start)
        .saturating_add(1)
        .min(RANGE_BRIDGE_CHUNK_BYTES)
        .min(remaining_budget);
    let fetch_end = start.saturating_add(clamped_len.saturating_sub(1)).min(total - 1);

    let fetched = match fetch_bytes_safe(
        &state.upstream_url,
        &state.headers,
        VIDEO_PREVIEW_ACCEPT,
        Some((start, fetch_end)),
        clamped_len as usize,
        true,
        &state.opts,
    )
    .await
    {
        Ok(f) if f.status == StatusCode::PARTIAL_CONTENT && !f.bytes.is_empty() => f,
        _ => {
            let _ = stream
                .write_all(b"HTTP/1.1 502 Bad Gateway\r\nContent-Length: 0\r\nConnection: close\r\n\r\n")
                .await;
            return Ok(());
        }
    };

    state
        .used_bytes
        .fetch_add(fetched.bytes.len(), Ordering::Relaxed);
    let actual_end = start.saturating_add(fetched.bytes.len().saturating_sub(1) as u64);
    let hdr = format!(
        "HTTP/1.1 206 Partial Content\r\nAccept-Ranges: bytes\r\nContent-Range: bytes {start}-{actual_end}/{total}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
        fetched.bytes.len()
    );
    stream.write_all(hdr.as_bytes()).await?;
    stream.write_all(&fetched.bytes).await?;
    stream.flush().await
}

fn parse_http_range_for_total(raw: &str, total: u64) -> Option<(u64, u64)> {
    if total == 0 {
        return None;
    }
    let spec = raw.trim().strip_prefix("bytes=")?.trim();
    if spec.contains(',') {
        return None;
    }
    let (start_s, end_s) = spec.split_once('-')?;
    let start_s = start_s.trim();
    let end_s = end_s.trim();
    if start_s.is_empty() {
        let suffix: u64 = end_s.parse().ok()?;
        if suffix == 0 {
            return None;
        }
        let start = total.saturating_sub(suffix);
        return Some((start, total - 1));
    }
    let start: u64 = start_s.parse().ok()?;
    if start >= total {
        return None;
    }
    let end = if end_s.is_empty() {
        total - 1
    } else {
        end_s.parse::<u64>().ok()?.min(total - 1)
    };
    if end < start {
        return None;
    }
    Some((start, end))
}

fn parse_preview_url(raw: &str) -> Result<Url, AppError> {
    let trimmed = raw.trim();
    let parsed = Url::parse(trimmed)
        .map_err(|err| AppError::BadRequest(format!("invalid preview image URL: {err}")))?;
    if !matches!(parsed.scheme(), "http" | "https") {
        return Err(AppError::BadRequest(
            "preview image URL must use http:// or https://".to_owned(),
        ));
    }
    if !parsed.username().is_empty() || parsed.password().is_some() {
        return Err(AppError::BadRequest(
            "preview image URL must not contain credentials".to_owned(),
        ));
    }
    if parsed.host_str().is_none() {
        return Err(AppError::BadRequest(
            "preview image URL is missing host".to_owned(),
        ));
    }
    Ok(parsed)
}

fn url_origin(url: &Url) -> (&str, Option<&str>, Option<u16>) {
    (url.scheme(), url.host_str(), url.port_or_known_default())
}

fn normalize_ip_host(host: &str) -> String {
    host.strip_prefix('[')
        .and_then(|s| s.strip_suffix(']'))
        .unwrap_or(host)
        .to_owned()
}

async fn resolve_and_validate_host(
    host: &str,
    port: u16,
    allow_private_ips: bool,
) -> Result<Vec<std::net::SocketAddr>, AppError> {
    let normalized = normalize_ip_host(host);
    let mut addrs: Vec<std::net::SocketAddr> = if let Ok(ip) = normalized.parse::<IpAddr>() {
        vec![std::net::SocketAddr::new(ip, port)]
    } else {
        tokio::net::lookup_host((normalized.as_str(), port))
            .await
            .map_err(|err| {
                AppError::ExternalTool(format!("failed to resolve preview host '{normalized}': {err}"))
            })?
            .collect()
    };

    if addrs.is_empty() {
        return Err(AppError::ExternalTool(format!(
            "preview host '{normalized}' resolved to no addresses"
        )));
    }

    if !allow_private_ips {
        for addr in &addrs {
            if !is_globally_routable_ip(addr.ip()) {
                return Err(AppError::BadRequest(
                    "preview image URL resolves to a blocked non-public IP address".to_owned(),
                ));
            }
        }
    }

    // Prefer IPv4 addresses before IPv6.
    addrs.sort_by_key(|a| if a.is_ipv4() { 0u8 } else { 1u8 });
    Ok(addrs)
}

fn build_hop_client(
    host: &str,
    addrs: &[std::net::SocketAddr],
    timeout: Duration,
) -> Result<reqwest::Client, AppError> {
    let mut builder = reqwest::Client::builder()
        .redirect(reqwest::redirect::Policy::none())
        .connect_timeout(timeout.min(Duration::from_secs(8)))
        .read_timeout(timeout)
        .tcp_nodelay(true);

    if host.parse::<IpAddr>().is_err() {
        builder = builder.resolve_to_addrs(host, addrs);
    }

    builder
        .build()
        .map_err(|err| AppError::Internal(format!("failed to build preview HTTP client: {err}")))
}

async fn read_body_with_limit(
    mut resp: reqwest::Response,
    max_bytes: usize,
    stop_at_limit: bool,
) -> Result<Vec<u8>, AppError> {
    let initial_cap = resp
        .content_length()
        .and_then(|len| usize::try_from(len).ok())
        .map(|len| len.min(max_bytes).min(256 * 1024))
        .unwrap_or(0);
    let mut buf = Vec::with_capacity(initial_cap);
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|err| AppError::ExternalTool(format!("failed reading preview body: {err}")))?
    {
        let next_len = buf.len().saturating_add(chunk.len());
        if next_len > max_bytes {
            if stop_at_limit {
                let take = max_bytes.saturating_sub(buf.len());
                buf.extend_from_slice(&chunk[..take]);
                break;
            }
            return Err(AppError::ExternalTool(format!(
                "preview response exceeds maximum size ({max_bytes} bytes)"
            )));
        }
        buf.extend_from_slice(&chunk);
        if stop_at_limit && buf.len() >= max_bytes {
            break;
        }
    }
    if buf.is_empty() {
        return Err(AppError::ExternalTool(
            "preview response body was empty".to_owned(),
        ));
    }
    Ok(buf)
}

async fn make_preview_temp_path(temp_dir: Option<&Path>, ext: &str) -> Result<PathBuf, AppError> {
    let dir = temp_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    tokio::fs::create_dir_all(&dir).await.map_err(|err| {
        AppError::ExternalTool(format!(
            "failed to create preview temp dir '{}': {err}",
            dir.display()
        ))
    })?;
    Ok(dir.join(format!("smf_preview_{}.{ext}", Uuid::new_v4().simple())))
}

async fn extract_jpeg_frame_from_file(path: &Path, ffmpeg_path: &str) -> Result<Vec<u8>, AppError> {
    let input = path.to_string_lossy().into_owned();
    extract_jpeg_frame_from_input(&input, false, ffmpeg_path).await
}

async fn extract_jpeg_frame_from_loopback_url(
    url: &str,
    ffmpeg_path: &str,
) -> Result<Vec<u8>, AppError> {
    extract_jpeg_frame_from_input(url, true, ffmpeg_path).await
}

async fn extract_jpeg_frame_from_input(
    input: &str,
    is_loopback_http: bool,
    ffmpeg_path: &str,
) -> Result<Vec<u8>, AppError> {
    match run_ffmpeg_frame_once(input, is_loopback_http, VIDEO_THUMBNAIL_FILTER, ffmpeg_path).await
    {
        Ok(jpeg) => Ok(jpeg),
        Err(_) => {
            run_ffmpeg_frame_once(input, is_loopback_http, VIDEO_SCALE_FILTER, ffmpeg_path).await
        }
    }
}

async fn run_ffmpeg_frame_once(
    input: &str,
    is_loopback_http: bool,
    vf_filter: &str,
    ffmpeg_path: &str,
) -> Result<Vec<u8>, AppError> {
    let mut command = crate::tools::new_background_command(ffmpeg_path);
    command.args(["-v", "error", "-hide_banner", "-nostdin", "-threads", "2"]);
    if is_loopback_http {
        command.args([
            "-protocol_whitelist",
            "http,tcp",
            "-seekable",
            "1",
            "-reconnect",
            "0",
        ]);
    }
    command
        .args(["-an", "-sn", "-dn", "-i", input, "-vf", vf_filter])
        .args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-q:v",
            "4",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    run_ffmpeg_jpeg_command(command, FFMPEG_FRAME_TIMEOUT).await
}

struct TempFileGuard {
    path: PathBuf,
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_file(&self.path);
    }
}

async fn transcode_still_to_jpeg(
    bytes: &[u8],
    ffmpeg_path: &str,
    temp_dir: Option<&Path>,
) -> Result<Vec<u8>, AppError> {
    let dir = temp_dir
        .map(Path::to_path_buf)
        .unwrap_or_else(std::env::temp_dir);
    tokio::fs::create_dir_all(&dir).await.map_err(|err| {
        AppError::ExternalTool(format!(
            "failed to create preview temp dir '{}': {err}",
            dir.display()
        ))
    })?;
    let input_path = dir.join(format!("smf_preview_{}.img", Uuid::new_v4().simple()));
    let _guard = TempFileGuard {
        path: input_path.clone(),
    };
    tokio::fs::write(&input_path, bytes).await.map_err(|err| {
        AppError::ExternalTool(format!("failed to write preview temp file: {err}"))
    })?;

    let mut command = crate::tools::new_background_command(ffmpeg_path);
    command
        .arg("-v")
        .arg("error")
        .arg("-i")
        .arg(&input_path)
        .args([
            "-frames:v",
            "1",
            "-f",
            "image2pipe",
            "-vcodec",
            "mjpeg",
            "-q:v",
            "4",
            "pipe:1",
        ])
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .kill_on_drop(true);

    run_ffmpeg_jpeg_command(command, FFMPEG_TRANSCODE_TIMEOUT).await
}

async fn run_ffmpeg_jpeg_command(
    mut command: tokio::process::Command,
    timeout: Duration,
) -> Result<Vec<u8>, AppError> {
    let mut child = command
        .spawn()
        .map_err(|err| AppError::ExternalTool(format!("failed to spawn ffmpeg for preview: {err}")))?;

    let mut stdout_pipe = child.stdout.take();
    let mut stderr_pipe = child.stderr.take();
    let stdout_task = tokio::spawn(async move {
        let mut out = Vec::new();
        if let Some(ref mut r) = stdout_pipe {
            let _ = r.read_to_end(&mut out).await;
        }
        out
    });
    let stderr_task = tokio::spawn(async move {
        let mut err = Vec::new();
        if let Some(ref mut r) = stderr_pipe {
            let _ = r.read_to_end(&mut err).await;
        }
        err
    });

    let status = tokio::select! {
        wait_res = child.wait() => {
            wait_res.map_err(|err| {
                stdout_task.abort();
                stderr_task.abort();
                AppError::ExternalTool(format!("failed waiting for ffmpeg preview: {err}"))
            })?
        }
        _ = tokio::time::sleep(timeout) => {
            let _ = child.kill().await;
            let _ = child.wait().await;
            stdout_task.abort();
            stderr_task.abort();
            return Err(AppError::ExternalTool(
                "ffmpeg preview extraction timed out".to_owned(),
            ));
        }
    };

    let out = stdout_task.await.unwrap_or_default();
    let err_bytes = stderr_task.await.unwrap_or_default();
    if !status.success() {
        let stderr = String::from_utf8_lossy(&err_bytes);
        return Err(AppError::ExternalTool(format!(
            "ffmpeg preview extraction failed: {}",
            stderr.trim()
        )));
    }
    if detect_image_format(&out) != Some(PreviewImageFormat::Jpeg) {
        return Err(AppError::ExternalTool(
            "ffmpeg preview output was not a valid JPEG".to_owned(),
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;
    use axum::Router;
    use axum::http::header;
    use axum::routing::get;
    use std::net::Ipv4Addr;
    use std::net::Ipv6Addr;
    use std::sync::Arc;
    use std::sync::Mutex;
    use tokio::net::TcpListener;

    const MIN_JPEG: &[u8] = &[0xff, 0xd8, 0xff, 0xe0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    const MIN_PNG: &[u8] = &[0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a, 0, 0, 0, 0];
    const MIN_GIF: &[u8] = b"GIF89a\x01\x00\x01\x00\x00\x00\x00;";
    const MIN_WEBP: &[u8] = b"RIFF\x10\x00\x00\x00WEBPVP8 ";

    fn ftyp_bytes(major: &[u8; 4], compat: &[&[u8; 4]]) -> Vec<u8> {
        let size = (16 + compat.len() * 4) as u32;
        let mut out = Vec::with_capacity(size as usize);
        out.extend_from_slice(&size.to_be_bytes());
        out.extend_from_slice(b"ftyp");
        out.extend_from_slice(major);
        out.extend_from_slice(&0u32.to_be_bytes());
        for brand in compat {
            out.extend_from_slice(*brand);
        }
        out
    }

    #[test]
    fn detect_image_format_sniffs_magic_bytes_and_rejects_non_images() {
        assert_eq!(detect_image_format(MIN_JPEG), Some(PreviewImageFormat::Jpeg));
        assert_eq!(detect_image_format(MIN_PNG), Some(PreviewImageFormat::Png));
        assert_eq!(detect_image_format(MIN_GIF), Some(PreviewImageFormat::Gif));
        assert_eq!(detect_image_format(MIN_WEBP), Some(PreviewImageFormat::Webp));
        assert_eq!(
            detect_image_format(&ftyp_bytes(b"avif", &[b"mif1"])),
            Some(PreviewImageFormat::Avif)
        );
        assert_eq!(
            detect_image_format(&ftyp_bytes(b"mif1", &[b"heic"])),
            Some(PreviewImageFormat::Heic)
        );
        assert_eq!(
            detect_image_format(&ftyp_bytes(b"heic", &[b"mif1"])),
            Some(PreviewImageFormat::Heic)
        );
        assert_eq!(
            detect_image_format(&ftyp_bytes(b"isom", &[b"mp42"])),
            None
        );
        assert_eq!(detect_image_format(b"<html><body>hi</body></html>"), None);
        assert_eq!(detect_image_format(b"<svg xmlns='http://www.w3.org/2000/svg'/>"), None);
        assert_eq!(detect_image_format(b""), None);
    }

    #[test]
    fn is_globally_routable_ip_filters_private_and_special_ranges() {
        assert!(is_globally_routable_ip(IpAddr::V4(Ipv4Addr::new(8, 8, 8, 8))));
        assert!(is_globally_routable_ip(IpAddr::V4(Ipv4Addr::new(142, 250, 1, 1))));
        assert!(is_globally_routable_ip(IpAddr::V6("2606:4700:4700::1111".parse().unwrap())));

        for ip in [
            "127.0.0.1",
            "10.0.0.1",
            "172.16.0.5",
            "192.168.1.1",
            "169.254.169.254",
            "100.64.0.1",
            "198.18.0.1",
            "0.0.0.0",
            "224.0.0.1",
            "240.0.0.1",
            "255.255.255.255",
            "192.0.2.1",
            "::1",
            "::",
            "fc00::1",
            "fd12:3456::1",
            "fe80::1",
            "fec0::1",
            "ff02::1",
            "2001:db8::1",
            "::ffff:127.0.0.1",
            "::ffff:10.0.0.1",
        ] {
            let parsed: IpAddr = ip.parse().expect("valid ip");
            assert!(!is_globally_routable_ip(parsed), "expected blocked IP: {ip}");
        }
        assert!(is_globally_routable_ip(IpAddr::V6(
            Ipv6Addr::new(0, 0, 0, 0, 0, 0xffff, 0x0808, 0x0808)
        )));
    }

    #[test]
    fn build_preview_request_headers_allowlists_and_strips_accept_encoding() {
        let mut raw = HashMap::new();
        raw.insert("Accept-Encoding".to_owned(), "gzip, deflate, br".to_owned());
        raw.insert("Referer".to_owned(), "https://www.tiktok.com/".to_owned());
        raw.insert("Cookie".to_owned(), "sid=abc".to_owned());
        raw.insert("X-Evil-Header".to_owned(), "bad".to_owned());
        raw.insert("Host".to_owned(), "evil.example".to_owned());

        let built = build_preview_request_headers(&raw);
        assert!(built.get("accept-encoding").is_none());
        assert!(built.get("x-evil-header").is_none());
        assert!(built.get("host").is_none());
        assert_eq!(built.get("referer").unwrap(), "https://www.tiktok.com/");
        assert_eq!(built.get("cookie").unwrap(), "sid=abc");
        assert!(built.get(USER_AGENT).is_some());
        assert_eq!(built.get(ACCEPT).unwrap(), DEFAULT_PREVIEW_ACCEPT);
    }

    #[tokio::test]
    async fn fetch_preview_image_blocks_private_ip_by_default() {
        let err = fetch_preview_image(
            "http://127.0.0.1:8080/thumb.jpg",
            &HashMap::new(),
            &PreviewFetchOptions::default(),
        )
        .await
        .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
    }

    #[tokio::test]
    async fn fetch_preview_image_with_fallbacks_handles_404_size_limit_and_cross_origin_cookie_strip() {
        let saw_cookie_after_redirect = Arc::new(Mutex::new(None::<String>));
        let saw_cookie_c = Arc::clone(&saw_cookie_after_redirect);

        let target_router = Router::new().route(
            "/ok.png",
            get(move |headers: axum::http::HeaderMap| {
                let saw_cookie_c = Arc::clone(&saw_cookie_c);
                async move {
                    *saw_cookie_c.lock().unwrap_or_else(|e| e.into_inner()) = headers
                        .get(header::COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .map(ToOwned::to_owned);
                    (
                        StatusCode::OK,
                        [(header::CONTENT_TYPE, "application/octet-stream")],
                        MIN_PNG.to_vec(),
                    )
                }
            }),
        );
        let target_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind target");
        let target_addr = target_listener.local_addr().expect("target addr");
        let target_srv = tokio::spawn(async move {
            let _ = axum::serve(target_listener, target_router).await;
        });

        let redirect_url = format!("http://{target_addr}/ok.png");
        let src_router = Router::new()
            .route("/missing.jpg", get(|| async { StatusCode::NOT_FOUND }))
            .route(
                "/big.jpg",
                get(|| async {
                    let mut big = MIN_JPEG.to_vec();
                    big.resize(2048, 0);
                    (StatusCode::OK, big)
                }),
            )
            .route(
                "/redirect",
                get(move || {
                    let redirect_url = redirect_url.clone();
                    async move { (StatusCode::FOUND, [(header::LOCATION, redirect_url)]) }
                }),
            );
        let src_listener = TcpListener::bind("127.0.0.1:0").await.expect("bind src");
        let src_addr = src_listener.local_addr().expect("src addr");
        let src_srv = tokio::spawn(async move {
            let _ = axum::serve(src_listener, src_router).await;
        });

        let opts = PreviewFetchOptions {
            allow_private_ips: true,
            max_bytes: 1024,
            timeout: Duration::from_secs(5),
            ..Default::default()
        };
        let mut headers = HashMap::new();
        headers.insert("Cookie".to_owned(), "secret=1".to_owned());

        // Fallback skips 404 and succeeds on cross-origin redirect without leaking Cookie
        let fetched = fetch_preview_image_with_fallbacks(
            &format!("http://{src_addr}/missing.jpg"),
            &[format!("http://{src_addr}/redirect")],
            &headers,
            &opts,
        )
        .await
        .expect("fallback success");
        assert_eq!(fetched.content_type, "image/png");
        assert_eq!(fetched.bytes, MIN_PNG);
        assert_eq!(
            saw_cookie_after_redirect
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .as_deref(),
            None
        );

        // Size limit rejects oversized body
        let size_err = fetch_preview_image(
            &format!("http://{src_addr}/big.jpg"),
            &HashMap::new(),
            &opts,
        )
        .await
        .unwrap_err();
        assert!(matches!(size_err, AppError::ExternalTool(_)));

        src_srv.abort();
        target_srv.abort();
    }

    fn run_ffmpeg_gen(args: &[&str]) -> Vec<u8> {
        let output = std::process::Command::new("ffmpeg")
            .args(args)
            .output()
            .expect("spawn ffmpeg test generator");
        assert!(
            output.status.success(),
            "ffmpeg failed: {}",
            String::from_utf8_lossy(&output.stderr)
        );
        output.stdout
    }

    #[tokio::test]
    async fn fetch_video_stream_preview_hls_master_aes128_png_disguised_picks_lowest_variant() {
        use crate::downloaders::aes128::encrypt_aes128_cbc;
        use crate::downloaders::aes128::iv_from_media_sequence;
        use std::sync::atomic::AtomicBool;

        let ts_bytes = run_ffmpeg_gen(&[
            "-v",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=0.4:size=320x180:rate=15",
            "-c:v",
            "libx264",
            "-preset",
            "ultrafast",
            "-f",
            "mpegts",
            "pipe:1",
        ]);
        let mut disguised = MIN_PNG.to_vec();
        disguised.extend_from_slice(&ts_bytes);
        let key: [u8; 16] = *b"0123456789abcdef";
        let enc_seg = encrypt_aes128_cbc(&key, &iv_from_media_sequence(0), &disguised);

        let hit_1080 = Arc::new(AtomicBool::new(false));
        let hit_1080_c = Arc::clone(&hit_1080);
        let hit_360 = Arc::new(AtomicBool::new(false));
        let hit_360_c = Arc::clone(&hit_360);

        let router = Router::new()
            .route(
                "/master.m3u8",
                get(|| async {
                    "#EXTM3U\n\
                     #EXT-X-STREAM-INF:BANDWIDTH=5000000,RESOLUTION=1920x1080\n\
                     v1080.m3u8\n\
                     #EXT-X-STREAM-INF:BANDWIDTH=700000,RESOLUTION=640x360\n\
                     v360.m3u8\n"
                }),
            )
            .route(
                "/v1080.m3u8",
                get(move || {
                    let hit_1080_c = Arc::clone(&hit_1080_c);
                    async move {
                        hit_1080_c.store(true, Ordering::Relaxed);
                        StatusCode::NOT_FOUND
                    }
                }),
            )
            .route(
                "/v360.m3u8",
                get(move || {
                    let hit_360_c = Arc::clone(&hit_360_c);
                    async move {
                        hit_360_c.store(true, Ordering::Relaxed);
                        "#EXTM3U\n\
                         #EXT-X-KEY:METHOD=AES-128,URI=\"key.bin\"\n\
                         #EXTINF:0.4,\n\
                         seg0.png\n"
                    }
                }),
            )
            .route("/key.bin", get(move || async move { key.to_vec() }))
            .route("/seg0.png", get(move || {
                let enc_seg = enc_seg.clone();
                async move { enc_seg }
            }));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let opts = PreviewFetchOptions {
            allow_private_ips: true,
            ffmpeg_path: Some("ffmpeg".to_owned()),
            ..Default::default()
        };
        let preview = fetch_preview(
            PreviewSourceKind::VideoStream,
            &format!("http://{addr}/master.m3u8"),
            &[],
            &HashMap::new(),
            &opts,
        )
        .await
        .expect("hls preview");

        assert_eq!(preview.content_type, "image/jpeg");
        assert_eq!(detect_image_format(&preview.bytes), Some(PreviewImageFormat::Jpeg));
        assert!(hit_360.load(Ordering::Relaxed));
        assert!(!hit_1080.load(Ordering::Relaxed));

        srv.abort();
    }

    #[tokio::test]
    async fn fetch_video_stream_preview_hls_fmp4_and_dash_mpd() {
        let dir = std::env::temp_dir().join(format!("smf-fmp4-dash-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let mp4_path = dir.join("frag.mp4");
        let status = std::process::Command::new("ffmpeg")
            .args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1.0:size=320x180:rate=15",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
                "-movflags",
                "frag_keyframe+empty_moov+default_base_moof",
            ])
            .arg(&mp4_path)
            .status()
            .expect("ffmpeg fmp4");
        assert!(status.success());
        let fmp4 = std::fs::read(&mp4_path).expect("read fmp4");
        let moof_pos = fmp4
            .windows(4)
            .position(|w| w == b"moof")
            .expect("find moof")
            - 4;
        let init_bytes = fmp4[..moof_pos].to_vec();
        let seg_bytes = fmp4[moof_pos..].to_vec();
        let _ = std::fs::remove_dir_all(&dir);

        let init_c = init_bytes.clone();
        let seg_c = seg_bytes.clone();
        let router = Router::new()
            .route(
                "/fmp4.m3u8",
                get(|| async {
                    "#EXTM3U\n\
                     #EXT-X-MAP:URI=\"init.mp4\"\n\
                     #EXTINF:1.0,\n\
                     seg_1.m4s\n"
                }),
            )
            .route(
                "/stream.mpd",
                get(|| async {
                    r#"<MPD type="dynamic">
                      <Period>
                        <AdaptationSet contentType="video" mimeType="video/mp4">
                          <Representation id="v360" bandwidth="500000" height="360">
                            <SegmentTemplate timescale="1" duration="1" media="seg_$Number$.m4s" initialization="init.mp4" startNumber="1"/>
                          </Representation>
                        </AdaptationSet>
                      </Period>
                    </MPD>"#
                }),
            )
            .route("/init.mp4", get(move || {
                let init_c = init_c.clone();
                async move { init_c }
            }))
            .route("/seg_1.m4s", get(move || {
                let seg_c = seg_c.clone();
                async move { seg_c }
            }));

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let opts = PreviewFetchOptions {
            allow_private_ips: true,
            ffmpeg_path: Some("ffmpeg".to_owned()),
            ..Default::default()
        };

        let hls_fmp4 = fetch_preview(
            PreviewSourceKind::VideoStream,
            &format!("http://{addr}/fmp4.m3u8"),
            &[],
            &HashMap::new(),
            &opts,
        )
        .await
        .expect("hls fmp4 preview");
        assert_eq!(hls_fmp4.content_type, "image/jpeg");
        assert_eq!(detect_image_format(&hls_fmp4.bytes), Some(PreviewImageFormat::Jpeg));

        let dash = fetch_preview(
            PreviewSourceKind::VideoStream,
            &format!("http://{addr}/stream.mpd"),
            &[],
            &HashMap::new(),
            &opts,
        )
        .await
        .expect("dash preview");
        assert_eq!(dash.content_type, "image/jpeg");
        assert_eq!(detect_image_format(&dash.bytes), Some(PreviewImageFormat::Jpeg));

        srv.abort();
    }

    #[tokio::test]
    async fn fetch_video_stream_preview_direct_faststart_and_non_faststart_range_bridge() {
        let dir = std::env::temp_dir().join(format!("smf-direct-vid-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let fast_path = dir.join("fast.mp4");
        let slow_path = dir.join("slow.mp4");
        let make_mp4 = |out: &Path, faststart: bool| {
            let mut cmd = std::process::Command::new("ffmpeg");
            cmd.args([
                "-v",
                "error",
                "-f",
                "lavfi",
                "-i",
                "testsrc=duration=1.5:size=320x180:rate=15",
                "-c:v",
                "libx264",
                "-preset",
                "ultrafast",
            ]);
            if faststart {
                cmd.args(["-movflags", "+faststart"]);
            }
            cmd.arg(out);
            let status = cmd.status().expect("ffmpeg direct mp4");
            assert!(status.success());
        };
        make_mp4(&fast_path, true);
        make_mp4(&slow_path, false);
        let fast_bytes = std::fs::read(&fast_path).expect("read fast");
        let slow_bytes = std::fs::read(&slow_path).expect("read slow");
        let _ = std::fs::remove_dir_all(&dir);

        let fast_c = fast_bytes.clone();
        let slow_c = slow_bytes.clone();
        let router = Router::new()
            .route(
                "/fast.mp4",
                get(move || {
                    let fast_c = fast_c.clone();
                    async move {
                        (
                            StatusCode::OK,
                            [(header::CONTENT_TYPE, "video/mp4")],
                            fast_c,
                        )
                    }
                }),
            )
            .route(
                "/slow.mp4",
                get(move |headers: HeaderMap| {
                    let slow_c = slow_c.clone();
                    async move {
                        let total = slow_c.len() as u64;
                        if let Some(range_raw) = headers.get(header::RANGE).and_then(|v| v.to_str().ok())
                            && let Some((start, end)) = parse_http_range_for_total(range_raw, total)
                        {
                            let body = slow_c[start as usize..=end as usize].to_vec();
                            let cr = format!("bytes {start}-{end}/{total}");
                            return (
                                StatusCode::PARTIAL_CONTENT,
                                [
                                    (header::CONTENT_TYPE, "video/mp4".to_owned()),
                                    (header::CONTENT_RANGE, cr),
                                ],
                                body,
                            );
                        }
                        (
                            StatusCode::OK,
                            [
                                (header::CONTENT_TYPE, "video/mp4".to_owned()),
                                (header::CONTENT_RANGE, format!("bytes 0-{}/{total}", total - 1)),
                            ],
                            slow_c,
                        )
                    }
                }),
            );

        let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
        let addr = listener.local_addr().expect("addr");
        let srv = tokio::spawn(async move {
            let _ = axum::serve(listener, router).await;
        });

        let opts = PreviewFetchOptions {
            allow_private_ips: true,
            ffmpeg_path: Some("ffmpeg".to_owned()),
            ..Default::default()
        };

        let fast_prev = fetch_preview(
            PreviewSourceKind::VideoStream,
            &format!("http://{addr}/fast.mp4"),
            &[],
            &HashMap::new(),
            &opts,
        )
        .await
        .expect("fast mp4 preview");
        assert_eq!(fast_prev.content_type, "image/jpeg");
        assert_eq!(detect_image_format(&fast_prev.bytes), Some(PreviewImageFormat::Jpeg));

        // Directly exercise the ephemeral loopback HTTP Range bridge with a tiny prefix.
        let tiny_prefix = slow_bytes[..64].to_vec();
        let bridge_jpeg = extract_jpeg_frame_via_range_bridge(
            format!("http://{addr}/slow.mp4"),
            tiny_prefix,
            slow_bytes.len() as u64,
            HashMap::new(),
            opts,
            "ffmpeg",
            "mp4",
        )
        .await
        .expect("range bridge preview");
        assert_eq!(detect_image_format(&bridge_jpeg), Some(PreviewImageFormat::Jpeg));

        srv.abort();
    }

    #[tokio::test]
    async fn fetch_video_stream_preview_blocks_ssrf_in_hls_playlist() {
        let fetched = FetchedBytes {
            bytes: b"#EXTM3U\n#EXTINF:2.0,\nhttp://127.0.0.1:1/secret.ts\n".to_vec(),
            status: StatusCode::OK,
            total_size: None,
            final_url: "https://public.example/list.m3u8".to_owned(),
        };
        let opts = PreviewFetchOptions {
            allow_private_ips: false,
            ffmpeg_path: Some("ffmpeg".to_owned()),
            ..Default::default()
        };
        let err = extract_frame_from_manifest_or_direct(fetched, &HashMap::new(), &opts)
            .await
            .unwrap_err();
        assert!(matches!(err, AppError::BadRequest(_)));
    }
}
