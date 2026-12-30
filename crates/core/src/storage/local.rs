use std::io::SeekFrom;
use std::path::Component;
use std::path::Path;
use std::path::PathBuf;
use std::time::UNIX_EPOCH;

use tokio::io::AsyncReadExt;
use tokio::io::AsyncSeekExt;
use tokio_util::io::ReaderStream;
use uuid::Uuid;

use crate::core::error::AppError;
use crate::core::zip_store::compute_file_size_and_crc32;
use crate::storage::file_store::BoxFuture;
use crate::storage::file_store::FileStorage;
use crate::storage::file_store::OpenedFile;
use crate::storage::file_store::StorageInfo;
use crate::storage::file_store::StoredFileSummary;
use crate::storage::file_store::parse_byte_range;

const STREAM_CHUNK_CAPACITY: usize = 256 * 1024;
const MAX_UNIQUE_ATTEMPTS: u32 = 9999;

#[cfg(unix)]
fn is_cross_device_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::CrossesDevices || err.raw_os_error() == Some(18)
}

#[cfg(windows)]
fn is_cross_device_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::CrossesDevices || err.raw_os_error() == Some(17)
}

#[cfg(not(any(unix, windows)))]
fn is_cross_device_error(err: &std::io::Error) -> bool {
    err.kind() == std::io::ErrorKind::CrossesDevices
}

#[derive(Clone)]
pub struct LocalFileStorage {
    root_dir: PathBuf,
}

impl LocalFileStorage {
    pub fn new(root_dir: PathBuf) -> Self {
        Self { root_dir }
    }

    pub fn root_dir(&self) -> &Path {
        &self.root_dir
    }

    pub fn resolve_key(&self, key: &str) -> Result<PathBuf, AppError> {
        self.safe_resolve(key)
    }

    fn safe_resolve(&self, key: &str) -> Result<PathBuf, AppError> {
        if key.is_empty()
            || key.contains('\0')
            || key.contains('\\')
            || key.starts_with('/')
        {
            return Err(AppError::BadRequest(format!("invalid storage key: '{key}'")));
        }

        let mut rel = PathBuf::new();
        for component in Path::new(key).components() {
            match component {
                Component::Normal(part) => rel.push(part),
                _ => {
                    return Err(AppError::BadRequest(format!("invalid storage key: '{key}'")));
                }
            }
        }

        if rel.as_os_str().is_empty() {
            return Err(AppError::BadRequest(format!("invalid storage key: '{key}'")));
        }

        Ok(self.root_dir.join(rel))
    }

    fn base_info(&self, healthy: bool, error: Option<String>) -> StorageInfo {
        StorageInfo {
            provider: "local".to_owned(),
            root_dir: self.root_dir.display().to_string(),
            healthy,
            error,
        }
    }
}

impl FileStorage for LocalFileStorage {
    fn init(&self) -> BoxFuture<'_, Result<(), AppError>> {
        Box::pin(async move {
            tokio::fs::create_dir_all(&self.root_dir)
                .await
                .map_err(|e| {
                    AppError::Storage(format!(
                        "failed to initialize storage directory '{}': {e}",
                        self.root_dir.display()
                    ))
                })
        })
    }

    fn health_check(&self) -> BoxFuture<'_, StorageInfo> {
        Box::pin(async move {
            match tokio::fs::metadata(&self.root_dir).await {
                Ok(meta) if meta.is_dir() => self.base_info(true, None),
                Ok(_) => self.base_info(
                    false,
                    Some(format!(
                        "storage path '{}' is not a directory",
                        self.root_dir.display()
                    )),
                ),
                Err(err) => self.base_info(false, Some(err.to_string())),
            }
        })
    }

    fn commit_file(&self, key: &str, source_path: &Path) -> BoxFuture<'_, Result<u64, AppError>> {
        let key = key.to_owned();
        let source_path = source_path.to_path_buf();

        Box::pin(async move {
            let dest = self.safe_resolve(&key)?;
            let parent = dest
                .parent()
                .ok_or_else(|| AppError::Storage("invalid destination path".to_owned()))?;
            tokio::fs::create_dir_all(parent).await.map_err(|e| {
                AppError::Storage(format!("failed to create storage directory: {e}"))
            })?;

            match tokio::fs::remove_file(&dest).await {
                Ok(()) => {}
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                Err(err) => {
                    return Err(AppError::Storage(format!(
                        "failed to replace existing file '{key}': {err}"
                    )));
                }
            }

            match tokio::fs::rename(&source_path, &dest).await {
                Ok(()) => {}
                Err(err) if is_cross_device_error(&err) => {
                    let tmp_dest = parent.join(format!(".tmp_{}", Uuid::new_v4().simple()));
                    if let Err(copy_err) = tokio::fs::copy(&source_path, &tmp_dest).await {
                        let _ = tokio::fs::remove_file(&tmp_dest).await;
                        return Err(AppError::Storage(format!(
                            "failed to copy file '{key}' across devices: {copy_err}"
                        )));
                    }
                    if let Err(ren_err) = tokio::fs::rename(&tmp_dest, &dest).await {
                        let _ = tokio::fs::remove_file(&tmp_dest).await;
                        return Err(AppError::Storage(format!(
                            "failed to finalize copied file '{key}': {ren_err}"
                        )));
                    }
                    let _ = tokio::fs::remove_file(&source_path).await;
                }
                Err(err) => {
                    return Err(AppError::Storage(format!(
                        "failed to move file '{key}' into storage: {err}"
                    )));
                }
            }

            let meta = tokio::fs::metadata(&dest).await.map_err(|e| {
                AppError::Storage(format!("failed to stat stored file '{key}': {e}"))
            })?;
            Ok(meta.len())
        })
    }

    fn commit_file_unique(
        &self,
        preferred_key: &str,
        source_path: &Path,
    ) -> BoxFuture<'_, Result<(String, u64), AppError>> {
        let preferred_key = preferred_key.to_owned();
        let source_path = source_path.to_path_buf();

        Box::pin(async move {
            let _ = self.safe_resolve(&preferred_key)?;
            let mut chosen_key = preferred_key.clone();

            for attempt in 1..=MAX_UNIQUE_ATTEMPTS {
                let candidate = if attempt == 1 {
                    preferred_key.clone()
                } else {
                    append_collision_suffix(&preferred_key, attempt)
                };
                let dest = self.safe_resolve(&candidate)?;
                if !dest.exists() {
                    chosen_key = candidate;
                    break;
                }
                if attempt == MAX_UNIQUE_ATTEMPTS {
                    return Err(AppError::Storage(format!(
                        "too many colliding filenames for '{preferred_key}'"
                    )));
                }
            }

            let size = self.commit_file(&chosen_key, &source_path).await?;
            Ok((chosen_key, size))
        })
    }

    fn open_file(
        &self,
        key: &str,
        range: Option<&str>,
    ) -> BoxFuture<'_, Result<OpenedFile, AppError>> {
        let key = key.to_owned();
        let range = range.map(str::to_owned);

        Box::pin(async move {
            let path = self.safe_resolve(&key)?;
            let mut file = tokio::fs::File::open(&path).await.map_err(|err| {
                if err.kind() == std::io::ErrorKind::NotFound {
                    AppError::NotFound("file not available".to_owned())
                } else {
                    AppError::Storage(format!("failed to open stored file '{key}': {err}"))
                }
            })?;

            let meta = file
                .metadata()
                .await
                .map_err(|e| AppError::Storage(format!("failed to stat stored file '{key}': {e}")))?;
            let total_len = meta.len();
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
                .unwrap_or(0);
            let etag = Some(format!("\"{total_len}-{modified_ms}\""));

            if let Some(range_header) = range {
                let (start, end_inclusive) = parse_byte_range(&range_header, total_len)?;
                file.seek(SeekFrom::Start(start)).await.map_err(|e| {
                    AppError::Storage(format!("failed to seek stored file '{key}': {e}"))
                })?;
                let len = end_inclusive - start + 1;
                let stream = ReaderStream::with_capacity(file.take(len), STREAM_CHUNK_CAPACITY);
                return Ok(OpenedFile {
                    stream: Box::pin(stream),
                    content_length: len,
                    content_range: Some(format!("bytes {start}-{end_inclusive}/{total_len}")),
                    is_partial: true,
                    etag,
                });
            }

            let stream = ReaderStream::with_capacity(file, STREAM_CHUNK_CAPACITY);
            Ok(OpenedFile {
                stream: Box::pin(stream),
                content_length: total_len,
                content_range: None,
                is_partial: false,
                etag,
            })
        })
    }

    fn delete_files(&self, keys: &[String]) -> BoxFuture<'_, Result<usize, AppError>> {
        let keys = keys.to_vec();
        Box::pin(async move {
            let mut removed = 0usize;
            for key in keys {
                let path = self.safe_resolve(&key)?;
                match tokio::fs::remove_file(&path).await {
                    Ok(()) => {
                        removed = removed.saturating_add(1);
                        prune_empty_parents(&self.root_dir, &path).await;
                    }
                    Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
                    Err(err) => {
                        return Err(AppError::Storage(format!(
                            "failed to delete stored file '{key}': {err}"
                        )));
                    }
                }
            }
            Ok(removed)
        })
    }

    fn list_files(&self) -> BoxFuture<'_, Result<Vec<StoredFileSummary>, AppError>> {
        let root = self.root_dir.clone();
        Box::pin(async move {
            tokio::task::spawn_blocking(move || walk_storage_dir(&root))
                .await
                .map_err(|e| AppError::Internal(format!("storage walk task failed: {e}")))?
        })
    }

    fn compute_crc32(&self, key: &str) -> BoxFuture<'_, Result<u32, AppError>> {
        let key = key.to_owned();
        Box::pin(async move {
            let path = self.safe_resolve(&key)?;
            let (_, crc) = compute_file_size_and_crc32(&path).await?;
            Ok(crc)
        })
    }
}

fn append_collision_suffix(key: &str, counter: u32) -> String {
    let (dir, name) = match key.rsplit_once('/') {
        Some((d, n)) => (Some(d), n),
        None => (None, key),
    };
    let (stem, ext) = match name.rsplit_once('.') {
        Some((s, e)) if !s.is_empty() && !e.is_empty() => (s, Some(e)),
        _ => (name, None),
    };
    let new_name = match ext {
        Some(e) => format!("{stem} ({counter}).{e}"),
        None => format!("{stem} ({counter})"),
    };
    match dir {
        Some(d) => format!("{d}/{new_name}"),
        None => new_name,
    }
}

async fn prune_empty_parents(root_dir: &Path, file_path: &Path) {
    let mut current = file_path.parent();
    while let Some(dir) = current {
        if dir == root_dir || !dir.starts_with(root_dir) {
            break;
        }
        if tokio::fs::remove_dir(dir).await.is_err() {
            break;
        }
        current = dir.parent();
    }
}

fn walk_storage_dir(root: &Path) -> Result<Vec<StoredFileSummary>, AppError> {
    if !root.exists() {
        return Ok(Vec::new());
    }

    let mut files = Vec::new();
    let mut stack = vec![root.to_path_buf()];

    while let Some(dir) = stack.pop() {
        let entries = match std::fs::read_dir(&dir) {
            Ok(entries) => entries,
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
            Err(err) => {
                return Err(AppError::Storage(format!(
                    "failed to read storage directory '{}': {err}",
                    dir.display()
                )));
            }
        };

        for entry in entries {
            let entry = entry.map_err(|e| {
                AppError::Storage(format!("failed to read storage directory entry: {e}"))
            })?;
            let name = entry.file_name();
            if name.to_string_lossy().starts_with('.') {
                continue;
            }
            let path = entry.path();
            let file_type = match entry.file_type() {
                Ok(ft) => ft,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(AppError::Storage(format!(
                        "failed to inspect storage entry '{}': {err}",
                        path.display()
                    )));
                }
            };

            if file_type.is_dir() {
                stack.push(path);
                continue;
            }
            if !file_type.is_file() {
                continue;
            }

            let meta = match entry.metadata() {
                Ok(meta) => meta,
                Err(err) if err.kind() == std::io::ErrorKind::NotFound => continue,
                Err(err) => {
                    return Err(AppError::Storage(format!(
                        "failed to stat storage file '{}': {err}",
                        path.display()
                    )));
                }
            };

            let rel = match path.strip_prefix(root) {
                Ok(rel) => rel,
                Err(_) => continue,
            };
            let key = rel
                .components()
                .map(|c| c.as_os_str().to_string_lossy().into_owned())
                .collect::<Vec<_>>()
                .join("/");
            let modified_ms = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_millis().min(i64::MAX as u128) as i64)
                .unwrap_or(0);

            files.push(StoredFileSummary {
                key,
                size_bytes: meta.len(),
                modified_ms,
            });
        }
    }

    files.sort_by(|a, b| a.key.cmp(&b.key));
    Ok(files)
}
