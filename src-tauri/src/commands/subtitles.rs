//! online subtitles and imported subtitle packs.

use magnolia_core::subtitle_packs::ImportResult;
use magnolia_core::subtitles::{self, Subtitle};
use std::collections::HashMap;

use super::CoreState;

#[tauri::command]
pub async fn fetch_subtitles(
    tmdb_id: String,
    media_type: String,
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<Vec<Subtitle>, String> {
    subtitles::fetch_subtitles(tmdb_id, media_type, season, episode).await
}

#[tauri::command]
pub async fn download_subtitle(
    app_handle: tauri::AppHandle,
    url: String,
) -> Result<String, String> {
    use tauri::Manager;
    let cache_dir = app_handle.path().app_cache_dir().ok();
    subtitles::download_subtitle_to(url, cache_dir).await
}

#[tauri::command]
pub async fn read_subtitle_text(path: String) -> Result<String, String> {
    let normalized = super::normalize_local_path(&path);
    tokio::task::spawn_blocking(move || {
        let bytes = std::fs::read(&normalized)
            .map_err(|e| format!("Failed to read subtitle {}: {}", normalized, e))?;
        let utf8 = subtitles::normalize_subtitle_bytes_to_utf8(&bytes);
        Ok(String::from_utf8_lossy(&utf8).into_owned())
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn import_subtitle_pack(core: CoreState<'_>, show_id: i64, paths: Vec<String>) -> Result<ImportResult, String> {
    let core = core.inner().clone();
    let normalized: Vec<String> = paths
        .iter()
        .map(|p| super::normalize_local_path(p))
        .collect();
    // walking folders and unpacking zips is blocking file io
    tokio::task::spawn_blocking(move || {
        let res = core.subtitle_packs.import(show_id, &normalized);
        let tmp_dir = std::env::temp_dir();
        for p in &normalized {
            let path = std::path::Path::new(p);
            if path.starts_with(&tmp_dir)
                && path
                    .file_name()
                    .and_then(|n| n.to_str())
                    .map(|n| n.starts_with("magnolia-folder-"))
                    .unwrap_or(false)
            {
                let _ = std::fs::remove_dir_all(path);
            }
        }
        res
    })
    .await
    .map_err(|e| e.to_string())?
}

#[tauri::command]
pub async fn get_subtitle_pack_for_episode(
    core: CoreState<'_>,
    show_id: i64,
    season: u32,
    episode: u32,
) -> Result<Option<String>, String> {
    Ok(core.subtitle_packs.episode_file(show_id, season, episode))
}

#[tauri::command]
pub async fn get_subtitle_pack_coverage(core: CoreState<'_>, show_id: i64) -> Result<HashMap<String, Vec<u32>>, String> {
    Ok(core.subtitle_packs.coverage(show_id))
}

#[tauri::command]
pub async fn remove_subtitle_pack_episode(
    core: CoreState<'_>,
    show_id: i64,
    season: u32,
    episode: u32,
) -> Result<(), String> {
    core.subtitle_packs.remove_episode(show_id, season, episode)
}

#[tauri::command]
pub async fn clear_subtitle_pack(core: CoreState<'_>, show_id: i64) -> Result<(), String> {
    core.subtitle_packs.clear(show_id)
}
