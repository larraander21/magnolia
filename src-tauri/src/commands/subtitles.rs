//! online subtitles and imported subtitle packs.

use magnolia_core::subtitle_packs::ImportResult;
use magnolia_core::subtitles::{self, Subtitle};
use std::collections::HashMap;

use super::CoreState;

#[tauri::command]
pub async fn fetch_subtitles(
    tmdb_id: String,
    imdb_id: Option<String>,
    media_type: String,
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<Vec<Subtitle>, String> {
    subtitles::fetch_subtitles(tmdb_id, imdb_id, media_type, season, episode).await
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

fn sanitize_subtitle_filename(name: &str) -> String {
    let cleaned: String = name
        .chars()
        .map(|c| match c {
            '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|' | '\0' => '_',
            c if c.is_control() => '_',
            _ => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.').to_string();
    if trimmed.is_empty() {
        "subtitle.srt".to_string()
    } else {
        trimmed
    }
}

#[cfg(not(any(target_os = "ios", target_os = "android")))]
fn unique_path(dir: &std::path::Path, file_name: &str) -> std::path::PathBuf {
    let candidate = dir.join(file_name);
    if !candidate.exists() {
        return candidate;
    }
    let path = std::path::Path::new(file_name);
    let stem = path
        .file_stem()
        .and_then(|s| s.to_str())
        .unwrap_or("subtitle");
    let ext = path.extension().and_then(|s| s.to_str());
    for n in 2..=999 {
        let next = match ext {
            Some(e) if !e.is_empty() => format!("{} ({}).{}", stem, n, e),
            _ => format!("{} ({})", stem, n),
        };
        let p = dir.join(next);
        if !p.exists() {
            return p;
        }
    }
    candidate
}

#[tauri::command]
pub async fn save_subtitle_file(
    app_handle: tauri::AppHandle,
    source_path: String,
    destination_path: Option<String>,
    suggested_name: String,
) -> Result<String, String> {
    #[cfg(not(target_os = "android"))]
    use tauri::Manager;

    let src = super::normalize_local_path(&source_path);
    let mut file_name = sanitize_subtitle_filename(&suggested_name);
    if let Some(ext) = std::path::Path::new(&src).extension().and_then(|e| e.to_str()) {
        if !file_name.to_lowercase().ends_with(&format!(".{}", ext.to_lowercase())) {
            file_name = format!("{}.{}", file_name, ext);
        }
    }

    #[cfg(target_os = "android")]
    {
        let _ = (app_handle, destination_path);
        let c_src = std::ffi::CString::new(src.clone())
            .map_err(|_| "Invalid subtitle source path".to_string())?;
        let c_name = std::ffi::CString::new(file_name.clone())
            .map_err(|_| "Invalid subtitle file name".to_string())?;
        let ptr = unsafe {
            crate::mpv::ffi::magnolia_android_save_to_downloads(c_src.as_ptr(), c_name.as_ptr())
        };
        if ptr.is_null() {
            return Err("Failed to save subtitle to Downloads".to_string());
        }
        let saved = unsafe { std::ffi::CStr::from_ptr(ptr) }
            .to_string_lossy()
            .into_owned();
        unsafe { crate::mpv::ffi::magnolia_android_free_str(ptr) };
        return Ok(saved);
    }

    #[cfg(target_os = "ios")]
    {
        let _ = destination_path;
        let bytes = std::fs::read(&src)
            .map_err(|e| format!("Failed to read downloaded subtitle: {}", e))?;
        let export_dir = app_handle
            .path()
            .app_cache_dir()
            .unwrap_or_else(|_| std::env::temp_dir())
            .join("subtitle_exports");
        std::fs::create_dir_all(&export_dir)
            .map_err(|e| format!("Failed to create export directory: {}", e))?;
        let dest = export_dir.join(&file_name);
        std::fs::write(&dest, &bytes)
            .map_err(|e| format!("Failed to write subtitle file: {}", e))?;
        let dest_str = dest.to_string_lossy().to_string();
        if let Ok(c_path) = std::ffi::CString::new(dest_str.clone()) {
            unsafe {
                crate::mpv::ffi::magnolia_ios_share_file(c_path.as_ptr());
            }
        }
        return Ok(dest_str);
    }

    #[cfg(not(any(target_os = "ios", target_os = "android")))]
    {
        let bytes = std::fs::read(&src)
            .map_err(|e| format!("Failed to read downloaded subtitle: {}", e))?;
        let dest = if let Some(raw_dest) = destination_path.filter(|s| !s.trim().is_empty()) {
            std::path::PathBuf::from(super::normalize_local_path(&raw_dest))
        } else {
            let base_dir = app_handle
                .path()
                .download_dir()
                .or_else(|_| app_handle.path().document_dir())
                .or_else(|_| app_handle.path().app_data_dir())
                .unwrap_or_else(|_| std::env::temp_dir());
            std::fs::create_dir_all(&base_dir)
                .map_err(|e| format!("Failed to create download directory: {}", e))?;
            unique_path(&base_dir, &file_name)
        };
        if let Some(parent) = dest.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        std::fs::write(&dest, &bytes)
            .map_err(|e| format!("Failed to save subtitle file: {}", e))?;
        Ok(dest.to_string_lossy().to_string())
    }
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
