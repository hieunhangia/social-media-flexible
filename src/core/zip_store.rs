use std::collections::HashSet;
use std::path::Path;
use std::path::PathBuf;

use axum::body::Body;
use tokio::io::AsyncReadExt;
use tokio::io::AsyncWriteExt;
use tokio_util::io::ReaderStream;

use crate::core::error::AppError;

const CHUNK_SIZE: usize = 64 * 1024;
const LOCAL_FILE_HEADER_SIG: u32 = 0x0403_4b50;
const CENTRAL_DIR_HEADER_SIG: u32 = 0x0201_4b50;
const END_OF_CENTRAL_DIR_SIG: u32 = 0x0605_4b50;
const ZIP_VERSION_20: u16 = 20;
const UTF8_FLAG: u16 = 0x0800;
const COMPRESSION_STORE: u16 = 0;

const CRC32_TABLE: [u32; 256] = {
    let mut table = [0u32; 256];
    let mut i = 0;
    while i < 256 {
        let mut crc = i as u32;
        let mut bit = 0;
        while bit < 8 {
            if (crc & 1) != 0 {
                crc = (crc >> 1) ^ 0xEDB8_8320;
            } else {
                crc >>= 1;
            }
            bit += 1;
        }
        table[i] = crc;
        i += 1;
    }
    table
};

#[derive(Debug, Clone)]
pub struct ZipEntrySpec {
    pub disk_path: PathBuf,
    pub archive_name: String,
    pub size: u32,
    pub crc32: u32,
}

pub fn crc32_ieee(bytes: &[u8], initial: u32) -> u32 {
    let mut crc = !initial;
    for &byte in bytes {
        let idx = ((crc ^ u32::from(byte)) & 0xFF) as usize;
        crc = (crc >> 8) ^ CRC32_TABLE[idx];
    }
    !crc
}

pub async fn prepare_zip_entries(
    download_dir: &Path,
    output_paths: &[String],
) -> Result<(Vec<ZipEntrySpec>, u64), AppError> {
    let canon_root = tokio::fs::canonicalize(download_dir)
        .await
        .map_err(|_| AppError::NotFound("no downloadable files available".to_owned()))?;

    let mut used_names = HashSet::new();
    let mut entries = Vec::new();
    let mut local_section_len: u64 = 0;
    let mut central_dir_len: u64 = 0;
    let mut total_file_bytes: u64 = 0;

    for raw_path in output_paths {
        let Ok(canon_file) = tokio::fs::canonicalize(Path::new(raw_path)).await else {
            continue;
        };
        if !canon_file.starts_with(&canon_root) {
            continue;
        }
        let Ok(meta) = tokio::fs::metadata(&canon_file).await else {
            continue;
        };
        if !meta.is_file() {
            continue;
        }
        if meta.len() > u64::from(u32::MAX) {
            return Err(AppError::BadRequest(
                "archive exceeds 4 GiB ZIP limit".to_owned(),
            ));
        }

        let base_name = canon_file
            .file_name()
            .and_then(|n| n.to_str())
            .filter(|n| !n.trim().is_empty())
            .unwrap_or("file");
        let archive_name = dedupe_archive_name(base_name, &mut used_names);
        let name_len = archive_name.len();
        if name_len > usize::from(u16::MAX) {
            return Err(AppError::BadRequest(
                "archive entry filename is too long".to_owned(),
            ));
        }

        let (size_u64, crc32) = compute_file_size_and_crc32(&canon_file).await?;
        if size_u64 > u64::from(u32::MAX) {
            return Err(AppError::BadRequest(
                "archive exceeds 4 GiB ZIP limit".to_owned(),
            ));
        }
        let size = u32::try_from(size_u64)
            .map_err(|_| AppError::BadRequest("archive exceeds 4 GiB ZIP limit".to_owned()))?;

        total_file_bytes = total_file_bytes.saturating_add(size_u64);
        if total_file_bytes > u64::from(u32::MAX) {
            return Err(AppError::BadRequest(
                "archive exceeds 4 GiB ZIP limit".to_owned(),
            ));
        }

        let name_len_u64 = name_len as u64;
        local_section_len = local_section_len
            .saturating_add(30)
            .saturating_add(name_len_u64)
            .saturating_add(size_u64);
        central_dir_len = central_dir_len
            .saturating_add(46)
            .saturating_add(name_len_u64);

        entries.push(ZipEntrySpec {
            disk_path: canon_file,
            archive_name,
            size,
            crc32,
        });
    }

    if entries.is_empty() {
        return Err(AppError::NotFound(
            "no downloadable files available".to_owned(),
        ));
    }
    if entries.len() > usize::from(u16::MAX) {
        return Err(AppError::BadRequest(
            "archive contains too many entries".to_owned(),
        ));
    }

    if local_section_len > u64::from(u32::MAX) {
        return Err(AppError::BadRequest(
            "archive exceeds 4 GiB ZIP limit".to_owned(),
        ));
    }
    let content_length = local_section_len
        .saturating_add(central_dir_len)
        .saturating_add(22);
    if content_length > u64::from(u32::MAX) {
        return Err(AppError::BadRequest(
            "archive exceeds 4 GiB ZIP limit".to_owned(),
        ));
    }

    Ok((entries, content_length))
}

pub fn stream_zip_archive(entries: Vec<ZipEntrySpec>) -> Body {
    let (mut writer, reader) = tokio::io::duplex(CHUNK_SIZE);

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

            let mut header = Vec::with_capacity(30 + name_bytes.len());
            header.extend_from_slice(&LOCAL_FILE_HEADER_SIG.to_le_bytes());
            header.extend_from_slice(&ZIP_VERSION_20.to_le_bytes());
            header.extend_from_slice(&UTF8_FLAG.to_le_bytes());
            header.extend_from_slice(&COMPRESSION_STORE.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // mod time
            header.extend_from_slice(&0u16.to_le_bytes()); // mod date
            header.extend_from_slice(&entry.crc32.to_le_bytes());
            header.extend_from_slice(&entry.size.to_le_bytes()); // compressed size
            header.extend_from_slice(&entry.size.to_le_bytes()); // uncompressed size
            header.extend_from_slice(&name_len.to_le_bytes());
            header.extend_from_slice(&0u16.to_le_bytes()); // extra len
            header.extend_from_slice(name_bytes);

            if writer.write_all(&header).await.is_err() {
                return;
            }
            offset = offset.saturating_add(header.len() as u64);

            let Ok(mut file) = tokio::fs::File::open(&entry.disk_path).await else {
                return;
            };
            let mut buf = vec![0u8; CHUNK_SIZE];
            let mut remaining = u64::from(entry.size);
            while remaining > 0 {
                let to_read = remaining.min(CHUNK_SIZE as u64) as usize;
                let Ok(n) = file.read(&mut buf[..to_read]).await else {
                    return;
                };
                if n == 0 {
                    // File shrank after prepare; abort without corrupting ZIP framing.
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
            cd.extend_from_slice(&ZIP_VERSION_20.to_le_bytes()); // version made by
            cd.extend_from_slice(&ZIP_VERSION_20.to_le_bytes()); // version needed
            cd.extend_from_slice(&UTF8_FLAG.to_le_bytes());
            cd.extend_from_slice(&COMPRESSION_STORE.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod time
            cd.extend_from_slice(&0u16.to_le_bytes()); // mod date
            cd.extend_from_slice(&entry.crc32.to_le_bytes());
            cd.extend_from_slice(&entry.size.to_le_bytes());
            cd.extend_from_slice(&entry.size.to_le_bytes());
            cd.extend_from_slice(&name_len.to_le_bytes());
            cd.extend_from_slice(&0u16.to_le_bytes()); // extra len
            cd.extend_from_slice(&0u16.to_le_bytes()); // comment len
            cd.extend_from_slice(&0u16.to_le_bytes()); // disk number start
            cd.extend_from_slice(&0u16.to_le_bytes()); // internal file attrs
            cd.extend_from_slice(&0u32.to_le_bytes()); // external file attrs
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

async fn compute_file_size_and_crc32(path: &Path) -> Result<(u64, u32), AppError> {
    let mut file = tokio::fs::File::open(path)
        .await
        .map_err(|e| AppError::Internal(format!("failed to open file for zip: {e}")))?;
    let mut buf = vec![0u8; CHUNK_SIZE];
    let mut size: u64 = 0;
    let mut crc: u32 = 0;

    loop {
        let n = file
            .read(&mut buf)
            .await
            .map_err(|e| AppError::Internal(format!("failed to read file for zip: {e}")))?;
        if n == 0 {
            break;
        }
        size = size.saturating_add(n as u64);
        if size > u64::from(u32::MAX) {
            return Err(AppError::BadRequest(
                "archive exceeds 4 GiB ZIP limit".to_owned(),
            ));
        }
        crc = crc32_ieee(&buf[..n], crc);
    }

    Ok((size, crc))
}

fn dedupe_archive_name(raw_name: &str, used: &mut HashSet<String>) -> String {
    let cleaned: String = raw_name
        .chars()
        .filter(|c| !matches!(c, '/' | '\\' | '\0' | '\r' | '\n'))
        .collect();
    let base = if cleaned.trim().is_empty() {
        "file"
    } else {
        cleaned.as_str()
    };

    if used.insert(base.to_owned()) {
        return base.to_owned();
    }

    let path = Path::new(base);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .filter(|s| !s.is_empty())
        .unwrap_or(base);
    let ext = path.extension().and_then(|e| e.to_str()).unwrap_or("");

    let mut counter: u32 = 2;
    loop {
        let candidate = if ext.is_empty() {
            format!("{stem}_{counter}")
        } else {
            format!("{stem}_{counter}.{ext}")
        };
        if used.insert(candidate.clone()) {
            return candidate;
        }
        counter = counter.saturating_add(1);
    }
}
