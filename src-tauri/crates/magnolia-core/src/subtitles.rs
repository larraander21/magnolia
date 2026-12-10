use serde::{Deserialize, Serialize};
use std::collections::HashSet;
use std::io::Read;

const SUBDL_API_URL: &str = "https://api.subdl.com/api/v1/subtitles";
const SUBDL_DL_BASE: &str = "https://dl.subdl.com";

#[derive(Debug, Deserialize)]
struct SubDLResult {
    #[allow(dead_code)]
    sd_id: Option<serde_json::Value>,
    name: Option<String>,
    language: Option<String>,
    lang: Option<String>,
    url: Option<String>,
    subtitles_url: Option<String>,
    hi: Option<bool>,
    #[allow(dead_code)]
    full_season: Option<bool>,
    #[allow(dead_code)]
    author: Option<String>,
    release_name: Option<String>,
}

#[derive(Debug, Deserialize)]
struct SubDLResponse {
    #[allow(dead_code)]
    status: bool,
    results: Option<Vec<SubDLResult>>,
}

#[derive(Debug, Clone, Serialize)]
pub struct Subtitle {
    pub id: String,
    pub language: String,
    pub lang: String,
    pub display: String,
    pub url: String,
    pub is_hearing_impaired: bool,
    pub source: String,
    pub name: String,
    pub release_name: Option<String>,
}

pub async fn fetch_subtitles(
    tmdb_id: String,
    imdb_id: Option<String>,
    media_type: String,
    season: Option<u32>,
    episode: Option<u32>,
) -> Result<Vec<Subtitle>, String> {
    let client = reqwest::Client::new();

    let media_type_param = if media_type == "tv" { "tv" } else { "movie" };

    let mut query: Vec<(&str, String)> = Vec::new();
    let trimmed_tmdb = tmdb_id.trim();
    if !trimmed_tmdb.is_empty() {
        query.push(("tmdb_id", trimmed_tmdb.to_string()));
    } else if let Some(imdb) = imdb_id.as_deref().map(str::trim).filter(|s| !s.is_empty()) {
        query.push(("imdb_id", imdb.to_string()));
    } else {
        return Ok(Vec::new());
    }
    query.push(("type", media_type_param.to_string()));

    if media_type == "tv" {
        if let (Some(s), Some(e)) = (season, episode) {
            query.push(("season_number", s.to_string()));
            query.push(("episode_number", e.to_string()));
        }
    }

    let response = client
        .get(SUBDL_API_URL)
        .query(&query)
        .send()
        .await
        .map_err(|e| e.to_string())?;

    let status = response.status();
    let body = response
        .text()
        .await
        .map_err(|e| e.to_string())?;

    if !status.is_success() {
        return Err(format!("SubDL API error {}: {}", status, body.chars().take(200).collect::<String>()));
    }

    let parsed: SubDLResponse = serde_json::from_str(&body)
        .map_err(|e| format!("SubDL parse error: {} — body: {}", e, body.chars().take(200).collect::<String>()))?;

    let results = parsed.results.unwrap_or_default();

    let mut seen: HashSet<String> = HashSet::new();
    let unique: Vec<Subtitle> = results
        .into_iter()
        .filter_map(|r| {
            let lang = r.lang.as_deref().unwrap_or("").to_string();
            let language = r.language.as_deref().unwrap_or("").to_string();
            let hi = r.hi.unwrap_or(false);
            let download_url = r
                .subtitles_url
                .or_else(|| r.url.as_deref().map(|u| format!("{}{}", SUBDL_DL_BASE, u)))?;

            let key = format!("{}-{}", lang, hi);
            if !seen.insert(key) {
                return None;
            }

            let display = if language.is_empty() { lang.clone() } else { language.clone() };
            let name = if hi {
                format!("{} (HI)", display)
            } else {
                display.clone()
            };

            Some(Subtitle {
                id: format!("subdl-{}", lang),
                language: language.clone(),
                lang,
                display,
                url: download_url,
                is_hearing_impaired: hi,
                source: "subdl".to_string(),
                name,
                release_name: r.release_name,
            })
        })
        .collect();

    Ok(unique)
}

fn extension_from_name(name: &str) -> Option<&'static str> {
    let lower = name.to_lowercase();
    // strip query string for URLs
    let lower = lower.split('?').next().unwrap_or(&lower);
    if lower.ends_with(".ass") || lower.ends_with(".ssa") {
        Some("ass")
    } else if lower.ends_with(".vtt") {
        Some("vtt")
    } else if lower.ends_with(".sub") {
        Some("sub")
    } else if lower.ends_with(".srt") {
        Some("srt")
    } else {
        None
    }
}

pub fn normalize_subtitle_bytes_to_utf8(bytes: &[u8]) -> Vec<u8> {
    if bytes.starts_with(&[0xEF, 0xBB, 0xBF]) {
        if let Ok(s) = std::str::from_utf8(&bytes[3..]) {
            return s.as_bytes().to_vec();
        }
    }
    if bytes.starts_with(&[0xFF, 0xFE]) {
        let (cow, _, _) = encoding_rs::UTF_16LE.decode(&bytes[2..]);
        return cow.into_owned().into_bytes();
    }
    if bytes.starts_with(&[0xFE, 0xFF]) {
        let (cow, _, _) = encoding_rs::UTF_16BE.decode(&bytes[2..]);
        return cow.into_owned().into_bytes();
    }
    if std::str::from_utf8(bytes).is_ok() {
        return bytes.to_vec();
    }
    // OpenSubtitles very frequently serves Spanish / Western European .srt files in
    // Windows-1252 / ISO-8859-1; libmpv on Android lacks uchardet and drops invalid UTF-8 lines.
    let (cow, _, _) = encoding_rs::WINDOWS_1252.decode(bytes);
    cow.into_owned().into_bytes()
}

fn clean_old_temp_subtitles(dir: &std::path::Path) {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };
    let cutoff = std::time::Duration::from_secs(6 * 3600);
    for entry in entries.flatten() {
        let path = entry.path();
        let is_temp_sub = path
            .file_name()
            .and_then(|n| n.to_str())
            .is_some_and(|n| n.starts_with("magnolia_sub_"));
        if !is_temp_sub {
            continue;
        }
        if let Ok(meta) = entry.metadata() {
            if let Ok(modified) = meta.modified() {
                if modified.elapsed().unwrap_or_default() > cutoff {
                    let _ = std::fs::remove_file(path);
                }
            }
        }
    }
}

pub async fn download_subtitle(url: String) -> Result<String, String> {
    download_subtitle_to(url, None).await
}

pub async fn download_subtitle_to(
    url: String,
    preferred_dir: Option<std::path::PathBuf>,
) -> Result<String, String> {
    let client = reqwest::Client::builder()
        .user_agent("Mozilla/5.0 (Linux; Android 13) AppleWebKit/537.36 Magnolia/1.0")
        .timeout(std::time::Duration::from_secs(25))
        .build()
        .map_err(|e| format!("HTTP client error: {}", e))?;

    let response = client
        .get(&url)
        .header(
            reqwest::header::ACCEPT,
            "application/x-subrip, text/vtt, text/plain, application/zip, application/gzip, */*",
        )
        .send()
        .await
        .map_err(|e| format!("Download failed: {}", e))?;

    let status = response.status();
    if !status.is_success() {
        return Err(format!("Subtitle server returned HTTP {}", status));
    }

    let content_disposition = response
        .headers()
        .get(reqwest::header::CONTENT_DISPOSITION)
        .and_then(|v| v.to_str().ok())
        .unwrap_or("")
        .to_string();

    let bytes = response
        .bytes()
        .await
        .map_err(|e| format!("Read failed: {}", e))?;

    let mut subtitle_content: Option<Vec<u8>> = None;
    let mut subtitle_ext = extension_from_name(&content_disposition)
        .or_else(|| extension_from_name(&url))
        .unwrap_or("srt")
        .to_string();

    if bytes.starts_with(b"PK") {
        // ZIP archive — extract the first subtitle file inside
        let cursor = std::io::Cursor::new(bytes);
        let mut archive =
            zip::ZipArchive::new(cursor).map_err(|e| format!("ZIP open failed: {}", e))?;

        for i in 0..archive.len() {
            let mut file = archive
                .by_index(i)
                .map_err(|e| format!("ZIP read failed: {}", e))?;
            let name = file
                .name()
                .map_err(|e| format!("ZIP read failed: {}", e))?
                .to_string();
            if let Some(ext) = extension_from_name(&name) {
                subtitle_ext = ext.to_string();
                let mut content = Vec::new();
                file.read_to_end(&mut content)
                    .map_err(|e| format!("Read sub file failed: {}", e))?;
                subtitle_content = Some(content);
                break;
            }
        }
    } else if bytes.starts_with(&[0x1f, 0x8b]) {
        // GZIP archive — OpenSubtitles download endpoints commonly serve raw .gz streams
        let mut decoder = flate2::read::GzDecoder::new(&bytes[..]);
        let mut content = Vec::new();
        decoder
            .read_to_end(&mut content)
            .map_err(|e| format!("GZIP decompress failed: {}", e))?;
        let url_without_gz = url
            .split('?')
            .next()
            .unwrap_or(&url)
            .trim_end_matches(".gz");
        if let Some(ext) = extension_from_name(url_without_gz) {
            subtitle_ext = ext.to_string();
        }
        subtitle_content = Some(content);
    } else {
        // Raw subtitle file (OpenSubtitles / Stremio / extension subtitle sources)
        subtitle_content = Some(bytes.to_vec());
    }

    let raw_content =
        subtitle_content.ok_or_else(|| "No subtitle file found in archive".to_string())?;
    let content = normalize_subtitle_bytes_to_utf8(&raw_content);

    // Guard against HTML rate-limit / Cloudflare pages returned with 200 OK
    let head_ascii = String::from_utf8_lossy(&content[..content.len().min(256)]).to_lowercase();
    let trimmed = head_ascii.trim_start();
    if trimmed.starts_with("<!doctype html") || trimmed.starts_with("<html") {
        return Err("Subtitle URL returned an HTML page instead of a subtitle file".to_string());
    }
    if trimmed.starts_with("webvtt") {
        subtitle_ext = "vtt".to_string();
    } else if trimmed.contains("[script info]") && subtitle_ext == "srt" {
        subtitle_ext = "ass".to_string();
    }

    let target_dir = preferred_dir
        .map(|d| d.join("subtitles_tmp"))
        .unwrap_or_else(std::env::temp_dir);
    let _ = std::fs::create_dir_all(&target_dir);
    clean_old_temp_subtitles(&target_dir);

    let ts = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_millis();
    let path = target_dir.join(format!("magnolia_sub_{}.{}", ts, subtitle_ext));
    std::fs::write(&path, &content).map_err(|e| format!("Write temp failed ({:?}): {}", path, e))?;

    Ok(path.to_string_lossy().to_string())
}

#[cfg(test)]
mod tests {
    use super::normalize_subtitle_bytes_to_utf8;

    #[test]
    fn test_windows_1252_spanish_subtitle_decoded_to_utf8() {
        // "¡Hola, señor! ¿Dónde está?" in Windows-1252 / ISO-8859-1
        let latin1: &[u8] = &[
            0xA1, b'H', b'o', b'l', b'a', b',', b' ', b's', b'e', 0xF1, b'o', b'r', b'!', b' ',
            0xBF, b'D', 0xF3, b'n', b'd', b'e', b' ', b'e', b's', b't', 0xE1, b'?',
        ];
        let utf8 = normalize_subtitle_bytes_to_utf8(latin1);
        assert_eq!(
            std::str::from_utf8(&utf8).unwrap(),
            "¡Hola, señor! ¿Dónde está?"
        );
    }
}

