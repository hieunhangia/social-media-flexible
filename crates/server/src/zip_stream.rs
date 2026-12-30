use std::sync::Arc;

use axum::body::Body;
use smf_core::core::zip_store::CENTRAL_DIR_HEADER_SIG;
use smf_core::core::zip_store::COMPRESSION_STORE;
use smf_core::core::zip_store::END_OF_CENTRAL_DIR_SIG;
use smf_core::core::zip_store::LOCAL_FILE_HEADER_SIG;
use smf_core::core::zip_store::UTF8_FLAG;
use smf_core::core::zip_store::ZIP_CHUNK_SIZE;
use smf_core::core::zip_store::ZIP_VERSION_20;
use smf_core::core::zip_store::ZipEntrySpec;
use smf_core::storage::FileStorage;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;
use tokio_util::io::StreamReader;

pub fn stream_zip_archive_from_storage(
    storage: Arc<dyn FileStorage>,
    entries: Vec<ZipEntrySpec>,
) -> Body {
    let (mut writer, reader) = tokio::io::duplex(ZIP_CHUNK_SIZE);

    tokio::spawn(async move {
        let mut central_records: Vec<(ZipEntrySpec, u32)> = Vec::with_capacity(entries.len());
        let mut offset: u64 = 0;

        for entry in entries {
            let Ok(local_offset) = u32::try_from(offset) else {
                return;
            };
            let name_bytes = entry.archive_name.as_bytes();
            let Ok(name_len) = u16::try_from(name_bytes.len()) else {
                return;
            };

            let opened = match storage.open_file(&entry.storage_key, None).await {
                Ok(file) => file,
                Err(err) => {
                    tracing::warn!(
                        "Failed to open stored file '{}' while streaming ZIP: {err}",
                        entry.storage_key
                    );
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

            if writer.write_all(&header).await.is_err() {
                return;
            }
            offset = offset.saturating_add(header.len() as u64);

            let mut stream_reader = StreamReader::new(opened.stream);
            let mut buf = vec![0u8; ZIP_CHUNK_SIZE];
            let mut remaining = u64::from(entry.size);
            while remaining > 0 {
                let to_read = remaining.min(ZIP_CHUNK_SIZE as u64) as usize;
                let Ok(n) = stream_reader.read(&mut buf[..to_read]).await else {
                    return;
                };
                if n == 0 {
                    return;
                }
                if writer.write_all(&buf[..n]).await.is_err() {
                    return;
                }
                remaining = remaining.saturating_sub(n as u64);
                offset = offset.saturating_add(n as u64);
            }

            central_records.push((entry, local_offset));
        }

        let Ok(central_dir_offset) = u32::try_from(offset) else {
            return;
        };
        let mut central_dir_size: u64 = 0;

        for (entry, local_offset) in &central_records {
            let name_bytes = entry.archive_name.as_bytes();
            let Ok(name_len) = u16::try_from(name_bytes.len()) else {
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

            if writer.write_all(&cd).await.is_err() {
                return;
            }
            central_dir_size = central_dir_size.saturating_add(cd.len() as u64);
        }

        let Ok(entry_count) = u16::try_from(central_records.len()) else {
            return;
        };
        let Ok(cd_size_u32) = u32::try_from(central_dir_size) else {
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

        if writer.write_all(&eocd).await.is_err() {
            return;
        }
        let _ = writer.shutdown().await;
    });

    Body::from_stream(ReaderStream::new(reader))
}
