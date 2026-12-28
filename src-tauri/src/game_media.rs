//! Optional public Steam CDN artwork for the big-picture cinema scene. Assets are
//! cached forever per game (or per SteamID result) and never overwrite user artwork.
use crate::error::{ApiError, AppResult};
use crate::models::StoredAppearance;
use base64::Engine;
use serde::{Deserialize, Serialize};
use std::fs;
use std::io::{Cursor, Read};
use std::path::{Path, PathBuf};
use std::time::Duration;

const MAX_ASSET_BYTES: u64 = 8 * 1024 * 1024;

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
#[serde(rename_all = "camelCase")]
struct MediaMeta {
    steam_id: Option<u32>,
    fetched_at: Option<String>,
    backdrop: Option<String>,
    cover: Option<String>,
    logo: Option<String>,
    poster: Option<String>,
}

#[derive(Debug, Clone, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct GameMediaView {
    pub steam_id: Option<u32>,
    pub fetched_at: Option<String>,
    pub backdrop_url: Option<String>,
    pub cover_url: Option<String>,
    pub logo_url: Option<String>,
    pub poster_url: Option<String>,
}

fn safe_game_id(game_id: &str) -> AppResult<()> {
    if game_id.is_empty()
        || game_id.len() > 128
        || game_id.contains('/')
        || game_id.contains('\\')
        || game_id.contains("..")
    {
        return Err(ApiError::new(
            "INVALID_GAME_MEDIA_ID",
            "游戏标识无效，不能读取素材",
            "REFRESH_LIBRARY",
        ));
    }
    Ok(())
}

fn media_dir(data_dir: &Path, game_id: &str) -> AppResult<PathBuf> {
    safe_game_id(game_id)?;
    Ok(data_dir.join("media").join(game_id))
}

fn meta_path(dir: &Path) -> PathBuf {
    dir.join("meta.json")
}

fn read_meta(dir: &Path) -> MediaMeta {
    fs::read_to_string(meta_path(dir))
        .ok()
        .and_then(|text| serde_json::from_str(&text).ok())
        .unwrap_or_default()
}

fn data_url(path: &Path) -> Option<String> {
    if fs::metadata(path).ok()?.len() > MAX_ASSET_BYTES {
        return None;
    }
    let bytes = fs::read(path).ok()?;
    let mime = match path
        .extension()?
        .to_string_lossy()
        .to_ascii_lowercase()
        .as_str()
    {
        "png" => "image/png",
        "jpg" | "jpeg" => "image/jpeg",
        "webp" => "image/webp",
        _ => return None,
    };
    Some(format!(
        "data:{mime};base64,{}",
        base64::engine::general_purpose::STANDARD.encode(bytes)
    ))
}

fn to_view(dir: &Path) -> GameMediaView {
    let meta = read_meta(dir);
    let url = |value: Option<String>| {
        value
            .filter(|name| {
                Path::new(name)
                    .file_name()
                    .is_some_and(|part| part == name.as_str())
            })
            .and_then(|name| data_url(&dir.join(name)))
    };
    GameMediaView {
        steam_id: meta.steam_id,
        fetched_at: meta.fetched_at,
        backdrop_url: url(meta.backdrop),
        cover_url: url(meta.cover),
        logo_url: url(meta.logo),
        poster_url: url(meta.poster),
    }
}

pub fn read_game_media(
    data_dir: &Path,
    game_id: &str,
    appearance: &StoredAppearance,
) -> AppResult<GameMediaView> {
    let dir = media_dir(data_dir, game_id)?;
    let mut view = to_view(&dir);
    for (id, url) in [
        (&appearance.backdrop_id, &mut view.backdrop_url),
        (&appearance.cover_id, &mut view.cover_url),
        (&appearance.logo_id, &mut view.logo_url),
    ] {
        if let Some(custom) = id
            .as_deref()
            .and_then(|id| crate::artwork::read_asset_data_url(data_dir, game_id, id))
        {
            *url = Some(custom);
        }
    }
    Ok(view)
}

fn valid_download(bytes: &[u8], slot: &str, extension: &str) -> bool {
    let format = match (slot, extension) {
        ("logo", "png") => image::ImageFormat::Png,
        ("logo", _) => return false,
        (_, "jpg") => image::ImageFormat::Jpeg,
        (_, "png") => image::ImageFormat::Png,
        _ => return false,
    };
    let mut reader = image::ImageReader::with_format(Cursor::new(bytes), format);
    let mut limits = image::Limits::default();
    limits.max_image_width = Some(8192);
    limits.max_image_height = Some(8192);
    limits.max_alloc = Some(128 * 1024 * 1024);
    reader.limits(limits);
    reader
        .decode()
        .is_ok_and(|image| slot != "logo" || crate::artwork::transparent_logo(&image))
}

/// Download/cache public Steam artwork. Cached results for the same SteamID are reused
/// forever. Missing assets are tolerated individually.
pub fn fetch_game_media(data_dir: &Path, game_id: &str, steam_id: u32) -> AppResult<()> {
    let dir = media_dir(data_dir, game_id)?;
    let meta = read_meta(&dir);
    if meta.steam_id == Some(steam_id) && meta.fetched_at.is_some() {
        return Ok(());
    }
    fs::create_dir_all(&dir).map_err(|_| media_error())?;
    let client = reqwest::blocking::Client::builder()
        .connect_timeout(Duration::from_secs(8))
        .timeout(Duration::from_secs(20))
        .user_agent(format!("GameHub/{}", env!("CARGO_PKG_VERSION")))
        .build()
        .map_err(|_| media_error())?;
    let specs = [
        ("library_hero.jpg", "backdrop"),
        ("header.jpg", "cover"),
        ("logo.png", "logo"),
        ("library_600x900.jpg", "poster"),
    ];
    let mut next = MediaMeta {
        steam_id: Some(steam_id),
        fetched_at: Some(
            chrono::Local::now().to_rfc3339_opts(chrono::SecondsFormat::Millis, false),
        ),
        ..MediaMeta::default()
    };
    let mut any = false;
    for (remote, slot) in specs {
        let url = format!(
            "https://shared.fastly.steamstatic.com/store_item_assets/steam/apps/{steam_id}/{remote}"
        );
        let Ok(response) = client.get(&url).send() else {
            continue;
        };
        if !response.status().is_success() {
            continue;
        }
        if response
            .content_length()
            .is_some_and(|size| size > MAX_ASSET_BYTES)
        {
            continue;
        }
        let content_type = response
            .headers()
            .get(reqwest::header::CONTENT_TYPE)
            .and_then(|value| value.to_str().ok())
            .unwrap_or("");
        let extension = if content_type.starts_with("image/png") {
            "png"
        } else if content_type.starts_with("image/jpeg") {
            "jpg"
        } else {
            continue;
        };
        let mut bytes = Vec::new();
        if response
            .take(MAX_ASSET_BYTES + 1)
            .read_to_end(&mut bytes)
            .is_err()
            || bytes.len() as u64 > MAX_ASSET_BYTES
            || !valid_download(&bytes, slot, extension)
        {
            continue;
        }
        let file = format!("{steam_id}-{slot}.{extension}");
        if fs::write(dir.join(&file), bytes).is_err() {
            continue;
        }
        match slot {
            "backdrop" => next.backdrop = Some(file),
            "cover" => next.cover = Some(file),
            "logo" => next.logo = Some(file),
            "poster" => next.poster = Some(file),
            _ => {}
        }
        any = true;
    }
    if any {
        let _ = fs::write(
            meta_path(&dir),
            serde_json::to_vec_pretty(&next).unwrap_or_default(),
        );
    }
    Ok(())
}

fn media_error() -> ApiError {
    ApiError::new(
        "GAME_MEDIA_UNAVAILABLE",
        "暂时无法获取游戏素材，不影响添加和启动游戏",
        "CONTINUE",
    )
}
