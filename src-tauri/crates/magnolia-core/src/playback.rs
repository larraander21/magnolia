//! deciding what to play, from which torrent file, and where to start.

use serde::{Deserialize, Serialize};

use crate::extensions::runtime::DebridListContext;
use crate::extensions::LoadedExtension;
use crate::files::{self, MediaFile};
use crate::search::{parse_release, ranking};
use crate::watch_state;
use crate::Core;

/// the video files of a torrent. `handle_id` is the local torrent handle, or
/// none when a debrid service will stream it instead.
#[derive(Debug, Clone, Serialize)]
pub struct TorrentFiles {
    pub handle_id: Option<usize>,
    pub files: Vec<MediaFile>,
}

#[derive(Debug, Clone, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct PlaybackRequest {
    pub media_id: u32,
    pub media_type: String,
    #[serde(default)]
    pub season: Option<u32>,
    #[serde(default)]
    pub episode: Option<u32>,
    pub magnet_link: String,
    pub file_index: usize,
    #[serde(default)]
    pub file_name: Option<String>,
    /// a handle from an earlier `torrent_files` call, reused instead of adding the torrent again
    #[serde(default)]
    pub handle_id: Option<usize>,
}

/// everything the player needs to start.
#[derive(Debug, Clone, Serialize)]
pub struct PlaybackPlan {
    pub handle_id: Option<usize>,
    pub file_index: usize,
    pub file_name: Option<String>,
    pub magnet_link: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub initial_timestamp: f64,
}

fn tracking_slot(media_type: &str, season: Option<u32>, episode: Option<u32>) -> (u32, u32) {
    // movies are tracked as season 0, episode 0
    if media_type == "movie" {
        (0, 0)
    } else {
        (season.unwrap_or(0), episode.unwrap_or(0))
    }
}

impl Core {
    /// the debrid extension chosen as streaming client, or none for the built-in torrent pipeline.
    pub async fn streaming_client(&self) -> Option<LoadedExtension> {
        let client_id = self.settings.get().await.streaming_client;
        if client_id == "builtin" {
            return None;
        }
        match self.extensions.get(&client_id).await {
            Some(ext) if ext.enabled && ext.manifest.ext_type == "debrid" => Some(ext),
            _ => {
                log::warn!("streaming client '{}' unavailable, falling back to built-in", client_id);
                None
            }
        }
    }

    /// lists the video files of a magnet, through the debrid client when one is
    /// active, otherwise by resolving its metadata with librqbit.
    pub async fn torrent_files(
        &self,
        magnet_link: &str,
        season: Option<u32>,
        episode: Option<u32>,
        media_type: Option<String>,
    ) -> Result<TorrentFiles, String> {
        if let Some(debrid) = self.streaming_client().await {
            let ctx = DebridListContext {
                magnet: magnet_link.to_string(),
                season,
                episode,
                media_type,
            };
            let listed = self.extensions.list_debrid_files(&debrid.id, ctx).await?;
            let files = listed
                .into_iter()
                .filter(|f| files::is_video_file(&f.path) || files::is_video_file(&f.name))
                .map(|f| {
                    let path = if f.path.is_empty() { f.name.clone() } else { f.path };
                    let name = files::base_name(&f.name).to_string();
                    MediaFile {
                        index: f.index.max(0) as usize,
                        name,
                        size: f.size,
                        path,
                    }
                })
                .collect();
            return Ok(TorrentFiles { handle_id: None, files });
        }

        let handle_id = self
            .torrents
            .add_torrent(magnet_link.to_string())
            .await
            .map_err(|e| e.to_string())?;
        let info = self.torrents.get_torrent_info(handle_id).await.map_err(|e| e.to_string())?;
        let files = info
            .files
            .into_iter()
            .map(|f| MediaFile {
                index: f.index,
                name: f.name,
                size: f.size,
                path: f.path,
            })
            .collect();
        Ok(TorrentFiles {
            handle_id: Some(handle_id),
            files,
        })
    }

    /// finds the requested episode in a torrent and remembers it. for season
    /// packs every other numbered episode is remembered too. none means the
    /// user has to pick the file by hand.
    pub async fn auto_assign_files(
        &self,
        show_id: u32,
        media_type: &str,
        season: u32,
        episode: u32,
        magnet_link: &str,
        files: &[MediaFile],
        episode_title: Option<&str>,
        torrent_name: Option<&str>,
    ) -> Option<MediaFile> {
        let videos: Vec<MediaFile> = files
            .iter()
            .filter(|f| files::is_video_file(f.full_path()))
            .cloned()
            .collect();
        if videos.is_empty() {
            return None;
        }

        // anime files follow anilist's numbering, and one file can hold several tmdb episodes
        let numbering = self.anime_db.numbering(show_id).filter(|_| media_type == "tv");
        if let Some(numbering) = numbering {
            if let Some(matched) = self
                .auto_assign_anime_files(show_id, season, episode, magnet_link, &videos, &numbering)
                .await
            {
                return Some(matched);
            }
        }

        let is_movie = media_type == "movie";
        let picked_pos = files::pick_media_file(
            &videos,
            &files::PickOptions {
                media_type: Some(media_type),
                season: (!is_movie && season > 0).then_some(season),
                episode: (!is_movie && episode > 0).then_some(episode),
                episode_title,
                torrent_name,
                file_id: None,
                file_name: None,
                allow_largest_fallback: false,
            },
        )?;
        let matched = videos[picked_pos].clone();
        let (slot_season, slot_episode) = tracking_slot(media_type, Some(season), Some(episode));

        self.selections
            .save_selection_with_name(
                show_id,
                slot_season,
                slot_episode,
                magnet_link.to_string(),
                matched.index,
                Some(matched.full_path().to_string()),
            )
            .await;

        if !is_movie && videos.len() > 1 {
            let has_large_videos = videos.iter().any(|f| {
                !files::is_junk_path(f.full_path()) && f.size >= files::MIN_REAL_VIDEO_BYTES
            });
            let mut by_ep: std::collections::HashMap<(u32, u32), (u64, usize, String)> =
                std::collections::HashMap::new();
            for f in videos.iter().filter(|f| f.index != matched.index) {
                let full = f.full_path();
                if files::is_junk_path(full) {
                    continue;
                }
                if has_large_videos && f.size > 0 && f.size < files::MIN_REAL_VIDEO_BYTES {
                    continue;
                }
                for (s, e) in files::parse_episode_entries(full, season) {
                    // Never let another file in the pack overwrite the matched episode
                    if s == season && e == episode {
                        continue;
                    }
                    by_ep
                        .entry((s, e))
                        .and_modify(|best| {
                            if f.size > best.0 {
                                *best = (f.size, f.index, full.to_string());
                            }
                        })
                        .or_insert_with(|| (f.size, f.index, full.to_string()));
                }
            }
            let batch: Vec<(u32, u32, String, usize, Option<String>)> = by_ep
                .into_iter()
                .map(|((s, e), (_, idx, name))| (s, e, magnet_link.to_string(), idx, Some(name)))
                .collect();
            if !batch.is_empty() {
                log::info!("auto-assigned {} more episodes from {}", batch.len(), magnet_link);
                self.selections.save_multiple_selections_with_names(show_id, batch).await;
            }
        }

        Some(matched)
    }

    /// `auto_assign_files` in anilist's numbering: a file named "- 13" holds every tmdb
    /// episode mapped to anilist episode 13. none when no file matches the requested one.
    async fn auto_assign_anime_files(
        &self,
        show_id: u32,
        season: u32,
        episode: u32,
        magnet_link: &str,
        videos: &[MediaFile],
        numbering: &crate::anime_db::ShowNumbering,
    ) -> Option<MediaFile> {
        let wanted = numbering.get(season, episode)?;
        let layout = self.anime_layout(show_id, numbering).await.unwrap_or_default();
        let clean_videos: Vec<&MediaFile> = videos
            .iter()
            .filter(|f| !files::is_junk_path(f.full_path()))
            .collect();
        let pool: Vec<MediaFile> = if clean_videos.is_empty() {
            videos.to_vec()
        } else {
            clean_videos.into_iter().cloned().collect()
        };

        let releases: Vec<_> = pool
            .iter()
            .map(|f| parse_release(files::base_name(f.full_path())))
            .collect();
        let holds = |i: usize, m: &crate::anime_db::MappedEpisode| {
            let file_name = files::base_name(pool[i].full_path());
            ranking::anime_match(&releases[i], file_name, &m.anime, (m.season, m.episode), &layout)
                == ranking::MatchKind::Exact
        };
        let matched = match pool.as_slice() {
            [only] => only.clone(),
            _ => (0..pool.len())
                .filter(|&i| holds(i, wanted))
                .max_by_key(|&i| pool[i].size)
                .map(|i| pool[i].clone())?,
        };

        let mut batch: Vec<(u32, u32, String, usize, Option<String>)> = numbering
            .group(season, episode)
            .into_iter()
            .map(|(s, e)| {
                (
                    s,
                    e,
                    magnet_link.to_string(),
                    matched.index,
                    Some(matched.full_path().to_string()),
                )
            })
            .collect();
        if pool.len() > 1 {
            for (i, file) in pool.iter().enumerate().filter(|(_, f)| f.index != matched.index) {
                batch.extend(
                    numbering
                        .episodes
                        .iter()
                        .filter(|m| holds(i, m))
                        .map(|m| {
                            (
                                m.season,
                                m.episode,
                                magnet_link.to_string(),
                                file.index,
                                Some(file.full_path().to_string()),
                            )
                        }),
                );
            }
        }
        log::info!(
            "auto-assigned {} tmdb episodes by anime numbering from {}",
            batch.len(),
            magnet_link
        );
        self.selections.save_multiple_selections_with_names(show_id, batch).await;
        Some(matched)
    }

    /// readies a chosen torrent file for the player. if the torrent can't be
    /// added its saved selection is dropped, so the next play asks for a new source.
    pub async fn prepare_playback(&self, req: PlaybackRequest) -> Result<PlaybackPlan, String> {
        let is_movie = req.media_type == "movie";
        let (season, episode) = if is_movie { (None, None) } else { (req.season, req.episode) };
        // a split anime episode plays, resumes and records as the first tmdb episode of its file
        let (season, episode) = match (season, episode) {
            (Some(s), Some(e)) => {
                let first = self.episode_group(req.media_id, &req.media_type, s, e)[0];
                (Some(first.0), Some(first.1))
            }
            other => other,
        };

        let handle_id = match req.handle_id {
            Some(id) => Some(id),
            // a debrid client streams remotely from the magnet, so it needs no local handle
            None if self.streaming_client().await.is_some() => None,
            None => match self.torrents.add_torrent(req.magnet_link.clone()).await {
                Ok(id) => Some(id),
                Err(e) => {
                    if let (Some(s), Some(ep)) = (season, episode) {
                        self.selections.remove_selection(req.media_id, s, ep).await;
                    }
                    return Err(e.to_string());
                }
            },
        };

        // the player opens and prepares the stream next; starting the file now saves that wait
        if handle_id.is_some() {
            self.warm_torrent(req.magnet_link.clone(), req.file_index);
        }

        let progress = self.watch_progress.get_entry(req.media_id, &req.media_type).await;
        Ok(PlaybackPlan {
            handle_id,
            file_index: req.file_index,
            file_name: req.file_name,
            magnet_link: req.magnet_link,
            season,
            episode,
            initial_timestamp: watch_state::initial_timestamp(progress.as_ref(), is_movie, season, episode),
        })
    }

    /// starts the remembered torrent file of an episode (or movie) that is likely to be
    /// played soon, like the one the details view offers to resume, so play finds its peers
    /// connected and its start downloaded. nothing happens when no torrent was picked for it.
    pub async fn warm_up_playback(&self, media_id: u32, media_type: &str, season: Option<u32>, episode: Option<u32>) {
        if self.streaming_client().await.is_some() {
            return;
        }
        let (slot_season, slot_episode) = tracking_slot(media_type, season, episode);
        if let Some(saved) = self.selections.get_selection(media_id, slot_season, slot_episode).await {
            self.warm_torrent(saved.magnet_link, saved.file_index);
        }
    }

    fn warm_torrent(&self, magnet_link: String, file_index: usize) {
        let torrents = self.torrents.clone();
        tokio::spawn(async move {
            if let Err(e) = torrents.warm(&magnet_link, file_index).await {
                log::warn!("warming {} failed: {:#}", magnet_link, e);
            }
        });
    }

    /// plays an episode (or movie) straight from its remembered torrent file.
    /// none when nothing was picked for it yet.
    pub async fn prepare_saved_playback(
        &self,
        media_id: u32,
        media_type: &str,
        season: Option<u32>,
        episode: Option<u32>,
    ) -> Result<Option<PlaybackPlan>, String> {
        let (slot_season, slot_episode) = tracking_slot(media_type, season, episode);
        let Some(saved) = self.selections.get_selection(media_id, slot_season, slot_episode).await else {
            return Ok(None);
        };
        self.prepare_playback(PlaybackRequest {
            media_id,
            media_type: media_type.to_string(),
            season,
            episode,
            magnet_link: saved.magnet_link,
            file_index: saved.file_index,
            file_name: saved.file_name,
            handle_id: None,
        })
        .await
        .map(Some)
    }

    /// continues a title from its saved progress without opening its details.
    /// none when the details view has to decide, e.g. a finished episode means
    /// the next one is up and only the details know the season layout.
    pub async fn plan_quick_play(&self, media_id: u32, media_type: &str) -> Result<Option<PlaybackPlan>, String> {
        if media_type == "movie" {
            return self.prepare_saved_playback(media_id, media_type, None, None).await;
        }
        let progress = self.watch_progress.get_entry(media_id, media_type).await;
        if progress.as_ref().is_some_and(|p| p.is_watched()) {
            return Ok(None);
        }
        let (season, episode) = progress.and_then(|p| p.episode()).unwrap_or((1, 1));
        self.prepare_saved_playback(media_id, media_type, Some(season), Some(episode)).await
    }
}
