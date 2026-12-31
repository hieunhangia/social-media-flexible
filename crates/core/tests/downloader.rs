use std::collections::HashMap;
use std::ffi::OsStr;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::time::Duration;

use axum::Router;
use axum::body::Body;
use axum::extract::State;
use axum::http::{HeaderMap, StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::head;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

use smf_core::core::cancel::cancel_pair;
use smf_core::core::error::AppError;
use smf_core::downloaders::hls::{
    ManifestFormat, build_manifest_ffmpeg_args, build_pipe_ffmpeg_args, download_manifest,
    strip_disguised_ts_prefix,
};
use smf_core::downloaders::remux::build_ffmpeg_args;
use smf_core::downloaders::{
    DEFAULT_USER_AGENT, DownloadConfig, DownloadProgress, DownloadRequest, ManifestDownloadRequest,
    RemuxRequest, SegmentedDownloader, SpeedEstimator, TransportConfig, TransportPool,
    parse_retry_after, remux_lossless,
};

struct TempDirGuard {
    path: PathBuf,
}

impl TempDirGuard {
    fn new(prefix: &str) -> Self {
        let path = std::env::temp_dir().join(format!("{prefix}-{}", Uuid::new_v4()));
        std::fs::create_dir_all(&path).expect("create temp dir");
        Self { path }
    }

    fn path(&self) -> &Path {
        &self.path
    }
}

impl Drop for TempDirGuard {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.path);
    }
}

fn deterministic_payload(len: usize) -> Vec<u8> {
    (0..len).map(|i| ((i * 37 + 13) % 251) as u8).collect()
}

fn parse_range_header(headers: &HeaderMap, total: usize) -> Option<(usize, usize)> {
    let raw = headers.get(header::RANGE)?.to_str().ok()?;
    let spec = raw.strip_prefix("bytes=")?;
    let (start_s, end_s) = spec.split_once('-')?;
    let start: usize = start_s.parse().ok()?;
    let end: usize = if end_s.is_empty() {
        total.checked_sub(1)?
    } else {
        end_s.parse().ok()?
    };
    if start > end || end >= total {
        return None;
    }
    Some((start, end))
}

fn part_path_for(dest: &Path) -> PathBuf {
    let mut os = dest.as_os_str().to_os_string();
    os.push(".part");
    PathBuf::from(os)
}

async fn spawn_server(router: Router) -> String {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        axum::serve(listener, router).await.expect("serve");
    });
    format!("http://{addr}")
}

fn fast_config() -> DownloadConfig {
    DownloadConfig {
        initial_connections: 4,
        max_connections: 4,
        min_segment_size: 1024,
        max_block_size: 4096,
        max_retries: 3,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        stall_timeout: Duration::from_secs(4),
        progress_interval: Duration::from_millis(20),
    }
}

type HeaderLog = Arc<Mutex<Vec<(Option<String>, Option<String>)>>>;

#[derive(Clone)]
struct ServerState {
    payload: Arc<Vec<u8>>,
    seen_headers: HeaderLog,
    head_count: Arc<AtomicUsize>,
}

#[tokio::test]
async fn segmented_download_exact_match_and_progress() {
    let payload = Arc::new(deterministic_payload(16 * 1024));
    let state = ServerState {
        payload,
        seen_headers: Arc::new(Mutex::new(Vec::new())),
        head_count: Arc::new(AtomicUsize::new(0)),
    };

    let router = Router::new()
        .route(
            "/file",
            head(|State(s): State<ServerState>| async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, s.payload.len().to_string())
                    .header(header::ACCEPT_RANGES, "bytes")
                    .body(Body::empty())
                    .unwrap()
            })
            .get(
                |State(s): State<ServerState>, headers: HeaderMap| async move {
                    if let Some((start, end)) = parse_range_header(&headers, s.payload.len()) {
                        let slice = s.payload[start..=end].to_vec();
                        let content_range = format!("bytes {start}-{end}/{}", s.payload.len());
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(header::CONTENT_RANGE, content_range)
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .header(header::ACCEPT_RANGES, "bytes")
                            .body(Body::from(slice))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .header(header::CONTENT_LENGTH, s.payload.len().to_string())
                        .body(Body::from((*s.payload).clone()))
                        .unwrap()
                },
            ),
        )
        .with_state(state.clone());

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-seg");
    let dest = dir.path().join("video.bin");

    let downloader = SegmentedDownloader::new(fast_config()).expect("build downloader");
    let (_handle, token) = cancel_pair();

    let events: Arc<Mutex<Vec<DownloadProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let cb = Arc::new(move |p: DownloadProgress| {
        if let Ok(mut guard) = events_cb.try_lock() {
            guard.push(p);
        }
    });

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/file"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: true,
                resume: false,
            },
            token,
            Some(cb),
        )
        .await
        .expect("segmented download should succeed");

    assert!(res.segments_used >= 2);
    assert_eq!(res.bytes_written, state.payload.len() as u64);
    assert_eq!(res.crc32, Some(crc32fast::hash(&state.payload)));
    assert_eq!(std::fs::read(&dest).expect("read dest"), *state.payload);
    assert!(!part_path_for(&dest).exists());

    let recorded = events.lock().await;
    let last = recorded.last().expect("final progress event");
    assert_eq!(last.downloaded_bytes, state.payload.len() as u64);
    assert_eq!(last.total_bytes, Some(state.payload.len() as u64));
}

#[tokio::test]
async fn single_stream_fallback_when_range_ignored() {
    let payload = Arc::new(deterministic_payload(10 * 1024));
    let payload_get = Arc::clone(&payload);
    let router = Router::new().route(
        "/single",
        head(move || {
            let len = payload.len();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, len.to_string())
                    .body(Body::empty())
                    .unwrap()
            }
        })
        .get(move || {
            let body = (*payload_get).clone();
            async move {
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, body.len().to_string())
                    .body(Body::from(body))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-single");
    let dest = dir.path().join("single.bin");
    let expected = deterministic_payload(10 * 1024);

    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_handle, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/single"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: true,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("single-stream download should succeed");

    assert_eq!(res.segments_used, 1);
    assert_eq!(res.bytes_written, expected.len() as u64);
    assert_eq!(res.crc32, Some(crc32fast::hash(&expected)));
    assert_eq!(std::fs::read(&dest).expect("read dest"), expected);
    assert!(!part_path_for(&dest).exists());
}

#[tokio::test]
async fn flaky_range_server_retries_503_and_resumes_truncated_segment() {
    let payload = Arc::new(deterministic_payload(16 * 1024));
    let fail_once_503 = Arc::new(AtomicBool::new(true));
    let truncate_once = Arc::new(AtomicBool::new(true));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    let payload_srv = Arc::clone(&payload);
    let fail_srv = Arc::clone(&fail_once_503);
    let trunc_srv = Arc::clone(&truncate_once);

    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            let payload = Arc::clone(&payload_srv);
            let fail_once = Arc::clone(&fail_srv);
            let trunc_once = Arc::clone(&trunc_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = match stream.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");

                if method == "HEAD" {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nAccept-Ranges: bytes\r\nConnection: close\r\n\r\n",
                        payload.len()
                    );
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let mut range = None;
                for line in req.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("range")
                        && let Some(spec) = v.trim().strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(start), Ok(end)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        range = Some((start, end));
                    }
                }

                let Some((start, end)) = range else {
                    let resp = "HTTP/1.1 400 Bad Request\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                };

                if start == 0 && end > 0 && fail_once.swap(false, Ordering::SeqCst) {
                    let resp = "HTTP/1.1 503 Service Unavailable\r\nContent-Length: 0\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }

                let slice = &payload[start..=end];
                let content_range = format!("bytes {start}-{end}/{}", payload.len());
                let header = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: {content_range}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    slice.len()
                );
                let _ = stream.write_all(header.as_bytes()).await;

                if start > 0 && trunc_once.swap(false, Ordering::SeqCst) {
                    let _ = stream.write_all(&slice[..slice.len() / 2]).await;
                    let _ = stream.shutdown().await;
                    return;
                }

                let _ = stream.write_all(slice).await;
                let _ = stream.shutdown().await;
            });
        }
    });

    let base_url = format!("http://{addr}");
    let dir = TempDirGuard::new("dl-flaky");
    let dest = dir.path().join("flaky.bin");

    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_handle, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/flaky"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("flaky download should succeed after retry");

    assert!(res.segments_used >= 2);
    assert_eq!(std::fs::read(&dest).expect("read dest"), *payload);
    assert!(!part_path_for(&dest).exists());
}

#[tokio::test]
async fn custom_headers_forwarded_and_403_fails_fast_cleaning_part() {
    let state = ServerState {
        payload: Arc::new(Vec::new()),
        seen_headers: Arc::new(Mutex::new(Vec::new())),
        head_count: Arc::new(AtomicUsize::new(0)),
    };

    let router = Router::new()
        .route(
            "/forbidden",
            head(
                |State(s): State<ServerState>, headers: HeaderMap| async move {
                    s.head_count.fetch_add(1, Ordering::SeqCst);
                    let referer = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let cookie = headers
                        .get(header::COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    s.seen_headers.lock().await.push((referer, cookie));
                    StatusCode::FORBIDDEN
                },
            )
            .get(
                |State(s): State<ServerState>, headers: HeaderMap| async move {
                    let referer = headers
                        .get(header::REFERER)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    let cookie = headers
                        .get(header::COOKIE)
                        .and_then(|v| v.to_str().ok())
                        .map(str::to_owned);
                    s.seen_headers.lock().await.push((referer, cookie));
                    StatusCode::FORBIDDEN
                },
            ),
        )
        .with_state(state.clone());

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-403");
    let dest = dir.path().join("nope.bin");

    let mut headers = HashMap::new();
    headers.insert("Referer".to_owned(), "https://example.com/watch".to_owned());
    headers.insert("Cookie".to_owned(), "session=abc123".to_owned());

    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_handle, token) = cancel_pair();

    let err = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/forbidden"),
                dest_path: dest.clone(),
                headers,
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect_err("403 must fail");

    assert!(matches!(err, AppError::Download(_)));
    assert!(!dest.exists());
    assert!(!part_path_for(&dest).exists());
    // 0-RTT probe-and-stream must fail fast on 403 in 1 single GET request (0 HEAD requests).
    assert_eq!(state.head_count.load(Ordering::SeqCst), 0);

    let seen = state.seen_headers.lock().await;
    assert_eq!(seen.len(), 1);
    for (referer, cookie) in seen.iter() {
        assert_eq!(referer.as_deref(), Some("https://example.com/watch"));
        assert_eq!(cookie.as_deref(), Some("session=abc123"));
    }
}

#[tokio::test]
async fn cancel_mid_stream_returns_canceled_and_removes_part() {
    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("local_addr");
    tokio::spawn(async move {
        use tokio::io::{AsyncReadExt, AsyncWriteExt};
        while let Ok((mut stream, _)) = listener.accept().await {
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = match stream.read(&mut buf).await {
                    Ok(n) if n > 0 => n,
                    _ => return,
                };
                let req = String::from_utf8_lossy(&buf[..n]);
                let first_line = req.lines().next().unwrap_or("");
                let method = first_line.split_whitespace().next().unwrap_or("");
                if method == "HEAD" {
                    let resp =
                        "HTTP/1.1 200 OK\r\nContent-Length: 102400\r\nConnection: close\r\n\r\n";
                    let _ = stream.write_all(resp.as_bytes()).await;
                    return;
                }
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 102400\r\nConnection: close\r\n\r\n";
                if stream.write_all(resp.as_bytes()).await.is_err() {
                    return;
                }
                let chunk = vec![42u8; 1024];
                for _ in 0..100 {
                    if stream.write_all(&chunk).await.is_err() {
                        break;
                    }
                    tokio::time::sleep(Duration::from_millis(40)).await;
                }
            });
        }
    });

    let base_url = format!("http://{addr}");
    let dir = TempDirGuard::new("dl-cancel");
    let dest = dir.path().join("slow.bin");

    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (handle, token) = cancel_pair();

    let handle_ref = tokio::spawn(async move {
        tokio::time::sleep(Duration::from_millis(120)).await;
        handle.cancel();
    });

    let err = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/slow"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect_err("canceled download should return error");

    let _ = handle_ref.await;
    assert!(matches!(err, AppError::Canceled(_)));
    assert!(!dest.exists());
    assert!(!part_path_for(&dest).exists());
}

#[tokio::test]
async fn cancel_handle_drop_does_not_trigger_cancellation() {
    let (handle, token) = cancel_pair();
    drop(handle);
    assert!(!token.is_canceled());
    let timed_out = tokio::time::timeout(Duration::from_millis(50), token.cancelled()).await;
    assert!(
        timed_out.is_err(),
        "cancelled() must pend when sender drops"
    );
}

#[test]
fn build_ffmpeg_args_omits_faststart_for_single_pass_remux() {
    let v = Path::new("v.mp4");
    let a = Path::new("a.m4a");

    let mp4_args = build_ffmpeg_args(v, a, Path::new("out.remuxing.mp4"));
    assert!(mp4_args.iter().any(|x| x == OsStr::new("-c")));
    assert!(mp4_args.iter().any(|x| x == OsStr::new("copy")));
    assert!(!mp4_args.iter().any(|x| x == OsStr::new("-movflags")));
    assert!(!mp4_args.iter().any(|x| x == OsStr::new("+faststart")));

    let mkv_args = build_ffmpeg_args(v, a, Path::new("out.remuxing.mkv"));
    assert!(!mkv_args.iter().any(|x| x == OsStr::new("-movflags")));
    assert!(!mkv_args.iter().any(|x| x == OsStr::new("+faststart")));
}

#[test]
fn build_pipe_ffmpeg_args_uses_mpegts_stdin_without_faststart() {
    let args: Vec<String> = build_pipe_ffmpeg_args(Path::new("out.remuxing.mp4"))
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(args.windows(2).any(|w| w == ["-f", "mpegts"]));
    assert!(args.windows(2).any(|w| w == ["-fflags", "+genpts"]));
    assert!(args.windows(2).any(|w| w == ["-i", "pipe:0"]));
    assert!(args.windows(2).any(|w| w == ["-c", "copy"]));
    assert!(!args.contains(&"-movflags".to_owned()));
    assert!(!args.contains(&"+faststart".to_owned()));
    assert_eq!(args.last().map(String::as_str), Some("out.remuxing.mp4"));
}

#[tokio::test]
async fn remux_lossless_error_paths_and_no_leftover_temp() {
    let dir = TempDirGuard::new("remux-err");
    let missing_v = dir.path().join("missing_v.mp4");
    let existing_a = dir.path().join("a.m4a");
    std::fs::write(&existing_a, b"audio").expect("write audio");
    let output = dir.path().join("final.mp4");
    let temp = dir.path().join("final.remuxing.mp4");

    let (_handle, token) = cancel_pair();
    let err = remux_lossless(
        "ffmpeg",
        RemuxRequest {
            video_path: missing_v,
            audio_path: existing_a.clone(),
            output_path: output.clone(),
            delete_inputs: false,
        },
        token.clone(),
    )
    .await
    .expect_err("missing input must fail");
    assert!(matches!(err, AppError::BadRequest(_)));
    assert!(!temp.exists());

    let existing_v = dir.path().join("v.mp4");
    std::fs::write(&existing_v, b"video").expect("write video");
    let err = remux_lossless(
        "definitely-not-a-real-ffmpeg-binary-xyz",
        RemuxRequest {
            video_path: existing_v,
            audio_path: existing_a,
            output_path: output,
            delete_inputs: false,
        },
        token,
    )
    .await
    .expect_err("missing ffmpeg binary must fail");
    assert!(matches!(err, AppError::ExternalTool(_)));
    assert!(!temp.exists());
}

fn make_ts_packet(payload_fill: u8) -> Vec<u8> {
    let mut pkt = vec![payload_fill; 188];
    pkt[0] = 0x47;
    pkt
}

#[test]
fn strip_disguised_ts_prefix_handles_fake_image_headers_and_raw_streams() {
    let mut valid_ts = Vec::new();
    valid_ts.extend(make_ts_packet(0x11));
    valid_ts.extend(make_ts_packet(0x22));
    valid_ts.extend(make_ts_packet(0x33));

    // Raw TS untouched
    assert_eq!(strip_disguised_ts_prefix(&valid_ts), valid_ts.as_slice());

    // Fake PNG header + TS
    let mut png_wrapped = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0x00, 0x00];
    png_wrapped.extend_from_slice(&valid_ts);
    assert_eq!(strip_disguised_ts_prefix(&png_wrapped), valid_ts.as_slice());

    // Fake JPEG header + TS
    let mut jpg_wrapped = vec![0xFF, 0xD8, 0xFF, 0xE0, 0x00, 0x10, b'J', b'F', b'I', b'F'];
    jpg_wrapped.extend_from_slice(&valid_ts);
    assert_eq!(strip_disguised_ts_prefix(&jpg_wrapped), valid_ts.as_slice());

    // Fake GIF header + 2-packet TS
    let mut two_pkt = Vec::new();
    two_pkt.extend(make_ts_packet(0x44));
    two_pkt.extend(make_ts_packet(0x55));
    let mut gif_wrapped = b"GIF89a\x01\x00\x01\x00".to_vec();
    gif_wrapped.extend_from_slice(&two_pkt);
    assert_eq!(strip_disguised_ts_prefix(&gif_wrapped), two_pkt.as_slice());

    // Non-TS fMP4 passthrough
    let fmp4 = b"\x00\x00\x00\x18ftypisom\x00\x00\x02\x00isomiso6mp41";
    assert_eq!(strip_disguised_ts_prefix(fmp4), fmp4.as_slice());
}

#[test]
fn build_manifest_ffmpeg_args_hls_and_dash_security_and_resilience() {
    let mut headers = HashMap::new();
    headers.insert(
        "Referer".to_owned(),
        "https://www.instagram.com/\r\nInjected: bad".to_owned(),
    );
    headers.insert("User-Agent".to_owned(), "TestUA\n".to_owned());
    headers.insert(" \r\n ".to_owned(), "ignored".to_owned());

    let hls_mp4 = ManifestDownloadRequest {
        url: "https://cdn.example.com/manifest-s1/01003.vl".to_owned(),
        output_path: PathBuf::from("out.mp4"),
        headers,
    };
    let args: Vec<String> =
        build_manifest_ffmpeg_args(&hls_mp4, ManifestFormat::Hls, Path::new("out.remuxing.mp4"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();

    let hdr_idx = args
        .iter()
        .position(|s| s == "-headers")
        .expect("-headers flag");
    let input_idx = args.iter().position(|s| s == "-i").expect("-i flag");
    assert!(hdr_idx < input_idx, "-headers must appear before -i");
    assert_eq!(
        args[hdr_idx + 1],
        "Referer: https://www.instagram.com/Injected: bad\r\nUser-Agent: TestUA\r\n"
    );

    // Security & resilience flags must be before -i and never allow file://
    let proto_idx = args
        .iter()
        .position(|s| s == "-protocol_whitelist")
        .expect("protocol_whitelist");
    assert!(proto_idx < input_idx);
    assert_eq!(args[proto_idx + 1], "http,https,tcp,tls,crypto");
    assert!(!args[proto_idx + 1].contains("file"));
    assert!(args.windows(2).any(|w| w == ["-allowed_extensions", "ALL"]));
    assert!(
        args.windows(2)
            .any(|w| w == ["-allowed_segment_extensions", "ALL"])
    );
    assert!(args.windows(2).any(|w| w == ["-extension_picky", "0"]));
    assert!(args.windows(2).any(|w| w == ["-seg_max_retry", "3"]));
    assert!(args.windows(2).any(|w| w == ["-reconnect", "1"]));
    assert!(args.windows(2).any(|w| w == ["-rw_timeout", "30000000"]));
    assert!(!args.contains(&"-movflags".to_owned()));
    assert!(!args.contains(&"+faststart".to_owned()));
    assert!(!args.contains(&"-bsf:a".to_owned()));

    // DASH must NOT include HLS-only options, and injects default Chrome UA when missing
    let dash_mp4 = ManifestDownloadRequest {
        url: "https://cdn.example.com/manifest.mpd".to_owned(),
        output_path: PathBuf::from("out.mp4"),
        headers: HashMap::new(),
    };
    let dash_args: Vec<String> =
        build_manifest_ffmpeg_args(&dash_mp4, ManifestFormat::Dash, Path::new("out.remuxing.mp4"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
    let dash_hdr_idx = dash_args
        .iter()
        .position(|s| s == "-headers")
        .expect("-headers flag on dash");
    assert_eq!(
        dash_args[dash_hdr_idx + 1],
        format!("User-Agent: {DEFAULT_USER_AGENT}\r\n")
    );
    assert!(
        dash_args
            .windows(2)
            .any(|w| w == ["-protocol_whitelist", "http,https,tcp,tls,crypto"])
    );
    assert!(
        dash_args
            .windows(2)
            .any(|w| w == ["-allowed_extensions", "ALL"])
    );
    assert!(!dash_args.contains(&"-allowed_segment_extensions".to_owned()));
    assert!(!dash_args.contains(&"-extension_picky".to_owned()));
    assert!(!dash_args.contains(&"-seg_max_retry".to_owned()));
    assert!(!dash_args.contains(&"-bsf:a".to_owned()));
    assert!(!dash_args.contains(&"-movflags".to_owned()));

    // Non-MP4 output omits -movflags
    let hls_mkv = ManifestDownloadRequest {
        url: "https://cdn.example.com/master.m3u8".to_owned(),
        output_path: PathBuf::from("out.mkv"),
        headers: HashMap::new(),
    };
    let mkv_args: Vec<String> =
        build_manifest_ffmpeg_args(&hls_mkv, ManifestFormat::Hls, Path::new("out.remuxing.mkv"))
            .into_iter()
            .map(|s| s.to_string_lossy().into_owned())
            .collect();
    assert!(!mkv_args.contains(&"-movflags".to_owned()));
}

#[cfg(unix)]
#[tokio::test]
async fn native_hls_vod_pipes_disguised_png_segments_without_temp_ts_and_fires_remux_callback() {
    use std::os::unix::fs::PermissionsExt;

    let mut clean_ts = Vec::new();
    clean_ts.extend(make_ts_packet(0x11));
    clean_ts.extend(make_ts_packet(0x22));
    clean_ts.extend(make_ts_packet(0x33));
    let mut disguised_seg = vec![0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0xDE, 0xAD];
    disguised_seg.extend_from_slice(&clean_ts);

    let seg_bytes = Arc::new(disguised_seg);
    let router = Router::new()
        .route(
            "/manifest-s1/01003.vl",
            axum::routing::get(|| async move {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXT-X-STREAM-INF:BANDWIDTH=1500000,RESOLUTION=1280x720\n/stream/low.vl\n#EXT-X-STREAM-INF:BANDWIDTH=4500000,RESOLUTION=1920x1080\n/stream/high.vl\n",
                )
            }),
        )
        .route(
            "/stream/high.vl",
            axum::routing::get(|| async move {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/obj/seg_a\n#EXTINF:2.0,\n/obj/seg_b\n#EXTINF:2.0,\n/obj/seg_c\n#EXT-X-ENDLIST\n",
                )
            }),
        )
        .route(
            "/obj/{id}",
            axum::routing::get({
                let seg_bytes = Arc::clone(&seg_bytes);
                move || {
                    let bytes = (*seg_bytes).clone();
                    async move { ([(header::CONTENT_TYPE, "image/png")], bytes) }
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("hls-native-pipe");
    let output = dir.path().join("movie.mp4");

    // Mock ffmpeg validates input is pipe:0, asserts no .segments.ts exists, reads stdin, and checks 0x47 sync byte.
    let mock_ffmpeg = dir.path().join("mock-ffmpeg.sh");
    let script = "#!/usr/bin/env bash\n\
set -eu\n\
in=\"\"\n\
out=\"${@: -1}\"\n\
prev=\"\"\n\
for arg in \"$@\"; do\n\
  if [ \"$prev\" = \"-i\" ]; then in=\"$arg\"; fi\n\
  prev=\"$arg\"\n\
done\n\
if [ \"$in\" != \"pipe:0\" ]; then\n\
  echo \"expected -i pipe:0, got $in\" >&2\n\
  exit 8\n\
fi\n\
parent=$(dirname \"$out\")\n\
if find \"$parent\" -name '*.segments.ts' | grep -q .; then\n\
  echo \"unexpected .segments.ts temp file\" >&2\n\
  exit 7\n\
fi\n\
cat > \"$out\"\n\
first=$(od -An -tx1 -N1 \"$out\" | tr -d ' \\n')\n\
if [ \"$first\" != \"47\" ]; then\n\
  echo \"expected TS sync 0x47, got 0x$first\" >&2\n\
  exit 9\n\
fi\n";
    std::fs::write(&mock_ffmpeg, script).expect("write mock ffmpeg");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let events: Arc<Mutex<Vec<DownloadProgress>>> = Arc::new(Mutex::new(Vec::new()));
    let events_cb = Arc::clone(&events);
    let cb = Arc::new(move |p: DownloadProgress| {
        if let Ok(mut g) = events_cb.try_lock() {
            g.push(p);
        }
    });
    let remux_fired = Arc::new(AtomicBool::new(false));
    let remux_flag = Arc::clone(&remux_fired);
    let on_remux = Arc::new(move || {
        remux_flag.store(true, Ordering::SeqCst);
    });

    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");
    let (_handle, token) = cancel_pair();
    let res = download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8 path"),
        ManifestDownloadRequest {
            url: format!("{base_url}/manifest-s1/01003.vl"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        Some(cb),
        Some(on_remux),
    )
    .await
    .expect("native HLS pipe VOD should succeed");

    assert_eq!(res, output);
    assert!(remux_fired.load(Ordering::SeqCst));
    let written = std::fs::read(&output).expect("read output");
    assert_eq!(written.len(), clean_ts.len() * 3);
    assert_eq!(written[0], 0x47);
    assert!(!written.starts_with(b"\x89PNG"));

    let recorded = events.lock().await;
    assert!(!recorded.is_empty(), "expected progress updates");
    assert_eq!(
        recorded.last().unwrap().downloaded_bytes,
        (clean_ts.len() * 3) as u64
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_hls_vod_split_video_and_audio_playlists() {
    use std::os::unix::fs::PermissionsExt;

    let mut v_ts = Vec::new();
    v_ts.extend(make_ts_packet(0x10));
    v_ts.extend(make_ts_packet(0x11));
    let mut a_ts = Vec::new();
    a_ts.extend(make_ts_packet(0x20));
    let v_bytes = Arc::new(v_ts.clone());
    let a_bytes = Arc::new(a_ts.clone());

    let router = Router::new()
        .route(
            "/master.m3u8",
            axum::routing::get(|| async move {
                (
                    [(header::CONTENT_TYPE, "application/vnd.apple.mpegurl")],
                    "#EXTM3U\n\
                     #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Alt\",AUTOSELECT=NO,DEFAULT=NO,URI=\"/audio/alt.m3u8\"\n\
                     #EXT-X-MEDIA:TYPE=AUDIO,GROUP-ID=\"aud\",NAME=\"Main\",DEFAULT=YES,URI=\"/audio/main.m3u8\"\n\
                     #EXT-X-STREAM-INF:BANDWIDTH=3000000,RESOLUTION=1920x1080,AUDIO=\"aud\"\n\
                     /video/1080.m3u8\n",
                )
            }),
        )
        .route(
            "/video/1080.m3u8",
            axum::routing::get(|| async move {
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/v/0.ts\n#EXTINF:2.0,\n/v/1.ts\n#EXT-X-ENDLIST\n"
            }),
        )
        .route(
            "/audio/main.m3u8",
            axum::routing::get(|| async move {
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/a/0.ts\n#EXTINF:2.0,\n/a/1.ts\n#EXT-X-ENDLIST\n"
            }),
        )
        .route(
            "/v/{id}",
            axum::routing::get({
                let v_bytes = Arc::clone(&v_bytes);
                move || {
                    let b = (*v_bytes).clone();
                    async move { b }
                }
            }),
        )
        .route(
            "/a/{id}",
            axum::routing::get({
                let a_bytes = Arc::clone(&a_bytes);
                move || {
                    let b = (*a_bytes).clone();
                    async move { b }
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("hls-split-vod");
    let output = dir.path().join("split.mp4");

    let mock_ffmpeg = dir.path().join("mock-ffmpeg-mux.sh");
    let script = "#!/usr/bin/env bash\n\
set -eu\n\
out=\"${@: -1}\"\n\
inputs=()\n\
prev=\"\"\n\
for arg in \"$@\"; do\n\
  if [ \"$prev\" = \"-i\" ]; then inputs+=(\"$arg\"); fi\n\
  prev=\"$arg\"\n\
done\n\
if [ \"${#inputs[@]}\" -ne 2 ]; then\n\
  echo \"expected 2 inputs for split HLS mux, got ${#inputs[@]}\" >&2\n\
  exit 6\n\
fi\n\
cat \"${inputs[0]}\" \"${inputs[1]}\" > \"$out\"\n";
    std::fs::write(&mock_ffmpeg, script).expect("write mock mux");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let remux_fired = Arc::new(AtomicBool::new(false));
    let remux_flag = Arc::clone(&remux_fired);
    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");
    let (_handle, token) = cancel_pair();

    download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8"),
        ManifestDownloadRequest {
            url: format!("{base_url}/master.m3u8"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        Some(Arc::new(move || {
            remux_flag.store(true, Ordering::SeqCst);
        })),
    )
    .await
    .expect("split HLS VOD should succeed");

    assert!(remux_fired.load(Ordering::SeqCst));
    let written = std::fs::read(&output).expect("read split output");
    assert_eq!(written.len(), v_ts.len() * 2 + a_ts.len() * 2);
}

#[tokio::test]
async fn real_ffmpeg_pipes_hls_mpegts_segments_into_valid_mp4() {
    let available = tokio::process::Command::new("ffmpeg")
        .arg("-version")
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .status()
        .await
        .is_ok_and(|s| s.success());
    if !available {
        eprintln!("Skipping real_ffmpeg_pipes_hls_mpegts_segments_into_valid_mp4 (ffmpeg missing)");
        return;
    }

    let dir = TempDirGuard::new("hls-real-ffmpeg");
    let seg_pattern = dir.path().join("seg_%02d.ts");
    let playlist_path = dir.path().join("index.m3u8");
    let status = tokio::process::Command::new("ffmpeg")
        .args([
            "-y",
            "-hide_banner",
            "-loglevel",
            "error",
            "-f",
            "lavfi",
            "-i",
            "testsrc=duration=2:size=160x120:rate=10",
            "-f",
            "lavfi",
            "-i",
            "sine=frequency=440:duration=2",
            "-c:v",
            "mpeg2video",
            "-c:a",
            "mp2",
            "-f",
            "hls",
            "-hls_time",
            "1",
            "-hls_list_size",
            "0",
            "-hls_segment_filename",
        ])
        .arg(&seg_pattern)
        .arg(&playlist_path)
        .status()
        .await
        .expect("generate hls fixtures");
    assert!(status.success(), "failed to generate synthetic HLS segments");

    let serve_dir = dir.path().to_path_buf();
    let router = Router::new().route(
        "/{name}",
        axum::routing::get({
            move |axum::extract::Path(name): axum::extract::Path<String>| {
                let path = serve_dir.join(&name);
                async move {
                    match std::fs::read(&path) {
                        Ok(bytes) => (StatusCode::OK, bytes).into_response(),
                        Err(_) => StatusCode::NOT_FOUND.into_response(),
                    }
                }
            }
        }),
    );
    let base_url = spawn_server(router).await;
    let output = dir.path().join("final.mp4");
    let (_handle, token) = cancel_pair();

    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");

    download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        "ffmpeg",
        ManifestDownloadRequest {
            url: format!("{base_url}/index.m3u8"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("real ffmpeg pipe HLS should succeed");

    let meta = std::fs::metadata(&output).expect("output metadata");
    assert!(meta.len() > 1000, "expected non-empty mp4 output");

    // Verify no leftover .segments.ts or .remuxing.mp4 files remain
    let entries: Vec<String> = std::fs::read_dir(dir.path())
        .expect("read dir")
        .filter_map(|e| e.ok())
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .collect();
    assert!(!entries.iter().any(|n| n.ends_with(".segments.ts")));
    assert!(!entries.iter().any(|n| n.contains(".remuxing.")));

    // Verify ffmpeg decodes the resulting MP4 cleanly without errors
    let verify = tokio::process::Command::new("ffmpeg")
        .args(["-v", "error", "-i"])
        .arg(&output)
        .args(["-f", "null", "-"])
        .status()
        .await
        .expect("verify output mp4");
    assert!(verify.success(), "resulting MP4 should decode cleanly");
}

#[tokio::test]
async fn hls_streams_live_progress_before_first_segment_completes() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let chunk_size = 32 * 1024;
    let chunk_count = 4;
    let total_len = chunk_size * chunk_count;
    let chunk_data = vec![0x42u8; chunk_size];
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.bin\n#EXT-X-ENDLIST\n";

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");

    let server = tokio::spawn(async move {
        for _ in 0..2 {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let chunk_data = chunk_data.clone();
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = socket.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /index.m3u8") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        playlist.len(),
                        playlist
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /seg0.bin") {
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {total_len}\r\nConnection: close\r\n\r\n"
                    );
                    if socket.write_all(hdr.as_bytes()).await.is_err() {
                        return;
                    }
                    for i in 0..chunk_count {
                        if socket.write_all(&chunk_data).await.is_err() {
                            return;
                        }
                        let _ = socket.flush().await;
                        if i + 1 < chunk_count {
                            tokio::time::sleep(Duration::from_millis(120)).await;
                        }
                    }
                }
            });
        }
    });

    let dir = TempDirGuard::new("hls-live-progress");
    let output = dir.path().join("out.mp4");
    let (_handle, token) = cancel_pair();
    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");

    let saw_partial = Arc::new(AtomicBool::new(false));
    let saw_partial_cb = Arc::clone(&saw_partial);
    let expected_total = total_len as u64;
    let cb: smf_core::downloaders::ProgressCallback = Arc::new(move |p| {
        if p.downloaded_bytes > 0 && p.downloaded_bytes < expected_total {
            saw_partial_cb.store(true, Ordering::Relaxed);
        }
    });

    // Non-TS payload is fine: we only verify live progress arrives during seg0 download
    // before ffmpeg remux even runs (missing binary fails cleanly after seg0 completes).
    let err = download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        "definitely-not-a-real-ffmpeg-binary-xyz",
        ManifestDownloadRequest {
            url: format!("{base_url}/index.m3u8"),
            output_path: output,
            headers: HashMap::new(),
        },
        token,
        Some(cb),
        None,
    )
    .await
    .expect_err("non-ts remux with missing ffmpeg should fail after downloading seg0");
    assert!(matches!(err, AppError::ExternalTool(_)));

    server.abort();
    assert!(
        saw_partial.load(Ordering::Relaxed),
        "expected live progress callback with partial bytes before segment #0 completed"
    );
}

#[tokio::test]
async fn hls_retries_truncated_segment_and_succeeds() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let expected_body = b"0123456789ABCDEF".repeat(128);
    let playlist = "#EXTM3U\n#EXT-X-VERSION:3\n#EXT-X-TARGETDURATION:4\n#EXTINF:4.0,\nseg0.bin\n#EXT-X-ENDLIST\n";
    let attempts = Arc::new(AtomicUsize::new(0));
    let attempts_srv = Arc::clone(&attempts);

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let base_url = format!("http://{addr}");

    let body_srv = expected_body.clone();
    let server = tokio::spawn(async move {
        loop {
            let Ok((mut socket, _)) = listener.accept().await else {
                break;
            };
            let body_srv = body_srv.clone();
            let attempts_srv = Arc::clone(&attempts_srv);
            tokio::spawn(async move {
                let mut req_buf = [0u8; 2048];
                let n = socket.read(&mut req_buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&req_buf[..n]);
                if req.starts_with("GET /index.m3u8") {
                    let resp = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/vnd.apple.mpegurl\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                        playlist.len(),
                        playlist
                    );
                    let _ = socket.write_all(resp.as_bytes()).await;
                } else if req.starts_with("GET /seg0.bin") {
                    let attempt = attempts_srv.fetch_add(1, Ordering::SeqCst);
                    let hdr = format!(
                        "HTTP/1.1 200 OK\r\nContent-Type: application/octet-stream\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                        body_srv.len()
                    );
                    let _ = socket.write_all(hdr.as_bytes()).await;
                    if attempt == 0 {
                        // Send truncated body and drop socket immediately.
                        let _ = socket.write_all(&body_srv[..100]).await;
                    } else {
                        let _ = socket.write_all(&body_srv).await;
                    }
                    let _ = socket.shutdown().await;
                }
            });
        }
    });

    let dir = TempDirGuard::new("hls-truncated-retry");
    let output = dir.path().join("out.mp4");
    let (_handle, token) = cancel_pair();
    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");

    let err = download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        "definitely-not-a-real-ffmpeg-binary-xyz",
        ManifestDownloadRequest {
            url: format!("{base_url}/index.m3u8"),
            output_path: output,
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect_err("missing ffmpeg fails after successful segment retry");
    server.abort();
    assert!(matches!(err, AppError::ExternalTool(_)));
    assert!(
        attempts.load(Ordering::SeqCst) >= 2,
        "expected truncated segment to be retried via HTTP/1.1 fallback"
    );
}

#[tokio::test]
async fn download_manifest_missing_binary_returns_external_tool() {
    let dir = TempDirGuard::new("hls-missing");
    let output = dir.path().join("stream.mp4");
    let temp = dir.path().join("stream.remuxing.mp4");
    let (_handle, token) = cancel_pair();

    let transport = TransportPool::new(TransportConfig::default()).expect("transport pool");

    let err = download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        "definitely-not-a-real-ffmpeg-binary-xyz",
        ManifestDownloadRequest {
            url: "https://cdn.example.com/master.m3u8".to_owned(),
            output_path: output,
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect_err("missing ffmpeg binary must fail");
    assert!(matches!(err, AppError::ExternalTool(_)));
    assert!(!temp.exists());
}

#[test]
fn transport_pool_sharding_h2_demotion_and_impersonate_hints() {
    let pool = TransportPool::new(TransportConfig::default()).expect("pool");
    assert_eq!(pool.shard_count(), 4);
    assert!(!pool.is_h2_demoted("cdn.example.com"));

    // First failure does not demote yet.
    pool.record_h2_failure("cdn.example.com");
    assert!(!pool.is_h2_demoted("cdn.example.com"));

    // Second consecutive failure demotes host to multi-TCP HTTP/1.1.
    pool.record_h2_failure("CDN.EXAMPLE.COM");
    assert!(pool.is_h2_demoted("cdn.example.com"));

    // Success resets failure counter.
    pool.record_h2_success("cdn.example.com");
    assert!(!pool.is_h2_demoted("cdn.example.com"));

    // Host impersonate hint persists per normalized host.
    assert!(!pool.host_needs_impersonate("www.tiktok.com"));
    pool.mark_host_needs_impersonate("WWW.TIKTOK.COM");
    assert!(pool.host_needs_impersonate("www.tiktok.com"));
}

#[test]
fn parse_retry_after_handles_seconds_http_date_negative_and_cap() {
    use smf_core::downloaders::transport::parse_retry_after_at;
    use std::time::SystemTime;

    let mut headers = HeaderMap::new();
    headers.insert(header::RETRY_AFTER, "7".parse().unwrap());
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(7)));

    // Capped at 30s
    headers.insert(header::RETRY_AFTER, "120".parse().unwrap());
    assert_eq!(parse_retry_after(&headers), Some(Duration::from_secs(30)));

    // Negative rejected
    headers.insert(header::RETRY_AFTER, "-5".parse().unwrap());
    assert_eq!(parse_retry_after(&headers), None);

    // HTTP-date relative to fixed now
    let now = SystemTime::UNIX_EPOCH + Duration::from_secs(1_700_000_000);
    let future = now + Duration::from_secs(12);
    headers.insert(
        header::RETRY_AFTER,
        httpdate::fmt_http_date(future).parse().unwrap(),
    );
    assert_eq!(
        parse_retry_after_at(&headers, now),
        Some(Duration::from_secs(12))
    );

    // Past HTTP-date clamps to 0
    let past = now - Duration::from_secs(10);
    headers.insert(
        header::RETRY_AFTER,
        httpdate::fmt_http_date(past).parse().unwrap(),
    );
    assert_eq!(parse_retry_after_at(&headers, now), Some(Duration::ZERO));
}

#[test]
fn speed_estimator_smooths_samples_and_computes_eta() {
    use std::time::Instant;

    let mut est = SpeedEstimator::new();
    let t0 = Instant::now();
    assert_eq!(est.record_at(t0, 0), 0);
    assert_eq!(est.eta_secs(1000), None);

    // 1 MiB in 1s -> 1 MiB/s
    let s1 = est.record_at(t0 + Duration::from_secs(1), 1024 * 1024);
    assert!((s1 as i64 - 1024 * 1024).abs() < 2048);

    // Sudden burst should be smoothed by EWMA instead of jumping wildly.
    let s2 = est.record_at(t0 + Duration::from_millis(1200), 2 * 1024 * 1024);
    assert!(s2 > s1);
    assert!(s2 < 5 * 1024 * 1024);

    let eta = est.eta_secs(s2).expect("eta");
    assert!((eta - 1.0).abs() < 0.05);
}

#[tokio::test]
async fn coalesced_disk_writer_out_of_order_and_parallel_crc32() {
    use smf_core::downloaders::disk::{CoalescedDiskWriter, ParallelCrc32};

    let dir = TempDirGuard::new("disk-writer-ooo");
    let path = dir.path().join("assembled.bin");
    let total = 256 * 1024usize;
    let payload = Arc::new(deterministic_payload(total));
    let expected_crc = crc32fast::hash(&payload);

    let writer = CoalescedDiskWriter::create(&path, Some(total as u64), true)
        .await
        .expect("create writer");
    let handle = writer.handle();

    let mut tasks = tokio::task::JoinSet::new();
    let chunk_size = total / 8;
    // Write out-of-order (reverse order) from 8 concurrent tasks.
    for i in (0..8).rev() {
        let start = i * chunk_size;
        let end = if i == 7 { total } else { start + chunk_size };
        let data = payload[start..end].to_vec();
        let h = handle.clone();
        tasks.spawn(async move {
            let mut buf = h.pool().acquire(data.len()).await;
            buf.extend_from_slice(&data);
            h.write_at(start as u64, buf).await.expect("write_at");
        });
    }
    while let Some(res) = tasks.join_next().await {
        res.expect("join");
    }
    drop(handle);

    let crc = writer.finish(total as u64).await.expect("finish");
    assert_eq!(crc, Some(expected_crc));
    assert_eq!(std::fs::read(&path).expect("read"), *payload);

    // Overlap safety: ParallelCrc32 must return None when chunks overlap.
    let tracker = ParallelCrc32::new();
    tracker.record(0, 10, 123);
    tracker.record(5, 10, 456);
    assert_eq!(tracker.finalize(15), None);

    // Abort cleanly closes file handle.
    let abort_path = dir.path().join("aborted.bin");
    let w2 = CoalescedDiskWriter::create(&abort_path, Some(4096), false)
        .await
        .expect("create w2");
    w2.abort().await;
    std::fs::remove_file(&abort_path).expect("remove aborted file");
}

#[tokio::test]
async fn probe_and_stream_completes_small_file_in_single_request() {
    let payload = Arc::new(deterministic_payload(512));
    let get_count = Arc::new(AtomicUsize::new(0));
    let head_count = Arc::new(AtomicUsize::new(0));

    let payload_get = Arc::clone(&payload);
    let get_c = Arc::clone(&get_count);
    let head_c = Arc::clone(&head_count);

    let router = Router::new().route(
        "/small.bin",
        head(move || {
            head_c.fetch_add(1, Ordering::SeqCst);
            async move { StatusCode::OK }
        })
        .get(move |headers: HeaderMap| {
            get_c.fetch_add(1, Ordering::SeqCst);
            let data = Arc::clone(&payload_get);
            async move {
                if let Some((start, end)) = parse_range_header(&headers, data.len()) {
                    let slice = data[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", data.len()),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, data.len().to_string())
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-0rtt-small");
    let dest = dir.path().join("small.bin");
    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_h, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/small.bin"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: true,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("0-rtt small download");

    assert_eq!(head_count.load(Ordering::SeqCst), 0);
    assert_eq!(get_count.load(Ordering::SeqCst), 1);
    assert_eq!(res.segments_used, 1);
    assert_eq!(res.crc32, Some(crc32fast::hash(&payload)));
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
}

#[tokio::test]
async fn eta_work_stealing_beats_straggler_connection() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let total = 32 * 1024usize;
    let payload = Arc::new(deterministic_payload(total));
    let slow_first = Arc::new(AtomicBool::new(true));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let p_srv = Arc::clone(&payload);
    let slow_srv = Arc::clone(&slow_first);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let payload = Arc::clone(&p_srv);
            let slow_flag = Arc::clone(&slow_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut range = None;
                for line in req.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("range")
                        && let Some(spec) = v.trim().strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(s), Ok(e)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        range = Some((s, e.min(payload.len() - 1)));
                    }
                }
                let Some((start, end)) = range else {
                    return;
                };
                let slice = &payload[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len(),
                    slice.len()
                );
                if stream.write_all(hdr.as_bytes()).await.is_err() {
                    return;
                }
                // Make one middle range request very slow so idle workers steal/hedge it.
                if start >= 1024 && slow_flag.swap(false, Ordering::SeqCst) {
                    for chunk in slice.chunks(256) {
                        if stream.write_all(chunk).await.is_err() {
                            return;
                        }
                        let _ = stream.flush().await;
                        tokio::time::sleep(Duration::from_millis(80)).await;
                    }
                } else {
                    let _ = stream.write_all(slice).await;
                }
            });
        }
    });

    let cfg = DownloadConfig {
        initial_connections: 4,
        max_connections: 4,
        min_segment_size: 1024,
        max_block_size: 16 * 1024,
        max_retries: 2,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        stall_timeout: Duration::from_secs(4),
        progress_interval: Duration::from_millis(20),
    };
    let dir = TempDirGuard::new("dl-steal");
    let dest = dir.path().join("stolen.bin");
    let downloader = SegmentedDownloader::new(cfg).expect("downloader");
    let (_h, token) = cancel_pair();

    let started = std::time::Instant::now();
    let res = downloader
        .download(
            DownloadRequest {
                url: format!("http://{addr}/stolen.bin"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("steal download succeeds");
    let elapsed = started.elapsed();
    server.abort();

    assert_eq!(res.bytes_written, total as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
    assert!(
        elapsed < Duration::from_secs(4),
        "expected ETA work stealing/hedging to beat slow stream, took {elapsed:?}"
    );
}

#[tokio::test]
async fn slow_socket_watchdog_recovers_stalled_stream_before_read_timeout() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let total = 12 * 1024usize;
    let payload = Arc::new(deterministic_payload(total));
    let stall_once = Arc::new(AtomicBool::new(true));

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind");
    let addr = listener.local_addr().expect("addr");
    let p_srv = Arc::clone(&payload);
    let stall_srv = Arc::clone(&stall_once);

    let server = tokio::spawn(async move {
        loop {
            let Ok((mut stream, _)) = listener.accept().await else {
                break;
            };
            let payload = Arc::clone(&p_srv);
            let stall_flag = Arc::clone(&stall_srv);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let Ok(n) = stream.read(&mut buf).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                let req = String::from_utf8_lossy(&buf[..n]);
                let mut range = None;
                for line in req.lines() {
                    if let Some((k, v)) = line.split_once(':')
                        && k.trim().eq_ignore_ascii_case("range")
                        && let Some(spec) = v.trim().strip_prefix("bytes=")
                        && let Some((s, e)) = spec.split_once('-')
                        && let (Ok(s), Ok(e)) = (s.parse::<usize>(), e.parse::<usize>())
                    {
                        range = Some((s, e.min(payload.len() - 1)));
                    }
                }
                let Some((start, end)) = range else {
                    return;
                };
                let slice = &payload[start..=end];
                let hdr = format!(
                    "HTTP/1.1 206 Partial Content\r\nContent-Range: bytes {start}-{end}/{}\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                    payload.len(),
                    slice.len()
                );
                if stream.write_all(hdr.as_bytes()).await.is_err() {
                    return;
                }
                if start >= 1024 && stall_flag.swap(false, Ordering::SeqCst) {
                    // Send nothing and hang well beyond stall_timeout (but < read_timeout).
                    tokio::time::sleep(Duration::from_secs(15)).await;
                    return;
                }
                let _ = stream.write_all(slice).await;
            });
        }
    });

    let cfg = DownloadConfig {
        initial_connections: 3,
        max_connections: 3,
        min_segment_size: 1024,
        max_block_size: 4096,
        max_retries: 2,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(12),
        stall_timeout: Duration::from_millis(500),
        progress_interval: Duration::from_millis(20),
    };
    let dir = TempDirGuard::new("dl-watchdog");
    let dest = dir.path().join("recovered.bin");
    let downloader = SegmentedDownloader::new(cfg).expect("downloader");
    let (_h, token) = cancel_pair();

    let started = std::time::Instant::now();
    let res = downloader
        .download(
            DownloadRequest {
                url: format!("http://{addr}/recovered.bin"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("watchdog recovery should succeed");
    let elapsed = started.elapsed();
    server.abort();

    assert_eq!(res.bytes_written, total as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
    assert!(
        elapsed < Duration::from_secs(5),
        "watchdog should recover stalled socket far before 12s read_timeout, took {elapsed:?}"
    );
}

#[tokio::test]
async fn respects_429_retry_after_and_completes() {
    let payload = Arc::new(deterministic_payload(4096));
    let throttle_once = Arc::new(AtomicBool::new(true));

    let p_get = Arc::clone(&payload);
    let t_get = Arc::clone(&throttle_once);
    let router = Router::new().route(
        "/rl.bin",
        axum::routing::get(move |headers: HeaderMap| {
            let data = Arc::clone(&p_get);
            let throttle = Arc::clone(&t_get);
            async move {
                if throttle.swap(false, Ordering::SeqCst) {
                    return Response::builder()
                        .status(StatusCode::TOO_MANY_REQUESTS)
                        .header(header::RETRY_AFTER, "0")
                        .body(Body::empty())
                        .unwrap();
                }
                if let Some((start, end)) = parse_range_header(&headers, data.len()) {
                    let slice = data[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", data.len()),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-429");
    let dest = dir.path().join("rl.bin");
    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_h, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/rl.bin"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("should recover from 429");
    assert_eq!(res.bytes_written, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
}

#[tokio::test]
async fn resumable_checkpoint_skips_completed_ranges_and_resets_on_etag_change() {
    use smf_core::downloaders::checkpoint::{DownloadCheckpoint, meta_path_for, save_checkpoint_atomic};

    let total = 16 * 1024usize;
    let payload_v1 = Arc::new(deterministic_payload(total));
    let payload_v2: Arc<Vec<u8>> = Arc::new(payload_v1.iter().map(|b| b.wrapping_add(7)).collect());
    let etag_v2 = Arc::new(AtomicBool::new(false));
    let served_ranges = Arc::new(Mutex::new(Vec::<(usize, usize)>::new()));

    let p1 = Arc::clone(&payload_v1);
    let p2 = Arc::clone(&payload_v2);
    let use_v2 = Arc::clone(&etag_v2);
    let ranges_log = Arc::clone(&served_ranges);

    let router = Router::new().route(
        "/resumable.bin",
        axum::routing::get(move |headers: HeaderMap| {
            let v2 = use_v2.load(Ordering::SeqCst);
            let data = if v2 { Arc::clone(&p2) } else { Arc::clone(&p1) };
            let etag = if v2 { "\"v2\"" } else { "\"v1\"" };
            let log = Arc::clone(&ranges_log);
            async move {
                // Simulate RFC 7233 If-Range: if client sends old ETag against v2, return full 200 OK.
                if let Some(if_range) = headers.get(header::IF_RANGE).and_then(|v| v.to_str().ok())
                    && if_range != etag
                {
                    return Response::builder()
                        .status(StatusCode::OK)
                        .header(header::ETAG, etag)
                        .header(header::CONTENT_LENGTH, data.len().to_string())
                        .body(Body::from((*data).clone()))
                        .unwrap();
                }
                if let Some((start, end)) = parse_range_header(&headers, data.len()) {
                    log.lock().await.push((start, end));
                    let slice = data[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::ETAG, etag)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", data.len()),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::ETAG, etag)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let url = format!("{base_url}/resumable.bin");
    let dir = TempDirGuard::new("dl-resume");
    let dest = dir.path().join("resumable.bin");
    let part = part_path_for(&dest);

    // Seed `.part` with the first half already downloaded and matching checkpoint.
    let mut seed = vec![0u8; total];
    let half = total / 2;
    seed[..half].copy_from_slice(&payload_v1[..half]);
    std::fs::write(&part, &seed).expect("write seeded part");
    let mut cp = DownloadCheckpoint::new(&url, total as u64, Some("\"v1\"".into()), None);
    cp.add_completed_range(0, (half - 1) as u64);
    save_checkpoint_atomic(&part, &cp)
        .await
        .expect("save seed cp");

    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_h, token) = cancel_pair();
    let res = downloader
        .download(
            DownloadRequest {
                url: url.clone(),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: true,
            },
            token.clone(),
            None,
        )
        .await
        .expect("resume should succeed");

    assert_eq!(res.bytes_written, total as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload_v1);
    assert!(!part.exists());
    assert!(!meta_path_for(&part).exists());
    // Verify NO range below `half` was re-requested!
    let logged = served_ranges.lock().await;
    assert!(!logged.is_empty());
    assert!(
        logged.iter().all(|&(s, _)| s >= half),
        "expected resume to skip bytes [0..{half}), saw {logged:?}"
    );
    drop(logged);

    // Now test ETag change: seed stale v1 checkpoint, switch server to v2 -> must download v2 cleanly!
    std::fs::write(&part, &seed).expect("re-seed part");
    save_checkpoint_atomic(&part, &cp)
        .await
        .expect("re-save cp");
    etag_v2.store(true, Ordering::SeqCst);

    let dest2 = dir.path().join("resumable_v2.bin");
    let part2 = part_path_for(&dest2);
    std::fs::rename(&part, &part2).expect("move part");
    std::fs::rename(meta_path_for(&part), meta_path_for(&part2)).expect("move meta");

    downloader
        .download(
            DownloadRequest {
                url,
                dest_path: dest2.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: true,
            },
            token,
            None,
        )
        .await
        .expect("etag-mismatch should reset and succeed");
    assert_eq!(std::fs::read(&dest2).expect("read v2"), *payload_v2);
}

#[cfg(unix)]
#[tokio::test]
async fn native_hls_fmp4_with_ext_x_map_and_byterange() {
    use std::os::unix::fs::PermissionsExt;

    let full_media = Arc::new(deterministic_payload(40));
    let media_srv = Arc::clone(&full_media);

    let router = Router::new()
        .route(
            "/fmp4.m3u8",
            axum::routing::get(|| async move {
                "#EXTM3U\n\
                 #EXT-X-VERSION:7\n\
                 #EXT-X-TARGETDURATION:2\n\
                 #EXT-X-MAP:URI=\"/media.mp4\",BYTERANGE=\"16@0\"\n\
                 #EXTINF:2.0,\n\
                 #EXT-X-BYTERANGE:12@16\n\
                 /media.mp4\n\
                 #EXTINF:2.0,\n\
                 #EXT-X-BYTERANGE:12\n\
                 /media.mp4\n\
                 #EXT-X-ENDLIST\n"
            }),
        )
        .route(
            "/media.mp4",
            axum::routing::get(move |headers: HeaderMap| {
                let data = Arc::clone(&media_srv);
                async move {
                    let Some((start, end)) = parse_range_header(&headers, data.len()) else {
                        return StatusCode::BAD_REQUEST.into_response();
                    };
                    let slice = data[start..=end].to_vec();
                    Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", data.len()),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap()
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("hls-fmp4-br");
    let output = dir.path().join("fmp4.mp4");

    // Mock ffmpeg validates input is a temp file (NOT pipe:0 for fMP4 init segment) and copies it.
    let mock_ffmpeg = dir.path().join("mock-ffmpeg-fmp4.sh");
    let script = "#!/usr/bin/env bash\n\
set -eu\n\
in=\"\"\n\
out=\"${@: -1}\"\n\
prev=\"\"\n\
for arg in \"$@\"; do\n\
  if [ \"$prev\" = \"-i\" ]; then in=\"$arg\"; fi\n\
  prev=\"$arg\"\n\
done\n\
if [ \"$in\" = \"pipe:0\" ]; then\n\
  echo \"expected disk file input for fMP4, got pipe:0\" >&2\n\
  exit 8\n\
fi\n\
cp \"$in\" \"$out\"\n";
    std::fs::write(&mock_ffmpeg, script).expect("write mock");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, token) = cancel_pair();
    download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8"),
        ManifestDownloadRequest {
            url: format!("{base_url}/fmp4.m3u8"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("fMP4 ByteRange HLS should succeed");

    assert_eq!(std::fs::read(&output).expect("read"), *full_media);
}

#[cfg(unix)]
#[tokio::test]
async fn native_hls_aes128_decrypts_in_memory() {
    use smf_core::downloaders::aes128::{encrypt_aes128_cbc, iv_from_media_sequence};
    use std::os::unix::fs::PermissionsExt;

    let key: [u8; 16] = [
        0x10, 0x21, 0x32, 0x43, 0x54, 0x65, 0x76, 0x87, 0x98, 0xa9, 0xba, 0xcb, 0xdc, 0xed, 0xfe,
        0x0f,
    ];
    let explicit_iv: [u8; 16] = [0xaa; 16];

    let make_ts = |fill: u8| {
        let mut v = Vec::new();
        v.extend(make_ts_packet(fill));
        v.extend(make_ts_packet(fill.wrapping_add(1)));
        v
    };
    let pt0 = make_ts(0x11);
    let pt1 = make_ts(0x22);
    let pt2 = make_ts(0x33);

    // seg0 & seg1 use implicit RFC 8216 sequence IVs (seq=5, seq=6); seg2 uses explicit IV.
    let ct0 = Arc::new(encrypt_aes128_cbc(&key, &iv_from_media_sequence(5), &pt0));
    let ct1 = Arc::new(encrypt_aes128_cbc(&key, &iv_from_media_sequence(6), &pt1));
    let ct2 = Arc::new(encrypt_aes128_cbc(&key, &explicit_iv, &pt2));
    let key_fetches = Arc::new(AtomicUsize::new(0));
    let kf_srv = Arc::clone(&key_fetches);

    let router = Router::new()
        .route(
            "/enc.m3u8",
            axum::routing::get(|| async move {
                "#EXTM3U\n\
                 #EXT-X-VERSION:3\n\
                 #EXT-X-MEDIA-SEQUENCE:5\n\
                 #EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\"\n\
                 #EXTINF:2.0,\n/s/0.ts\n\
                 #EXTINF:2.0,\n/s/1.ts\n\
                 #EXT-X-KEY:METHOD=AES-128,URI=\"/key.bin\",IV=0xaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa\n\
                 #EXTINF:2.0,\n/s/2.ts\n\
                 #EXT-X-ENDLIST\n"
            }),
        )
        .route(
            "/key.bin",
            axum::routing::get(move || {
                kf_srv.fetch_add(1, Ordering::SeqCst);
                async move { key.to_vec() }
            }),
        )
        .route(
            "/s/{id}",
            axum::routing::get({
                let ct0 = Arc::clone(&ct0);
                let ct1 = Arc::clone(&ct1);
                let ct2 = Arc::clone(&ct2);
                move |axum::extract::Path(id): axum::extract::Path<String>| {
                    let b = match id.as_str() {
                        "0.ts" => (*ct0).clone(),
                        "1.ts" => (*ct1).clone(),
                        _ => (*ct2).clone(),
                    };
                    async move { b }
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("hls-aes128");
    let output = dir.path().join("decrypted.mp4");

    let mock_ffmpeg = dir.path().join("mock-ffmpeg-cat.sh");
    std::fs::write(&mock_ffmpeg, "#!/usr/bin/env bash\nset -eu\ncat > \"${@: -1}\"\n")
        .expect("write mock");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, token) = cancel_pair();
    download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8"),
        ManifestDownloadRequest {
            url: format!("{base_url}/enc.m3u8"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("AES-128 HLS should decrypt and pipe");

    let mut expected = Vec::new();
    expected.extend_from_slice(&pt0);
    expected.extend_from_slice(&pt1);
    expected.extend_from_slice(&pt2);
    assert_eq!(std::fs::read(&output).expect("read"), expected);
    assert_eq!(
        key_fetches.load(Ordering::SeqCst),
        1,
        "KeyCache must fetch the AES-128 key URI only once"
    );
}

#[cfg(unix)]
#[tokio::test]
async fn manifest_runner_hedged_retry_escapes_stalled_head_segment() {
    use smf_core::downloaders::ManifestRunnerConfig;
    use std::os::unix::fs::PermissionsExt;

    let seg0 = Arc::new(make_ts_packet(0x41));
    let seg1 = Arc::new(make_ts_packet(0x42));
    let seg0_hits = Arc::new(AtomicUsize::new(0));
    let seg0_srv = Arc::clone(&seg0);
    let seg1_srv = Arc::clone(&seg1);
    let hits_srv = Arc::clone(&seg0_hits);

    let router = Router::new()
        .route(
            "/hedge.m3u8",
            axum::routing::get(|| async move {
                "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/h/0.ts\n#EXTINF:2.0,\n/h/1.ts\n#EXT-X-ENDLIST\n"
            }),
        )
        .route(
            "/h/{id}",
            axum::routing::get(move |axum::extract::Path(id): axum::extract::Path<String>| {
                let s0 = Arc::clone(&seg0_srv);
                let s1 = Arc::clone(&seg1_srv);
                let hits = Arc::clone(&hits_srv);
                async move {
                    if id == "0.ts" {
                        let n = hits.fetch_add(1, Ordering::SeqCst);
                        if n == 0 {
                            tokio::time::sleep(Duration::from_secs(10)).await;
                        }
                        (*s0).clone()
                    } else {
                        (*s1).clone()
                    }
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("hls-hedge");
    let output = dir.path().join("hedged.mp4");

    let mock_ffmpeg = dir.path().join("mock-ffmpeg-hedge.sh");
    std::fs::write(&mock_ffmpeg, "#!/usr/bin/env bash\nset -eu\ncat > \"${@: -1}\"\n")
        .expect("write mock");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let cfg = ManifestRunnerConfig {
        hedge_min_delay: Duration::from_millis(150),
        ..Default::default()
    };
    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, token) = cancel_pair();

    let started = std::time::Instant::now();
    download_manifest(
        &transport,
        &cfg,
        mock_ffmpeg.to_str().expect("utf8"),
        ManifestDownloadRequest {
            url: format!("{base_url}/hedge.m3u8"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("hedged HLS should succeed quickly");
    let elapsed = started.elapsed();

    let mut expected = Vec::new();
    expected.extend_from_slice(&seg0);
    expected.extend_from_slice(&seg1);
    assert_eq!(std::fs::read(&output).expect("read"), expected);
    assert!(
        seg0_hits.load(Ordering::SeqCst) >= 2,
        "expected hedged duplicate request for stalled segment #0"
    );
    assert!(
        elapsed < Duration::from_secs(3),
        "hedged anti-HoL retry should beat 10s stall, took {elapsed:?}"
    );
}

#[test]
fn dash_parse_segment_template_number_and_timeline() {
    use smf_core::downloaders::dash::{ResolvedDash, parse_dash_mpd};

    let mpd_number = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT6S">
  <Period>
    <BaseURL>https://cdn.example.com/v/</BaseURL>
    <AdaptationSet contentType="video">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1"
        initialization="$RepresentationID$/init.mp4"
        media="$RepresentationID$/seg_$Number%04d$.m4s" />
      <Representation id="720p" height="720" bandwidth="1500000" />
      <Representation id="1080p" height="1080" bandwidth="4000000" />
    </AdaptationSet>
    <AdaptationSet contentType="audio">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1"
        initialization="a/init.mp4"
        media="a/seg_$Number$.m4s" />
      <Representation id="aac" bandwidth="128000" />
    </AdaptationSet>
  </Period>
</MPD>"#;

    let Some(ResolvedDash::SplitTracks {
        video,
        audio: Some(audio),
    }) = parse_dash_mpd("https://cdn.example.com/manifest.mpd", mpd_number)
    else {
        panic!("expected SplitTracks");
    };
    assert_eq!(
        video.init_segment.unwrap().url,
        "https://cdn.example.com/v/1080p/init.mp4"
    );
    assert_eq!(video.segments.len(), 3);
    assert_eq!(
        video.segments[0].url,
        "https://cdn.example.com/v/1080p/seg_0001.m4s"
    );
    assert_eq!(
        video.segments[2].url,
        "https://cdn.example.com/v/1080p/seg_0003.m4s"
    );
    assert_eq!(audio.segments.len(), 3);
    assert_eq!(
        audio.segments[1].url,
        "https://cdn.example.com/v/a/seg_2.m4s"
    );

    // SegmentTimeline with r="-1" repeating to fill Period duration (10s at timescale 1000, d=2500 -> 4 segs).
    let mpd_tl = r#"<?xml version="1.0" encoding="UTF-8"?>
<MPD type="static" mediaPresentationDuration="PT10S">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" height="1080" bandwidth="3000000">
        <SegmentTemplate timescale="1000" initialization="init.m4s" media="chunk_$Time$.m4s">
          <SegmentTimeline>
            <S t="0" d="2500" r="-1" />
          </SegmentTimeline>
        </SegmentTemplate>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let Some(ResolvedDash::SplitTracks { video, audio: None }) =
        parse_dash_mpd("https://cdn.example.com/tl/manifest.mpd", mpd_tl)
    else {
        panic!("expected video-only SplitTracks");
    };
    assert_eq!(video.segments.len(), 4);
    assert_eq!(
        video.segments[0].url,
        "https://cdn.example.com/tl/chunk_0.m4s"
    );
    assert_eq!(
        video.segments[3].url,
        "https://cdn.example.com/tl/chunk_7500.m4s"
    );
}

#[test]
fn dash_parse_segment_list_with_media_ranges() {
    use smf_core::downloaders::ByteRangeSpec;
    use smf_core::downloaders::dash::{ResolvedDash, parse_dash_mpd};

    let mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="v1" height="720" bandwidth="1000000">
        <SegmentList>
          <Initialization sourceURL="video.mp4" range="0-99" />
          <SegmentURL media="video.mp4" mediaRange="100-199" />
          <SegmentURL media="video.mp4" mediaRange="200-349" />
        </SegmentList>
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let Some(ResolvedDash::SplitTracks { video, audio: None }) =
        parse_dash_mpd("https://cdn.example.com/list/m.mpd", mpd)
    else {
        panic!("expected SplitTracks");
    };
    assert_eq!(
        video.init_segment.unwrap().byte_range,
        Some(ByteRangeSpec {
            offset: 0,
            length: 100
        })
    );
    assert_eq!(video.segments.len(), 2);
    assert_eq!(
        video.segments[0].byte_range,
        Some(ByteRangeSpec {
            offset: 100,
            length: 100
        })
    );
    assert_eq!(
        video.segments[1].byte_range,
        Some(ByteRangeSpec {
            offset: 200,
            length: 150
        })
    );
}

#[test]
fn dash_parse_segment_base_direct_split_and_skips_drm() {
    use smf_core::downloaders::dash::{ResolvedDash, parse_dash_mpd};

    let mpd = r#"<MPD type="static">
  <Period>
    <AdaptationSet mimeType="video/mp4">
      <ContentProtection schemeIdUri="urn:mpeg:dash:mp4protection:2011" value="cenc" />
      <Representation id="drm" height="2160" bandwidth="9000000">
        <BaseURL>https://cdn.example.com/drm.mp4</BaseURL>
        <SegmentBase indexRange="0-100" />
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="video/mp4">
      <Representation id="clear_v" height="1080" bandwidth="3000000">
        <BaseURL>https://cdn.example.com/clear_video.mp4</BaseURL>
        <SegmentBase indexRange="0-100" />
      </Representation>
    </AdaptationSet>
    <AdaptationSet mimeType="audio/mp4">
      <Representation id="clear_a" bandwidth="128000">
        <BaseURL>https://cdn.example.com/clear_audio.m4a</BaseURL>
        <SegmentBase indexRange="0-100" />
      </Representation>
    </AdaptationSet>
  </Period>
</MPD>"#;

    let Some(ResolvedDash::DirectSplit {
        video_url,
        audio_url,
    }) = parse_dash_mpd("https://cdn.example.com/fb.mpd", mpd)
    else {
        panic!("expected DirectSplit");
    };
    assert_eq!(video_url, "https://cdn.example.com/clear_video.mp4");
    assert_eq!(
        audio_url.as_deref(),
        Some("https://cdn.example.com/clear_audio.m4a")
    );

    // Dynamic (live) MPD must return None so ffmpeg handles it safely.
    let live_mpd = r#"<MPD type="dynamic"><Period><AdaptationSet mimeType="video/mp4"><Representation id="1"><BaseURL>https://cdn.example.com/live.mp4</BaseURL></Representation></AdaptationSet></Period></MPD>"#;
    assert_eq!(
        parse_dash_mpd("https://cdn.example.com/live.mpd", live_mpd),
        None
    );
}

#[cfg(unix)]
#[tokio::test]
async fn native_dash_mpd_downloads_video_and_audio_in_parallel() {
    use std::os::unix::fs::PermissionsExt;

    let v_init = b"VINIT".to_vec();
    let v_s1 = b"VSEG1".to_vec();
    let v_s2 = b"VSEG2".to_vec();
    let a_init = b"AINIT".to_vec();
    let a_s1 = b"ASEG1".to_vec();

    let router = Router::new()
        .route(
            "/manifest.mpd",
            axum::routing::get(|| async move {
                (
                    [(header::CONTENT_TYPE, "application/dash+xml")],
                    r#"<?xml version="1.0"?>
<MPD type="static" mediaPresentationDuration="PT4S">
  <Period>
    <AdaptationSet contentType="video">
      <SegmentTemplate timescale="1000" duration="2000" startNumber="1" initialization="/v/init.mp4" media="/v/seg_$Number$.m4s" />
      <Representation id="v" height="1080" bandwidth="2000000" />
    </AdaptationSet>
    <AdaptationSet contentType="audio">
      <SegmentTemplate timescale="1000" duration="4000" startNumber="1" initialization="/a/init.mp4" media="/a/seg_$Number$.m4s" />
      <Representation id="a" bandwidth="128000" />
    </AdaptationSet>
  </Period>
</MPD>"#,
                )
            }),
        )
        .route(
            "/v/{name}",
            axum::routing::get({
                let v_init = v_init.clone();
                let v_s1 = v_s1.clone();
                let v_s2 = v_s2.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let b = match name.as_str() {
                        "init.mp4" => v_init.clone(),
                        "seg_1.m4s" => v_s1.clone(),
                        _ => v_s2.clone(),
                    };
                    async move { b }
                }
            }),
        )
        .route(
            "/a/{name}",
            axum::routing::get({
                let a_init = a_init.clone();
                let a_s1 = a_s1.clone();
                move |axum::extract::Path(name): axum::extract::Path<String>| {
                    let b = match name.as_str() {
                        "init.mp4" => a_init.clone(),
                        _ => a_s1.clone(),
                    };
                    async move { b }
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dash-parallel");
    let output = dir.path().join("dash.mp4");

    let mock_ffmpeg = dir.path().join("mock-ffmpeg-dash.sh");
    let script = "#!/usr/bin/env bash\n\
set -eu\n\
out=\"${@: -1}\"\n\
inputs=()\n\
prev=\"\"\n\
for arg in \"$@\"; do\n\
  if [ \"$prev\" = \"-i\" ]; then inputs+=(\"$arg\"); fi\n\
  prev=\"$arg\"\n\
done\n\
if [ \"${#inputs[@]}\" -ne 2 ]; then\n\
  echo \"expected 2 inputs for native DASH mux, got ${#inputs[@]}\" >&2\n\
  exit 6\n\
fi\n\
cat \"${inputs[0]}\" \"${inputs[1]}\" > \"$out\"\n";
    std::fs::write(&mock_ffmpeg, script).expect("write mock");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, token) = cancel_pair();
    download_manifest(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8"),
        ManifestDownloadRequest {
            url: format!("{base_url}/manifest.mpd"),
            output_path: output.clone(),
            headers: HashMap::new(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("native parallel DASH should succeed");

    assert_eq!(
        std::fs::read(&output).expect("read"),
        b"VINITVSEG1VSEG2AINITASEG1"
    );
}

#[tokio::test]
async fn single_shot_two_part_succeeds_with_zero_retries() {
    let payload = Arc::new(deterministic_payload(400 * 1024));
    let srv_payload = Arc::clone(&payload);
    let router = Router::new().route(
        "/small",
        axum::routing::get(move |headers: HeaderMap| {
            let p = Arc::clone(&srv_payload);
            async move {
                if let Some((start, end)) = parse_range_header(&headers, p.len()) {
                    let slice = p[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_RANGE, format!("bytes {start}-{end}/{}", p.len()))
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .header(header::ACCEPT_RANGES, "bytes")
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, p.len().to_string())
                    .body(Body::from((*p).clone()))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-two-part-zero-retry");
    let dest = dir.path().join("small.bin");
    let cfg = DownloadConfig {
        min_segment_size: 256 * 1024,
        max_retries: 0,
        ..fast_config()
    };
    let downloader = SegmentedDownloader::new(cfg).expect("downloader");
    let (_h, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/small"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: true,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("two-part small file must not consume retry budget");

    assert_eq!(res.bytes_written, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
}

#[tokio::test]
async fn buggy_206_without_content_range_falls_back_to_full_get() {
    let payload = Arc::new(deterministic_payload(300 * 1024));
    let srv_payload = Arc::clone(&payload);
    let router = Router::new().route(
        "/buggy206",
        axum::routing::get(move |headers: HeaderMap| {
            let p = Arc::clone(&srv_payload);
            async move {
                if headers.contains_key(header::RANGE) {
                    // Simulate broken origin returning 206 with block length but NO Content-Range.
                    let slice = p[..64 * 1024].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .header(header::CONTENT_LENGTH, p.len().to_string())
                    .body(Body::from((*p).clone()))
                    .unwrap()
            }
        }),
    );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("dl-buggy-206");
    let dest = dir.path().join("full.bin");
    let downloader = SegmentedDownloader::new(fast_config()).expect("downloader");
    let (_h, token) = cancel_pair();

    let res = downloader
        .download(
            DownloadRequest {
                url: format!("{base_url}/buggy206"),
                dest_path: dest.clone(),
                headers: HashMap::new(),
                compute_crc32: true,
                resume: false,
            },
            token,
            None,
        )
        .await
        .expect("must fall back to full GET and avoid truncation");

    assert_eq!(res.bytes_written, payload.len() as u64);
    assert_eq!(std::fs::read(&dest).expect("read"), *payload);
}

#[cfg(unix)]
#[tokio::test]
async fn download_split_manifests_runs_single_ffmpeg_remux_with_per_track_headers() {
    use smf_core::downloaders::{SplitManifestDownloadRequest, download_split_manifests};
    use std::os::unix::fs::PermissionsExt;

    let video_seg = Arc::new(b"VIDEO_SEG_BYTES_".to_vec());
    let audio_seg = Arc::new(b"AUDIO_SEG_BYTES_".to_vec());
    let v_seg_c = Arc::clone(&video_seg);
    let a_seg_c = Arc::clone(&audio_seg);

    let router = Router::new()
        .route(
            "/video.m3u8",
            axum::routing::get(|headers: HeaderMap| async move {
                if headers.get("x-track").and_then(|v| v.to_str().ok()) != Some("video") {
                    return (StatusCode::FORBIDDEN, "missing video header".to_owned());
                }
                (
                    StatusCode::OK,
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/vseg/1\n#EXT-X-ENDLIST\n".to_owned(),
                )
            }),
        )
        .route(
            "/audio.m3u8",
            axum::routing::get(|headers: HeaderMap| async move {
                if headers.get("x-track").and_then(|v| v.to_str().ok()) != Some("audio") {
                    return (StatusCode::FORBIDDEN, "missing audio header".to_owned());
                }
                (
                    StatusCode::OK,
                    "#EXTM3U\n#EXT-X-VERSION:3\n#EXTINF:2.0,\n/aseg/1\n#EXT-X-ENDLIST\n".to_owned(),
                )
            }),
        )
        .route(
            "/vseg/{id}",
            axum::routing::get(move |headers: HeaderMap| {
                let bytes = (*v_seg_c).clone();
                async move {
                    if headers.get("x-track").and_then(|v| v.to_str().ok()) != Some("video") {
                        return (StatusCode::FORBIDDEN, Vec::new());
                    }
                    (StatusCode::OK, bytes)
                }
            }),
        )
        .route(
            "/aseg/{id}",
            axum::routing::get(move |headers: HeaderMap| {
                let bytes = (*a_seg_c).clone();
                async move {
                    if headers.get("x-track").and_then(|v| v.to_str().ok()) != Some("audio") {
                        return (StatusCode::FORBIDDEN, Vec::new());
                    }
                    (StatusCode::OK, bytes)
                }
            }),
        );

    let base_url = spawn_server(router).await;
    let dir = TempDirGuard::new("split-manifest-1pass");
    let count_file = dir.path().join("ffmpeg_count");
    let output = dir.path().join("final.mp4");
    let mock_ffmpeg = dir.path().join("mock-ffmpeg.sh");

    let script = format!(
        "#!/usr/bin/env bash\n\
         set -eu\n\
         echo x >> '{count}'\n\
         inputs=()\n\
         prev=\"\"\n\
         for a in \"$@\"; do\n\
           if [ \"$prev\" = \"-i\" ]; then inputs+=(\"$a\"); fi\n\
           prev=\"$a\"\n\
         done\n\
         if [ \"${{#inputs[@]}}\" -ne 2 ]; then\n\
           echo \"expected exactly 2 inputs, got ${{#inputs[@]}}\" >&2\n\
           exit 1\n\
         fi\n\
         out=\"${{@: -1}}\"\n\
         cat \"${{inputs[0]}}\" \"${{inputs[1]}}\" > \"$out\"\n",
        count = count_file.display()
    );
    std::fs::write(&mock_ffmpeg, script).expect("write mock ffmpeg");
    let mut perms = std::fs::metadata(&mock_ffmpeg).expect("meta").permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&mock_ffmpeg, perms).expect("chmod");

    let transport = TransportPool::new(TransportConfig::default()).expect("transport");
    let (_h, token) = cancel_pair();
    download_split_manifests(
        &transport,
        &smf_core::downloaders::ManifestRunnerConfig::default(),
        mock_ffmpeg.to_str().expect("utf8"),
        SplitManifestDownloadRequest {
            video_url: format!("{base_url}/video.m3u8"),
            video_headers: HashMap::from([("X-Track".to_owned(), "video".to_owned())]),
            audio_url: format!("{base_url}/audio.m3u8"),
            audio_headers: HashMap::from([("X-Track".to_owned(), "audio".to_owned())]),
            output_path: output.clone(),
        },
        token,
        None,
        None,
    )
    .await
    .expect("split manifests should complete in 1 ffmpeg pass");

    let invocations = std::fs::read_to_string(&count_file)
        .expect("count")
        .lines()
        .count();
    assert_eq!(invocations, 1, "expected exactly 1 ffmpeg pass, got {invocations}");
    let combined = std::fs::read(&output).expect("read output");
    assert_eq!(combined, b"VIDEO_SEG_BYTES_AUDIO_SEG_BYTES_");
}

#[tokio::test]
async fn transport_pool_with_http_proxy_routes_requests_and_disables_http3() {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    let listener = TcpListener::bind("127.0.0.1:0").await.expect("bind proxy");
    let proxy_addr = listener.local_addr().expect("addr");
    let seen_target = Arc::new(Mutex::new(String::new()));
    let seen_c = Arc::clone(&seen_target);

    let proxy_task = tokio::spawn(async move {
        if let Ok((mut stream, _)) = listener.accept().await {
            let mut buf = [0u8; 2048];
            if let Ok(n) = stream.read(&mut buf).await {
                let first_line = String::from_utf8_lossy(&buf[..n])
                    .lines()
                    .next()
                    .unwrap_or("")
                    .to_owned();
                *seen_c.lock().await = first_line;
                let resp = "HTTP/1.1 200 OK\r\nContent-Length: 9\r\nConnection: close\r\n\r\nPROXY_OK!";
                let _ = stream.write_all(resp.as_bytes()).await;
            }
        }
    });

    let pool = TransportPool::new(TransportConfig {
        proxy: Some(format!("http://{proxy_addr}")),
        ..Default::default()
    })
    .expect("proxied transport pool");

    assert!(pool.has_proxy());
    assert!(pool.http3_pool().is_none(), "HTTP/3 must be disabled when proxied");

    let body = pool
        .bulk_client()
        .get("http://example.test/file")
        .send()
        .await
        .expect("proxied GET")
        .text()
        .await
        .expect("body text");
    assert_eq!(body, "PROXY_OK!");
    let seen = seen_target.lock().await.clone();
    assert!(
        seen.starts_with("GET http://example.test/file "),
        "expected absolute-form HTTP proxy request, got: {seen}"
    );
    let _ = proxy_task.await;

    // Non-HTTP proxy scheme must be rejected by TransportPool.
    let err = TransportPool::new(TransportConfig {
        proxy: Some("socks5h://127.0.0.1:1080".to_owned()),
        ..Default::default()
    })
    .err()
    .expect("socks proxy must be rejected by TransportPool");
    assert!(matches!(err, AppError::BadRequest(_)));
}

#[tokio::test]
async fn download_with_mirrors_races_faster_mirror_and_fails_over_on_403() {
    use smf_core::downloaders::DownloadMirror;

    let total = 32 * 1024usize;
    let payload = Arc::new(deterministic_payload(total));
    let mirror_hits = Arc::new(AtomicUsize::new(0));

    let p_slow = Arc::clone(&payload);
    let slow_router = Router::new()
        .route(
            "/slow.mp4",
            axum::routing::get(move |headers: HeaderMap| {
                let data = Arc::clone(&p_slow);
                async move {
                    tokio::time::sleep(Duration::from_millis(450)).await;
                    if let Some((start, end)) = parse_range_header(&headers, data.len()) {
                        let slice = data[start..=end].to_vec();
                        return Response::builder()
                            .status(StatusCode::PARTIAL_CONTENT)
                            .header(
                                header::CONTENT_RANGE,
                                format!("bytes {start}-{end}/{}", data.len()),
                            )
                            .header(header::CONTENT_LENGTH, slice.len().to_string())
                            .body(Body::from(slice))
                            .unwrap();
                    }
                    Response::builder()
                        .status(StatusCode::OK)
                        .body(Body::from((*data).clone()))
                        .unwrap()
                }
            }),
        )
        .route(
            "/forbid.mp4",
            axum::routing::get(|| async { StatusCode::FORBIDDEN }),
        );

    let p_fast = Arc::clone(&payload);
    let hits_c = Arc::clone(&mirror_hits);
    let fast_router = Router::new().route(
        "/fast.mp4",
        axum::routing::get(move |headers: HeaderMap| {
            let data = Arc::clone(&p_fast);
            let hits = Arc::clone(&hits_c);
            async move {
                hits.fetch_add(1, Ordering::Relaxed);
                if let Some((start, end)) = parse_range_header(&headers, data.len()) {
                    let slice = data[start..=end].to_vec();
                    return Response::builder()
                        .status(StatusCode::PARTIAL_CONTENT)
                        .header(
                            header::CONTENT_RANGE,
                            format!("bytes {start}-{end}/{}", data.len()),
                        )
                        .header(header::CONTENT_LENGTH, slice.len().to_string())
                        .body(Body::from(slice))
                        .unwrap();
                }
                Response::builder()
                    .status(StatusCode::OK)
                    .body(Body::from((*data).clone()))
                    .unwrap()
            }
        }),
    );

    let slow_base = spawn_server(slow_router).await;
    let fast_base = spawn_server(fast_router).await;

    let downloader = SegmentedDownloader::new(DownloadConfig {
        initial_connections: 4,
        max_connections: 4,
        min_segment_size: 4 * 1024,
        max_block_size: 16 * 1024,
        max_retries: 1,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
        stall_timeout: Duration::from_secs(5),
        progress_interval: Duration::from_millis(20),
    })
    .expect("downloader");
    let dir = TempDirGuard::new("dl-mirrors");

    // 1. Speed race: fast mirror beats 450ms slow primary
    let dest1 = dir.path().join("raced.mp4");
    let (_h1, tok1) = cancel_pair();
    let started = std::time::Instant::now();
    let res1 = downloader
        .download_with_mirrors(
            DownloadRequest {
                url: format!("{slow_base}/slow.mp4"),
                dest_path: dest1.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            vec![DownloadMirror {
                url: format!("{fast_base}/fast.mp4"),
                headers: HashMap::new(),
            }],
            tok1,
            None,
        )
        .await
        .expect("mirror race succeeds");
    let elapsed = started.elapsed();
    assert_eq!(res1.bytes_written, total as u64);
    assert_eq!(std::fs::read(&dest1).expect("read raced"), *payload);
    assert!(
        elapsed < Duration::from_millis(350),
        "expected fast mirror to win before 450ms primary, took {elapsed:?}"
    );
    assert!(
        mirror_hits.load(Ordering::Relaxed) >= 2,
        "expected winning mirror to serve subsequent Range requests"
    );

    // 2. 403 failover: primary returns 403, mirror succeeds seamlessly
    let dest2 = dir.path().join("failover.mp4");
    let (_h2, tok2) = cancel_pair();
    let res2 = downloader
        .download_with_mirrors(
            DownloadRequest {
                url: format!("{slow_base}/forbid.mp4"),
                dest_path: dest2.clone(),
                headers: HashMap::new(),
                compute_crc32: false,
                resume: false,
            },
            vec![DownloadMirror {
                url: format!("{fast_base}/fast.mp4"),
                headers: HashMap::new(),
            }],
            tok2,
            None,
        )
        .await
        .expect("403 failover succeeds");
    assert_eq!(res2.bytes_written, total as u64);
    assert_eq!(std::fs::read(&dest2).expect("read failover"), *payload);
}
