use std::ffi::OsString;
use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use crate::core::error::AppError;

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct DownloadCheckpoint {
    pub url_hash: String,
    pub total_bytes: u64,
    pub etag: Option<String>,
    pub last_modified: Option<String>,
    /// Sorted, merged inclusive byte intervals `[start, end]` durably written to `.part`.
    pub completed_ranges: Vec<(u64, u64)>,
}

impl DownloadCheckpoint {
    pub fn new(
        url: &str,
        total_bytes: u64,
        etag: Option<String>,
        last_modified: Option<String>,
    ) -> Self {
        Self {
            url_hash: hash_url_128(url),
            total_bytes,
            etag,
            last_modified,
            completed_ranges: Vec::new(),
        }
    }

    pub fn add_completed_range(&mut self, start: u64, end: u64) {
        if start > end || self.total_bytes == 0 {
            return;
        }
        let clamped_end = end.min(self.total_bytes - 1);
        if start > clamped_end {
            return;
        }

        self.completed_ranges.push((start, clamped_end));
        self.normalize_ranges();
    }

    fn normalize_ranges(&mut self) {
        if self.completed_ranges.len() <= 1 {
            return;
        }
        self.completed_ranges.sort_by_key(|&(s, e)| (s, e));
        let mut merged: Vec<(u64, u64)> = Vec::with_capacity(self.completed_ranges.len());
        for (s, e) in self.completed_ranges.drain(..) {
            if let Some(last) = merged.last_mut()
                && s <= last.1.saturating_add(1)
            {
                last.1 = last.1.max(e);
                continue;
            }
            merged.push((s, e));
        }
        self.completed_ranges = merged;
    }

    pub fn completed_bytes(&self) -> u64 {
        self.completed_ranges
            .iter()
            .fold(0u64, |acc, &(s, e)| acc.saturating_add(e - s + 1))
    }

    pub fn missing_ranges(&self) -> Vec<(u64, u64)> {
        if self.total_bytes == 0 {
            return Vec::new();
        }
        self.subtract_completed(0, self.total_bytes - 1)
    }

    /// Returns the sorted inclusive sub-ranges of `[start, end]` that are NOT yet completed.
    pub fn subtract_completed(&self, start: u64, end: u64) -> Vec<(u64, u64)> {
        if start > end {
            return Vec::new();
        }
        let mut remaining = Vec::new();
        let mut cursor = start;
        for &(cs, ce) in &self.completed_ranges {
            if ce < cursor {
                continue;
            }
            if cs > end {
                break;
            }
            if cs > cursor {
                remaining.push((cursor, cs - 1));
            }
            let next = ce.saturating_add(1);
            if next > end {
                return remaining;
            }
            cursor = next;
        }
        if cursor <= end {
            remaining.push((cursor, end));
        }
        remaining
    }

    pub fn matches_remote(
        &self,
        url: &str,
        total_bytes: u64,
        etag: Option<&str>,
        last_modified: Option<&str>,
    ) -> bool {
        if self.total_bytes != total_bytes {
            return false;
        }
        let strong_etag_match = match (self.etag.as_deref(), etag) {
            (Some(saved), Some(remote)) if saved != remote => return false,
            (Some(saved), Some(_)) if !saved.is_empty() && !saved.starts_with("W/") => true,
            (Some(_), None) => return false,
            _ => false,
        };
        // Signed CDN URLs often rotate query tokens across retries; a matching strong
        // ETag + exact total length safely validates identity even if url_hash changed.
        if !strong_etag_match && self.url_hash != hash_url_128(url) {
            return false;
        }
        match (self.last_modified.as_deref(), last_modified) {
            (Some(saved), Some(remote)) if saved != remote => return false,
            _ => {}
        }
        true
    }

    pub fn if_range_value(&self) -> Option<&str> {
        self.etag
            .as_deref()
            .filter(|s| !s.is_empty() && !s.starts_with("W/"))
            .or_else(|| self.last_modified.as_deref().filter(|s| !s.is_empty()))
    }
}

pub fn meta_path_for(part_path: &Path) -> PathBuf {
    let mut os: OsString = part_path.as_os_str().to_os_string();
    os.push(".meta");
    PathBuf::from(os)
}

pub async fn load_checkpoint(part_path: &Path) -> Option<DownloadCheckpoint> {
    let meta_path = meta_path_for(part_path);
    let data = tokio::fs::read(&meta_path).await.ok()?;
    let mut cp: DownloadCheckpoint = serde_json::from_slice(&data).ok()?;
    cp.normalize_ranges();
    Some(cp)
}

pub async fn save_checkpoint_atomic(
    part_path: &Path,
    cp: &DownloadCheckpoint,
) -> Result<(), AppError> {
    let meta_path = meta_path_for(part_path);
    let mut tmp_os: OsString = meta_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    let tmp_path = PathBuf::from(tmp_os);

    let json = serde_json::to_vec(cp)
        .map_err(|err| AppError::Download(format!("failed to serialize checkpoint: {err}")))?;

    tokio::fs::write(&tmp_path, json)
        .await
        .map_err(|err| AppError::Download(format!("failed to write checkpoint: {err}")))?;

    match tokio::fs::remove_file(&meta_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }

    tokio::fs::rename(&tmp_path, &meta_path).await.map_err(|err| {
        let _ = std::fs::remove_file(&tmp_path);
        AppError::Download(format!("failed to commit checkpoint: {err}"))
    })
}

pub async fn remove_checkpoint_if_exists(part_path: &Path) {
    let meta_path = meta_path_for(part_path);
    match tokio::fs::remove_file(&meta_path).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
    let mut tmp_os: OsString = meta_path.as_os_str().to_os_string();
    tmp_os.push(".tmp");
    match tokio::fs::remove_file(Path::new(&tmp_os)).await {
        Ok(()) => {}
        Err(err) if err.kind() == std::io::ErrorKind::NotFound => {}
        Err(_) => {}
    }
}

/// Lightweight deterministic 128-bit FNV-1a hex digest so checkpoints match URLs
/// without persisting signed query parameters in plaintext or adding crate deps.
pub fn hash_url_128(url: &str) -> String {
    let mut h1: u64 = 0xcbf2_9ce4_8422_2325;
    let mut h2: u64 = 0x8422_2325_cbf2_9ce4;
    for &b in url.as_bytes() {
        h1 ^= u64::from(b);
        h1 = h1.wrapping_mul(0x0100_0000_01b3);
        h2 = h2.wrapping_mul(0x0100_0000_01b3);
        h2 ^= u64::from(b);
    }
    format!("{h1:016x}{h2:016x}")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn subtract_completed_handles_all_overlap_shapes() {
        let mut cp = DownloadCheckpoint::new("https://example.com/a.mp4", 100, None, None);
        cp.add_completed_range(10, 29);
        cp.add_completed_range(50, 59);
        cp.add_completed_range(80, 99);

        // Full overlap
        assert!(cp.subtract_completed(10, 29).is_empty());
        assert!(cp.subtract_completed(15, 25).is_empty());
        // Partial left & right overlap
        assert_eq!(cp.subtract_completed(0, 15), vec![(0, 9)]);
        assert_eq!(cp.subtract_completed(20, 40), vec![(30, 40)]);
        // Multiple middle gaps
        assert_eq!(
            cp.subtract_completed(0, 99),
            vec![(0, 9), (30, 49), (60, 79)]
        );
        // Disjoint
        assert_eq!(cp.subtract_completed(35, 45), vec![(35, 45)]);
        assert!(cp.subtract_completed(50, 40).is_empty());
    }
}
