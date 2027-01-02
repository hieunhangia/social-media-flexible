use std::collections::HashMap;
use std::sync::Arc;
use std::sync::Mutex;
use std::time::Duration;
use std::time::Instant;

use smf_core::PreviewSourceKind;
use smf_core::preview::PreviewImage;
use tokio::sync::OwnedSemaphorePermit;
use tokio::sync::Semaphore;
use uuid::Uuid;

const MAX_PREVIEW_ENTRIES: usize = 256;
const MAX_CACHED_IMAGE_ENTRIES: usize = 64;
const MAX_CACHED_IMAGE_BYTES: usize = 2 * 1024 * 1024;
const MAX_CONCURRENT_VIDEO_PREVIEWS: usize = 4;
const PREVIEW_TTL: Duration = Duration::from_secs(600);

#[derive(Debug, Clone)]
pub struct PreviewTarget {
    pub kind: PreviewSourceKind,
    pub primary_url: String,
    pub fallback_urls: Vec<String>,
    pub headers: HashMap<String, String>,
    pub cached_image: Option<PreviewImage>,
}

struct StoredPreview {
    owner_id: Uuid,
    kind: PreviewSourceKind,
    primary_url: String,
    fallback_urls: Vec<String>,
    headers: HashMap<String, String>,
    expires_at: Instant,
    cached_image: Option<PreviewImage>,
    cached_at: Option<Instant>,
}

#[derive(Clone)]
pub struct ThumbnailPreviewStore {
    inner: Arc<Mutex<HashMap<String, StoredPreview>>>,
    video_extract_permits: Arc<Semaphore>,
}

impl Default for ThumbnailPreviewStore {
    fn default() -> Self {
        Self {
            inner: Arc::new(Mutex::new(HashMap::new())),
            video_extract_permits: Arc::new(Semaphore::new(MAX_CONCURRENT_VIDEO_PREVIEWS)),
        }
    }
}

impl ThumbnailPreviewStore {
    pub fn new() -> Self {
        Self::default()
    }

    pub async fn acquire_video_permit(&self) -> Option<OwnedSemaphorePermit> {
        Arc::clone(&self.video_extract_permits)
            .acquire_owned()
            .await
            .ok()
    }

    pub fn register(
        &self,
        owner_id: Uuid,
        kind: PreviewSourceKind,
        primary_url: String,
        fallback_urls: Vec<String>,
        headers: HashMap<String, String>,
    ) -> String {
        let now = Instant::now();
        let token = Uuid::new_v4().simple().to_string();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, entry| entry.expires_at > now);

        while guard.len() >= MAX_PREVIEW_ENTRIES {
            let Some(oldest_key) = guard
                .iter()
                .min_by_key(|(_, entry)| entry.expires_at)
                .map(|(k, _)| k.clone())
            else {
                break;
            };
            guard.remove(&oldest_key);
        }

        guard.insert(
            token.clone(),
            StoredPreview {
                owner_id,
                kind,
                primary_url,
                fallback_urls,
                headers,
                expires_at: now + PREVIEW_TTL,
                cached_image: None,
                cached_at: None,
            },
        );
        token
    }

    pub fn get_for_owner(&self, token: &str, owner_id: Uuid) -> Option<PreviewTarget> {
        let trimmed = token.trim();
        if !is_valid_preview_token(trimmed) {
            return None;
        }
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(entry) = guard.get(trimmed) {
            if entry.expires_at <= now {
                guard.remove(trimmed);
                return None;
            }
            if entry.owner_id != owner_id {
                return None;
            }
            return Some(PreviewTarget {
                kind: entry.kind,
                primary_url: entry.primary_url.clone(),
                fallback_urls: entry.fallback_urls.clone(),
                headers: entry.headers.clone(),
                cached_image: entry.cached_image.clone(),
            });
        }
        None
    }

    pub fn put_cached_image(&self, token: &str, owner_id: Uuid, image: PreviewImage) {
        if image.bytes.len() > MAX_CACHED_IMAGE_BYTES {
            return;
        }
        let now = Instant::now();
        let mut guard = self.inner.lock().unwrap_or_else(|e| e.into_inner());
        guard.retain(|_, entry| entry.expires_at > now);

        let cached_count = guard.values().filter(|e| e.cached_image.is_some()).count();
        if cached_count >= MAX_CACHED_IMAGE_ENTRIES
            && let Some(evict_key) = guard
                .iter()
                .filter(|(_, e)| e.cached_image.is_some())
                .min_by_key(|(_, e)| e.cached_at.unwrap_or(e.expires_at))
                .map(|(k, _)| k.clone())
            && let Some(evict_entry) = guard.get_mut(&evict_key)
        {
            evict_entry.cached_image = None;
            evict_entry.cached_at = None;
        }

        if let Some(entry) = guard.get_mut(token.trim())
            && entry.owner_id == owner_id
            && entry.expires_at > now
        {
            entry.cached_image = Some(image);
            entry.cached_at = Some(now);
        }
    }
}

pub fn is_valid_preview_token(token: &str) -> bool {
    !token.is_empty() && token.len() <= 64 && token.bytes().all(|b| b.is_ascii_hexdigit())
}
