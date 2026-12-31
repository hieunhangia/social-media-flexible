use std::collections::BTreeMap;
use std::fs::File;
use std::io::{self, BufReader, BufWriter, Read, Write};
use std::path::{Path, PathBuf};
use std::time::Duration;

use lzma_rust2::XzReader;
use reqwest::header::{CONTENT_LENGTH, CONTENT_RANGE, ETAG, LAST_MODIFIED, LOCATION, RANGE};
use reqwest::{Client, Method, StatusCode, Url};
use serde::{Deserialize, Serialize};
use smf_core::tools::{
    BGUTIL_POT_PLUGIN_FILENAME, BinariesStatus, BinaryStatus, TOOLS_SUBDIR, YTDLP_PLUGINS_SUBDIR,
    app_data_dir_in_dir, platform_exe_name, probe_all_binaries, probe_binary,
};
use tokio::io::{AsyncWriteExt, BufWriter as TokioBufWriter};
use tokio::sync::mpsc;
use uuid::Uuid;

use crate::format::format_io_error;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(20);
const HEAD_TIMEOUT: Duration = Duration::from_secs(20);
const IO_BUFFER_BYTES: usize = 256 * 1024;
const PROGRESS_INTERVAL_BYTES: u64 = 256 * 1024;
const MAX_REDIRECTS: usize = 8;
const MAX_TAR_META_BYTES: u64 = 1024 * 1024;
const VERSIONS_FILENAME: &str = ".versions.json";
const USER_AGENT: &str = "social-media-flexible-desktop/0.1";

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DesktopBinariesStatus {
    pub core: BinariesStatus,
    pub bgutil_pot: BinaryStatus,
    pub bgutil_pot_plugin: BinaryStatus,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ToolId {
    Ffmpeg,
    YtDlp,
    GalleryDl,
    Deno,
    BgutilPot,
    BgutilPotPlugin,
}

impl ToolId {
    pub const ALL: [Self; 6] = [
        Self::Ffmpeg,
        Self::YtDlp,
        Self::GalleryDl,
        Self::Deno,
        Self::BgutilPot,
        Self::BgutilPotPlugin,
    ];

    pub fn base_name(self) -> &'static str {
        match self {
            Self::Ffmpeg => "ffmpeg",
            Self::YtDlp => "yt-dlp",
            Self::GalleryDl => "gallery-dl",
            Self::Deno => "deno",
            Self::BgutilPot => "bgutil-pot",
            Self::BgutilPotPlugin => "bgutil-pot-plugin",
        }
    }

    pub fn display_name(self) -> &'static str {
        self.base_name()
    }

    pub fn exe_name(self) -> String {
        match self {
            Self::BgutilPotPlugin => BGUTIL_POT_PLUGIN_FILENAME.to_owned(),
            other => platform_exe_name(other.base_name()),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ArchiveKind {
    Direct,
    Zip,
    TarXz,
    PluginZip,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct ToolSpec {
    pub id: ToolId,
    pub url: &'static str,
    pub archive: ArchiveKind,
}

#[derive(Debug, Clone, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RemoteFingerprint {
    pub release_tag: Option<String>,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    pub content_length: Option<u64>,
}

type VersionsMap = BTreeMap<String, RemoteFingerprint>;

#[derive(Debug, Clone)]
pub enum InstallStage {
    Checking,
    Downloading {
        downloaded: u64,
        total: Option<u64>,
    },
    Extracting,
}

#[derive(Debug, Clone)]
pub enum InstallEvent {
    Progress {
        tool: ToolId,
        index: usize,
        total: usize,
        stage: InstallStage,
    },
    Finished {
        installed: Vec<ToolId>,
        skipped: Vec<(ToolId, String)>,
    },
    Failed {
        tool: Option<ToolId>,
        message: String,
    },
}

#[derive(Debug, Clone)]
pub enum UpdateEvent {
    Progress {
        tool: ToolId,
        index: usize,
        total: usize,
        stage: InstallStage,
    },
    Finished {
        updated: Vec<ToolId>,
        up_to_date: Vec<ToolId>,
        skipped: Vec<(ToolId, String)>,
        errors: Vec<(Option<ToolId>, String)>,
    },
}

fn missing_tools(status: &DesktopBinariesStatus) -> Vec<ToolId> {
    let mut missing = Vec::new();
    if !status.core.ffmpeg.available {
        missing.push(ToolId::Ffmpeg);
    }
    if !status.core.yt_dlp.available {
        missing.push(ToolId::YtDlp);
    }
    if !status.core.gallery_dl.available {
        missing.push(ToolId::GalleryDl);
    }
    if !status.core.deno.available {
        missing.push(ToolId::Deno);
    }
    if !status.bgutil_pot.available {
        missing.push(ToolId::BgutilPot);
    }
    if !status.bgutil_pot_plugin.available {
        missing.push(ToolId::BgutilPotPlugin);
    }
    missing
}

pub fn missing_required_tools(status: &DesktopBinariesStatus) -> Vec<ToolId> {
    missing_tools(status)
        .into_iter()
        .filter(|id| spec_for_current_platform(*id).is_ok())
        .collect()
}

pub async fn probe_desktop_binaries(
    ytdlp_path: String,
    gallery_dl_path: String,
    ffmpeg_path: String,
    deno_path: String,
    bgutil_pot_path: String,
    plugin_zip_path: PathBuf,
) -> DesktopBinariesStatus {
    let (core, bgutil_pot, bgutil_pot_plugin) = tokio::join!(
        probe_all_binaries(&ytdlp_path, &gallery_dl_path, &ffmpeg_path, &deno_path),
        probe_binary(&bgutil_pot_path, "--version"),
        probe_ytdlp_plugin(plugin_zip_path),
    );
    DesktopBinariesStatus {
        core,
        bgutil_pot,
        bgutil_pot_plugin,
    }
}

async fn probe_ytdlp_plugin(zip_path: PathBuf) -> BinaryStatus {
    let path_str = zip_path.to_string_lossy().into_owned();
    let available = tokio::task::spawn_blocking(move || validate_ytdlp_plugin_zip(&zip_path).is_ok())
        .await
        .unwrap_or(false);
    BinaryStatus {
        available,
        path: path_str,
        version: None,
    }
}

fn validate_ytdlp_plugin_zip(zip_path: &Path) -> Result<(), String> {
    let file = File::open(zip_path)
        .map_err(|e| format_io_error("Không mở được gói plugin yt-dlp", &e))?;
    let mut archive = zip::ZipArchive::new(BufReader::with_capacity(IO_BUFFER_BYTES, file))
        .map_err(|e| format!("Gói plugin yt-dlp không hợp lệ ({e})."))?;

    let has_plugin_entry = (0..archive.len()).any(|i| {
        archive
            .by_index_raw(i)
            .ok()
            .is_some_and(|entry| entry.name().replace('\\', "/").starts_with("yt_dlp_plugins/"))
    });
    if has_plugin_entry {
        Ok(())
    } else {
        Err("Gói plugin yt-dlp thiếu thư mục yt_dlp_plugins/.".to_owned())
    }
}

pub fn target_tools_dir() -> Result<PathBuf, String> {
    let exe = std::env::current_exe()
        .map_err(|e| format_io_error("Không xác định được thư mục chứa ứng dụng", &e))?;
    let dir = exe
        .parent()
        .ok_or_else(|| "Không xác định được thư mục chứa ứng dụng.".to_owned())?;
    Ok(app_data_dir_in_dir(dir).join(TOOLS_SUBDIR))
}

pub fn spec_for_current_platform(id: ToolId) -> Result<ToolSpec, &'static str> {
    spec_for_platform(id, std::env::consts::OS, std::env::consts::ARCH)
}

pub fn spec_for_platform(id: ToolId, os: &str, arch: &str) -> Result<ToolSpec, &'static str> {
    let (url, archive) = match (os, arch, id) {
        ("linux", "x86_64", ToolId::YtDlp) => (
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux",
            ArchiveKind::Direct,
        ),
        ("linux", "x86_64", ToolId::GalleryDl) => (
            "https://codeberg.org/mikf/gallery-dl/releases/download/latest/gallery-dl.bin",
            ArchiveKind::Direct,
        ),
        ("linux", "x86_64", ToolId::Deno) => (
            "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-unknown-linux-gnu.zip",
            ArchiveKind::Zip,
        ),
        ("linux", "x86_64", ToolId::Ffmpeg) => (
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz",
            ArchiveKind::TarXz,
        ),
        ("linux", "x86_64", ToolId::BgutilPot) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-pot-linux-x86_64",
            ArchiveKind::Direct,
        ),
        ("linux", "x86_64", ToolId::BgutilPotPlugin) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-ytdlp-pot-provider-rs.zip",
            ArchiveKind::PluginZip,
        ),

        ("linux", "aarch64", ToolId::YtDlp) => (
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp_linux_aarch64",
            ArchiveKind::Direct,
        ),
        ("linux", "aarch64", ToolId::GalleryDl) => {
            return Err("gallery-dl chưa có bản binary chính thức cho Linux ARM64.");
        }
        ("linux", "aarch64", ToolId::Deno) => (
            "https://github.com/denoland/deno/releases/latest/download/deno-aarch64-unknown-linux-gnu.zip",
            ArchiveKind::Zip,
        ),
        ("linux", "aarch64", ToolId::Ffmpeg) => (
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linuxarm64-gpl.tar.xz",
            ArchiveKind::TarXz,
        ),
        ("linux", "aarch64", ToolId::BgutilPot) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-pot-linux-aarch64",
            ArchiveKind::Direct,
        ),
        ("linux", "aarch64", ToolId::BgutilPotPlugin) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-ytdlp-pot-provider-rs.zip",
            ArchiveKind::PluginZip,
        ),

        ("windows", "x86_64", ToolId::YtDlp) => (
            "https://github.com/yt-dlp/yt-dlp/releases/latest/download/yt-dlp.exe",
            ArchiveKind::Direct,
        ),
        ("windows", "x86_64", ToolId::GalleryDl) => (
            "https://codeberg.org/mikf/gallery-dl/releases/download/latest/gallery-dl.exe",
            ArchiveKind::Direct,
        ),
        ("windows", "x86_64", ToolId::Deno) => (
            "https://github.com/denoland/deno/releases/latest/download/deno-x86_64-pc-windows-msvc.zip",
            ArchiveKind::Zip,
        ),
        ("windows", "x86_64", ToolId::Ffmpeg) => (
            "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-win64-gpl.zip",
            ArchiveKind::Zip,
        ),
        ("windows", "x86_64", ToolId::BgutilPot) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-pot-windows-x86_64.exe",
            ArchiveKind::Direct,
        ),
        ("windows", "x86_64", ToolId::BgutilPotPlugin) => (
            "https://github.com/jim60105/bgutil-ytdlp-pot-provider-rs/releases/latest/download/bgutil-ytdlp-pot-provider-rs.zip",
            ArchiveKind::PluginZip,
        ),

        _ => return Err("Chưa hỗ trợ tự tải công cụ cho hệ điều hành hoặc kiến trúc này."),
    };

    Ok(ToolSpec { id, url, archive })
}

struct PreparedContext {
    tools_dir: PathBuf,
    download_client: Client,
    probe_client: Client,
}

fn prepare_context() -> Result<PreparedContext, String> {
    let tools_dir = target_tools_dir()?;
    std::fs::create_dir_all(&tools_dir)
        .map_err(|e| format_io_error("Không tạo được thư mục data/tools cạnh ứng dụng", &e))?;

    let download_client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("Không khởi tạo được kết nối tải xuống: {e}"))?;

    let probe_client = Client::builder()
        .connect_timeout(CONNECT_TIMEOUT)
        .redirect(reqwest::redirect::Policy::none())
        .user_agent(USER_AGENT)
        .build()
        .map_err(|e| format!("Không khởi tạo được kết nối kiểm tra phiên bản: {e}"))?;

    Ok(PreparedContext {
        tools_dir,
        download_client,
        probe_client,
    })
}

fn partition_supported(tools: impl IntoIterator<Item = ToolId>) -> (Vec<ToolSpec>, Vec<(ToolId, String)>) {
    let mut supported = Vec::new();
    let mut skipped = Vec::new();
    for id in tools {
        match spec_for_current_platform(id) {
            Ok(spec) => supported.push(spec),
            Err(reason) => skipped.push((id, reason.to_owned())),
        }
    }
    (supported, skipped)
}

pub async fn install_tools(tools: Vec<ToolId>, tx: mpsc::Sender<InstallEvent>) {
    let ctx = match prepare_context() {
        Ok(ctx) => ctx,
        Err(message) => {
            let _ = tx.send(InstallEvent::Failed { tool: None, message }).await;
            return;
        }
    };

    let (downloadable, skipped) = partition_supported(tools);
    let total_count = downloadable.len();
    let mut installed = Vec::new();
    let mut versions = load_versions(&ctx.tools_dir);

    for (idx, spec) in downloadable.into_iter().enumerate() {
        let index = idx + 1;
        let _ = tx
            .send(InstallEvent::Progress {
                tool: spec.id,
                index,
                total: total_count,
                stage: InstallStage::Checking,
            })
            .await;

        let probed_fp = probe_remote_fingerprint(&ctx.probe_client, spec.url)
            .await
            .ok();

        match download_and_install_one(&ctx.download_client, &ctx.tools_dir, spec, |stage| {
            let tx = tx.clone();
            async move {
                let _ = tx
                    .send(InstallEvent::Progress {
                        tool: spec.id,
                        index,
                        total: total_count,
                        stage,
                    })
                    .await;
            }
        })
        .await
        {
            Ok(installed_fp) => {
                let merged = match probed_fp {
                    Some(probed) => merge_fingerprints(probed, installed_fp),
                    None => installed_fp,
                };
                versions.insert(spec.id.base_name().to_owned(), merged);
                let _ = save_versions(&ctx.tools_dir, &versions);
                installed.push(spec.id);
            }
            Err(message) => {
                let _ = tx
                    .send(InstallEvent::Failed {
                        tool: Some(spec.id),
                        message,
                    })
                    .await;
                return;
            }
        }
    }

    let _ = tx
        .send(InstallEvent::Finished { installed, skipped })
        .await;
}

pub async fn check_and_update_all_tools(
    binaries: DesktopBinariesStatus,
    tx: mpsc::Sender<UpdateEvent>,
) {
    let ctx = match prepare_context() {
        Ok(ctx) => ctx,
        Err(message) => {
            let _ = tx
                .send(UpdateEvent::Finished {
                    updated: Vec::new(),
                    up_to_date: Vec::new(),
                    skipped: Vec::new(),
                    errors: vec![(None, message)],
                })
                .await;
            return;
        }
    };

    let (supported, skipped) = partition_supported(ToolId::ALL);
    let total_count = supported.len();
    let mut versions = load_versions(&ctx.tools_dir);
    let mut updated = Vec::new();
    let mut up_to_date = Vec::new();
    let mut errors = Vec::new();

    for (idx, spec) in supported.into_iter().enumerate() {
        let index = idx + 1;
        let _ = tx
            .send(UpdateEvent::Progress {
                tool: spec.id,
                index,
                total: total_count,
                stage: InstallStage::Checking,
            })
            .await;

        let local_status = match spec.id {
            ToolId::Ffmpeg => &binaries.core.ffmpeg,
            ToolId::YtDlp => &binaries.core.yt_dlp,
            ToolId::GalleryDl => &binaries.core.gallery_dl,
            ToolId::Deno => &binaries.core.deno,
            ToolId::BgutilPot => &binaries.bgutil_pot,
            ToolId::BgutilPotPlugin => &binaries.bgutil_pot_plugin,
        };
        let recorded = versions.get(spec.id.base_name());

        let remote_fp = match probe_remote_fingerprint(&ctx.probe_client, spec.url).await {
            Ok(fp) => fp,
            Err(err) => {
                errors.push((Some(spec.id), err));
                continue;
            }
        };

        if local_status.available
            && is_up_to_date(
                spec.id,
                local_status.version.as_deref(),
                recorded,
                &remote_fp,
            )
        {
            if recorded.is_none() {
                versions.insert(spec.id.base_name().to_owned(), remote_fp);
                let _ = save_versions(&ctx.tools_dir, &versions);
            }
            up_to_date.push(spec.id);
            continue;
        }

        match download_and_install_one(&ctx.download_client, &ctx.tools_dir, spec, |stage| {
            let tx = tx.clone();
            async move {
                let _ = tx
                    .send(UpdateEvent::Progress {
                        tool: spec.id,
                        index,
                        total: total_count,
                        stage,
                    })
                    .await;
            }
        })
        .await
        {
            Ok(installed_fp) => {
                let merged = merge_fingerprints(remote_fp, installed_fp);
                versions.insert(spec.id.base_name().to_owned(), merged);
                let _ = save_versions(&ctx.tools_dir, &versions);
                updated.push(spec.id);
            }
            Err(err) => errors.push((Some(spec.id), err)),
        }
    }

    let _ = tx
        .send(UpdateEvent::Finished {
            updated,
            up_to_date,
            skipped,
            errors,
        })
        .await;
}

/// Walks redirects manually in a single pass so we extract `release_tag` from intermediate
/// GitHub/Codeberg `Location` headers AND read `ETag`/`Last-Modified`/`Content-Length` from
/// the final response without making redundant HTTP round-trips.
async fn probe_remote_fingerprint(
    probe_client: &Client,
    initial_url: &str,
) -> Result<RemoteFingerprint, String> {
    let mut current_url =
        Url::parse(initial_url).map_err(|e| format!("URL cập nhật không hợp lệ: {e}"))?;
    let mut release_tag: Option<String> = extract_release_tag(initial_url).map(ToOwned::to_owned);
    let mut use_range_get = false;

    for _ in 0..=MAX_REDIRECTS {
        let req = if use_range_get {
            probe_client
                .request(Method::GET, current_url.clone())
                .header(RANGE, "bytes=0-0")
        } else {
            probe_client.request(Method::HEAD, current_url.clone())
        };

        let resp = req
            .timeout(HEAD_TIMEOUT)
            .send()
            .await
            .map_err(|e| format!("Không kết nối được máy chủ cập nhật ({e})."))?;

        let status = resp.status();
        if status.is_redirection() {
            let Some(loc) = resp.headers().get(LOCATION).and_then(|v| v.to_str().ok()) else {
                return Err(format!(
                    "Máy chủ trả về chuyển hướng HTTP {} không có đích.",
                    status.as_u16()
                ));
            };
            if release_tag.is_none() {
                release_tag = extract_release_tag(loc).map(ToOwned::to_owned);
            }
            current_url = current_url
                .join(loc)
                .map_err(|e| format!("Đường dẫn chuyển hướng không hợp lệ: {e}"))?;
            continue;
        }

        if !use_range_get
            && matches!(
                status,
                StatusCode::FORBIDDEN
                    | StatusCode::METHOD_NOT_ALLOWED
                    | StatusCode::NOT_IMPLEMENTED
            )
        {
            use_range_get = true;
            continue;
        }

        if !status.is_success() {
            return Err(format!("Máy chủ trả về lỗi HTTP {}.", status.as_u16()));
        }

        let mut fp = fingerprint_from_response(&resp);
        if fp.release_tag.is_none() {
            fp.release_tag = release_tag;
        }
        return Ok(fp);
    }

    Err("Quá nhiều lượt chuyển hướng khi kiểm tra phiên bản mới.".to_owned())
}

fn merge_fingerprints(probed: RemoteFingerprint, installed: RemoteFingerprint) -> RemoteFingerprint {
    RemoteFingerprint {
        release_tag: probed.release_tag.or(installed.release_tag),
        etag: probed.etag.or(installed.etag),
        last_modified: probed.last_modified.or(installed.last_modified),
        content_length: probed.content_length.or(installed.content_length),
    }
}

fn parse_content_length_from_headers(headers: &reqwest::header::HeaderMap) -> Option<u64> {
    if let Some(range) = headers.get(CONTENT_RANGE).and_then(|v| v.to_str().ok())
        && let Some((_, total)) = range.rsplit_once('/')
        && let Ok(parsed) = total.trim().parse::<u64>()
    {
        return Some(parsed);
    }
    headers
        .get(CONTENT_LENGTH)
        .and_then(|v| v.to_str().ok())
        .and_then(|s| s.trim().parse::<u64>().ok())
}

fn normalize_etag(etag: &str) -> &str {
    let trimmed = etag.trim();
    trimmed
        .strip_prefix("W/")
        .or_else(|| trimmed.strip_prefix("w/"))
        .unwrap_or(trimmed)
        .trim()
}

fn fingerprint_from_response(resp: &reqwest::Response) -> RemoteFingerprint {
    let headers = resp.headers();
    let etag = headers
        .get(ETAG)
        .and_then(|v| v.to_str().ok())
        .map(|s| normalize_etag(s).to_owned())
        .filter(|s| !s.is_empty());
    let last_modified = headers
        .get(LAST_MODIFIED)
        .and_then(|v| v.to_str().ok())
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty());
    let content_length = parse_content_length_from_headers(headers);
    let release_tag = extract_release_tag(resp.url().as_str()).map(ToOwned::to_owned);
    RemoteFingerprint {
        release_tag,
        etag,
        last_modified,
        content_length,
    }
}

fn load_versions(tools_dir: &Path) -> VersionsMap {
    let path = tools_dir.join(VERSIONS_FILENAME);
    let Ok(raw) = std::fs::read_to_string(path) else {
        return VersionsMap::new();
    };
    serde_json::from_str(&raw).unwrap_or_default()
}

fn save_versions(tools_dir: &Path, map: &VersionsMap) -> Result<(), String> {
    let path = tools_dir.join(VERSIONS_FILENAME);
    let tmp = TempFileGuard::new(tools_dir.join(format!(".versions-{}.tmp", Uuid::new_v4())));
    let json = serde_json::to_string_pretty(map)
        .map_err(|e| format!("Không mã hóa được tệp phiên bản: {e}"))?;
    std::fs::write(&tmp.path, json)
        .map_err(|e| format_io_error("Không lưu được tệp phiên bản công cụ", &e))?;
    atomic_replace(&tmp.path, &path)
        .map_err(|e| format_io_error("Không cập nhật được tệp phiên bản công cụ", &e))?;
    let _ = tmp.into_path();
    Ok(())
}

pub fn extract_release_tag(url: &str) -> Option<&str> {
    let (_, after) = url.split_once("/releases/download/")?;
    let (tag, _) = after.split_once('/')?;
    if tag.is_empty() || tag == "latest" {
        None
    } else {
        Some(tag)
    }
}

pub fn is_up_to_date(
    tool: ToolId,
    local_version: Option<&str>,
    recorded: Option<&RemoteFingerprint>,
    remote: &RemoteFingerprint,
) -> bool {
    if let Some(rec) = recorded {
        if let (Some(rt), Some(nt)) = (rec.release_tag.as_deref(), remote.release_tag.as_deref()) {
            return rt == nt;
        }
        if let (Some(re), Some(ne)) = (rec.etag.as_deref(), remote.etag.as_deref()) {
            return normalize_etag(re) == normalize_etag(ne);
        }
        if let (Some(rl), Some(nl)) = (
            rec.last_modified.as_deref(),
            remote.last_modified.as_deref(),
        ) {
            if let (Some(rc), Some(nc)) = (rec.content_length, remote.content_length) {
                return rl == nl && rc == nc;
            }
            return rl == nl;
        }
        if let (Some(rc), Some(nc)) = (rec.content_length, remote.content_length) {
            return rc == nc;
        }
        return false;
    }

    let Some(local) = local_version.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let Some(tag) = remote.release_tag.as_deref() else {
        return false;
    };
    let clean_tag = tag.strip_prefix('v').unwrap_or(tag);
    match tool {
        ToolId::YtDlp | ToolId::GalleryDl => local == clean_tag || local == tag,
        ToolId::Deno => local
            .strip_prefix("deno ")
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|ver| ver == clean_tag || ver == tag),
        ToolId::BgutilPot => local
            .strip_prefix("bgutil-pot ")
            .and_then(|rest| rest.split_whitespace().next())
            .is_some_and(|ver| ver == clean_tag || ver == tag),
        ToolId::Ffmpeg | ToolId::BgutilPotPlugin => false,
    }
}

async fn download_and_install_one<F, Fut>(
    client: &Client,
    tools_dir: &Path,
    spec: ToolSpec,
    on_stage: F,
) -> Result<RemoteFingerprint, String>
where
    F: Fn(InstallStage) -> Fut,
    Fut: std::future::Future<Output = ()>,
{
    let exe_name = spec.id.exe_name();
    let is_plugin = spec.archive == ArchiveKind::PluginZip;
    let dest_dir = if is_plugin {
        let dir = tools_dir.join(YTDLP_PLUGINS_SUBDIR);
        std::fs::create_dir_all(&dir)
            .map_err(|e| format_io_error("Không tạo được thư mục yt-dlp-plugins", &e))?;
        dir
    } else {
        tools_dir.to_path_buf()
    };
    let dest_path = dest_dir.join(&exe_name);
    let download_tmp = TempFileGuard::new(dest_dir.join(format!(
        ".smf-dep-{}-{}.download",
        spec.id.base_name(),
        Uuid::new_v4()
    )));

    on_stage(InstallStage::Downloading {
        downloaded: 0,
        total: None,
    })
    .await;

    let mut resp = client.get(spec.url).send().await.map_err(|e| {
        format!(
            "Không tải được {}: kiểm tra kết nối mạng ({e}).",
            spec.id.display_name()
        )
    })?;

    if !resp.status().is_success() {
        return Err(format!(
            "Máy chủ trả về lỗi HTTP {} khi tải {}.",
            resp.status().as_u16(),
            spec.id.display_name()
        ));
    }

    let fingerprint = fingerprint_from_response(&resp);
    let total_bytes = resp.content_length();
    let raw_file = tokio::fs::File::create(&download_tmp.path)
        .await
        .map_err(|e| format_io_error("Không ghi được vào thư mục data/tools cạnh ứng dụng", &e))?;
    let mut writer = TokioBufWriter::with_capacity(IO_BUFFER_BYTES, raw_file);

    let mut downloaded: u64 = 0;
    let mut last_reported: u64 = 0;
    while let Some(chunk) = resp
        .chunk()
        .await
        .map_err(|e| format!("Gián đoạn khi tải {}: {e}", spec.id.display_name()))?
    {
        writer
            .write_all(&chunk)
            .await
            .map_err(|e| format_io_error("Không ghi được tệp tạm khi tải công cụ", &e))?;
        downloaded += chunk.len() as u64;
        if downloaded.saturating_sub(last_reported) >= PROGRESS_INTERVAL_BYTES
            || total_bytes.is_some_and(|t| downloaded >= t)
        {
            last_reported = downloaded;
            on_stage(InstallStage::Downloading {
                downloaded,
                total: total_bytes,
            })
            .await;
        }
    }
    writer
        .flush()
        .await
        .map_err(|e| format_io_error("Không hoàn tất ghi tệp tải xuống", &e))?;
    drop(writer);

    if spec.archive != ArchiveKind::Direct {
        on_stage(InstallStage::Extracting).await;
    }

    let archive_path = download_tmp.path.clone();
    let archive_kind = spec.archive;
    let tool_id = spec.id;

    let staged_path = match archive_kind {
        ArchiveKind::Direct => download_tmp.into_path(),
        ArchiveKind::PluginZip => {
            let check_path = archive_path.clone();
            tokio::task::spawn_blocking(move || validate_ytdlp_plugin_zip(&check_path))
                .await
                .map_err(|e| format!("Lỗi tác vụ kiểm tra {}: {e}", tool_id.display_name()))??;
            download_tmp.into_path()
        }
        ArchiveKind::Zip | ArchiveKind::TarXz => {
            let staged_tmp = TempFileGuard::new(tools_dir.join(format!(
                ".smf-dep-{}-{}.bin",
                tool_id.base_name(),
                Uuid::new_v4()
            )));
            let out_path = staged_tmp.path.clone();
            let target_name = exe_name.clone();
            let extract_res = tokio::task::spawn_blocking(move || match archive_kind {
                ArchiveKind::Zip => extract_zip_member(&archive_path, &target_name, &out_path),
                ArchiveKind::TarXz => extract_tar_xz_member(&archive_path, &target_name, &out_path),
                ArchiveKind::Direct | ArchiveKind::PluginZip => unreachable!(),
            })
            .await
            .map_err(|e| format!("Lỗi tác vụ giải nén {}: {e}", tool_id.display_name()))?;
            extract_res?;
            drop(download_tmp);
            staged_tmp.into_path()
        }
    };

    let staged_guard = TempFileGuard::new(staged_path);
    if !is_plugin {
        set_executable_permissions(&staged_guard.path)
            .map_err(|e| format_io_error("Không cấp quyền thực thi cho công cụ", &e))?;
    }

    atomic_replace(&staged_guard.path, &dest_path)
        .map_err(|e| format_io_error("Không cài đặt được công cụ vào thư mục data/tools", &e))?;
    let _ = staged_guard.into_path();

    Ok(fingerprint)
}

fn matches_target_member(entry_name: &str, target_name: &str) -> bool {
    let normalized = entry_name.replace('\\', "/");
    let trimmed = normalized.trim_start_matches("./");
    trimmed == target_name || trimmed.ends_with(&format!("/bin/{target_name}"))
}

fn copy_to_buffered_file(src: &mut impl Read, dest_path: &Path) -> Result<(), String> {
    let out = File::create(dest_path)
        .map_err(|e| format_io_error("Không tạo được tệp công cụ", &e))?;
    let mut writer = BufWriter::with_capacity(IO_BUFFER_BYTES, out);
    io::copy(src, &mut writer)
        .map_err(|e| format_io_error("Không giải nén được tệp công cụ", &e))?;
    writer
        .flush()
        .map_err(|e| format_io_error("Không ghi hoàn tất tệp công cụ", &e))?;
    Ok(())
}

pub fn extract_zip_member(
    archive_path: &Path,
    target_name: &str,
    dest_path: &Path,
) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|e| format_io_error("Không mở được tệp nén zip", &e))?;
    let mut archive = zip::ZipArchive::new(file)
        .map_err(|e| format!("Tệp nén zip bị hỏng hoặc không hợp lệ: {e}"))?;

    for i in 0..archive.len() {
        let mut entry = archive
            .by_index(i)
            .map_err(|e| format!("Không đọc được mục trong tệp zip: {e}"))?;
        if entry.is_dir() {
            continue;
        }
        if matches_target_member(entry.name(), target_name) {
            return copy_to_buffered_file(&mut entry, dest_path);
        }
    }

    Err(format!(
        "Không tìm thấy '{target_name}' bên trong tệp nén zip."
    ))
}

pub fn extract_tar_xz_member(
    archive_path: &Path,
    target_name: &str,
    dest_path: &Path,
) -> Result<(), String> {
    let file = File::open(archive_path)
        .map_err(|e| format_io_error("Không mở được tệp nén tar.xz", &e))?;
    let mut xz = XzReader::new(BufReader::with_capacity(IO_BUFFER_BYTES, file), true);
    let mut header = [0u8; 512];
    let mut gnu_long_name: Option<String> = None;
    let mut pax_path: Option<String> = None;

    loop {
        if !read_tar_header(&mut xz, &mut header)? || header.iter().all(|&b| b == 0) {
            break;
        }

        let size = parse_tar_size(&header[124..136])
            .map_err(|msg| format!("Tệp nén tar.xz không hợp lệ: {msg}"))?;
        let typeflag = header[156];
        let padding = (512 - (size % 512)) % 512;

        if typeflag == b'L' {
            let data = read_tar_bytes(&mut xz, size, padding)?;
            gnu_long_name = Some(nul_terminated_str(&data));
            continue;
        }
        if typeflag == b'x' {
            let data = read_tar_bytes(&mut xz, size, padding)?;
            if let Some(path) = parse_pax_path(&data) {
                pax_path = Some(path);
            }
            continue;
        }

        let full_path = pax_path
            .take()
            .or_else(|| gnu_long_name.take())
            .unwrap_or_else(|| parse_ustar_path(&header));

        let is_regular_file = typeflag == b'0' || typeflag == 0;
        if is_regular_file && matches_target_member(&full_path, target_name) {
            let mut limited = (&mut xz).take(size);
            return copy_to_buffered_file(&mut limited, dest_path);
        }

        skip_exact(&mut xz, size.saturating_add(padding))?;
    }

    Err(format!(
        "Không tìm thấy '{target_name}' bên trong tệp nén tar.xz."
    ))
}

fn read_tar_header(reader: &mut impl Read, buf: &mut [u8; 512]) -> Result<bool, String> {
    let mut filled = 0;
    while filled < buf.len() {
        let n = reader
            .read(&mut buf[filled..])
            .map_err(|e| format!("Tệp nén tar.xz bị hỏng hoặc không hợp lệ: {e}"))?;
        if n == 0 {
            return if filled == 0 {
                Ok(false)
            } else {
                Err("Tệp nén tar.xz bị cắt cụt.".to_owned())
            };
        }
        filled += n;
    }
    Ok(true)
}

fn read_tar_bytes(reader: &mut impl Read, size: u64, padding: u64) -> Result<Vec<u8>, String> {
    if size > MAX_TAR_META_BYTES {
        return Err("Metadata trong tệp nén tar.xz vượt quá giới hạn an toàn.".to_owned());
    }
    let mut buf = vec![0u8; size as usize];
    reader
        .read_exact(&mut buf)
        .map_err(|e| format!("Không đọc được dữ liệu trong tar.xz: {e}"))?;
    skip_exact(reader, padding)?;
    Ok(buf)
}

fn skip_exact(reader: &mut impl Read, mut count: u64) -> Result<(), String> {
    let mut scratch = [0u8; 16 * 1024];
    while count > 0 {
        let to_read = (count as usize).min(scratch.len());
        let n = reader
            .read(&mut scratch[..to_read])
            .map_err(|e| format!("Tệp nén tar.xz bị hỏng hoặc không hợp lệ: {e}"))?;
        if n == 0 {
            return Err("Tệp nén tar.xz bị cắt cụt.".to_owned());
        }
        count -= n as u64;
    }
    Ok(())
}

fn parse_tar_size(field: &[u8]) -> Result<u64, &'static str> {
    if let Some(&first) = field.first()
        && first & 0x80 != 0
    {
        let mut value: u64 = 0;
        for &b in &field[1..] {
            value = value
                .checked_shl(8)
                .and_then(|v| v.checked_add(u64::from(b)))
                .ok_or("kích thước tệp tràn số")?;
        }
        return Ok(value);
    }

    let raw = nul_terminated_str(field);
    let text = raw.trim();
    if text.is_empty() {
        return Ok(0);
    }
    u64::from_str_radix(text, 8).map_err(|_| "kích thước octal không hợp lệ")
}

fn nul_terminated_str(bytes: &[u8]) -> String {
    let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
    String::from_utf8_lossy(&bytes[..end]).into_owned()
}

fn parse_ustar_path(header: &[u8; 512]) -> String {
    let name = nul_terminated_str(&header[0..100]);
    let prefix = nul_terminated_str(&header[345..500]);
    if prefix.is_empty() {
        name
    } else {
        format!("{prefix}/{name}")
    }
}

fn parse_pax_path(data: &[u8]) -> Option<String> {
    let text = String::from_utf8_lossy(data);
    for line in text.lines() {
        if let Some((_, kv)) = line.split_once(' ')
            && let Some(path) = kv.strip_prefix("path=")
        {
            return Some(path.to_owned());
        }
    }
    None
}

fn atomic_replace(src: &Path, dest: &Path) -> io::Result<()> {
    #[cfg(windows)]
    {
        if dest.exists() {
            let backup = dest.with_extension(format!("old-{}", Uuid::new_v4()));
            std::fs::rename(dest, &backup)?;
            match std::fs::rename(src, dest) {
                Ok(()) => {
                    let _ = std::fs::remove_file(&backup);
                    return Ok(());
                }
                Err(err) => {
                    let _ = std::fs::rename(&backup, dest);
                    return Err(err);
                }
            }
        }
    }
    std::fs::rename(src, dest)
}

fn set_executable_permissions(path: &Path) -> io::Result<()> {
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o755))?;
    }
    #[cfg(not(unix))]
    {
        let _ = path;
    }
    Ok(())
}

struct TempFileGuard {
    path: PathBuf,
    armed: bool,
}

impl TempFileGuard {
    fn new(path: PathBuf) -> Self {
        Self { path, armed: true }
    }

    fn into_path(mut self) -> PathBuf {
        self.armed = false;
        self.path.clone()
    }
}

impl Drop for TempFileGuard {
    fn drop(&mut self) {
        if self.armed {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use lzma_rust2::{XzOptions, XzWriter};
    use smf_core::tools::BinaryStatus;
    use zip::write::SimpleFileOptions;

    fn status(available: bool) -> BinaryStatus {
        BinaryStatus {
            available,
            path: String::new(),
            version: None,
        }
    }

    #[test]
    fn missing_tools_returns_only_unavailable_in_order() {
        let all_ok = DesktopBinariesStatus {
            core: BinariesStatus {
                yt_dlp: status(true),
                gallery_dl: status(true),
                ffmpeg: status(true),
                deno: status(true),
            },
            bgutil_pot: status(true),
            bgutil_pot_plugin: status(true),
        };
        assert!(missing_tools(&all_ok).is_empty());

        let partial = DesktopBinariesStatus {
            core: BinariesStatus {
                yt_dlp: status(false),
                gallery_dl: status(true),
                ffmpeg: status(false),
                deno: status(true),
            },
            bgutil_pot: status(false),
            bgutil_pot_plugin: status(false),
        };
        assert_eq!(
            missing_tools(&partial),
            vec![
                ToolId::Ffmpeg,
                ToolId::YtDlp,
                ToolId::BgutilPot,
                ToolId::BgutilPotPlugin,
            ]
        );
    }

    #[test]
    fn validate_plugin_zip_checks_yt_dlp_plugins_prefix() {
        let base = std::env::temp_dir().join(format!("smf-plugin-zip-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).expect("dir");

        let valid_zip = base.join("valid.zip");
        {
            let file = File::create(&valid_zip).expect("create valid zip");
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file(
                "yt_dlp_plugins/extractor/getpot_bgutil_http.py",
                SimpleFileOptions::default(),
            )
            .expect("start entry");
            zw.write_all(b"# plugin").expect("write");
            zw.finish().expect("finish");
        }
        assert!(validate_ytdlp_plugin_zip(&valid_zip).is_ok());

        let invalid_zip = base.join("invalid.zip");
        {
            let file = File::create(&invalid_zip).expect("create invalid zip");
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file("wrong_root/plugin.py", SimpleFileOptions::default())
                .expect("start entry");
            zw.write_all(b"# wrong").expect("write");
            zw.finish().expect("finish");
        }
        assert!(validate_ytdlp_plugin_zip(&invalid_zip).is_err());

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn spec_for_platform_covers_supported_targets() {
        assert_eq!(
            spec_for_platform(ToolId::YtDlp, "linux", "x86_64")
                .expect("linux x64 ytdlp")
                .archive,
            ArchiveKind::Direct
        );
        assert_eq!(
            spec_for_platform(ToolId::Ffmpeg, "linux", "x86_64")
                .expect("linux x64 ffmpeg")
                .archive,
            ArchiveKind::TarXz
        );
        assert_eq!(
            spec_for_platform(ToolId::Ffmpeg, "windows", "x86_64")
                .expect("win x64 ffmpeg")
                .archive,
            ArchiveKind::Zip
        );
        assert!(spec_for_platform(ToolId::GalleryDl, "linux", "aarch64").is_err());
        assert!(spec_for_platform(ToolId::Ffmpeg, "macos", "aarch64").is_err());
    }

    #[test]
    fn extract_zip_member_handles_root_and_bin_subdir() {
        let base = std::env::temp_dir().join(format!("smf-deps-zip-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).expect("base");

        let deno_zip = base.join("deno.zip");
        {
            let file = File::create(&deno_zip).expect("create zip");
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file("deno", SimpleFileOptions::default())
                .expect("start deno");
            zw.write_all(b"DENO_BYTES").expect("write deno");
            zw.finish().expect("finish zip");
        }
        let deno_out = base.join("deno");
        extract_zip_member(&deno_zip, "deno", &deno_out).expect("extract deno");
        assert_eq!(std::fs::read(&deno_out).expect("read"), b"DENO_BYTES");

        let ffmpeg_zip = base.join("ffmpeg.zip");
        {
            let file = File::create(&ffmpeg_zip).expect("create ffmpeg zip");
            let mut zw = zip::ZipWriter::new(file);
            zw.start_file(
                "ffmpeg-master-win64-gpl/bin/ffmpeg.exe",
                SimpleFileOptions::default(),
            )
            .expect("start ffmpeg");
            zw.write_all(b"FFMPEG_WIN").expect("write ffmpeg");
            zw.finish().expect("finish zip");
        }
        let ffmpeg_out = base.join("ffmpeg.exe");
        extract_zip_member(&ffmpeg_zip, "ffmpeg.exe", &ffmpeg_out).expect("extract ffmpeg");
        assert_eq!(std::fs::read(&ffmpeg_out).expect("read"), b"FFMPEG_WIN");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn extract_tar_xz_member_extracts_nested_bin_file() {
        let base = std::env::temp_dir().join(format!("smf-deps-tarxz-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&base).expect("base");

        let archive_path = base.join("ffmpeg.tar.xz");
        {
            let file = File::create(&archive_path).expect("create tar.xz");
            let mut xz_writer =
                XzWriter::new(file, XzOptions::with_preset(1)).expect("create xz writer");
            let payload = b"FFMPEG_LINUX_STATIC";
            let mut header = [0u8; 512];
            let entry_name = b"ffmpeg-master-linux64-gpl/bin/ffmpeg";
            header[..entry_name.len()].copy_from_slice(entry_name);
            header[100..108].copy_from_slice(b"0000755\0");
            let size_oct = format!("{:011o}\0", payload.len());
            header[124..136].copy_from_slice(size_oct.as_bytes());
            header[156] = b'0';
            header[257..263].copy_from_slice(b"ustar\0");
            xz_writer.write_all(&header).expect("write tar header");
            xz_writer.write_all(payload).expect("write tar payload");
            let padding = (512 - (payload.len() % 512)) % 512;
            xz_writer
                .write_all(&vec![0u8; padding])
                .expect("write tar padding");
            xz_writer
                .write_all(&[0u8; 1024])
                .expect("write tar eof blocks");
            xz_writer.finish().expect("finish xz");
        }

        let out = base.join("ffmpeg");
        extract_tar_xz_member(&archive_path, "ffmpeg", &out).expect("extract tar.xz");
        assert_eq!(std::fs::read(&out).expect("read"), b"FFMPEG_LINUX_STATIC");

        let _ = std::fs::remove_dir_all(&base);
    }

    #[test]
    fn release_tag_and_up_to_date_matching() {
        assert_eq!(
            extract_release_tag(
                "https://github.com/yt-dlp/yt-dlp/releases/download/2026.03.13/yt-dlp_linux"
            ),
            Some("2026.03.13")
        );
        assert_eq!(
            extract_release_tag("/mikf/gallery-dl/releases/download/v1.29.7/gallery-dl.bin"),
            Some("v1.29.7")
        );
        assert_eq!(
            extract_release_tag(
                "https://github.com/BtbN/FFmpeg-Builds/releases/download/latest/ffmpeg-master-latest-linux64-gpl.tar.xz"
            ),
            None
        );

        let remote_yt = RemoteFingerprint {
            release_tag: Some("2026.03.13".to_owned()),
            etag: Some("\"abc\"".to_owned()),
            last_modified: Some("Mon, 01 Jan 2026 00:00:00 GMT".to_owned()),
            content_length: Some(100),
        };
        let same_tag = RemoteFingerprint {
            release_tag: Some("2026.03.13".to_owned()),
            etag: None,
            last_modified: None,
            content_length: None,
        };
        let diff_tag = RemoteFingerprint {
            release_tag: Some("2026.01.01".to_owned()),
            ..same_tag.clone()
        };
        let weak_etag = RemoteFingerprint {
            release_tag: None,
            etag: Some("W/\"abc\"".to_owned()),
            last_modified: Some("Mon, 01 Jan 2026 00:00:00 GMT".to_owned()),
            content_length: Some(100),
        };
        let strong_etag = RemoteFingerprint {
            release_tag: None,
            etag: Some("\"abc\"".to_owned()),
            last_modified: None,
            content_length: None,
        };
        let diff_etag = RemoteFingerprint {
            release_tag: None,
            etag: Some("\"xyz\"".to_owned()),
            last_modified: None,
            content_length: None,
        };

        assert!(is_up_to_date(ToolId::YtDlp, None, Some(&same_tag), &remote_yt));
        assert!(!is_up_to_date(ToolId::YtDlp, None, Some(&diff_tag), &remote_yt));
        assert!(is_up_to_date(ToolId::Ffmpeg, None, Some(&weak_etag), &strong_etag));
        assert!(!is_up_to_date(ToolId::Ffmpeg, None, Some(&weak_etag), &diff_etag));
        assert!(is_up_to_date(
            ToolId::YtDlp,
            Some("2026.03.13"),
            None,
            &remote_yt
        ));
        assert!(!is_up_to_date(
            ToolId::YtDlp,
            Some("2026.01.01"),
            None,
            &remote_yt
        ));

        let remote_deno = RemoteFingerprint {
            release_tag: Some("v2.2.4".to_owned()),
            etag: None,
            last_modified: None,
            content_length: None,
        };
        assert!(is_up_to_date(
            ToolId::Deno,
            Some("deno 2.2.4 (stable, release, x86_64-unknown-linux-gnu)"),
            None,
            &remote_deno
        ));
        assert!(!is_up_to_date(
            ToolId::Deno,
            Some("deno 2.1.0 (stable, release, x86_64-unknown-linux-gnu)"),
            None,
            &remote_deno
        ));

        let remote_pot = RemoteFingerprint {
            release_tag: Some("v0.8.1".to_owned()),
            etag: None,
            last_modified: None,
            content_length: None,
        };
        assert!(is_up_to_date(
            ToolId::BgutilPot,
            Some("bgutil-pot 0.8.1"),
            None,
            &remote_pot
        ));
        assert!(!is_up_to_date(
            ToolId::BgutilPot,
            Some("bgutil-pot 0.7.0"),
            None,
            &remote_pot
        ));
    }
}
