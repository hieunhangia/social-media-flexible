use std::collections::HashMap;
use std::hash::Hash;
use std::hash::Hasher;
use std::path::PathBuf;
use std::sync::Arc;

use iced::Alignment;
use iced::Background;
use iced::Border;
use iced::Color;
use iced::ContentFit;
use iced::Element;
use iced::Event;
use iced::Length;
use iced::Size;
use iced::Subscription;
use iced::Task;
use iced::Theme;
use iced::event;
use iced::futures::SinkExt as _;
use iced::keyboard;
use iced::keyboard::Key;
use iced::keyboard::key::Named;
use iced::mouse;
use iced::widget::button;
use iced::widget::column;
use iced::widget::container;
use iced::widget::image;
use iced::widget::mouse_area;
use iced::widget::opaque;
use iced::widget::pick_list;
use iced::widget::progress_bar;
use iced::widget::row;
use iced::widget::scrollable;
use iced::widget::stack;
use iced::widget::text;
use iced::widget::text_input;
use iced::window;
use smf_core::DownloadMode;
use smf_core::InspectInput;
use smf_core::InspectResult;
use smf_core::JobEvent;
use smf_core::JobManager;
use smf_core::url_input::build_job_input_from_url;
use smf_core::core::manager::cleanup_temp_dir;
use smf_core::core::models::Job;
use smf_core::core::models::JobLane;
use smf_core::core::models::JobStatus;
use smf_core::core::models::MediaKind;
use smf_core::core::models::detect_platform;
use smf_core::downloaders::DownloadConfig;
use smf_core::downloaders::SegmentedDownloader;
use smf_core::extractors::decode_cookie_code;
use smf_core::extractors::summarize_cookies_by_domain;
use smf_core::storage::FileStorage;
use smf_core::storage::JobStore;
use smf_core::storage::LocalFileStorage;
use smf_core::storage::SqliteStore;
use tokio::sync::broadcast::error::RecvError;
use uuid::Uuid;

use crate::config::DesktopSettings;
use crate::deps::DesktopBinariesStatus;
use crate::deps::InstallEvent;
use crate::deps::InstallStage;
use crate::deps::ToolId;
use crate::deps::UpdateEvent;
use crate::deps::check_and_update_all_tools;
use crate::deps::install_tools;
use crate::deps::missing_required_tools;
use crate::deps::probe_desktop_binaries;
use crate::deps::spec_for_current_platform;
use crate::deps::target_tools_dir;
use crate::pot_server::PotServerHandle;
use crate::preview::LoadedPreview;
use crate::preview::fetch_and_decode_preview;
use crate::format::detect_input_badge;
use crate::format::format_app_error;
use crate::format::format_bytes;
use crate::format::format_io_error;
use crate::format::format_job_error;
use crate::format::format_speed;
use crate::format::is_active_status;
use crate::format::status_label;
use crate::platform::open_path_in_os;

const MAX_CONCURRENT_DOWNLOADS: usize = 3;

const BG_CARD: Color = Color::from_rgb(0.11, 0.13, 0.19);
const BG_JOB: Color = Color::from_rgb(0.08, 0.10, 0.15);
const BG_BADGE_OK: Color = Color::from_rgba(0.13, 0.77, 0.37, 0.18);
const BG_BADGE_ERR: Color = Color::from_rgba(0.94, 0.27, 0.27, 0.20);
const BG_BADGE_INFO: Color = Color::from_rgba(0.22, 0.74, 0.97, 0.18);
const BG_BADGE_WARN: Color = Color::from_rgba(0.96, 0.62, 0.04, 0.18);
const BG_BADGE_PURPLE: Color = Color::from_rgba(0.65, 0.55, 0.98, 0.20);
const BORDER_SUBTLE: Color = Color::from_rgba(1.0, 1.0, 1.0, 0.10);
const TEXT_MUTED: Color = Color::from_rgb(0.62, 0.67, 0.78);
const TEXT_OK: Color = Color::from_rgb(0.35, 0.90, 0.55);
const TEXT_ERR: Color = Color::from_rgb(0.99, 0.45, 0.45);
const TEXT_INFO: Color = Color::from_rgb(0.45, 0.82, 0.99);
const TEXT_WARN: Color = Color::from_rgb(0.99, 0.75, 0.25);
const TEXT_PURPLE: Color = Color::from_rgb(0.76, 0.68, 0.99);

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum FilterTab {
    All,
    Active,
    Completed,
    Failed,
}

#[derive(Debug, Clone)]
enum NoticeKind {
    Info,
    Ok,
    Error,
}

#[derive(Debug, Clone)]
struct Notice {
    kind: NoticeKind,
    text: String,
}

#[derive(Clone)]
struct SubscriptionKey {
    generation: u64,
    manager: JobManager,
}

impl Hash for SubscriptionKey {
    fn hash<H: Hasher>(&self, state: &mut H) {
        self.generation.hash(state);
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct QualityChoice {
    pub id: String,
    pub label: String,
}

impl std::fmt::Display for QualityChoice {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.label)
    }
}

#[derive(Debug, Clone)]
enum PreviewLoadState {
    None,
    Loading,
    Ready(LoadedPreview),
    Failed,
}

#[derive(Debug, Clone)]
pub enum Message {
    UrlChanged(String),
    InspectUrl,
    InspectFinished(Result<(String, InspectResult), String>),
    PreviewLoaded {
        generation: u64,
        result: Result<LoadedPreview, String>,
    },
    OpenPreviewModal,
    ClosePreviewModal,
    VideoQualitySelected(QualityChoice),
    AudioQualitySelected(QualityChoice),
    SubmitSelectedDownload(DownloadMode),
    JobSubmitted(Result<Job, String>),
    JobEventReceived(JobEvent),
    JobsRefreshed(Result<Vec<Job>, String>),
    RefreshJobs,
    FilterSelected(FilterTab),
    CancelJob(Uuid),
    RetryJob(Uuid),
    RemoveJobRecord(Uuid),
    DeleteJobAndFiles(Uuid),
    ActionFinished(Result<Option<String>, String>),
    OpenFile(PathBuf),
    OpenFolder(PathBuf),
    OpenDownloadRoot,
    ToggleSettings,
    DraftDownloadDirChanged(String),
    DraftCookieStringChanged(String),
    PickDownloadFolder,
    FolderPicked(Option<PathBuf>),
    SaveSettings,
    BinariesProbed(DesktopBinariesStatus),
    PotServerStarted(Result<PotServerHandle, String>),
    InstallMissingDeps,
    DepsInstallEvent(InstallEvent),
    CheckAllDepsUpdates,
    DepsUpdateReady(DesktopBinariesStatus),
    DepsUpdateEvent(UpdateEvent),
    CloseRequested(window::Id),
    ReadyToExit,
}

pub struct DesktopApp {
    settings: DesktopSettings,
    draft_download_dir: String,
    draft_cookie_string: String,
    settings_open: bool,
    store: SqliteStore,
    storage: Arc<LocalFileStorage>,
    manager: JobManager,
    manager_generation: u64,
    binaries: Option<DesktopBinariesStatus>,
    pot_server: Option<PotServerHandle>,
    auto_pot_url: Option<String>,
    pot_server_starting: bool,
    tools_dir: Option<PathBuf>,
    deps_installing: Option<DepsInstallProgress>,
    deps_error: Option<String>,
    url_input: String,
    inspecting: bool,
    inspected_raw_input: Option<String>,
    inspect_result: Option<InspectResult>,
    inspect_preview_generation: u64,
    inspect_preview_state: PreviewLoadState,
    preview_modal_open: bool,
    selected_video: Option<QualityChoice>,
    selected_audio: Option<QualityChoice>,
    jobs: HashMap<Uuid, Job>,
    active_filter: FilterTab,
    notice: Option<Notice>,
    deps_updating: Option<DepsInstallProgress>,
    shutting_down: bool,
    init_error: Option<String>,
}

struct DepsInstallProgress {
    tool: ToolId,
    index: usize,
    total: usize,
    stage: InstallStage,
}

pub fn run() -> iced::Result {
    iced::application(boot, update, view)
        .title(|_state: &DesktopApp| "social-media-flexible".to_owned())
        .theme(|_state: &DesktopApp| Theme::TokyoNight)
        .window_size(Size::new(960.0, 680.0))
        .centered()
        .exit_on_close_request(false)
        .subscription(subscription)
        .run()
}

fn build_manager(
    settings: &DesktopSettings,
    store: &SqliteStore,
    auto_pot_url: Option<&str>,
) -> (Arc<LocalFileStorage>, JobManager) {
    let storage = Arc::new(LocalFileStorage::new(settings.download_dir.clone()));
    let _ = std::fs::create_dir_all(&settings.download_dir);
    let _ = std::fs::create_dir_all(settings.temp_dir());
    let downloader = SegmentedDownloader::new(DownloadConfig::default())
        .expect("failed to initialize HTTP downloader");
    let manager = JobManager::new(
        settings.to_engine_config_with_pot(auto_pot_url),
        Arc::new(store.clone()) as Arc<dyn JobStore>,
        Arc::clone(&storage) as Arc<dyn FileStorage>,
        downloader,
        MAX_CONCURRENT_DOWNLOADS,
    );
    (storage, manager)
}

fn boot() -> (DesktopApp, Task<Message>) {
    let settings = DesktopSettings::load();
    let db_path = DesktopSettings::db_path();
    let (store, init_error) = match SqliteStore::open(&db_path) {
        Ok(store) => (store, None),
        Err(err) => (
            SqliteStore::open_in_memory().expect("in-memory sqlite fallback"),
            Some(format!(
                "Không mở được cơ sở dữ liệu cục bộ: {}",
                format_app_error(&err, None)
            )),
        ),
    };

    let (storage, manager) = build_manager(&settings, &store, None);

    let startup_store = store.clone();
    let startup_temp = settings.temp_dir();
    let startup_storage = Arc::clone(&storage);

    let init_tasks = Task::batch([
        Task::perform(
            async move {
                let _ = startup_storage.init().await;
                let _ = startup_store.mark_interrupted_jobs_failed().await;
                let _ = cleanup_temp_dir(&startup_temp).await;
                startup_store
                    .list_jobs(150, 0)
                    .await
                    .map_err(|e| format!("Không tải được lịch sử: {}", format_app_error(&e, None)))
            },
            Message::JobsRefreshed,
        ),
        probe_binaries_task(),
    ]);

    let state = DesktopApp {
        draft_download_dir: settings.download_dir.display().to_string(),
        draft_cookie_string: settings.cookie_string.clone(),
        settings,
        settings_open: false,
        store,
        storage,
        manager,
        manager_generation: 1,
        binaries: None,
        pot_server: None,
        auto_pot_url: None,
        pot_server_starting: false,
        tools_dir: target_tools_dir().ok(),
        deps_installing: None,
        deps_error: None,
        url_input: String::new(),
        inspecting: false,
        inspected_raw_input: None,
        inspect_result: None,
        inspect_preview_generation: 0,
        inspect_preview_state: PreviewLoadState::None,
        preview_modal_open: false,
        selected_video: None,
        selected_audio: None,
        jobs: HashMap::new(),
        active_filter: FilterTab::All,
        notice: init_error.clone().map(|text| Notice {
            kind: NoticeKind::Error,
            text,
        }),
        deps_updating: None,
        shutting_down: false,
        init_error,
    };

    (state, init_tasks)
}

fn subscription(state: &DesktopApp) -> Subscription<Message> {
    let key = SubscriptionKey {
        generation: state.manager_generation,
        manager: state.manager.clone(),
    };
    let mut subs = vec![
        Subscription::run_with(key, stream_job_events),
        window::close_requests().map(Message::CloseRequested),
    ];
    if state.preview_modal_open {
        subs.push(event::listen_with(|evt, _status, _window| match evt {
            Event::Keyboard(keyboard::Event::KeyPressed {
                key: Key::Named(Named::Escape),
                ..
            }) => Some(Message::ClosePreviewModal),
            _ => None,
        }));
    }
    Subscription::batch(subs)
}

fn stream_job_events(key: &SubscriptionKey) -> iced::futures::stream::BoxStream<'static, Message> {
    let manager = key.manager.clone();
    Box::pin(iced::stream::channel(64, async move |mut output| {
        let mut rx = manager.subscribe();
        loop {
            match rx.recv().await {
                Ok(event) => {
                    if output.send(Message::JobEventReceived(event)).await.is_err() {
                        break;
                    }
                }
                Err(RecvError::Lagged(_)) => {
                    if let Ok(jobs) = manager.list_jobs(150, 0).await
                        && output
                            .send(Message::JobEventReceived(JobEvent::Snapshot { jobs }))
                            .await
                            .is_err()
                    {
                        break;
                    }
                }
                Err(RecvError::Closed) => break,
            }
        }
    }))
}

fn update(state: &mut DesktopApp, message: Message) -> Task<Message> {
    match message {
        Message::UrlChanged(v) => {
            state.url_input = v;
            Task::none()
        }
        Message::InspectUrl => {
            if state.inspecting {
                return Task::none();
            }
            let raw_input = state.url_input.trim().to_owned();
            if raw_input.is_empty() {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: "Vui lòng nhập URL video hoặc luồng .m3u8/.mpd"
                        .to_owned(),
                });
                return Task::none();
            }
            let platform = detect_platform(&raw_input);
            state.inspecting = true;
            state.inspect_result = None;
            state.inspected_raw_input = None;
            state.inspect_preview_generation = state.inspect_preview_generation.wrapping_add(1);
            state.inspect_preview_state = PreviewLoadState::None;
            state.preview_modal_open = false;
            state.selected_video = None;
            state.selected_audio = None;
            state.notice = Some(Notice {
                kind: NoticeKind::Info,
                text: "Đang kiểm tra các tùy chọn chất lượng...".to_owned(),
            });

            let manager = state.manager.clone();
            let raw_for_task = raw_input.clone();
            Task::perform(
                async move {
                    manager
                        .inspect_url(InspectInput {
                            source_url: raw_for_task.clone(),
                            cookies: None,
                            referer: None,
                            origin: None,
                        })
                        .await
                        .map(|res| (raw_for_task, res))
                        .map_err(|e| format_app_error(&e, Some(platform)))
                },
                Message::InspectFinished,
            )
        }
        Message::InspectFinished(res) => {
            state.inspecting = false;
            match res {
                Ok((raw_input, result)) => {
                    let selected_video = result
                        .default_video_id
                        .as_deref()
                        .and_then(|id| result.video_options.iter().find(|o| o.id == id))
                        .or_else(|| result.video_options.first())
                        .map(|o| QualityChoice {
                            id: o.id.clone(),
                            label: o.label.clone(),
                        });
                    let selected_audio = result
                        .default_audio_id
                        .as_deref()
                        .and_then(|id| result.audio_options.iter().find(|o| o.id == id))
                        .or_else(|| result.audio_options.first())
                        .map(|o| QualityChoice {
                            id: o.id.clone(),
                            label: o.label.clone(),
                        });

                    let v_count = result.video_options.len();
                    let a_count = result.audio_options.len();
                    state.notice = Some(Notice {
                        kind: NoticeKind::Ok,
                        text: format!(
                            "Đã tìm thấy {v_count} tùy chọn hình ảnh và {a_count} tùy chọn âm thanh."
                        ),
                    });

                    let preview_task = if let Some(primary_url) = result.thumbnail_url.clone() {
                        state.inspect_preview_generation =
                            state.inspect_preview_generation.wrapping_add(1);
                        let generation = state.inspect_preview_generation;
                        state.inspect_preview_state = PreviewLoadState::Loading;
                        state.preview_modal_open = false;
                        let preview_kind = result.thumbnail_kind;
                        let fallback_urls = result.thumbnail_fallback_urls.clone();
                        let headers = result.thumbnail_headers.clone();
                        let ffmpeg_path = DesktopSettings::resolved_ffmpeg();
                        let temp_dir = state.settings.temp_dir();
                        Task::perform(
                            fetch_and_decode_preview(
                                preview_kind,
                                primary_url,
                                fallback_urls,
                                headers,
                                ffmpeg_path,
                                temp_dir,
                            ),
                            move |result| Message::PreviewLoaded { generation, result },
                        )
                    } else {
                        state.inspect_preview_state = PreviewLoadState::None;
                        state.preview_modal_open = false;
                        Task::none()
                    };

                    state.inspected_raw_input = Some(raw_input);
                    state.inspect_result = Some(result);
                    state.selected_video = selected_video;
                    state.selected_audio = selected_audio;
                    return preview_task;
                }
                Err(err) => {
                    state.inspect_preview_state = PreviewLoadState::None;
                    state.preview_modal_open = false;
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: err,
                    });
                }
            }
            Task::none()
        }
        Message::PreviewLoaded { generation, result } => {
            if generation != state.inspect_preview_generation {
                return Task::none();
            }
            match result {
                Ok(preview) => {
                    state.inspect_preview_state = PreviewLoadState::Ready(preview);
                }
                Err(_) => {
                    state.inspect_preview_state = PreviewLoadState::Failed;
                    state.preview_modal_open = false;
                }
            }
            Task::none()
        }
        Message::OpenPreviewModal => {
            if matches!(state.inspect_preview_state, PreviewLoadState::Ready(_)) {
                state.preview_modal_open = true;
            }
            Task::none()
        }
        Message::ClosePreviewModal => {
            state.preview_modal_open = false;
            Task::none()
        }
        Message::VideoQualitySelected(choice) => {
            state.selected_video = Some(choice);
            Task::none()
        }
        Message::AudioQualitySelected(choice) => {
            state.selected_audio = Some(choice);
            Task::none()
        }
        Message::SubmitSelectedDownload(mode) => {
            let Some(ref result) = state.inspect_result else {
                return Task::none();
            };
            let raw_input = state
                .inspected_raw_input
                .as_deref()
                .unwrap_or(&result.source_url);
            let title = result.title.clone();
            let platform = detect_platform(&result.source_url);
            let mut input = match build_job_input_from_url(raw_input, title, None, None) {
                Ok(input) => input,
                Err(err) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: format_app_error(&err, Some(platform)),
                    });
                    return Task::none();
                }
            };
            input.download_mode = Some(mode);
            match mode {
                DownloadMode::VideoOnly => {
                    input.video_format_id = state.selected_video.as_ref().map(|c| c.id.clone());
                    if input.video_format_id.is_none() {
                        return Task::none();
                    }
                }
                DownloadMode::AudioOnly => {
                    input.audio_format_id = state.selected_audio.as_ref().map(|c| c.id.clone());
                    if input.audio_format_id.is_none() {
                        return Task::none();
                    }
                }
                DownloadMode::Merged => {
                    input.video_format_id = state.selected_video.as_ref().map(|c| c.id.clone());
                    input.audio_format_id = state.selected_audio.as_ref().map(|c| c.id.clone());
                    if input.video_format_id.is_none() {
                        return Task::none();
                    }
                }
                DownloadMode::Auto => {}
            }

            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .submit_job(input)
                        .await
                        .map_err(|e| format_app_error(&e, Some(platform)))
                },
                Message::JobSubmitted,
            )
        }
        Message::JobSubmitted(res) => {
            match res {
                Ok(job) => {
                    state.jobs.insert(job.id, job);
                    state.notice = Some(Notice {
                        kind: NoticeKind::Ok,
                        text: "Đã thêm tác vụ và bắt đầu tải trực tiếp về máy.".to_owned(),
                    });
                }
                Err(err) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: err,
                    });
                }
            }
            Task::none()
        }
        Message::JobEventReceived(event) => {
            match event {
                JobEvent::Snapshot { jobs } => {
                    state.jobs.clear();
                    for job in jobs {
                        state.jobs.insert(job.id, job);
                    }
                }
                JobEvent::JobCreated { job } | JobEvent::JobUpdated { job } => {
                    state.jobs.insert(job.id, job);
                }
                JobEvent::JobDeleted { id, .. } => {
                    state.jobs.remove(&id);
                }
            }
            Task::none()
        }
        Message::JobsRefreshed(res) => {
            match res {
                Ok(jobs) => {
                    state.jobs.clear();
                    for job in jobs {
                        state.jobs.insert(job.id, job);
                    }
                }
                Err(err) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: err,
                    });
                }
            }
            Task::none()
        }
        Message::RefreshJobs => {
            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .list_jobs(150, 0)
                        .await
                        .map_err(|e| {
                            format!(
                                "Không làm mới được danh sách: {}",
                                format_app_error(&e, None)
                            )
                        })
                },
                Message::JobsRefreshed,
            )
        }
        Message::FilterSelected(tab) => {
            state.active_filter = tab;
            Task::none()
        }
        Message::CancelJob(id) => {
            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .cancel_job(id)
                        .await
                        .map(|_| Some("Đã hủy tác vụ.".to_owned()))
                        .map_err(|e| {
                            format!("Không hủy được tác vụ: {}", format_app_error(&e, None))
                        })
                },
                Message::ActionFinished,
            )
        }
        Message::RetryJob(id) => {
            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .retry_job(id, None)
                        .await
                        .map(|_| Some("Đã đưa tác vụ vào hàng đợi tải lại.".to_owned()))
                        .map_err(|e| {
                            format!("Không thử lại được tác vụ: {}", format_app_error(&e, None))
                        })
                },
                Message::ActionFinished,
            )
        }
        Message::RemoveJobRecord(id) => {
            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .remove_job_record(id)
                        .await
                        .map(|_| Some("Đã xóa khỏi danh sách (giữ nguyên file trên máy).".to_owned()))
                        .map_err(|e| {
                            format!("Không xóa được bản ghi: {}", format_app_error(&e, None))
                        })
                },
                Message::ActionFinished,
            )
        }
        Message::DeleteJobAndFiles(id) => {
            let manager = state.manager.clone();
            Task::perform(
                async move {
                    manager
                        .delete_job(id)
                        .await
                        .map(|_| Some("Đã xóa tác vụ và file trên máy.".to_owned()))
                        .map_err(|e| {
                            format!("Không xóa được tác vụ: {}", format_app_error(&e, None))
                        })
                },
                Message::ActionFinished,
            )
        }
        Message::ActionFinished(res) => {
            match res {
                Ok(Some(msg)) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Info,
                        text: msg,
                    });
                }
                Ok(None) => {}
                Err(err) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: err,
                    });
                }
            }
            Task::none()
        }
        Message::OpenFile(path) => {
            if let Err(err) = open_path_in_os(&path) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: err,
                });
            }
            Task::none()
        }
        Message::OpenFolder(path) => {
            let folder = if path.is_dir() {
                path
            } else {
                path.parent()
                    .map(PathBuf::from)
                    .unwrap_or_else(|| state.settings.download_dir.clone())
            };
            if let Err(err) = open_path_in_os(&folder) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: err,
                });
            }
            Task::none()
        }
        Message::OpenDownloadRoot => {
            let _ = std::fs::create_dir_all(&state.settings.download_dir);
            if let Err(err) = open_path_in_os(&state.settings.download_dir) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: err,
                });
            }
            Task::none()
        }
        Message::ToggleSettings => {
            state.settings_open = !state.settings_open;
            if state.settings_open {
                state.draft_download_dir = state.settings.download_dir.display().to_string();
                state.draft_cookie_string = state.settings.cookie_string.clone();
            }
            Task::none()
        }
        Message::DraftDownloadDirChanged(v) => {
            state.draft_download_dir = v;
            Task::none()
        }
        Message::DraftCookieStringChanged(v) => {
            state.draft_cookie_string = v;
            Task::none()
        }
        Message::PickDownloadFolder => {
            let initial = state.settings.download_dir.clone();
            Task::perform(
                async move {
                    let mut dialog = rfd::AsyncFileDialog::new();
                    if initial.is_dir() {
                        dialog = dialog.set_directory(initial);
                    }
                    dialog.pick_folder().await.map(|h| h.path().to_path_buf())
                },
                Message::FolderPicked,
            )
        }
        Message::FolderPicked(Some(path)) => {
            state.draft_download_dir = path.display().to_string();
            Task::none()
        }
        Message::FolderPicked(None) => Task::none(),
        Message::SaveSettings => {
            if state.jobs.values().any(|j| is_active_status(j.status)) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: "Vui lòng đợi hoặc hủy các tác vụ đang chạy trước khi đổi cài đặt."
                        .to_owned(),
                });
                return Task::none();
            }

            let trimmed_dir = state.draft_download_dir.trim();
            if trimmed_dir.is_empty() {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: "Thư mục lưu file không được để trống.".to_owned(),
                });
                return Task::none();
            }

            let trimmed_cookie = state.draft_cookie_string.trim();
            let cookie_summary = if trimmed_cookie.is_empty() {
                String::new()
            } else {
                match decode_cookie_code(trimmed_cookie) {
                    Ok(items) => {
                        let domains = summarize_cookies_by_domain(&items);
                        if domains.is_empty() {
                            String::new()
                        } else {
                            format!(" ({})", domains.join(", "))
                        }
                    }
                    Err(err) => {
                        state.notice = Some(Notice {
                            kind: NoticeKind::Error,
                            text: format_app_error(&err, None),
                        });
                        return Task::none();
                    }
                }
            };

            let new_settings = DesktopSettings {
                download_dir: PathBuf::from(trimmed_dir),
                cookie_string: trimmed_cookie.to_owned(),
            };

            if let Err(err) = std::fs::create_dir_all(&new_settings.download_dir) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format_io_error("Không tạo được thư mục tải", &err),
                });
                return Task::none();
            }
            if let Err(err) = new_settings.save() {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: err,
                });
                return Task::none();
            }

            let (new_storage, new_manager) =
                build_manager(&new_settings, &state.store, state.auto_pot_url.as_deref());
            let old_manager = std::mem::replace(&mut state.manager, new_manager);
            state.storage = new_storage;
            state.settings = new_settings;
            state.draft_cookie_string = state.settings.cookie_string.clone();
            state.manager_generation = state.manager_generation.wrapping_add(1);
            state.settings_open = false;
            state.notice = Some(Notice {
                kind: NoticeKind::Ok,
                text: format!(
                    "Đã lưu cài đặt{cookie_summary}. Thư mục tải: {}",
                    state.settings.download_dir.display()
                ),
            });

            Task::batch([
                Task::perform(
                    async move {
                        old_manager.shutdown().await;
                        None
                    },
                    |_: Option<String>| Message::ActionFinished(Ok(None)),
                ),
                probe_binaries_task(),
            ])
        }
        Message::BinariesProbed(status) => {
            let should_start_pot = !state.shutting_down
                && status.bgutil_pot.available
                && status.bgutil_pot_plugin.available
                && state.pot_server.is_none()
                && !state.pot_server_starting
                && state.deps_updating.is_none()
                && state.deps_installing.is_none();
            state.binaries = Some(status);
            if should_start_pot {
                state.pot_server_starting = true;
                let pot_bin = PathBuf::from(DesktopSettings::resolved_bgutil_pot());
                Task::perform(
                    async move { PotServerHandle::start(&pot_bin).await },
                    Message::PotServerStarted,
                )
            } else {
                Task::none()
            }
        }
        Message::PotServerStarted(res) => {
            state.pot_server_starting = false;
            match res {
                Ok(handle) => {
                    if state.shutting_down || state.deps_updating.is_some() {
                        return Task::perform(
                            async move {
                                handle.shutdown().await;
                                None
                            },
                            |_: Option<String>| Message::ActionFinished(Ok(None)),
                        );
                    }
                    let base_url = handle.base_url().to_owned();
                    state.pot_server = Some(handle);
                    state.auto_pot_url = Some(base_url);
                    if !state.jobs.values().any(|j| is_active_status(j.status)) {
                        let (new_storage, new_manager) = build_manager(
                            &state.settings,
                            &state.store,
                            state.auto_pot_url.as_deref(),
                        );
                        let old_manager = std::mem::replace(&mut state.manager, new_manager);
                        state.storage = new_storage;
                        state.manager_generation = state.manager_generation.wrapping_add(1);
                        return Task::perform(
                            async move {
                                old_manager.shutdown().await;
                                None
                            },
                            |_: Option<String>| Message::ActionFinished(Ok(None)),
                        );
                    }
                    Task::none()
                }
                Err(err) => {
                    state.notice = Some(Notice {
                        kind: NoticeKind::Error,
                        text: format!("Không tự bật được PO Token nội bộ: {err}"),
                    });
                    Task::none()
                }
            }
        }
        Message::InstallMissingDeps => {
            if state.deps_installing.is_some() {
                return Task::none();
            }
            let Some(binaries) = &state.binaries else {
                return Task::none();
            };
            let missing = missing_required_tools(binaries);
            if missing.is_empty() {
                return Task::none();
            }
            state.deps_error = None;
            state.deps_installing = Some(DepsInstallProgress {
                tool: missing[0],
                index: 1,
                total: missing.len(),
                stage: InstallStage::Downloading {
                    downloaded: 0,
                    total: None,
                },
            });

            Task::run(
                iced::stream::channel(64, async move |mut output| {
                    let (tx, mut rx) = tokio::sync::mpsc::channel(64);
                    let worker = tokio::spawn(install_tools(missing, tx));
                    while let Some(event) = rx.recv().await {
                        if output.send(event).await.is_err() {
                            worker.abort();
                            break;
                        }
                    }
                    let _ = worker.await;
                }),
                Message::DepsInstallEvent,
            )
        }
        Message::DepsInstallEvent(event) => match event {
            InstallEvent::Progress {
                tool,
                index,
                total,
                stage,
            } => {
                state.deps_installing = Some(DepsInstallProgress {
                    tool,
                    index,
                    total,
                    stage,
                });
                Task::none()
            }
            InstallEvent::Failed { tool, message } => {
                state.deps_installing = None;
                let formatted = match tool {
                    Some(t) => format!("{}: {message}", t.display_name()),
                    None => message.clone(),
                };
                state.deps_error = Some(formatted.clone());
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: format!("Tải công cụ thất bại: {formatted}"),
                });
                probe_binaries_task()
            }
            InstallEvent::Finished { installed, skipped } => {
                state.deps_installing = None;
                state.deps_error = None;
                let mut parts = Vec::new();
                if !installed.is_empty() {
                    let names: Vec<&str> = installed.iter().map(|t| t.display_name()).collect();
                    parts.push(format!("Đã tải và cài đặt: {}", names.join(", ")));
                }
                if !skipped.is_empty() {
                    let skip_msgs: Vec<String> = skipped
                        .iter()
                        .map(|(t, r)| format!("{} ({r})", t.display_name()))
                        .collect();
                    parts.push(format!("Bỏ qua: {}", skip_msgs.join("; ")));
                }
                if !parts.is_empty() {
                    state.notice = Some(Notice {
                        kind: if skipped.is_empty() {
                            NoticeKind::Ok
                        } else {
                            NoticeKind::Error
                        },
                        text: parts.join(". "),
                    });
                }
                probe_binaries_task()
            }
        },
        Message::CheckAllDepsUpdates => {
            if state.deps_updating.is_some() || state.deps_installing.is_some() {
                return Task::none();
            }
            if state.jobs.values().any(|j| is_active_status(j.status)) {
                state.notice = Some(Notice {
                    kind: NoticeKind::Error,
                    text: "Vui lòng đợi hoặc hủy các tác vụ đang chạy trước khi cập nhật công cụ."
                        .to_owned(),
                });
                return Task::none();
            }
            let Some(binaries) = state.binaries.clone() else {
                return Task::none();
            };
            let stopped_pot = state.pot_server.take();
            state.auto_pot_url = None;
            state.deps_updating = Some(DepsInstallProgress {
                tool: ToolId::Ffmpeg,
                index: 1,
                total: ToolId::ALL.len(),
                stage: InstallStage::Checking,
            });
            Task::perform(
                async move {
                    if let Some(pot) = stopped_pot {
                        pot.shutdown().await;
                    }
                    binaries
                },
                Message::DepsUpdateReady,
            )
        }
        Message::DepsUpdateReady(binaries) => Task::run(
            iced::stream::channel(64, async move |mut output| {
                let (tx, mut rx) = tokio::sync::mpsc::channel(64);
                let worker = tokio::spawn(check_and_update_all_tools(binaries, tx));
                while let Some(event) = rx.recv().await {
                    if output.send(event).await.is_err() {
                        worker.abort();
                        break;
                    }
                }
                let _ = worker.await;
            }),
            Message::DepsUpdateEvent,
        ),
        Message::DepsUpdateEvent(event) => match event {
            UpdateEvent::Progress {
                tool,
                index,
                total,
                stage,
            } => {
                state.deps_updating = Some(DepsInstallProgress {
                    tool,
                    index,
                    total,
                    stage,
                });
                Task::none()
            }
            UpdateEvent::Finished {
                updated,
                up_to_date,
                skipped,
                errors,
            } => {
                state.deps_updating = None;
                let mut parts = Vec::new();
                if !updated.is_empty() {
                    let names: Vec<&str> = updated.iter().map(|t| t.display_name()).collect();
                    parts.push(format!("Đã cập nhật: {}", names.join(", ")));
                }
                if !up_to_date.is_empty() {
                    let names: Vec<&str> = up_to_date.iter().map(|t| t.display_name()).collect();
                    if updated.is_empty() && errors.is_empty() {
                        parts.push("Tất cả công cụ đều đã là bản mới nhất.".to_owned());
                    } else {
                        parts.push(format!("Đã mới nhất: {}", names.join(", ")));
                    }
                }
                if !skipped.is_empty() {
                    let names: Vec<&str> = skipped.iter().map(|(t, _)| t.display_name()).collect();
                    parts.push(format!("Bỏ qua (không hỗ trợ): {}", names.join(", ")));
                }
                if !errors.is_empty() {
                    let err_msgs: Vec<String> = errors
                        .iter()
                        .map(|(t, e)| match t {
                            Some(id) => format!("{} ({e})", id.display_name()),
                            None => e.clone(),
                        })
                        .collect();
                    parts.push(format!("Lỗi: {}", err_msgs.join("; ")));
                }
                state.notice = Some(Notice {
                    kind: if errors.is_empty() {
                        NoticeKind::Ok
                    } else {
                        NoticeKind::Error
                    },
                    text: if parts.is_empty() {
                        "Hoàn tất kiểm tra cập nhật.".to_owned()
                    } else {
                        parts.join(". ")
                    },
                });
                probe_binaries_task()
            }
        },
        Message::CloseRequested(_id) => {
            if state.shutting_down {
                return Task::none();
            }
            state.shutting_down = true;
            let manager = state.manager.clone();
            let pot_server = state.pot_server.take();
            Task::perform(
                async move {
                    manager.shutdown().await;
                    if let Some(pot) = pot_server {
                        pot.shutdown().await;
                    }
                },
                |()| Message::ReadyToExit,
            )
        }
        Message::ReadyToExit => iced::exit(),
    }
}

fn view(state: &DesktopApp) -> Element<'_, Message> {
    let Some(binaries) = &state.binaries else {
        return view_startup_checking(state);
    };

    let missing_required = missing_required_tools(binaries);
    if state.deps_installing.is_some() || !missing_required.is_empty() {
        return view_mandatory_deps_gate(state, binaries, &missing_required);
    }

    let header = view_header(state);
    let mut content = column![header].spacing(12);

    if let Some(err) = &state.init_error {
        content = content.push(
            container(text(err).size(13).color(TEXT_ERR))
                .padding([8, 12])
                .width(Length::Fill)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(BG_BADGE_ERR)),
                    border: Border {
                        color: TEXT_ERR,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                }),
        );
    }

    if let Some(progress) = &state.deps_updating {
        content = content.push(view_deps_update_bar(progress));
    }

    if state.settings_open {
        content = content.push(view_settings_panel(state));
    }

    content = content.push(view_download_card(state));
    content = content.push(view_jobs_section(state));

    let base_view: Element<'_, Message> = container(content)
        .padding(16)
        .width(Length::Fill)
        .height(Length::Fill)
        .into();

    if state.preview_modal_open
        && let PreviewLoadState::Ready(ref preview) = state.inspect_preview_state
        && let Some(ref result) = state.inspect_result
    {
        return stack![base_view, view_preview_modal(result, preview)].into();
    }

    base_view
}

fn view_header(state: &DesktopApp) -> Element<'_, Message> {
    let brand = text("social-media-flexible").size(22);

    let update_btn_label = if state.deps_updating.is_some() {
        "Đang kiểm tra..."
    } else {
        "Kiểm tra cập nhật"
    };
    let mut update_btn = button(text(update_btn_label).size(13)).style(button::secondary);
    if state.deps_updating.is_none() {
        update_btn = update_btn.on_press(Message::CheckAllDepsUpdates);
    }

    let open_dir_btn = button(text("Mở thư mục tải").size(13))
        .style(button::secondary)
        .on_press(Message::OpenDownloadRoot);

    let settings_label = if state.settings_open {
        "Đóng cài đặt"
    } else {
        "Cài đặt"
    };
    let settings_btn = button(text(settings_label).size(13))
        .style(button::secondary)
        .on_press(Message::ToggleSettings);

    row![
        brand,
        iced::widget::space::horizontal(),
        update_btn,
        open_dir_btn,
        settings_btn,
    ]
    .spacing(8)
    .align_y(Alignment::Center)
    .into()
}

fn probe_binaries_task() -> Task<Message> {
    Task::perform(
        async move {
            probe_desktop_binaries(
                DesktopSettings::resolved_ytdlp(),
                DesktopSettings::resolved_gallery_dl(),
                DesktopSettings::resolved_ffmpeg(),
                DesktopSettings::resolved_deno(),
                DesktopSettings::resolved_bgutil_pot(),
                DesktopSettings::resolved_bgutil_pot_plugin(),
            )
            .await
        },
        Message::BinariesProbed,
    )
}

fn format_progress_stage(progress: &DepsInstallProgress, action_prefix: &str) -> (String, f32) {
    match &progress.stage {
        InstallStage::Checking => (
            format!(
                "({}/{}) Đang kiểm tra phiên bản {}...",
                progress.index,
                progress.total,
                progress.tool.display_name()
            ),
            0.0,
        ),
        InstallStage::Downloading { downloaded, total } => match total {
            Some(t) if *t > 0 => (
                format!(
                    "({}/{}) {} {}: {} / {}",
                    progress.index,
                    progress.total,
                    action_prefix,
                    progress.tool.display_name(),
                    format_bytes(*downloaded),
                    format_bytes(*t)
                ),
                (*downloaded as f32 / *t as f32).clamp(0.0, 1.0),
            ),
            _ => (
                format!(
                    "({}/{}) {} {}: {}",
                    progress.index,
                    progress.total,
                    action_prefix,
                    progress.tool.display_name(),
                    format_bytes(*downloaded)
                ),
                0.0,
            ),
        },
        InstallStage::Extracting => (
            format!(
                "({}/{}) Đang giải nén và cài đặt {}...",
                progress.index,
                progress.total,
                progress.tool.display_name()
            ),
            1.0,
        ),
    }
}

fn view_deps_update_bar(progress: &DepsInstallProgress) -> Element<'_, Message> {
    let (detail, ratio) = format_progress_stage(progress, "Đang tải bản mới");
    container(
        column![
            text(detail).size(13).color(TEXT_INFO),
            progress_bar(0.0..=1.0, ratio),
        ]
        .spacing(6),
    )
    .padding([8, 12])
    .width(Length::Fill)
    .style(|_theme: &Theme| container::Style {
        background: Some(Background::Color(BG_BADGE_INFO)),
        border: Border {
            color: TEXT_INFO.scale_alpha(0.45),
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    })
    .into()
}

fn view_startup_checking(state: &DesktopApp) -> Element<'_, Message> {
    let dest_label = state
        .tools_dir
        .as_ref()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "thư mục data/tools cạnh file chạy".to_owned());

    let panel = column![
        text("social-media-flexible").size(24),
        text("Đang kiểm tra các công cụ bắt buộc...")
            .size(14)
            .color(TEXT_INFO),
        text(format!("Thư mục công cụ: {dest_label}"))
            .size(12)
            .color(TEXT_MUTED),
    ]
    .spacing(10)
    .align_x(Alignment::Center);

    container(container(panel).max_width(520))
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .padding(24)
        .into()
}

fn view_mandatory_deps_gate<'a>(
    state: &'a DesktopApp,
    binaries: &DesktopBinariesStatus,
    missing_required: &[ToolId],
) -> Element<'a, Message> {
    let dest_label = state
        .tools_dir
        .as_ref()
        .map(|d| d.display().to_string())
        .unwrap_or_else(|| "thư mục data/tools cạnh file chạy".to_owned());

    let tool_entries = [
        (ToolId::Ffmpeg, binaries.core.ffmpeg.available),
        (ToolId::YtDlp, binaries.core.yt_dlp.available),
        (ToolId::GalleryDl, binaries.core.gallery_dl.available),
        (ToolId::Deno, binaries.core.deno.available),
        (ToolId::BgutilPot, binaries.bgutil_pot.available),
        (ToolId::BgutilPotPlugin, binaries.bgutil_pot_plugin.available),
    ];

    let mut status_list = column![].spacing(6);
    for (tool, available) in tool_entries {
        let status_badge = if available {
            badge("Đã có", BG_BADGE_OK, TEXT_OK)
        } else if let Err(reason) = spec_for_current_platform(tool) {
            badge(reason, BG_BADGE_WARN, TEXT_WARN)
        } else {
            badge("Bắt buộc — còn thiếu", BG_BADGE_ERR, TEXT_ERR)
        };
        status_list = status_list.push(
            row![
                text(tool.display_name()).size(13),
                iced::widget::space::horizontal(),
                status_badge,
            ]
            .align_y(Alignment::Center),
        );
    }

    let mut panel = column![
        text("social-media-flexible").size(24),
        text("Cài đặt công cụ bắt buộc trước khi sử dụng")
            .size(16)
            .color(TEXT_WARN),
        text(
            "Ứng dụng cần đủ các công cụ hỗ trợ bên dưới để hoạt động. Tất cả sẽ được tải và đặt gọn vào thư mục riêng cạnh file chạy:"
        )
        .size(13)
        .color(TEXT_MUTED),
        container(text(dest_label).size(12).color(TEXT_INFO))
            .padding([6, 10])
            .width(Length::Fill)
            .style(|_theme: &Theme| container::Style {
                background: Some(Background::Color(BG_JOB)),
                border: Border {
                    color: TEXT_INFO.scale_alpha(0.35),
                    width: 1.0,
                    radius: 6.0.into(),
                },
                ..Default::default()
            }),
        status_list,
    ]
    .spacing(12);

    if let Some(progress) = &state.deps_installing {
        let (detail, ratio) = format_progress_stage(progress, "Đang tải");

        panel = panel.push(
            column![
                text(detail).size(13).color(TEXT_INFO),
                progress_bar(0.0..=1.0, ratio),
            ]
            .spacing(6),
        );
    } else {
        if let Some(err) = &state.deps_error {
            panel = panel.push(text(err).size(12).color(TEXT_ERR));
        }

        let download_label = if state.deps_error.is_some() {
            "Thử tải lại"
        } else {
            "Tải và cài đặt ngay"
        };

        let mut download_btn = button(text(download_label).size(14))
            .padding([10, 18])
            .style(button::primary);
        if !missing_required.is_empty() {
            download_btn = download_btn.on_press(Message::InstallMissingDeps);
        }

        panel = panel.push(
            row![
                iced::widget::space::horizontal(),
                button(text("Thoát").size(13))
                    .padding([10, 14])
                    .style(button::secondary)
                    .on_press(Message::ReadyToExit),
                download_btn,
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    let card_box = container(card(panel.into())).max_width(580);
    container(card_box)
        .width(Length::Fill)
        .height(Length::Fill)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center)
        .padding(24)
        .into()
}

fn view_settings_panel(state: &DesktopApp) -> Element<'_, Message> {
    let folder_row = row![
        text_input("Đường dẫn thư mục lưu file...", &state.draft_download_dir)
            .on_input(Message::DraftDownloadDirChanged)
            .padding(8)
            .width(Length::Fill),
        button(text("Chọn thư mục...").size(13))
            .style(button::secondary)
            .on_press(Message::PickDownloadFolder),
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let cookie_input = labeled_input(
        "Chuỗi cookie từ extension (smfc1:..., tuỳ chọn)",
        "Dán chuỗi cookie sao chép từ extension...",
        &state.draft_cookie_string,
        Message::DraftCookieStringChanged,
    );

    let trimmed_cookie = state.draft_cookie_string.trim();
    let cookie_status: Element<'_, Message> = if trimmed_cookie.is_empty() {
        text("Nhấn \"Copy cookie tải video\" 1 lần trên extension để lấy đủ cookie YouTube, Facebook, Instagram, TikTok.")
            .size(11)
            .color(TEXT_MUTED)
            .into()
    } else {
        match decode_cookie_code(trimmed_cookie) {
            Ok(items) => {
                let domains = summarize_cookies_by_domain(&items);
                let status = if domains.is_empty() {
                    "Đã nhận diện chuỗi cookie hợp lệ.".to_owned()
                } else {
                    format!("Đã nhận diện cookie ({}).", domains.join(", "))
                };
                text(status).size(11).color(TEXT_OK).into()
            }
            Err(_) => text("Chuỗi cookie không hợp lệ hoặc bị hỏng. Hãy sao chép lại từ extension.")
                .size(11)
                .color(TEXT_ERR)
                .into(),
        }
    };

    let panel = column![
        text("Cài đặt ứng dụng cục bộ").size(15),
        text("Thư mục lưu file tải về").size(12).color(TEXT_MUTED),
        folder_row,
        column![cookie_input, cookie_status].spacing(4),
        row![
            iced::widget::space::horizontal(),
            button(text("Lưu & Áp dụng").size(13))
                .style(button::primary)
                .on_press(Message::SaveSettings),
        ]
        .align_y(Alignment::Center)
        .spacing(8),
    ]
    .spacing(10);

    card(panel.into())
}

fn view_download_card(state: &DesktopApp) -> Element<'_, Message> {
    let mode_text = detect_input_badge(&state.url_input);
    let mode_pill = badge(mode_text, BG_BADGE_INFO, TEXT_INFO);

    let inspect_label = if state.inspecting {
        "Đang kiểm tra..."
    } else {
        "Kiểm tra link"
    };
    let mut inspect_btn = button(text(inspect_label).size(14))
        .padding([9, 16])
        .style(button::primary);
    if !state.inspecting {
        inspect_btn = inspect_btn.on_press(Message::InspectUrl);
    }

    let url_row = row![
        text_input(
            "Dán URL video hoặc luồng .m3u8/.mpd...",
            &state.url_input
        )
        .on_input(Message::UrlChanged)
        .on_submit(Message::InspectUrl)
        .padding(9)
        .width(Length::Fill),
        inspect_btn,
    ]
    .spacing(8)
    .align_y(Alignment::Center);

    let mut body = column![
        row![
            text("Tải nhanh trực tiếp về máy").size(15),
            iced::widget::space::horizontal(),
            mode_pill,
        ]
        .align_y(Alignment::Center),
        url_row,
    ]
    .spacing(8);

    if let Some(ref result) = state.inspect_result {
        body = body.push(view_inspect_panel(state, result));
    }

    if let Some(notice) = &state.notice {
        let color = match notice.kind {
            NoticeKind::Ok => TEXT_OK,
            NoticeKind::Error => TEXT_ERR,
            NoticeKind::Info => TEXT_INFO,
        };
        body = body.push(text(&notice.text).size(12).color(color));
    }

    card(body.into())
}

fn view_inspect_panel<'a>(
    state: &'a DesktopApp,
    result: &'a InspectResult,
) -> Element<'a, Message> {
    let title = result
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&result.source_url);

    let mut duration_clock: Option<String> = None;
    let mut summary_parts = vec![result.platform.as_str().to_owned()];
    if let Some(secs) = result.duration_seconds {
        let total = secs.floor() as u64;
        let h = total / 3600;
        let m = (total % 3600) / 60;
        let s = total % 60;
        let clock = if h > 0 {
            format!("{h}:{m:02}:{s:02}")
        } else {
            format!("{m}:{s:02}")
        };
        summary_parts.push(clock.clone());
        duration_clock = Some(clock);
    }
    if !result.video_options.is_empty() {
        summary_parts.push(format!("{} hình ảnh", result.video_options.len()));
    }
    if !result.audio_options.is_empty() {
        summary_parts.push(format!("{} âm thanh", result.audio_options.len()));
    }
    if result.media_kind == MediaKind::Album && result.item_count > 1 {
        summary_parts.push(format!("{} tệp", result.item_count));
    }

    let is_multi_album = result.media_kind == MediaKind::Album && result.item_count > 1;
    let thumb_badge_text: Option<String> = if is_multi_album {
        Some(format!("{} tệp", result.item_count))
    } else if let Some(clock) = duration_clock {
        Some(clock)
    } else if result.media_kind == MediaKind::Image {
        Some("Ảnh".to_owned())
    } else {
        None
    };

    let mut meta_col = column![
        text(title).size(14),
        text(summary_parts.join(" · ")).size(11).color(TEXT_MUTED),
    ]
    .spacing(3)
    .width(Length::Fill);

    if matches!(state.inspect_preview_state, PreviewLoadState::Ready(_)) {
        meta_col = meta_col.push(
            button(text("Xem ảnh lớn").size(11))
                .padding([3, 8])
                .style(button::secondary)
                .on_press(Message::OpenPreviewModal),
        );
    }

    let header: Element<'a, Message> = match &state.inspect_preview_state {
        PreviewLoadState::Loading => {
            let placeholder = container(text("Đang tải ảnh...").size(11).color(TEXT_MUTED))
                .width(Length::Fixed(168.0))
                .height(Length::Fixed(96.0))
                .align_x(Alignment::Center)
                .align_y(Alignment::Center)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.04, 0.05, 0.08))),
                    border: Border {
                        color: BORDER_SUBTLE,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                });
            row![placeholder, meta_col]
                .spacing(12)
                .align_y(Alignment::Start)
                .into()
        }
        PreviewLoadState::Ready(preview) => {
            let img_widget = image(preview.thumb.clone())
                .content_fit(ContentFit::Contain)
                .width(Length::Fill)
                .height(Length::Fill);
            let frame_content: Element<'a, Message> = if let Some(badge_text) = thumb_badge_text {
                let overlay_badge = container(
                    container(text(badge_text).size(10).color(Color::WHITE))
                        .padding([2, 6])
                        .style(|_theme: &Theme| container::Style {
                            background: Some(Background::Color(Color::from_rgba(
                                0.03, 0.04, 0.06, 0.82,
                            ))),
                            border: Border {
                                radius: 999.0.into(),
                                ..Default::default()
                            },
                            ..Default::default()
                        }),
                )
                .width(Length::Fill)
                .height(Length::Fill)
                .padding(5)
                .align_x(Alignment::End)
                .align_y(Alignment::End);
                stack![img_widget, overlay_badge].into()
            } else {
                img_widget.into()
            };
            let thumb_frame = container(frame_content)
                .width(Length::Fixed(168.0))
                .height(Length::Fixed(96.0))
                .padding(2)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(Color::from_rgb(0.04, 0.05, 0.08))),
                    border: Border {
                        color: BORDER_SUBTLE,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                });
            let clickable_thumb = mouse_area(thumb_frame)
                .on_press(Message::OpenPreviewModal)
                .interaction(mouse::Interaction::Pointer);
            row![clickable_thumb, meta_col]
                .spacing(12)
                .align_y(Alignment::Start)
                .into()
        }
        PreviewLoadState::None | PreviewLoadState::Failed => meta_col.into(),
    };

    let mut panel_col = column![header].spacing(10);

    let video_choices: Vec<QualityChoice> = result
        .video_options
        .iter()
        .map(|o| QualityChoice {
            id: o.id.clone(),
            label: o.label.clone(),
        })
        .collect();
    let audio_choices: Vec<QualityChoice> = result
        .audio_options
        .iter()
        .map(|o| QualityChoice {
            id: o.id.clone(),
            label: o.label.clone(),
        })
        .collect();

    let has_any_stream = !video_choices.is_empty() || !audio_choices.is_empty();
    if has_any_stream {
        let video_picker: Element<'a, Message> = if !video_choices.is_empty() {
            pick_list(
                video_choices.clone(),
                state.selected_video.clone(),
                Message::VideoQualitySelected,
            )
            .placeholder("Chọn chất lượng hình ảnh")
            .padding([7, 10])
            .width(Length::Fill)
            .into()
        } else {
            container(text("Không có tùy chọn hình ảnh").size(12).color(TEXT_MUTED))
                .padding([8, 10])
                .width(Length::Fill)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(BG_JOB)),
                    border: Border {
                        color: BORDER_SUBTLE,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                })
                .into()
        };

        let mut video_only_btn = button(text("Tải chỉ video").size(12))
            .padding([7, 10])
            .width(Length::Fill)
            .style(button::secondary);
        if state.selected_video.is_some() && !video_choices.is_empty() {
            video_only_btn = video_only_btn
                .on_press(Message::SubmitSelectedDownload(DownloadMode::VideoOnly));
        }

        let video_col = column![
            text("Chất lượng hình ảnh").size(12).color(TEXT_MUTED),
            video_picker,
            video_only_btn,
        ]
        .spacing(6)
        .width(Length::FillPortion(2));

        let audio_picker: Element<'a, Message> = if !audio_choices.is_empty() {
            pick_list(
                audio_choices.clone(),
                state.selected_audio.clone(),
                Message::AudioQualitySelected,
            )
            .placeholder("Chọn chất lượng âm thanh")
            .padding([7, 10])
            .width(Length::Fill)
            .into()
        } else {
            container(text("Không có âm thanh riêng").size(12).color(TEXT_MUTED))
                .padding([8, 10])
                .width(Length::Fill)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(BG_JOB)),
                    border: Border {
                        color: BORDER_SUBTLE,
                        width: 1.0,
                        radius: 6.0.into(),
                    },
                    ..Default::default()
                })
                .into()
        };

        let mut audio_only_btn = button(text("Tải chỉ âm thanh").size(12))
            .padding([7, 10])
            .width(Length::Fill)
            .style(button::secondary);
        if state.selected_audio.is_some() && !audio_choices.is_empty() {
            audio_only_btn = audio_only_btn
                .on_press(Message::SubmitSelectedDownload(DownloadMode::AudioOnly));
        }

        let audio_col = column![
            text("Chất lượng âm thanh").size(12).color(TEXT_MUTED),
            audio_picker,
            audio_only_btn,
        ]
        .spacing(6)
        .width(Length::FillPortion(2));

        let merge_sublabel = if !video_choices.is_empty() && !audio_choices.is_empty() {
            "Hình + tiếng"
        } else if !video_choices.is_empty() {
            "Bản đã chọn"
        } else {
            "Cần chọn hình"
        };

        let mut merged_btn = button(
            column![
                text("Tải xuống").size(14),
                text(merge_sublabel).size(11),
            ]
            .spacing(2)
            .align_x(Alignment::Center),
        )
        .padding([14, 16])
        .width(Length::Fill)
        .style(button::primary);
        if state.selected_video.is_some() && !video_choices.is_empty() {
            merged_btn =
                merged_btn.on_press(Message::SubmitSelectedDownload(DownloadMode::Merged));
        }

        let merge_col = column![
            text("").size(12),
            merged_btn,
        ]
        .spacing(6)
        .width(Length::FillPortion(1));

        panel_col = panel_col.push(
            row![video_col, audio_col, merge_col]
                .spacing(10)
                .align_y(Alignment::Start),
        );
    }

    if result.media_kind == MediaKind::Album
        || (!has_any_stream && result.media_kind == MediaKind::Image)
    {
        let album_label = if result.item_count > 1 {
            format!("Phát hiện album gồm {} tệp hình ảnh/media.", result.item_count)
        } else {
            "Phát hiện nội dung hình ảnh.".to_owned()
        };
        panel_col = panel_col.push(
            row![
                text(album_label).size(13).width(Length::Fill),
                button(text("Tải tất cả").size(13))
                    .padding([8, 14])
                    .style(button::primary)
                    .on_press(Message::SubmitSelectedDownload(DownloadMode::Auto)),
            ]
            .spacing(8)
            .align_y(Alignment::Center),
        );
    }

    container(panel_col)
        .padding(12)
        .width(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Background::Color(BG_JOB)),
            border: Border {
                color: BORDER_SUBTLE,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn view_preview_modal<'a>(
    result: &'a InspectResult,
    preview: &'a LoadedPreview,
) -> Element<'a, Message> {
    let title = result
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&result.source_url);
    let is_multi_album = result.media_kind == MediaKind::Album && result.item_count > 1;
    let subtitle = if is_multi_album {
        format!(
            "Ảnh đại diện · {} tệp · {}×{}",
            result.item_count, preview.width, preview.height
        )
    } else {
        format!("{}×{}", preview.width, preview.height)
    };

    let top_bar = row![
        column![
            text(title).size(14),
            text(subtitle).size(11).color(TEXT_MUTED),
        ]
        .spacing(2)
        .width(Length::Fill),
        button(text("Đóng").size(13))
            .padding([6, 12])
            .style(button::secondary)
            .on_press(Message::ClosePreviewModal),
    ]
    .spacing(12)
    .align_y(Alignment::Center);

    let img_stage = container(
        image(preview.large.clone())
            .content_fit(ContentFit::Contain)
            .width(Length::Fill)
            .height(Length::Fill),
    )
    .width(Length::Fill)
    .height(Length::Fixed(480.0))
    .padding(4)
    .align_x(Alignment::Center)
    .align_y(Alignment::Center)
    .style(|_theme: &Theme| container::Style {
        background: Some(Background::Color(Color::from_rgb(0.03, 0.04, 0.06))),
        border: Border {
            color: BORDER_SUBTLE,
            width: 1.0,
            radius: 6.0.into(),
        },
        ..Default::default()
    });

    let modal_card = opaque(
        container(column![top_bar, img_stage].spacing(10))
            .padding(14)
            .max_width(860.0)
            .width(Length::Fill)
            .style(|_theme: &Theme| container::Style {
                background: Some(Background::Color(BG_CARD)),
                border: Border {
                    color: BORDER_SUBTLE,
                    width: 1.0,
                    radius: 10.0.into(),
                },
                ..Default::default()
            }),
    );

    let centered_modal = container(modal_card)
        .width(Length::Fill)
        .height(Length::Fill)
        .padding(24)
        .align_x(Alignment::Center)
        .align_y(Alignment::Center);

    let backdrop = opaque(
        mouse_area(
            container(iced::widget::space())
                .width(Length::Fill)
                .height(Length::Fill)
                .style(|_theme: &Theme| container::Style {
                    background: Some(Background::Color(Color::from_rgba(
                        0.02, 0.03, 0.05, 0.80,
                    ))),
                    ..Default::default()
                }),
        )
        .on_press(Message::ClosePreviewModal),
    );

    stack![backdrop, centered_modal].into()
}

fn view_jobs_section(state: &DesktopApp) -> Element<'_, Message> {
    let mut all_jobs: Vec<&Job> = state.jobs.values().collect();
    all_jobs.sort_by_key(|a| std::cmp::Reverse(a.created_at_ms));

    let count_all = all_jobs.len();
    let count_active = all_jobs.iter().filter(|j| is_active_status(j.status)).count();
    let count_done = all_jobs
        .iter()
        .filter(|j| j.status == JobStatus::Completed)
        .count();
    let count_failed = all_jobs
        .iter()
        .filter(|j| matches!(j.status, JobStatus::Failed | JobStatus::Canceled))
        .count();

    let tabs = row![
        filter_tab(FilterTab::All, format!("Tất cả ({count_all})"), state.active_filter),
        filter_tab(
            FilterTab::Active,
            format!("Đang chạy ({count_active})"),
            state.active_filter
        ),
        filter_tab(
            FilterTab::Completed,
            format!("Hoàn thành ({count_done})"),
            state.active_filter
        ),
        filter_tab(
            FilterTab::Failed,
            format!("Lỗi / Đã hủy ({count_failed})"),
            state.active_filter
        ),
        iced::widget::space::horizontal(),
        button(text("Làm mới").size(12))
            .style(button::secondary)
            .on_press(Message::RefreshJobs),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let visible: Vec<&Job> = all_jobs
        .into_iter()
        .filter(|job| match state.active_filter {
            FilterTab::All => true,
            FilterTab::Active => is_active_status(job.status),
            FilterTab::Completed => job.status == JobStatus::Completed,
            FilterTab::Failed => matches!(job.status, JobStatus::Failed | JobStatus::Canceled),
        })
        .collect();

    let list_body: Element<'_, Message> = if visible.is_empty() {
        container(
            text("Chưa có tác vụ nào trong mục này. Dán URL ở trên để tải trực tiếp về máy.")
                .size(13)
                .color(TEXT_MUTED),
        )
        .padding(24)
        .width(Length::Fill)
        .align_x(Alignment::Center)
        .into()
    } else {
        let mut items = column![].spacing(8);
        for job in visible {
            items = items.push(view_job_card(state, job));
        }
        scrollable(items)
            .width(Length::Fill)
            .height(Length::Fill)
            .into()
    };

    card(
        column![tabs, list_body]
            .spacing(10)
            .height(Length::Fill)
            .into(),
    )
}

fn view_job_card<'a>(state: &'a DesktopApp, job: &'a Job) -> Element<'a, Message> {
    let title = job
        .title
        .as_deref()
        .filter(|s| !s.trim().is_empty())
        .unwrap_or(&job.source_url);

    let (status_bg, status_fg) = match job.status {
        JobStatus::Completed => (BG_BADGE_OK, TEXT_OK),
        JobStatus::Failed => (BG_BADGE_ERR, TEXT_ERR),
        JobStatus::Downloading => (BG_BADGE_INFO, TEXT_INFO),
        JobStatus::Remuxing => (BG_BADGE_PURPLE, TEXT_PURPLE),
        JobStatus::Extracting | JobStatus::Queued => (BG_BADGE_WARN, TEXT_WARN),
        JobStatus::Canceled => (BG_BADGE_ERR, TEXT_MUTED),
    };

    let top_row = row![
        text(title).size(14).width(Length::Fill),
        badge(job.platform.as_str(), BG_BADGE_INFO, TEXT_INFO),
        badge(status_label(job.status), status_bg, status_fg),
    ]
    .spacing(6)
    .align_y(Alignment::Center);

    let pct = if job.status == JobStatus::Completed {
        100.0
    } else {
        job.progress_percent.clamp(0.0, 100.0)
    };
    let bar = progress_bar(0.0..=100.0, pct).girth(8);

    let stats_text = match job.total_bytes {
        Some(total) if total > 0 => format!(
            "{} / {} ({pct:.1}%) · Tốc độ: {}",
            format_bytes(job.downloaded_bytes),
            format_bytes(total),
            format_speed(job.speed_bps)
        ),
        _ if job.status == JobStatus::Completed => {
            format!("{} (100%)", format_bytes(job.downloaded_bytes))
        }
        _ => format!(
            "{} · Tốc độ: {}",
            format_bytes(job.downloaded_bytes),
            format_speed(job.speed_bps)
        ),
    };

    let mut body = column![top_row, bar, text(stats_text).size(12).color(TEXT_MUTED)].spacing(6);

    if job.status == JobStatus::Failed {
        body = body.push(text(format_job_error(job)).size(12).color(TEXT_ERR));
    }

    if !job.output_files.is_empty() {
        let mut files_col = column![].spacing(4);
        for file in &job.output_files {
            let full_path = state
                .storage
                .resolve_key(&file.storage_key)
                .unwrap_or_else(|_| state.settings.download_dir.join(&file.storage_key));
            let file_row = row![
                text(format!(
                    "{} ({})",
                    file.filename,
                    format_bytes(file.size_bytes)
                ))
                .size(12)
                .width(Length::Fill),
                button(text("Mở file").size(12))
                    .padding([4, 8])
                    .style(button::primary)
                    .on_press(Message::OpenFile(full_path.clone())),
                button(text("Mở thư mục").size(12))
                    .padding([4, 8])
                    .style(button::secondary)
                    .on_press(Message::OpenFolder(full_path)),
            ]
            .spacing(6)
            .align_y(Alignment::Center);
            files_col = files_col.push(file_row);
        }
        body = body.push(files_col);
    }

    let mut actions = row![].spacing(6).align_y(Alignment::Center);
    if is_active_status(job.status) {
        actions = actions.push(
            button(text("Hủy").size(12))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::CancelJob(job.id)),
        );
    }
    if matches!(job.status, JobStatus::Failed | JobStatus::Canceled) && job.lane == JobLane::Server
    {
        actions = actions.push(
            button(text("Thử lại").size(12))
                .padding([4, 10])
                .style(button::secondary)
                .on_press(Message::RetryJob(job.id)),
        );
    }
    actions = actions.push(
        button(text("Xóa khỏi DS").size(12))
            .padding([4, 10])
            .style(button::secondary)
            .on_press(Message::RemoveJobRecord(job.id)),
    );
    if !job.output_files.is_empty() {
        actions = actions.push(
            button(text("Xóa kèm file").size(12))
                .padding([4, 10])
                .style(button::danger)
                .on_press(Message::DeleteJobAndFiles(job.id)),
        );
    }

    body = body.push(actions);

    container(body)
        .padding(10)
        .width(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Background::Color(BG_JOB)),
            border: Border {
                color: BORDER_SUBTLE,
                width: 1.0,
                radius: 8.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn card(content: Element<'_, Message>) -> Element<'_, Message> {
    container(content)
        .padding(14)
        .width(Length::Fill)
        .style(|_theme: &Theme| container::Style {
            background: Some(Background::Color(BG_CARD)),
            border: Border {
                color: BORDER_SUBTLE,
                width: 1.0,
                radius: 10.0.into(),
            },
            ..Default::default()
        })
        .into()
}

fn labeled_input<'a>(
    label: &'a str,
    placeholder: &'a str,
    value: &'a str,
    on_input: impl Fn(String) -> Message + 'a,
) -> Element<'a, Message> {
    column![
        text(label).size(12).color(TEXT_MUTED),
        text_input(placeholder, value)
            .on_input(on_input)
            .padding(7)
            .width(Length::Fill),
    ]
    .spacing(4)
    .width(Length::Fill)
    .into()
}

fn filter_tab<'a>(
    tab: FilterTab,
    label: String,
    active: FilterTab,
) -> Element<'a, Message> {
    let style = if tab == active {
        button::primary
    } else {
        button::secondary
    };
    button(text(label).size(12))
        .padding([6, 12])
        .style(style)
        .on_press(Message::FilterSelected(tab))
        .into()
}

fn badge<'a>(label: impl text::IntoFragment<'a>, bg: Color, fg: Color) -> Element<'a, Message> {
    container(text(label).size(11).color(fg))
        .padding([3, 8])
        .style(move |_theme: &Theme| container::Style {
            background: Some(Background::Color(bg)),
            border: Border {
                color: fg.scale_alpha(0.45),
                width: 1.0,
                radius: 999.0.into(),
            },
            ..Default::default()
        })
        .into()
}
