use serde::{Deserialize, Serialize};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;
use tokio::sync::RwLock;

const MAX_SAVED_SUBTITLE_BYTES: u64 = 10 * 1024 * 1024;
const MAX_SAVED_SUBTITLE_FILES: usize = 60;

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct TrackPreference {
    /// mpv / libVLC track id for the preferred audio track.
    #[serde(default)]
    pub audio_track_id: Option<i64>,
    /// Language of the preferred audio track, matched when the track id isn't saved or doesn't fit.
    #[serde(default)]
    pub audio_language: Option<String>,
    /// mpv / libVLC track id for the preferred embedded subtitle track.
    #[serde(default)]
    pub subtitle_track_id: Option<i64>,
    /// Positional index fallback for matching embedded subtitle tracks across engines.
    #[serde(default)]
    pub subtitle_track_index: Option<usize>,
    /// Title of the preferred embedded subtitle track.
    #[serde(default)]
    pub subtitle_track_title: Option<String>,
    /// Language tag used to match subtitles across sessions / episodes.
    #[serde(default)]
    pub subtitle_language: Option<String>,
    /// Sub-delay in seconds (positive = delay, negative = advance).
    #[serde(default)]
    pub subtitle_offset: Option<f64>,
    /// Explicit subtitle mode: "off" | "embedded" | "external" | "local" | "file".
    #[serde(default)]
    pub subtitle_mode: Option<String>,
    /// Exact external subtitle URL or identifier.
    #[serde(default)]
    pub subtitle_url: Option<String>,
    /// Subtitle provider/extension name (e.g. "subdl", "OpenSubtitles").
    #[serde(default)]
    pub subtitle_source: Option<String>,
    /// Subtitle display name or loaded local filename.
    #[serde(default)]
    pub subtitle_name: Option<String>,
    /// Subtitle release name for finer fallback matching across episodes.
    #[serde(default)]
    pub subtitle_release_name: Option<String>,
    /// Local filesystem (or Android content://) path to the subtitle file.
    #[serde(default)]
    pub subtitle_path: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize, Default)]
pub struct PreferencesData {
    #[serde(default)]
    pub torrents: HashMap<String, TrackPreference>,
    #[serde(default)]
    pub items: HashMap<String, TrackPreference>,
}

pub struct TrackPreferencesManager {
    file_path: PathBuf,
    saved_subs_dir: PathBuf,
    data: Arc<RwLock<PreferencesData>>,
}

pub fn torrent_identity(magnet_link: &str) -> String {
    let trimmed = magnet_link.trim();
    let lower = trimmed.to_ascii_lowercase();
    if let Some(pos) = lower.find("xt=urn:btih:") {
        let rest = &lower[pos + "xt=urn:btih:".len()..];
        let hash = rest.split('&').next().unwrap_or(rest).trim();
        if !hash.is_empty() {
            return format!("btih:{}", hash);
        }
    }
    trimmed.to_string()
}

pub fn make_item_key(
    magnet_link: &str,
    file_index: Option<usize>,
    season: Option<u32>,
    episode: Option<u32>,
) -> String {
    let base = torrent_identity(magnet_link);
    let file_part = file_index.map(|f| f.to_string()).unwrap_or_default();
    match (season, episode) {
        (Some(s), Some(e)) => format!("{base}|f:{file_part}|s:{s}|e:{e}"),
        _ => format!("{base}|f:{file_part}"),
    }
}

fn fnv1a_64(input: &str) -> u64 {
    let mut hash: u64 = 0xcbf29ce484222325;
    for byte in input.as_bytes() {
        hash ^= u64::from(*byte);
        hash = hash.wrapping_mul(0x100000001b3);
    }
    hash
}

fn subtitle_extension_from_path(path: &Path) -> &'static str {
    match path
        .extension()
        .and_then(|e| e.to_str())
        .map(|s| s.to_ascii_lowercase())
        .as_deref()
    {
        Some("ass") => "ass",
        Some("ssa") => "ssa",
        Some("vtt") => "vtt",
        Some("sub") => "sub",
        _ => "srt",
    }
}

fn build_portable_preference(pref: &TrackPreference) -> TrackPreference {
    let portable_mode = match pref.subtitle_mode.as_deref() {
        Some(m @ ("off" | "embedded" | "external" | "local")) => Some(m.to_string()),
        _ => None,
    };
    let keep_sub_metadata = portable_mode.as_deref() != Some("file");
    TrackPreference {
        audio_track_id: pref.audio_track_id,
        audio_language: pref.audio_language.clone(),
        subtitle_track_id: if keep_sub_metadata { pref.subtitle_track_id } else { None },
        subtitle_track_index: if keep_sub_metadata { pref.subtitle_track_index } else { None },
        subtitle_track_title: if keep_sub_metadata { pref.subtitle_track_title.clone() } else { None },
        subtitle_language: if keep_sub_metadata { pref.subtitle_language.clone() } else { None },
        subtitle_offset: pref.subtitle_offset,
        subtitle_mode: portable_mode,
        subtitle_url: None,
        subtitle_source: if keep_sub_metadata { pref.subtitle_source.clone() } else { None },
        subtitle_name: None,
        subtitle_release_name: None,
        subtitle_path: None,
    }
}

impl TrackPreferencesManager {
    pub fn new(app_data_dir: PathBuf) -> Self {
        let file_path = app_data_dir.join("track_preferences.json");
        let saved_subs_dir = app_data_dir.join("saved_subtitles");
        let data = if file_path.exists() {
            let content = fs::read_to_string(&file_path).unwrap_or_default();
            serde_json::from_str(&content).unwrap_or_default()
        } else {
            PreferencesData::default()
        };

        Self {
            file_path,
            saved_subs_dir,
            data: Arc::new(RwLock::new(data)),
        }
    }

    fn persist_subtitle_copy(
        &self,
        item_key: &str,
        source_path: &str,
        discriminator: &str,
    ) -> Option<String> {
        let trimmed = source_path.trim();
        if trimmed.is_empty() || trimmed.starts_with("content://") {
            return None;
        }
        let src = Path::new(trimmed);
        let meta = fs::metadata(src).ok()?;
        if !meta.is_file() || meta.len() == 0 || meta.len() > MAX_SAVED_SUBTITLE_BYTES {
            return None;
        }

        if src.starts_with(&self.saved_subs_dir) {
            return Some(src.to_string_lossy().to_string());
        }
        if let (Ok(canon_src), Ok(canon_dir)) = (src.canonicalize(), self.saved_subs_dir.canonicalize()) {
            if canon_src.starts_with(&canon_dir) {
                return Some(src.to_string_lossy().to_string());
            }
        }

        fs::create_dir_all(&self.saved_subs_dir).ok()?;
        let ext = subtitle_extension_from_path(src);
        let hash = fnv1a_64(&format!("{item_key}|{discriminator}"));
        let dest = self.saved_subs_dir.join(format!("sub_{hash:016x}.{ext}"));

        if src != dest {
            fs::copy(src, &dest).ok()?;
        }

        self.prune_saved_subtitles(&dest);
        Some(dest.to_string_lossy().to_string())
    }

    fn prune_saved_subtitles(&self, keep: &Path) {
        let Ok(entries) = fs::read_dir(&self.saved_subs_dir) else {
            return;
        };
        let mut files: Vec<(PathBuf, SystemTime)> = entries
            .flatten()
            .filter_map(|entry| {
                let path = entry.path();
                if path == keep {
                    return None;
                }
                let meta = entry.metadata().ok()?;
                if !meta.is_file() {
                    return None;
                }
                let modified = meta.modified().unwrap_or(SystemTime::UNIX_EPOCH);
                Some((path, modified))
            })
            .collect();

        let max_others = MAX_SAVED_SUBTITLE_FILES.saturating_sub(1);
        if files.len() <= max_others {
            return;
        }
        files.sort_by_key(|(_, modified)| *modified);
        let remove_count = files.len() - max_others;
        for (path, _) in files.into_iter().take(remove_count) {
            let _ = fs::remove_file(path);
        }
    }

    pub async fn save_preference(
        &self,
        magnet_link: String,
        file_index: Option<usize>,
        season: Option<u32>,
        episode: Option<u32>,
        mut preference: TrackPreference,
    ) -> TrackPreference {
        let item_key = make_item_key(&magnet_link, file_index, season, episode);
        if matches!(preference.subtitle_mode.as_deref(), Some("external" | "file")) {
            if let Some(ref src) = preference.subtitle_path {
                let discriminator = preference.subtitle_url.as_deref().unwrap_or(src.as_str());
                if let Some(saved) = self.persist_subtitle_copy(&item_key, src, discriminator) {
                    preference.subtitle_path = Some(saved);
                }
            }
        }

        let mut data = self.data.write().await;
        data.items.insert(item_key, preference.clone());
        let portable = build_portable_preference(&preference);
        data.torrents.insert(magnet_link, portable);

        if let Some(parent) = self.file_path.parent() {
            let _ = fs::create_dir_all(parent);
        }
        if let Ok(content) = serde_json::to_string_pretty(&*data) {
            let _ = fs::write(&self.file_path, content);
        }

        preference
    }

    pub async fn get_preference(
        &self,
        magnet_link: &str,
        file_index: Option<usize>,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Option<TrackPreference> {
        let data = self.data.read().await;
        let item_key = make_item_key(magnet_link, file_index, season, episode);
        let mut pref = data.items.get(&item_key).cloned().or_else(|| {
            data.torrents.get(magnet_link).cloned().or_else(|| {
                let target_id = torrent_identity(magnet_link);
                data.torrents
                    .iter()
                    .find(|(k, _)| torrent_identity(k) == target_id)
                    .map(|(_, v)| v.clone())
            })
        })?;

        if let Some(ref p) = pref.subtitle_path {
            if !p.starts_with("content://") && !Path::new(p).exists() {
                pref.subtitle_path = None;
            }
        }

        Some(pref)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn temp_test_dir(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "magnolia_track_prefs_{name}_{}_{}",
            std::process::id(),
            SystemTime::now()
                .duration_since(SystemTime::UNIX_EPOCH)
                .unwrap_or_default()
                .as_nanos()
        ));
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[tokio::test]
    async fn exact_resume_caches_external_subtitle_and_survives_temp_deletion() {
        let dir = temp_test_dir("exact_resume");
        let tmp_sub = dir.join("magnolia_sub_12345.srt");
        fs::write(&tmp_sub, "1\n00:00:01,000 --> 00:00:02,000\nHola\n").unwrap();

        let mgr = TrackPreferencesManager::new(dir.clone());
        let magnet = "magnet:?xt=urn:btih:AABBCCDD11223344556677889900AABBCCDD1122&dn=Movie".to_string();
        let saved = mgr
            .save_preference(
                magnet.clone(),
                Some(0),
                None,
                None,
                TrackPreference {
                    audio_track_id: Some(1),
                    audio_language: Some("eng".into()),
                    subtitle_track_id: None,
                    subtitle_track_index: None,
                    subtitle_track_title: None,
                    subtitle_language: Some("es".into()),
                    subtitle_offset: Some(0.5),
                    subtitle_mode: Some("external".into()),
                    subtitle_url: Some("https://example.com/sub/999.srt".into()),
                    subtitle_source: Some("OpenSubtitles".into()),
                    subtitle_name: Some("Spanish [OpenSubtitles]".into()),
                    subtitle_release_name: Some("Movie.2025.WEB".into()),
                    subtitle_path: Some(tmp_sub.to_string_lossy().to_string()),
                },
            )
            .await;

        let cached_path = saved.subtitle_path.clone().expect("cached subtitle path");
        assert!(cached_path.contains("saved_subtitles"));
        assert!(Path::new(&cached_path).exists());

        // Delete original temp file and reload manager from disk.
        fs::remove_file(&tmp_sub).unwrap();
        let reloaded = TrackPreferencesManager::new(dir.clone());
        let restored = reloaded
            .get_preference(&magnet, Some(0), None, None)
            .await
            .expect("restored preference");

        assert_eq!(restored.subtitle_mode.as_deref(), Some("external"));
        assert_eq!(restored.subtitle_url.as_deref(), Some("https://example.com/sub/999.srt"));
        assert_eq!(restored.subtitle_source.as_deref(), Some("OpenSubtitles"));
        assert_eq!(restored.subtitle_name.as_deref(), Some("Spanish [OpenSubtitles]"));
        assert_eq!(restored.subtitle_path.as_deref(), Some(cached_path.as_str()));

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn season_pack_isolates_urls_and_paths_per_episode_while_inheriting_defaults() {
        let dir = temp_test_dir("season_pack");
        let tmp_sub = dir.join("ep1.srt");
        fs::write(&tmp_sub, "1\n00:00:01,000 --> 00:00:02,000\nEp1\n").unwrap();

        let mgr = TrackPreferencesManager::new(dir.clone());
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=ShowS01".to_string();
        mgr.save_preference(
            magnet.clone(),
            Some(0),
            Some(1),
            Some(1),
            TrackPreference {
                audio_track_id: Some(2),
                audio_language: Some("jpn".into()),
                subtitle_language: Some("es".into()),
                subtitle_offset: Some(-0.4),
                subtitle_mode: Some("external".into()),
                subtitle_url: Some("https://example.com/s01e01.srt".into()),
                subtitle_source: Some("SubDL".into()),
                subtitle_name: Some("Spanish S01E01".into()),
                subtitle_path: Some(tmp_sub.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await;

        // Resuming S01E01 gives the exact URL and cached path.
        let ep1 = mgr
            .get_preference(&magnet, Some(0), Some(1), Some(1))
            .await
            .expect("ep1 pref");
        assert_eq!(ep1.subtitle_url.as_deref(), Some("https://example.com/s01e01.srt"));
        assert!(ep1.subtitle_path.is_some());

        // Moving to S01E02 inherits audio, mode, language, source, and offset without S01E01's URL/path.
        let ep2 = mgr
            .get_preference(&magnet, Some(1), Some(1), Some(2))
            .await
            .expect("ep2 inherited pref");
        assert_eq!(ep2.subtitle_mode.as_deref(), Some("external"));
        assert_eq!(ep2.subtitle_language.as_deref(), Some("es"));
        assert_eq!(ep2.subtitle_source.as_deref(), Some("SubDL"));
        assert_eq!(ep2.audio_track_id, Some(2));
        assert_eq!(ep2.subtitle_offset, Some(-0.4));
        assert_eq!(ep2.subtitle_url, None);
        assert_eq!(ep2.subtitle_path, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn explicit_off_mode_persists_across_reloads() {
        let dir = temp_test_dir("explicit_off");
        let mgr = TrackPreferencesManager::new(dir.clone());
        let magnet = "magnet:?xt=urn:btih:ffffffffffffffffffffffffffffffffffffffff".to_string();

        mgr.save_preference(
            magnet.clone(),
            Some(0),
            None,
            None,
            TrackPreference {
                audio_track_id: Some(1),
                subtitle_mode: Some("off".into()),
                ..Default::default()
            },
        )
        .await;

        let reloaded = TrackPreferencesManager::new(dir.clone());
        let restored = reloaded
            .get_preference(&magnet, Some(0), None, None)
            .await
            .expect("off pref");
        assert_eq!(restored.subtitle_mode.as_deref(), Some("off"));
        assert_eq!(restored.subtitle_track_id, None);
        assert_eq!(restored.subtitle_language, None);

        let _ = fs::remove_dir_all(&dir);
    }

    #[tokio::test]
    async fn legacy_json_deserializes_and_clears_missing_path() {
        let dir = temp_test_dir("legacy_and_missing");
        let legacy_json = r#"{
  "torrents": {
    "magnet:?xt=urn:btih:1111111111111111111111111111111111111111": {
      "audio_track_id": 1,
      "audio_language": "eng",
      "subtitle_track_id": 2,
      "subtitle_language": null,
      "subtitle_offset": 0.25
    }
  }
}"#;
        fs::write(dir.join("track_preferences.json"), legacy_json).unwrap();
        let mgr = TrackPreferencesManager::new(dir.clone());
        let restored = mgr
            .get_preference(
                "magnet:?xt=urn:btih:1111111111111111111111111111111111111111&dn=SameHash",
                Some(0),
                None,
                None,
            )
            .await
            .expect("legacy pref by btih");
        assert_eq!(restored.audio_track_id, Some(1));
        assert_eq!(restored.subtitle_track_id, Some(2));
        assert_eq!(restored.subtitle_mode, None);

        // Saving with a deleted path must yield subtitle_path = None on read.
        let missing_sub = dir.join("gone.srt");
        let magnet = "magnet:?xt=urn:btih:2222222222222222222222222222222222222222".to_string();
        mgr.save_preference(
            magnet.clone(),
            Some(0),
            None,
            None,
            TrackPreference {
                subtitle_mode: Some("file".into()),
                subtitle_path: Some(missing_sub.to_string_lossy().to_string()),
                ..Default::default()
            },
        )
        .await;
        let check = mgr.get_preference(&magnet, Some(0), None, None).await.unwrap();
        assert_eq!(check.subtitle_path, None);

        let _ = fs::remove_dir_all(&dir);
    }
}
