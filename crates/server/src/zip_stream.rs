use std::pin::Pin;
use std::sync::Arc;
use std::task::{Context, Poll};

use axum::body::Body;
use bytes::Bytes;
use futures_core::Stream;
use smf_core::core::zip_store::CENTRAL_DIR_HEADER_SIG;
use smf_core::core::zip_store::COMPRESSION_STORE;
use smf_core::core::zip_store::END_OF_CENTRAL_DIR_SIG;
use smf_core::core::zip_store::LOCAL_FILE_HEADER_SIG;
use smf_core::core::zip_store::UTF8_FLAG;
use smf_core::core::zip_store::ZIP_VERSION_20;
use smf_core::core::zip_store::ZipEntrySpec;
use smf_core::storage::FileStorage;
use tokio::sync::mpsc;

const ZIP_CHANNEL_CAPACITY: usize = 8;

struct ChannelStream {
    rx: mpsc::Receiver<Result<Bytes, std::io::Error>>,
}

impl Stream for ChannelStream {
    type Item = Result<Bytes, std::io::Error>;

    fn poll_next(mut self: Pin<&mut Self>, cx: &mut Context<'_>) -> Poll<Option<Self::Item>> {
        self.rx.poll_recv(cx)
    }
}

async fn send_err(tx: &mpsc::Sender<Result<Bytes, std::io::Error>>, msg: impl Into<String>) {
    let _ = tx.send(Err(std::io::Error::other(msg.into()))).await;
}

/// Streams an uncompressed ZIP archive directly from storage `Bytes` chunks without
/// `tokio::io::duplex` or intermediate 256 KiB copy buffers.
pub fn stream_zip_archive_from_storage(
    storage: Arc<dyn FileStorage>,
    entries: Vec<ZipEntrySpec>,
) -> Body {
    let (tx, rx) = mpsc::channel::<Result<Bytes, std::io::Error>>(ZIP_CHANNEL_CAPACITY);

    tokio::spawn(async move {
        let mut central_records: Vec<(ZipEntrySpec, u32)> = Vec::with_capacity(entries.len());
        let mut offset: u64 = 0;

        for entry in entries {
            let Ok(local_offset) = u32::try_from(offset) else {
                send_err(&tx, "ZIP archive exceeds 4 GiB offset limit").await;
                return;
            };
            let name_bytes = entry.archive_name.as_bytes();
            let Ok(name_len) = u16::try_from(name_bytes.len()) else {
                send_err(&tx, "ZIP entry name exceeds 65535 bytes").await;
                return;
            };

            let mut opened = match storage.open_file(&entry.storage_key, None).await {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!(
                        "Failed to open stored file '{}' while streaming ZIP: {err}",
                        entry.storage_key
                    );
                    send_err(&tx, format!("failed to open '{}': {err}", entry.storage_key)).await;
                    return;
                }
            };

            let mut header = Vec::with_capacity(30 + name_bytes.len());
            header.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
            header.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
            header.extend_from_slice(&UTF8_FLAG.to_le_bytes());
            header.extend_from_slice(&COMPRESSION_STORE.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(&entry.crc32.to_le_bytes());
            header.extend_from_slice(&entry.size.to_le_bytes());
            header.extend_from_slice(&entry.size.to_le_bytes());
            header.extend_from_slice(&name_len.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes());
            header.extend_from_slice(name_bytes);

            let header_len = header.len() as u64;
            if tx.send(Ok(Bytes::from(header))).await.is_err() {
                return;
            }
            offset = offset.saturating_add(header_len);

            let mut remaining = u64::from(entry.size);
            while remaining > 0 {
                let next_chunk =
                    std::future::poll_fn(|cx| opened.stream.as_mut().poll_next(cx)).await;
                let chunk = match next_chunk {
                    Some(Ok(c)) => c,
                    Some(Err(err)) => {
                        send_err(&tx, format!("error reading '{}': {err}", entry.storage_key))
                            .await;
                        return;
                    }
                    None => {
                        send_err(&tx, format!("unexpected EOF reading '{}'", entry.storage_key))
                            .await;
                        return;
                    }
                };
                if chunk.is_empty() {
                    continue;
                }
                let take = (chunk.len() as u64).min(remaining) as usize;
                let frame = if take == chunk.len() {
                    chunk
                } else {
                    chunk.slice(..take)
                };
                if tx.send(Ok(frame)).await.is_err() {
                    return;
                }
                remaining = remaining.saturating_sub(take as u64);
                offset = offset.saturating_add(take as u64);
            }

            central_records.push((entry, local_offset));
        }

        let Ok(central_dir_offset) = u32::try_from(offset) else {
            send_err(&tx, "ZIP central directory offset exceeds 4 GiB").await;
            return;
        };
        let mut central_dir_size: u64 = 0;

        for (entry, local_offset) in &central_records {
            let name_bytes = entry.archive_name.as_bytes();
            let Ok(name_len) = u16::try_from(name_bytes.len()) else {
                send_err(&tx, "ZIP central directory entry name exceeds 65535 bytes").await;
                return;
            };

            let mut cd = Vec::with_capacity(46 + name_bytes.len());
            cd.extend_from_slice(&CENTRAL_DIR_HEADER_SIG.to_le_bytes());
            cd.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
            cd.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
            cd.extend_from_slice(&UTF8_FLAG.to_le_bytes());
            cd.extend_from_slice(&COMPRESSION_STORE.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&entry.crc32.to_le_bytes());
            cd.extend_from_slice(&entry.size.to_le_bytes());
            cd.extend_from_slice(&entry.size.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes());
            cd.extend_from_slice(&0u32.to_le_bytes());
            cd.extend_from_slice(&local_offset.to_le_bytes());
            cd.extend_from_slice(name_bytes);

            let cd_len = cd.len() as u64;
            if tx.send(Ok(Bytes::from(cd))).await.is_err() {
                return;
            }
            central_dir_size = central_dir_size.saturating_add(cd_len);
        }

        let Ok(entry_count) = u16::try_from(central_records.len()) else {
            send_err(&tx, "ZIP entry count exceeds 65535").await;
            return;
        };
        let Ok(cd_size_u32) = u32::try_from(central_dir_size) else {
            send_err(&tx, "ZIP central directory size exceeds 4 GiB").await;
            return;
        };

        let mut eocd = [0u8; 22];
        eocd[0..4].copy_from_slice(&END_OF_CENTRAL_DIR_SIG.to_le_bytes());
        eocd[4..6].copy_from_slice(&0u16.to_le_bytes());
        eocd[6..8].copy_from_slice(&0u16.to_le_bytes());
        eocd[8..10].copy_from_slice(&entry_count.to_le_bytes());
        eocd[10..12].copy_from_slice(&entry_count.to_le_bytes());
        eocd[12..16].copy_from_slice(&cd_size_u32.to_le_bytes());
        eocd[16..20].copy_from_slice(&central_dir_offset.to_le_bytes());
        eocd[20..22].copy_from_slice(&0u16.to_le_bytes());

        let _ = tx.send(Ok(Bytes::copy_from_slice(&eocd))).await;
    });

    Body::from_stream(ChannelStream { rx })
}

#[cfg(test)]
mod tests {
    use super::*;
    use http_body_util::BodyExt;
    use smf_core::storage::LocalFileStorage;

    #[tokio::test]
    async fn zip_stream_emits_error_on_missing_storage_file() {
        let dir = std::env::temp_dir().join(format!("smf-zip-err-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&dir).expect("mkdir");
        let storage: Arc<dyn FileStorage> = Arc::new(LocalFileStorage::new(dir.clone()));

        let mut body = stream_zip_archive_from_storage(
            storage,
            vec![ZipEntrySpec {
                storage_key: "missing.bin".to_owned(),
                archive_name: "missing.bin".to_owned(),
                size: 16,
                crc32: 0,
            }],
        );

        let mut saw_err = false;
        while let Some(frame) = body.frame().await {
            if frame.is_err() {
                saw_err = true;
                break;
            }
        }
        let _ = std::fs::remove_dir_all(&dir);
        assert!(saw_err, "ZIP stream must yield Err on missing file, not clean EOF");
    }
}
