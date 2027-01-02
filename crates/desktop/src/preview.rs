use std::collections::HashMap;
use std::io::Cursor;
use std::path::PathBuf;

use iced::widget::image::Handle;
use image::DynamicImage;
use image::ImageDecoder;
use image::ImageReader;
use image::Limits;
use image::metadata::Orientation;
use smf_core::PreviewSourceKind;
use smf_core::preview::PreviewFetchOptions;
use smf_core::preview::fetch_preview;

const MAX_DECODE_WIDTH: u32 = 8192;
const MAX_DECODE_HEIGHT: u32 = 8192;
const MAX_DECODE_ALLOC_BYTES: u64 = 128 * 1024 * 1024;
const THUMB_MAX_WIDTH: u32 = 320;
const THUMB_MAX_HEIGHT: u32 = 180;
const LARGE_MAX_WIDTH: u32 = 960;
const LARGE_MAX_HEIGHT: u32 = 720;

#[derive(Debug, Clone)]
pub struct LoadedPreview {
    pub thumb: Handle,
    pub large: Handle,
    pub width: u32,
    pub height: u32,
}

pub fn decode_preview_handles(bytes: &[u8]) -> Result<LoadedPreview, String> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|err| format!("Không nhận diện được định dạng ảnh: {err}"))?;

    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_WIDTH);
    limits.max_image_height = Some(MAX_DECODE_HEIGHT);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let mut decoder = reader
        .into_decoder()
        .map_err(|err| format!("Không khởi tạo được bộ giải mã ảnh: {err}"))?;
    let orientation = decoder.orientation().unwrap_or(Orientation::NoTransforms);
    let mut image = DynamicImage::from_decoder(decoder)
        .map_err(|err| format!("Không giải mã được dữ liệu ảnh: {err}"))?;
    image.apply_orientation(orientation);

    let width = image.width();
    let height = image.height();
    if width == 0 || height == 0 {
        return Err("Ảnh xem trước có kích thước không hợp lệ.".to_owned());
    }

    let large_img = if width > LARGE_MAX_WIDTH || height > LARGE_MAX_HEIGHT {
        image.thumbnail(LARGE_MAX_WIDTH, LARGE_MAX_HEIGHT)
    } else {
        image
    };
    let large_rgba = large_img.to_rgba8();
    let large_w = large_rgba.width();
    let large_h = large_rgba.height();
    let large = Handle::from_rgba(large_w, large_h, large_rgba.into_raw());

    let thumb = if large_w <= THUMB_MAX_WIDTH && large_h <= THUMB_MAX_HEIGHT {
        large.clone()
    } else {
        let thumb_rgba = large_img
            .thumbnail(THUMB_MAX_WIDTH, THUMB_MAX_HEIGHT)
            .into_rgba8();
        Handle::from_rgba(thumb_rgba.width(), thumb_rgba.height(), thumb_rgba.into_raw())
    };

    Ok(LoadedPreview {
        thumb,
        large,
        width,
        height,
    })
}

pub async fn fetch_and_decode_preview(
    kind: PreviewSourceKind,
    primary_url: String,
    fallback_urls: Vec<String>,
    headers: HashMap<String, String>,
    ffmpeg_path: String,
    temp_dir: PathBuf,
) -> Result<LoadedPreview, String> {
    let opts = PreviewFetchOptions {
        allow_private_ips: true,
        ffmpeg_path: Some(ffmpeg_path),
        temp_dir: Some(temp_dir),
        transcode_avif_to_jpeg: true,
        ..Default::default()
    };
    let fetched = fetch_preview(kind, &primary_url, &fallback_urls, &headers, &opts)
        .await
        .map_err(|err| format!("Không tải được ảnh xem trước: {err}"))?;

    tokio::task::spawn_blocking(move || decode_preview_handles(&fetched.bytes))
        .await
        .map_err(|err| format!("Lỗi tác vụ giải mã ảnh: {err}"))?
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::ImageFormat;
    use image::RgbImage;

    fn encode_test_image(width: u32, height: u32, format: ImageFormat) -> Vec<u8> {
        let img = RgbImage::from_fn(width, height, |x, y| {
            image::Rgb([(x % 255) as u8, (y % 255) as u8, 128u8])
        });
        let dyn_img = DynamicImage::ImageRgb8(img);
        let mut cursor = Cursor::new(Vec::new());
        dyn_img.write_to(&mut cursor, format).expect("encode image");
        cursor.into_inner()
    }

    #[test]
    fn decode_preview_handles_supports_png_jpeg_gif_webp() {
        for (name, format) in [
            ("png", ImageFormat::Png),
            ("jpeg", ImageFormat::Jpeg),
            ("gif", ImageFormat::Gif),
            ("webp", ImageFormat::WebP),
        ] {
            let bytes = encode_test_image(64, 48, format);
            let loaded = decode_preview_handles(&bytes)
                .unwrap_or_else(|e| panic!("failed decoding {name}: {e}"));
            assert_eq!(loaded.width, 64, "format={name}");
            assert_eq!(loaded.height, 48, "format={name}");
        }
    }

    #[test]
    fn decode_preview_handles_preserves_original_dimensions_and_rejects_corrupt_bytes() {
        let large_png = encode_test_image(1280, 720, ImageFormat::Png);
        let loaded = decode_preview_handles(&large_png).expect("decode large png");
        assert_eq!(loaded.width, 1280);
        assert_eq!(loaded.height, 720);

        let err = decode_preview_handles(b"not an image at all").unwrap_err();
        assert!(!err.is_empty());
    }
}
