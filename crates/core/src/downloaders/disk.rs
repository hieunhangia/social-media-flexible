use std::path::Path;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use crc32fast::Hasher;
use tokio::sync::mpsc;
use tokio::task::JoinHandle;

use crate::core::error::AppError;

pub const WRITE_COALESCE_SIZE: usize = 512 * 1024;
pub const BUFFER_POOL_CAPACITY: usize = 32;
const WRITER_CHANNEL_CAPACITY: usize = 32;

pub fn preallocate_file(file: &std::fs::File, total_bytes: u64) -> std::io::Result<()> {
    if total_bytes == 0 {
        return Ok(());
    }

    #[cfg(target_os = "linux")]
    {
        use std::os::unix::io::AsRawFd;
        let Ok(len) = i64::try_from(total_bytes) else {
            return file.set_len(total_bytes);
        };
        // SAFETY: `file` owns a valid open fd for the duration of this call; mode 0
        // reserves contiguous blocks and extends file size like ftruncate.
        let rc = unsafe { libc::fallocate(file.as_raw_fd(), 0, 0, len) };
        if rc == 0 {
            return Ok(());
        }
        let err = std::io::Error::last_os_error();
        if matches!(
            err.raw_os_error(),
            Some(libc::EOPNOTSUPP | libc::ENOSYS | libc::EINVAL | libc::EPERM)
        ) {
            return file.set_len(total_bytes);
        }
        Err(err)
    }

    #[cfg(not(target_os = "linux"))]
    {
        file.set_len(total_bytes)
    }
}

#[cfg(unix)]
fn write_all_at_platform(file: &std::fs::File, data: &[u8], offset: u64) -> std::io::Result<()> {
    use std::os::unix::fs::FileExt;
    file.write_all_at(data, offset)
}

#[cfg(windows)]
fn write_all_at_platform(
    file: &std::fs::File,
    mut data: &[u8],
    mut offset: u64,
) -> std::io::Result<()> {
    use std::os::windows::fs::FileExt;
    while !data.is_empty() {
        let written = file.seek_write(data, offset)?;
        if written == 0 {
            return Err(std::io::Error::new(
                std::io::ErrorKind::WriteZero,
                "failed to write whole buffer",
            ));
        }
        data = &data[written..];
        offset = offset.saturating_add(written as u64);
    }
    Ok(())
}

#[cfg(not(any(unix, windows)))]
fn write_all_at_platform(file: &std::fs::File, data: &[u8], offset: u64) -> std::io::Result<()> {
    use std::io::{Seek, SeekFrom, Write};
    let mut f = file;
    f.seek(SeekFrom::Start(offset))?;
    f.write_all(data)
}

#[derive(Clone)]
pub struct BufferPool {
    tx: mpsc::Sender<Vec<u8>>,
    rx: Arc<tokio::sync::Mutex<mpsc::Receiver<Vec<u8>>>>,
    allocated: Arc<AtomicUsize>,
    capacity: usize,
    default_buf_size: usize,
}

impl Default for BufferPool {
    fn default() -> Self {
        Self::new(BUFFER_POOL_CAPACITY, WRITE_COALESCE_SIZE)
    }
}

impl BufferPool {
    pub fn new(capacity: usize, default_buf_size: usize) -> Self {
        let cap = capacity.max(1);
        let (tx, rx) = mpsc::channel(cap);
        Self {
            tx,
            rx: Arc::new(tokio::sync::Mutex::new(rx)),
            allocated: Arc::new(AtomicUsize::new(0)),
            capacity: cap,
            default_buf_size: default_buf_size.max(1),
        }
    }

    pub async fn acquire(&self, hint_cap: usize) -> Vec<u8> {
        // Fast path: pop a recycled buffer without waiting.
        if let Ok(mut rx) = self.rx.try_lock()
            && let Ok(mut buf) = rx.try_recv()
        {
            buf.clear();
            return buf;
        }

        // Lazy allocation up to `capacity` so small files don't reserve 16 MiB upfront.
        let mut cur = self.allocated.load(Ordering::Relaxed);
        while cur < self.capacity {
            match self.allocated.compare_exchange_weak(
                cur,
                cur + 1,
                Ordering::AcqRel,
                Ordering::Relaxed,
            ) {
                Ok(_) => {
                    let alloc = hint_cap.clamp(1024, self.default_buf_size);
                    return Vec::with_capacity(alloc);
                }
                Err(actual) => cur = actual,
            }
        }

        // Backpressure: wait for the writer thread to return a recycled buffer.
        let mut rx = self.rx.lock().await;
        match rx.recv().await {
            Some(mut buf) => {
                buf.clear();
                buf
            }
            None => Vec::with_capacity(hint_cap.clamp(1024, self.default_buf_size)),
        }
    }

    pub fn release(&self, mut buf: Vec<u8>) {
        if buf.capacity() == 0 {
            return;
        }
        buf.clear();
        if self.tx.try_send(buf).is_err() {
            // Channel full or closed; decrement allocated counter as buffer drops.
            let _ = self.allocated.fetch_sub(1, Ordering::Relaxed);
        }
    }
}

#[derive(Debug, Clone, Copy)]
struct CrcChunk {
    offset: u64,
    len: u64,
    crc: u32,
}

#[derive(Default)]
pub struct ParallelCrc32 {
    chunks: Mutex<Vec<CrcChunk>>,
}

impl ParallelCrc32 {
    pub fn new() -> Self {
        Self::default()
    }

    pub fn record(&self, offset: u64, len: u64, crc: u32) {
        if len == 0 {
            return;
        }
        let mut guard = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
        guard.push(CrcChunk { offset, len, crc });
    }

    /// Combines all recorded chunks in offset order using `crc32fast::Hasher::combine`.
    /// Returns `None` if there is any gap or overlap so callers fall back safely.
    pub fn finalize(&self, expected_total: u64) -> Option<u32> {
        if expected_total == 0 {
            return Some(0);
        }

        let mut chunks = {
            let mut guard = self.chunks.lock().unwrap_or_else(|e| e.into_inner());
            std::mem::take(&mut *guard)
        };
        if chunks.is_empty() {
            return None;
        }

        chunks.sort_by_key(|c| (c.offset, c.len));

        let mut acc_offset = 0u64;
        let mut acc_hasher = Hasher::new();
        for chunk in chunks {
            if chunk.offset != acc_offset {
                // Gap or overlap detected (e.g., from a retried/hedged write).
                return None;
            }
            let part = Hasher::new_with_initial_len(chunk.crc, chunk.len);
            acc_hasher.combine(&part);
            acc_offset = acc_offset.checked_add(chunk.len)?;
        }

        if acc_offset != expected_total {
            return None;
        }

        Some(acc_hasher.finalize())
    }
}

struct WriteOp {
    offset: u64,
    buf: Vec<u8>,
}

#[derive(Clone)]
pub struct DiskWriteHandle {
    tx: mpsc::Sender<WriteOp>,
    pool: BufferPool,
    crc: Option<Arc<ParallelCrc32>>,
}

impl DiskWriteHandle {
    pub fn pool(&self) -> &BufferPool {
        &self.pool
    }

    pub fn computes_crc32(&self) -> bool {
        self.crc.is_some()
    }

    pub fn record_crc(&self, offset: u64, len: u64, crc: u32) {
        if let Some(ref tracker) = self.crc {
            tracker.record(offset, len, crc);
        }
    }

    pub async fn write_at(&self, offset: u64, buf: Vec<u8>) -> Result<(), AppError> {
        if buf.is_empty() {
            self.pool.release(buf);
            return Ok(());
        }
        let len = buf.len() as u64;
        if let Some(ref tracker) = self.crc {
            let mut hasher = Hasher::new();
            hasher.update(&buf);
            tracker.record(offset, len, hasher.finalize());
        }
        self.tx
            .send(WriteOp { offset, buf })
            .await
            .map_err(|_| AppError::Download("disk writer stopped unexpectedly".into()))
    }
}

pub struct CoalescedDiskWriter {
    tx: Option<mpsc::Sender<WriteOp>>,
    pool: BufferPool,
    crc: Option<Arc<ParallelCrc32>>,
    writer_task: JoinHandle<Result<(), AppError>>,
}

impl CoalescedDiskWriter {
    pub async fn create(
        path: &Path,
        prealloc_len: Option<u64>,
        compute_crc32: bool,
    ) -> Result<Self, AppError> {
        let path_owned = path.to_path_buf();
        let file = tokio::task::spawn_blocking(move || -> Result<std::fs::File, AppError> {
            let file = std::fs::File::create(&path_owned).map_err(|err| {
                AppError::Download(format!("failed to create part file: {err}"))
            })?;
            if let Some(total) = prealloc_len
                && total > 0
            {
                preallocate_file(&file, total).map_err(|err| {
                    AppError::Download(format!("failed to pre-allocate part file: {err}"))
                })?;
            }
            Ok(file)
        })
        .await
        .map_err(|err| AppError::Download(format!("file creation task failed: {err}")))??;

        Ok(Self::from_file(file, compute_crc32))
    }

    pub async fn open_existing(path: &Path, compute_crc32: bool) -> Result<Self, AppError> {
        let path_owned = path.to_path_buf();
        let file = tokio::task::spawn_blocking(move || -> Result<std::fs::File, AppError> {
            std::fs::OpenOptions::new()
                .read(true)
                .write(true)
                .open(&path_owned)
                .map_err(|err| {
                    AppError::Download(format!("failed to open existing part file: {err}"))
                })
        })
        .await
        .map_err(|err| AppError::Download(format!("file open task failed: {err}")))??;

        Ok(Self::from_file(file, compute_crc32))
    }

    fn from_file(file: std::fs::File, compute_crc32: bool) -> Self {
        let (tx, mut rx) = mpsc::channel::<WriteOp>(WRITER_CHANNEL_CAPACITY);
        let pool = BufferPool::default();
        let writer_pool = pool.clone();
        let crc = compute_crc32.then(|| Arc::new(ParallelCrc32::new()));

        let writer_task = tokio::task::spawn_blocking(move || -> Result<(), AppError> {
            use std::io::Write;
            let mut file = file;
            while let Some(op) = rx.blocking_recv() {
                let res = write_all_at_platform(&file, &op.buf, op.offset);
                writer_pool.release(op.buf);
                res.map_err(|err| AppError::Download(format!("failed to write part file: {err}")))?;
            }
            file.flush()
                .map_err(|err| AppError::Download(format!("failed to flush part file: {err}")))?;
            drop(file);
            Ok(())
        });

        Self {
            tx: Some(tx),
            pool,
            crc,
            writer_task,
        }
    }

    pub fn handle(&self) -> DiskWriteHandle {
        DiskWriteHandle {
            tx: self.tx.as_ref().expect("writer active").clone(),
            pool: self.pool.clone(),
            crc: self.crc.as_ref().map(Arc::clone),
        }
    }

    /// Flushes and closes the underlying file handle BEFORE returning so callers
    /// can safely `rename()` on both Linux and Windows.
    pub async fn finish(mut self, expected_bytes: u64) -> Result<Option<u32>, AppError> {
        drop(self.tx.take());
        self.writer_task
            .await
            .map_err(|err| AppError::Download(format!("disk writer task panicked: {err}")))??;
        Ok(self.crc.as_ref().and_then(|c| c.finalize(expected_bytes)))
    }

    /// Drops the channel and waits for the writer thread to close the file handle
    /// before cleaning up `.part` files.
    pub async fn abort(mut self) {
        drop(self.tx.take());
        let _ = self.writer_task.await;
    }
}
