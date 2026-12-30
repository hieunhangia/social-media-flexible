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
use axum::response::Response;
use axum::routing::head;
use tokio::net::TcpListener;
use tokio::sync::Mutex;
use uuid::Uuid;

use social_media_flexible::core::cancel::cancel_pair;
use social_media_flexible::core::error::AppError;
use social_media_flexible::downloaders::hls::build_hls_ffmpeg_args;
use social_media_flexible::downloaders::remux::build_ffmpeg_args;
use social_media_flexible::downloaders::{
    DownloadConfig, DownloadProgress, DownloadRequest, ManifestDownloadRequest, RemuxRequest,
    SegmentedDownloader, download_manifest_via_ffmpeg, remux_lossless,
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
        connections: 4,
        min_segment_size: 1024,
        max_retries: 3,
        connect_timeout: Duration::from_secs(5),
        read_timeout: Duration::from_secs(5),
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
            },
            token,
            Some(cb),
        )
        .await
        .expect("segmented download should succeed");

    assert_eq!(res.segments_used, 4);
    assert_eq!(res.bytes_written, state.payload.len() as u64);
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
            },
            token,
            None,
        )
        .await
        .expect("single-stream download should succeed");

    assert_eq!(res.segments_used, 1);
    assert_eq!(res.bytes_written, expected.len() as u64);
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
            },
            token,
            None,
        )
        .await
        .expect("flaky download should succeed after retry");

    assert_eq!(res.segments_used, 4);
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
            },
            token,
            None,
        )
        .await
        .expect_err("403 must fail");

    assert!(matches!(err, AppError::Download(_)));
    assert!(!dest.exists());
    assert!(!part_path_for(&dest).exists());
    assert_eq!(state.head_count.load(Ordering::SeqCst), 1);

    let seen = state.seen_headers.lock().await;
    assert!(!seen.is_empty());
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
fn build_ffmpeg_args_faststart_only_for_mp4_family() {
    let v = Path::new("v.mp4");
    let a = Path::new("a.m4a");

    let mp4_args = build_ffmpeg_args(v, a, Path::new("out.remuxing.mp4"));
    assert!(mp4_args.iter().any(|x| x == OsStr::new("-movflags")));
    assert!(mp4_args.iter().any(|x| x == OsStr::new("+faststart")));

    let mkv_args = build_ffmpeg_args(v, a, Path::new("out.remuxing.mkv"));
    assert!(!mkv_args.iter().any(|x| x == OsStr::new("-movflags")));
    assert!(!mkv_args.iter().any(|x| x == OsStr::new("+faststart")));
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

#[test]
fn build_hls_ffmpeg_args_headers_and_bitstream_filter() {
    let mut headers = HashMap::new();
    headers.insert(
        "Referer".to_owned(),
        "https://www.instagram.com/\r\nInjected: bad".to_owned(),
    );
    headers.insert("User-Agent".to_owned(), "TestUA\n".to_owned());
    headers.insert(" \r\n ".to_owned(), "ignored".to_owned());

    let m3u8_mp4 = ManifestDownloadRequest {
        url: "https://cdn.example.com/live/master.m3u8?token=1".to_owned(),
        output_path: PathBuf::from("out.mp4"),
        headers,
    };
    let args: Vec<String> = build_hls_ffmpeg_args(&m3u8_mp4, Path::new("out.remuxing.mp4"))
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
    assert!(args.windows(2).any(|w| w == ["-bsf:a", "aac_adtstoasc"]));
    assert!(args.windows(2).any(|w| w == ["-movflags", "+faststart"]));

    let mpd_mp4 = ManifestDownloadRequest {
        url: "https://cdn.example.com/manifest.mpd".to_owned(),
        output_path: PathBuf::from("out.mp4"),
        headers: HashMap::new(),
    };
    let mpd_args: Vec<String> = build_hls_ffmpeg_args(&mpd_mp4, Path::new("out.remuxing.mp4"))
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!mpd_args.contains(&"-headers".to_owned()));
    assert!(!mpd_args.contains(&"-bsf:a".to_owned()));
    assert!(
        mpd_args
            .windows(2)
            .any(|w| w == ["-movflags", "+faststart"])
    );

    let m3u8_mkv = ManifestDownloadRequest {
        url: "https://cdn.example.com/master.m3u8".to_owned(),
        output_path: PathBuf::from("out.mkv"),
        headers: HashMap::new(),
    };
    let mkv_args: Vec<String> = build_hls_ffmpeg_args(&m3u8_mkv, Path::new("out.remuxing.mkv"))
        .into_iter()
        .map(|s| s.to_string_lossy().into_owned())
        .collect();
    assert!(!mkv_args.contains(&"-bsf:a".to_owned()));
    assert!(!mkv_args.contains(&"-movflags".to_owned()));
}

#[tokio::test]
async fn download_manifest_via_ffmpeg_missing_binary_returns_external_tool() {
    let dir = TempDirGuard::new("hls-missing");
    let output = dir.path().join("stream.mp4");
    let temp = dir.path().join("stream.remuxing.mp4");
    let (_handle, token) = cancel_pair();

    let err = download_manifest_via_ffmpeg(
        "definitely-not-a-real-ffmpeg-binary-xyz",
        ManifestDownloadRequest {
            url: "https://cdn.example.com/master.m3u8".to_owned(),
            output_path: output,
            headers: HashMap::new(),
        },
        token,
    )
    .await
    .expect_err("missing ffmpeg binary must fail");
    assert!(matches!(err, AppError::ExternalTool(_)));
    assert!(!temp.exists());
}
