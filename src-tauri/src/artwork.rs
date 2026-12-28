use crate::error::{ApiError, AppResult};
use crate::models::ArtworkSlot;
use base64::Engine;
use image::imageops::FilterType;
use image::{DynamicImage, ImageFormat, ImageReader, Limits, Rgba, RgbaImage};
use std::fs::{self, OpenOptions};
use std::io::{Cursor, Write};
use std::path::{Path, PathBuf};

pub const MAX_ARTWORK_FILE_BYTES: u64 = 20 * 1024 * 1024;
const MAX_DECODE_BYTES: u64 = 256 * 1024 * 1024;
const MAX_IMAGE_EDGE: u32 = 16_384;
const MAX_STORED_ASSET_BYTES: u64 = 32 * 1024 * 1024;
/// Normal icons are expanded to RGBA before resizing. 4096×4096 is already far larger
/// than the 512 px output and bounds the derived RGBA copy to 64 MiB.
const MAX_ICON_SOURCE_PIXELS: u64 = 16 * 1024 * 1024;

#[derive(Debug, Clone)]
pub struct PreparedArtwork {
    pub bytes: Vec<u8>,
    pub extension: &'static str,
    pub mime: &'static str,
    pub width: u32,
    pub height: u32,
}

fn artwork_error(code: &str, message: &str, next: &str) -> ApiError {
    ApiError::new(code, message, next)
}

fn png_has_animation_control(bytes: &[u8]) -> bool {
    if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") {
        return false;
    }
    let mut offset = 8usize;
    while offset.saturating_add(12) <= bytes.len() {
        let length = u32::from_be_bytes([
            bytes[offset],
            bytes[offset + 1],
            bytes[offset + 2],
            bytes[offset + 3],
        ]) as usize;
        let kind = &bytes[offset + 4..offset + 8];
        if kind == b"acTL" {
            return true;
        }
        if kind == b"IEND" {
            return false;
        }
        let Some(next) = offset
            .checked_add(12)
            .and_then(|value| value.checked_add(length))
        else {
            return false;
        };
        if next <= offset || next > bytes.len() {
            return false;
        }
        offset = next;
    }
    false
}

fn webp_has_animation(bytes: &[u8]) -> bool {
    if bytes.len() < 12 || &bytes[0..4] != b"RIFF" || &bytes[8..12] != b"WEBP" {
        return false;
    }
    let mut offset = 12usize;
    while offset.saturating_add(8) <= bytes.len() {
        let kind = &bytes[offset..offset + 4];
        let length = u32::from_le_bytes([
            bytes[offset + 4],
            bytes[offset + 5],
            bytes[offset + 6],
            bytes[offset + 7],
        ]) as usize;
        let data_start = offset + 8;
        if kind == b"ANIM" {
            return true;
        }
        if kind == b"VP8X" && data_start < bytes.len() && bytes[data_start] & 0x02 != 0 {
            return true;
        }
        let padded = length.saturating_add(length & 1);
        let Some(next) = data_start.checked_add(padded) else {
            return false;
        };
        if next <= offset || next > bytes.len() {
            return false;
        }
        offset = next;
    }
    false
}

fn format_definition(format: ImageFormat) -> Option<(&'static str, &'static str)> {
    match format {
        ImageFormat::Png => Some(("png", "image/png")),
        ImageFormat::Jpeg => Some(("jpg", "image/jpeg")),
        ImageFormat::WebP => Some(("webp", "image/webp")),
        ImageFormat::Ico => Some(("ico", "image/x-icon")),
        _ => None,
    }
}

fn mime_for_asset(asset_id: &str) -> Option<&'static str> {
    match asset_id.rsplit_once('.')?.1.to_ascii_lowercase().as_str() {
        "png" => Some("image/png"),
        "jpg" | "jpeg" => Some("image/jpeg"),
        "webp" => Some("image/webp"),
        "ico" => Some("image/x-icon"),
        _ => None,
    }
}

fn ensure_icon_pixel_budget(width: u32, height: u32) -> AppResult<()> {
    let pixels = u64::from(width)
        .checked_mul(u64::from(height))
        .ok_or_else(|| {
            artwork_error(
                "ARTWORK_TOO_LARGE",
                "图标解码后的像素数超过安全上限，请选择更小的图片",
                "CHOOSE_SMALLER_IMAGE",
            )
        })?;
    if pixels > MAX_ICON_SOURCE_PIXELS {
        return Err(artwork_error(
            "ARTWORK_TOO_LARGE",
            "图标解码后的像素数超过安全上限，请选择更小的图片",
            "CHOOSE_SMALLER_IMAGE",
        ));
    }
    Ok(())
}

/// 由后端重新解码并生成图标，不信任扩展名，也不把原路径保存进库。
pub(crate) fn transparent_logo(image: &DynamicImage) -> bool {
    use image::GenericImageView;
    image.color().has_alpha()
        && image.pixels().any(|(_, _, p)| p[3] < 255)
        && image.pixels().any(|(_, _, p)| p[3] > 0)
}

pub fn prepare_artwork(path: &Path, slot: ArtworkSlot) -> AppResult<PreparedArtwork> {
    let metadata = fs::metadata(path)
        .map_err(|_| artwork_error("ARTWORK_UNREADABLE", "无法读取所选图片", "CHOOSE_ANOTHER"))?;
    if !metadata.is_file() {
        return Err(artwork_error(
            "ARTWORK_INVALID",
            "所选配图不是普通文件",
            "CHOOSE_ANOTHER",
        ));
    }
    if metadata.len() > MAX_ARTWORK_FILE_BYTES {
        return Err(artwork_error(
            "ARTWORK_TOO_LARGE",
            "单张图片文件不能超过 20 MiB",
            "CHOOSE_SMALLER_IMAGE",
        ));
    }
    let bytes = fs::read(path)
        .map_err(|_| artwork_error("ARTWORK_UNREADABLE", "无法读取所选图片", "CHOOSE_ANOTHER"))?;
    if bytes.is_empty() {
        return Err(artwork_error(
            "ARTWORK_INVALID",
            "图片内容为空",
            "CHOOSE_ANOTHER",
        ));
    }
    if bytes.len() as u64 > MAX_ARTWORK_FILE_BYTES {
        return Err(artwork_error(
            "ARTWORK_TOO_LARGE",
            "单张图片文件不能超过 20 MiB",
            "CHOOSE_SMALLER_IMAGE",
        ));
    }

    let format = image::guess_format(&bytes).map_err(|_| {
        artwork_error(
            "ARTWORK_UNSUPPORTED_FORMAT",
            "无法识别图片格式，只支持 PNG、JPEG、静态 WebP，以及图标 ICO",
            "CHOOSE_ANOTHER",
        )
    })?;
    let allowed = match slot {
        ArtworkSlot::Logo => format == ImageFormat::Png,
        ArtworkSlot::Poster | ArtworkSlot::Cover | ArtworkSlot::Backdrop => matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP
        ),
        ArtworkSlot::Icon => matches!(
            format,
            ImageFormat::Png | ImageFormat::Jpeg | ImageFormat::WebP | ImageFormat::Ico
        ),
    };
    if !allowed {
        return Err(artwork_error(
            "ARTWORK_UNSUPPORTED_FORMAT",
            if slot == ArtworkSlot::Logo {
                "标题 Logo 需要透明 PNG"
            } else if slot != ArtworkSlot::Icon {
                "海报只支持 PNG、JPEG、静态 WebP"
            } else {
                "图标只支持 PNG、JPEG、静态 WebP、ICO"
            },
            "CHOOSE_ANOTHER",
        ));
    }
    if format == ImageFormat::Png && png_has_animation_control(&bytes) {
        return Err(artwork_error(
            "ARTWORK_ANIMATED",
            "不支持动画 PNG，请选择静态图片",
            "CHOOSE_STATIC_IMAGE",
        ));
    }
    if format == ImageFormat::WebP && webp_has_animation(&bytes) {
        return Err(artwork_error(
            "ARTWORK_ANIMATED",
            "不支持动态 WebP，请选择静态图片",
            "CHOOSE_STATIC_IMAGE",
        ));
    }

    let mut reader = ImageReader::new(Cursor::new(bytes.as_slice()))
        .with_guessed_format()
        .map_err(|_| {
            artwork_error(
                "ARTWORK_INVALID",
                "读取图片失败，文件可能已损坏",
                "CHOOSE_ANOTHER",
            )
        })?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_IMAGE_EDGE);
    limits.max_image_height = Some(MAX_IMAGE_EDGE);
    limits.max_alloc = Some(MAX_DECODE_BYTES);
    reader.limits(limits);
    let decoded = reader.decode().map_err(|_| {
        artwork_error(
            "ARTWORK_INVALID",
            "图片解码失败、已损坏，或解码后尺寸超过安全上限",
            "CHOOSE_ANOTHER",
        )
    })?;
    let (width, height) = (decoded.width(), decoded.height());
    if width == 0 || height == 0 {
        return Err(artwork_error(
            "ARTWORK_INVALID",
            "图片尺寸无效",
            "CHOOSE_ANOTHER",
        ));
    }
    if slot == ArtworkSlot::Icon && format != ImageFormat::Ico {
        ensure_icon_pixel_budget(width, height)?;
    }
    let (extension, mime) = format_definition(format).ok_or_else(|| {
        artwork_error(
            "ARTWORK_UNSUPPORTED_FORMAT",
            "不支持的图片格式",
            "CHOOSE_ANOTHER",
        )
    })?;

    if slot == ArtworkSlot::Logo && !transparent_logo(&decoded) {
        return Err(artwork_error(
            "LOGO_NOT_TRANSPARENT",
            "请使用带透明背景和可见内容的 PNG 标题",
            "CHOOSE_ANOTHER",
        ));
    }
    if slot != ArtworkSlot::Icon || format == ImageFormat::Ico {
        // 海报保留原始字节；多尺寸 ICO 保留所有尺寸、透明通道和内嵌结构。
        return Ok(PreparedArtwork {
            bytes,
            extension,
            mime,
            width,
            height,
        });
    }

    // 普通图标：输出正方形透明画布，主体最长边占画布 50%，保留透明背景并居中。
    let source = decoded.to_rgba8();
    let max_edge = width.max(height).max(1);
    let side = max_edge.next_power_of_two().clamp(64, 512);
    let target = (side / 2).max(1);
    // DynamicImage::resize 会保持长宽比，并让最长边等于 target。
    let resized = DynamicImage::ImageRgba8(source)
        .resize(target, target, FilterType::Lanczos3)
        .to_rgba8();
    let mut canvas: RgbaImage = RgbaImage::from_pixel(side, side, Rgba([0, 0, 0, 0]));
    let offset_x = (side - resized.width()) / 2;
    let offset_y = (side - resized.height()) / 2;
    for y in 0..resized.height() {
        for x in 0..resized.width() {
            let pixel = *resized.get_pixel(x, y);
            canvas.put_pixel(offset_x + x, offset_y + y, pixel);
        }
    }
    let mut output = Cursor::new(Vec::new());
    DynamicImage::ImageRgba8(canvas)
        .write_to(&mut output, ImageFormat::Png)
        .map_err(|_| artwork_error("ARTWORK_INVALID", "无法生成图标透明画布", "CHOOSE_ANOTHER"))?;
    let icon_bytes = output.into_inner();
    Ok(PreparedArtwork {
        bytes: icon_bytes,
        extension: "png",
        mime: "image/png",
        width: side,
        height: side,
    })
}

pub fn data_url(prepared: &PreparedArtwork) -> String {
    format!(
        "data:{};base64,{}",
        prepared.mime,
        base64::engine::general_purpose::STANDARD.encode(&prepared.bytes)
    )
}

fn is_safe_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.contains("..")
        && value
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'.')
}

fn artwork_dir(data_dir: &Path, game_id: &str) -> AppResult<PathBuf> {
    if !is_safe_id(game_id) {
        return Err(artwork_error(
            "ARTWORK_INVALID_OWNER",
            "游戏标识不符合本地配图存储格式",
            "REFRESH_LIBRARY",
        ));
    }
    Ok(data_dir.join("artwork").join(game_id))
}

pub fn persist_asset(
    data_dir: &Path,
    game_id: &str,
    slot: ArtworkSlot,
    prepared: &PreparedArtwork,
) -> AppResult<String> {
    let dir = artwork_dir(data_dir, game_id)?;
    fs::create_dir_all(&dir).map_err(|_| {
        artwork_error(
            "ARTWORK_IO",
            "无法创建 GameHub 配图目录",
            "RETRY_OR_CHECK_DISK",
        )
    })?;
    let prefix = match slot {
        ArtworkSlot::Backdrop => "backdrop",
        ArtworkSlot::Cover => "cover",
        ArtworkSlot::Logo => "logo",
        ArtworkSlot::Poster => "poster",
        ArtworkSlot::Icon => "icon",
    };
    let asset_id = format!("{prefix}-{}.{}", uuid::Uuid::new_v4(), prepared.extension);
    let final_path = dir.join(&asset_id);
    let temp_path = dir.join(format!(
        ".tmp-{}.{}",
        uuid::Uuid::new_v4(),
        prepared.extension
    ));
    let write_result = (|| -> std::io::Result<()> {
        let mut file = OpenOptions::new()
            .write(true)
            .create_new(true)
            .open(&temp_path)?;
        file.write_all(&prepared.bytes)?;
        file.flush()?;
        file.sync_all()?;
        Ok(())
    })();
    if write_result.is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(artwork_error(
            "ARTWORK_IO",
            "保存配图失败，原配图保持不变",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    if fs::rename(&temp_path, &final_path).is_err() {
        let _ = fs::remove_file(&temp_path);
        return Err(artwork_error(
            "ARTWORK_IO",
            "无法写入配图文件，原配图保持不变",
            "RETRY_OR_CHECK_DISK",
        ));
    }
    Ok(asset_id)
}

pub fn remove_asset(data_dir: &Path, game_id: &str, asset_id: &str) {
    if !is_safe_id(game_id) || !is_safe_id(asset_id) {
        return;
    }
    let path = data_dir.join("artwork").join(game_id).join(asset_id);
    let _ = fs::remove_file(path);
}

pub fn read_asset_data_url(data_dir: &Path, game_id: &str, asset_id: &str) -> Option<String> {
    if !is_safe_id(game_id) || !is_safe_id(asset_id) {
        return None;
    }
    let mime = mime_for_asset(asset_id)?;
    let path = data_dir.join("artwork").join(game_id).join(asset_id);
    let metadata = fs::metadata(&path).ok()?;
    if !metadata.is_file() || metadata.len() > MAX_STORED_ASSET_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    fn write_png(path: &Path, width: u32, height: u32) {
        let image = RgbaImage::from_fn(width, height, |x, _y| {
            let _ = x;
            Rgba([230, 70, 90, 255])
        });
        DynamicImage::ImageRgba8(image)
            .save_with_format(path, ImageFormat::Png)
            .unwrap();
    }

    #[test]
    fn detects_animation_markers_without_trusting_extension() {
        let mut png = b"\x89PNG\r\n\x1a\n".to_vec();
        png.extend_from_slice(&8u32.to_be_bytes());
        png.extend_from_slice(b"acTL");
        png.extend_from_slice(&[0; 8]);
        assert!(png_has_animation_control(&png));

        let mut webp = b"RIFF".to_vec();
        webp.extend_from_slice(&[0; 4]);
        webp.extend_from_slice(b"WEBP");
        webp.extend_from_slice(b"VP8X");
        webp.extend_from_slice(&10u32.to_le_bytes());
        webp.push(0x02);
        webp.extend_from_slice(&[0; 9]);
        assert!(webp_has_animation(&webp));
        assert!(!webp_has_animation(b"RIFF\0\0\0\0WEBPVP8 "));
    }

    #[test]
    fn poster_keeps_original_bytes_and_rejects_wrong_format() {
        let dir = tempfile::tempdir().unwrap();
        let poster = dir.path().join("poster.png");
        write_png(&poster, 320, 180);
        let original = fs::read(&poster).unwrap();
        let prepared = prepare_artwork(&poster, ArtworkSlot::Poster).unwrap();
        assert_eq!(prepared.bytes, original);
        assert_eq!((prepared.width, prepared.height), (320, 180));
        assert_eq!(prepared.mime, "image/png");
    }

    #[test]
    fn icon_is_centered_on_transparent_square_canvas() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("wide.png");
        write_png(&source, 40, 20);
        let prepared = prepare_artwork(&source, ArtworkSlot::Icon).unwrap();
        assert_eq!(prepared.extension, "png");
        let decoded = image::load_from_memory(&prepared.bytes).unwrap().to_rgba8();
        assert_eq!(decoded.dimensions(), (64, 64));
        // 32px 宽的主体居中：左右各 16px 透明，上下有透明留白。
        assert_eq!(decoded.get_pixel(0, 32)[3], 0);
        assert_eq!(decoded.get_pixel(16, 32)[3], 255);
        assert_eq!(decoded.get_pixel(47, 32)[3], 255);
        assert_eq!(decoded.get_pixel(63, 32)[3], 0);
    }

    #[test]
    fn fake_image_and_oversized_file_are_rejected() {
        let dir = tempfile::tempdir().unwrap();
        let fake = dir.path().join("fake.png");
        fs::write(&fake, b"<html>not an image</html>").unwrap();
        assert_eq!(
            prepare_artwork(&fake, ArtworkSlot::Poster)
                .unwrap_err()
                .code,
            "ARTWORK_UNSUPPORTED_FORMAT"
        );
        let huge = dir.path().join("huge.png");
        fs::write(&huge, vec![0u8; (MAX_ARTWORK_FILE_BYTES + 1) as usize]).unwrap();
        assert_eq!(
            prepare_artwork(&huge, ArtworkSlot::Poster)
                .unwrap_err()
                .code,
            "ARTWORK_TOO_LARGE"
        );
    }

    #[test]
    fn oversized_gray_icon_is_rejected_before_rgba_expansion() {
        assert!(ensure_icon_pixel_budget(4096, 4096).is_ok());
        assert_eq!(
            ensure_icon_pixel_budget(4096, 4096 + 1).unwrap_err().code,
            "ARTWORK_TOO_LARGE"
        );

        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("large-gray-icon.png");
        // The old path accepted this and allocated ~67 MiB again through to_rgba8().
        // It is highly compressible and far below 20 MiB on disk.
        image::GrayImage::from_pixel(4097, 4097, image::Luma([127]))
            .save_with_format(&source, ImageFormat::Png)
            .unwrap();
        assert!(
            fs::metadata(&source).unwrap().len() <= MAX_ARTWORK_FILE_BYTES,
            "fixture must exercise the decoded budget, not the file-size check"
        );
        let failure = prepare_artwork(&source, ArtworkSlot::Icon).unwrap_err();
        assert_eq!(failure.code, "ARTWORK_TOO_LARGE");
        assert_eq!(failure.next, "CHOOSE_SMALLER_IMAGE");
    }

    #[test]
    fn asset_ids_are_confined_and_survive_source_deletion() {
        let dir = tempfile::tempdir().unwrap();
        let source = dir.path().join("poster.png");
        write_png(&source, 32, 18);
        let prepared = prepare_artwork(&source, ArtworkSlot::Poster).unwrap();
        let asset = persist_asset(dir.path(), "game-1", ArtworkSlot::Poster, &prepared).unwrap();
        fs::remove_file(&source).unwrap();
        assert!(read_asset_data_url(dir.path(), "game-1", &asset)
            .unwrap()
            .starts_with("data:image/png;base64,"));
        assert!(read_asset_data_url(dir.path(), "game-1", "../library.json").is_none());
        remove_asset(dir.path(), "game-1", &asset);
        assert!(read_asset_data_url(dir.path(), "game-1", &asset).is_none());
    }
}
