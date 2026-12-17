//! Picking and matching video files inside torrents and debrid listings.
//!
//! Ported closely from VyseTV's `ParseTorrentTitle`, `DebridMediaMatcher`, and
//! `pickTorrentFile` so movies, single episodes, season packs, multi-season
//! folder packs, multi-episode files, and anime releases match reliably.

use regex::Regex;
use serde::{Deserialize, Serialize};
use std::sync::OnceLock;

const VIDEO_EXTENSIONS: &[&str] = &[
    ".mkv", ".mp4", ".m4v", ".avi", ".webm", ".mov", ".ts", ".m2ts", ".wmv", ".flv", ".mpg",
    ".mpeg",
];

/// Minimum size (25 MB) for a file to be considered a full episode or movie
/// when other larger video files are present (mirrors VyseTV).
pub const MIN_REAL_VIDEO_BYTES: u64 = 25 * 1024 * 1024;

/// Score threshold above which a file is considered a confident episode match
/// (matches VyseTV's `isFileMatch` / `_sureScore = 500.0`).
const SURE_SCORE: f64 = 500.0;
const JUNK_SCORE: f64 = -1000.0;

pub fn is_video_file(name: &str) -> bool {
    let lower = name.trim().to_ascii_lowercase();
    VIDEO_EXTENSIONS.iter().any(|ext| lower.ends_with(ext))
}

/// A playable file inside a torrent, from librqbit or a debrid service.
/// `index` is what the streaming side wants back when this file is played.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct MediaFile {
    pub index: usize,
    pub name: String,
    #[serde(default)]
    pub size: u64,
    #[serde(default)]
    pub path: String,
}

impl MediaFile {
    /// Returns the full relative path reported by the source when present, or
    /// falls back to the basename.
    pub fn full_path(&self) -> &str {
        if !self.path.is_empty() {
            &self.path
        } else {
            &self.name
        }
    }
}

/// Last path component.
pub fn base_name(name: &str) -> &str {
    name.rsplit(&['/', '\\'][..]).next().unwrap_or(name)
}

/// Normalizes multiplication characters often seen in Russian/international torrents.
pub fn normalize_torrent_title(title: &str) -> String {
    title
        .replace('×', "x")
        .replace('✕', "x")
        .replace('✖', "x")
        .replace('Х', "x")
        .replace('х', "x")
}

/// Returns `true` for samples, trailers, extras, featurettes, deleted scenes,
/// behind-the-scenes clips, creditless OP/ED, teasers, and promos.
pub fn is_junk_path(raw_path: &str) -> bool {
    let normalized = raw_path.replace('\\', "/");
    let lower = normalized.to_ascii_lowercase();
    if lower.ends_with(".sample") || lower.contains("sample.") {
        return true;
    }

    struct JunkRegexes {
        strict: Regex,
        soft: Regex,
        explicit_ep: Regex,
    }
    static RE: OnceLock<JunkRegexes> = OnceLock::new();
    let re = RE.get_or_init(|| JunkRegexes {
        strict: Regex::new(
            r"(?i)(?:^|[/\s._\-\[\(])(?:samples?|trailers?|extras?|bonus|featurettes?|deleted[._ -]scenes?|behind[._ -]the[._ -]scenes|teasers?|promos?|ncop\d*|nced\d*|creditless)(?:$|[/\s._\-\]\)\.])",
        )
        .unwrap(),
        // Preview/interview clips are common extras, but if the filename itself has an explicit
        // SxxEyy or NxNN tag then it's probably the episode title (e.g. "S01E05 - The Interview.mkv").
        soft: Regex::new(r"(?i)(?:^|[/\s._\-\[\(])(?:previews?|interviews?)(?:$|[/\s._\-\]\)\.])")
            .unwrap(),
        explicit_ep: Regex::new(r"(?i)(?:S\d{1,2}[\s._-]*E\d{1,4}|\b\d{1,2}x\d{1,4}\b)").unwrap(),
    });

    if re.strict.is_match(&lower) {
        return true;
    }
    if re.soft.is_match(&lower) && !re.explicit_ep.is_match(base_name(&normalized)) {
        return true;
    }
    false
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ParsedPath {
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub episode_range: Option<(u32, u32)>,
}

#[derive(Debug, Clone, Default)]
struct SegmentParse {
    season: Option<u32>,
    episode: Option<u32>,
    episode_range: Option<(u32, u32)>,
    is_season_range: bool,
}

fn has_unit_token(tail: &str, token: &str) -> bool {
    tail.strip_prefix(token)
        .is_some_and(|rest| rest.chars().next().map_or(true, |c| !c.is_ascii_alphabetic()))
}

fn is_ignored_number(n: u32, after: &str) -> bool {
    let raw_lower = after.to_ascii_lowercase();
    if has_unit_token(&raw_lower, "p") || has_unit_token(&raw_lower, "i") {
        return true;
    }
    let trimmed_lower = after.trim_start_matches([' ', '.', '_', '-']).to_ascii_lowercase();
    for unit in ["bit", "bits", "fps", "khz", "hz", "mb", "gb"] {
        if has_unit_token(&trimmed_lower, unit) {
            return true;
        }
    }
    matches!(n, 264 | 265 | 480 | 576 | 720 | 1080 | 2160) || (1900..=2099).contains(&n)
}

struct SegmentRegexes {
    season_range_s: Regex,
    season_range_word: Regex,
    // Season
    s_tag_with_ep: Regex,
    s_cross_ep: Regex,
    s_cross_all: Regex,
    s_word: Regex,
    s_sezon_post: Regex,
    s_bare: Regex,
    bracket_pair: Regex,
    // Episode
    ep_se: Regex,
    ep_cross: Regex,
    ep_word: Regex,
    ep_ru: Regex,
    ep_bare_e: Regex,
    ep_dash: Regex,
    ep_leading: Regex,
    ep_bare_file: Regex,
    ep_bracket_single: Regex,
    ep_delimited: Regex,
    // Ranges
    range_se: Regex,
    range_cross: Regex,
    range_e: Regex,
    range_word: Regex,
    range_plain: Regex,
}

fn segment_regexes() -> &'static SegmentRegexes {
    static RE: OnceLock<SegmentRegexes> = OnceLock::new();
    RE.get_or_init(|| SegmentRegexes {
        season_range_s: Regex::new(
            r"(?i)(?:^|[^a-z0-9])S\d{1,2}\s*[-&+~]\s*S?\d{1,2}(?:$|[^a-z0-9])",
        )
        .unwrap(),
        season_range_word: Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:seasons?|saisons?|temporadas?)\s*\d{1,2}\s*(?:-|to|&)\s*\d{1,2}(?:$|[^0-9])",
        )
        .unwrap(),
        s_tag_with_ep: Regex::new(r"(?i)(?:^|[^a-z0-9])S(\d{1,2})[\s._-]*E\d{1,5}(?:$|[^0-9])")
            .unwrap(),
        s_cross_ep: Regex::new(r"(?i)(?:^|[^0-9])(\d{1,2})x\d{1,5}(?:$|[^0-9])").unwrap(),
        s_cross_all: Regex::new(r"(?i)(?:^|[^0-9])(\d{1,2})xall(?:$|[^a-z0-9])").unwrap(),
        s_word: Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:season|saison|temporada|series|sezon|сезон)[\s._-]*(\d{1,2})(?:$|[^0-9])",
        )
        .unwrap(),
        s_sezon_post: Regex::new(r"(?i)(?:^|[^0-9])(\d{1,2})[\s._-]*(?:sezon|сезон)(?:$|[^a-z])")
            .unwrap(),
        s_bare: Regex::new(r"(?i)(?:^|[^a-z0-9])S(\d{1,2})(?:$|[^0-9])").unwrap(),
        bracket_pair: Regex::new(r"\[(\d{1,2})([._ -])(\d{1,3})\]").unwrap(),

        ep_se: Regex::new(r"(?i)(?:^|[^a-z0-9])S\d{1,2}[\s._-]*E(\d{1,5})(?:v\d+)?(?:$|[^0-9])")
            .unwrap(),
        ep_cross: Regex::new(r"(?i)(?:^|[^0-9])\d{1,2}x(\d{1,5})(?:v\d+)?(?:$|[^0-9])").unwrap(),
        ep_word: Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:[ée]p(?:isode)?|cap(?:[ií]tulo)?)[\s._-]*(\d{1,5})(?:$|[^0-9])",
        )
        .unwrap(),
        ep_ru: Regex::new(r"(?i)(?:^|[^0-9])(\d{1,4})[\s._|-]*серия|серия[\s._|-]*(\d{1,4})(?:$|[^0-9])")
            .unwrap(),
        ep_bare_e: Regex::new(
            r"(?i)(?:^|[^0-9a-zA-Z])E(\d{1,5})(?:v\d+)?(?:$|[^0-9a-zA-Z])",
        )
        .unwrap(),
        ep_dash: Regex::new(
            r"(?i)(?:^|[\s._\)\]])[-–]\s*0*(\d{1,4})(?:v\d+)?(?:$|[\s._\-\[\(\)\]–])",
        )
        .unwrap(),
        ep_leading: Regex::new(r"^\s*0*(\d{1,4})(?:v\d+)?[\s._-]+(?:[-–]\s*)?[a-zA-Z]").unwrap(),
        ep_bare_file: Regex::new(r"^\s*0*(\d{1,4})(?:v\d+)?\.[a-zA-Z0-9]{2,5}$").unwrap(),
        ep_bracket_single: Regex::new(r"\[0*(\d{1,3})(?:v\d+)?\]").unwrap(),
        ep_delimited: Regex::new(r"[-\[\s]0*(\d{2,3})[-\]\s]").unwrap(),

        range_se: Regex::new(
            r"(?i)(?:^|[^a-z0-9])S\d{1,2}[\s._-]*E(\d{1,4})[\s._x\-+~]+E?(\d{1,4})(?:$|[^0-9])",
        )
        .unwrap(),
        range_cross: Regex::new(
            r"(?i)(?:^|[^0-9])\d{1,2}x(\d{1,4})[\s._x\-+~]+(?:\d{1,2}x)?(\d{1,4})(?:$|[^0-9])",
        )
        .unwrap(),
        range_e: Regex::new(
            r"(?i)(?:^|[^0-9a-zA-Z])E(\d{1,4})[\s._x\-+~]+E?(\d{1,4})(?:$|[^0-9])",
        )
        .unwrap(),
        range_word: Regex::new(
            r"(?i)(?:^|[^a-z0-9])(?:[ée]p(?:isode)?|cap(?:[ií]tulo)?)[\s._-]*(\d{1,4})[\s._\-+~]+(?:[ée]p(?:isode)?|cap(?:[ií]tulo)?)?[\s._-]*(\d{1,4})(?:$|[^0-9])",
        )
        .unwrap(),
        range_plain: Regex::new(r"(?:^|[\s._\[])0*(\d{1,4})\s*[-–~]\s*0*(\d{1,4})(?:$|[\s._\]\)])")
            .unwrap(),
    })
}

fn parse_segment(raw: &str) -> SegmentParse {
    let title = normalize_torrent_title(raw);
    let r = segment_regexes();

    let is_season_range = r.season_range_s.is_match(&title) || r.season_range_word.is_match(&title);

    let bracket_pair = r.bracket_pair.captures(&title).and_then(|c| {
        let s: u32 = c[1].parse().ok()?;
        let sep = &c[2];
        let e: u32 = c[3].parse().ok()?;
        // Avoid misreading audio channels like [5.1] or [2.0].
        if sep == "." && matches!((s, e), (2, 0) | (5, 1) | (6, 1) | (7, 1)) {
            return None;
        }
        if s > 0 && s <= 40 && e > 0 {
            Some((s, e))
        } else {
            None
        }
    });

    let season = if let Some(c) = r.s_tag_with_ep.captures(&title) {
        c[1].parse().ok()
    } else if let Some(c) = r.s_cross_ep.captures(&title) {
        c[1].parse().ok()
    } else if let Some(c) = r.s_cross_all.captures(&title) {
        c[1].parse().ok()
    } else if let Some(c) = r.s_word.captures(&title) {
        c[1].parse().ok()
    } else if let Some(c) = r.s_sezon_post.captures(&title) {
        c[1].parse().ok()
    } else if !is_season_range {
        r.s_bare
            .captures(&title)
            .and_then(|c| c[1].parse().ok())
            .or_else(|| bracket_pair.map(|(s, _)| s))
    } else {
        bracket_pair.map(|(s, _)| s)
    };

    let parse_ep_cap = |re: &Regex| -> Option<u32> {
        re.captures(&title)
            .and_then(|c| c[1].parse::<u32>().ok())
            .filter(|&e| e > 0)
    };

    let mut episode = parse_ep_cap(&r.ep_se)
        .or_else(|| parse_ep_cap(&r.ep_cross))
        .or_else(|| parse_ep_cap(&r.ep_word))
        .or_else(|| {
            r.ep_ru.captures(&title).and_then(|c| {
                c.get(1)
                    .or_else(|| c.get(2))
                    .and_then(|m| m.as_str().parse::<u32>().ok())
                    .filter(|&e| e > 0)
            })
        })
        .or_else(|| parse_ep_cap(&r.ep_bare_e))
        .or_else(|| bracket_pair.map(|(_, e)| e));

    if episode.is_none() {
        for c in r.ep_dash.captures_iter(&title) {
            if let Some(num_m) = c.get(1) {
                if let Ok(n) = num_m.as_str().parse::<u32>() {
                    let tail = &title[num_m.end()..];
                    if n > 0 && !is_ignored_number(n, tail) {
                        episode = Some(n);
                        break;
                    }
                }
            }
        }
    }

    if episode.is_none() {
        if let Some(c) = r.ep_leading.captures(&title) {
            if let Some(num_m) = c.get(1) {
                if let Ok(n) = num_m.as_str().parse::<u32>() {
                    let tail = &title[num_m.end()..];
                    if n > 0 && !is_ignored_number(n, tail) {
                        episode = Some(n);
                    }
                }
            }
        }
    }

    if episode.is_none() {
        if let Some(c) = r.ep_bare_file.captures(&title) {
            if let Ok(n) = c[1].parse::<u32>() {
                if n > 0 && !(1900..=2099).contains(&n) {
                    episode = Some(n);
                }
            }
        }
    }

    if episode.is_none() {
        for c in r.ep_bracket_single.captures_iter(&title) {
            if let Ok(n) = c[1].parse::<u32>() {
                if n > 0 && !is_ignored_number(n, "") {
                    episode = Some(n);
                    break;
                }
            }
        }
    }

    if episode.is_none() {
        for c in r.ep_delimited.captures_iter(&title) {
            if let Some(num_m) = c.get(1) {
                if let Ok(n) = num_m.as_str().parse::<u32>() {
                    let tail = &title[num_m.end()..];
                    if n > 0 && !is_ignored_number(n, tail) {
                        episode = Some(n);
                        break;
                    }
                }
            }
        }
    }

    // Multi-episode range detection (e.g. S01E01-E04, 01x01-04, E01-E04, 01-24).
    let mut episode_range = None;
    let range_regexes = [&r.range_se, &r.range_cross, &r.range_e, &r.range_word];
    for re in range_regexes {
        if let Some(c) = re.captures(&title) {
            if let (Ok(start), Ok(end)) = (c[1].parse::<u32>(), c[2].parse::<u32>()) {
                if start > 0 && end > start && (end - start) <= 25 {
                    episode_range = Some((start, end));
                    break;
                }
            }
        }
    }
    if episode_range.is_none() && !is_season_range {
        for c in r.range_plain.captures_iter(&title) {
            if let (Ok(start), Ok(end)) = (c[1].parse::<u32>(), c[2].parse::<u32>()) {
                if start > 0
                    && end > start
                    && (end - start) <= 25
                    && !(1900..=2099).contains(&start)
                    && !(1900..=2099).contains(&end)
                {
                    episode_range = Some((start, end));
                    break;
                }
            }
        }
    }

    SegmentParse {
        season,
        episode,
        episode_range,
        is_season_range,
    }
}

/// Parses a full file path (e.g. `"Show/Season 02/05 - Episode.mkv"`).
///
/// Parses the filename first so root pack folder names never override the file's
/// own episode number; only consults parent folders for `season` when the
/// filename omits the season and the parent folder itself isn't an episode
/// file or multi-season range.
pub fn parse_path(full_path: &str) -> ParsedPath {
    let normalized = full_path.replace('\\', "/");
    let segments: Vec<&str> = normalized
        .split('/')
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .collect();
    if segments.is_empty() {
        let seg = parse_segment(full_path);
        return ParsedPath {
            season: seg.season,
            episode: seg.episode,
            episode_range: seg.episode_range,
        };
    }

    let filename = segments[segments.len() - 1];
    let file_seg = parse_segment(filename);
    let mut season = file_seg.season;

    if season.is_none() {
        for folder in segments[..segments.len() - 1].iter().rev() {
            let folder_seg = parse_segment(folder);
            if folder_seg.season.is_some()
                && folder_seg.episode.is_none()
                && folder_seg.episode_range.is_none()
                && !folder_seg.is_season_range
            {
                season = folder_seg.season;
                break;
            }
        }
    }

    ParsedPath {
        season,
        episode: file_seg.episode,
        episode_range: file_seg.episode_range,
    }
}

fn contains_digits_token(haystack: &str, needle: &str, allow_s_before: bool) -> bool {
    let bytes = haystack.as_bytes();
    let mut offset = 0;
    while let Some(pos) = haystack[offset..].find(needle) {
        let start = offset + pos;
        let end = start + needle.len();
        let ok_before = start == 0 || {
            let b = bytes[start - 1];
            !b.is_ascii_alphanumeric() || (allow_s_before && b == b's')
        };
        let ok_after = end == bytes.len() || !bytes[end].is_ascii_digit();
        if ok_before && ok_after {
            return true;
        }
        offset = start + 1;
    }
    false
}

/// Secondary fallback check (mirrors VyseTV's `DebridMediaMatcher` fallback regexes)
/// when `parse_path` couldn't confidently identify the season/episode pair.
fn matches_fallback_patterns(raw_path: &str, season: u32, episode: u32) -> bool {
    let norm = normalize_torrent_title(raw_path).to_ascii_lowercase();
    let s2 = format!("{:02}", season);
    let e2 = format!("{:02}", episode);

    for needle in [
        format!("s{}e{}", season, episode),
        format!("s{}e{}", s2, episode),
        format!("s{}e{}", season, e2),
        format!("s{}e{}", s2, e2),
        format!("s{} e{}", s2, e2),
        format!("s{}.e{}", s2, e2),
        format!("s{}-e{}", s2, e2),
        format!("s{}_e{}", s2, e2),
        format!("{}x{}", season, episode),
        format!("{}x{}", season, e2),
        format!("{}x{}", s2, e2),
    ] {
        if contains_digits_token(&norm, &needle, false) {
            return true;
        }
    }

    // e.g. "season 2 ... episode 5"
    let season_pat = Regex::new(&format!(
        r"(?i)(?:season|saison|temporada)[\s._-]*0*{}(?:$|[^0-9]).*(?:episode|ep|e|cap(?:[ií]tulo)?)[\s._-]*0*{}(?:$|[^0-9])",
        season, episode
    ));
    if let Ok(re) = season_pat {
        if re.is_match(&norm) {
            return true;
        }
    }
    false
}

fn clean_words(input: &str) -> String {
    let mut out = String::with_capacity(input.len());
    let mut last_space = true;
    for ch in input.chars() {
        if ch.is_alphanumeric() {
            for lc in ch.to_lowercase() {
                out.push(lc);
            }
            last_space = false;
        } else if !last_space {
            out.push(' ');
            last_space = true;
        }
    }
    out.trim().to_string()
}

/// Calculates VyseTV's comprehensive match score for a torrent file candidate.
pub fn compute_file_match_score(
    raw_path: &str,
    size_bytes: u64,
    season: Option<u32>,
    episode: Option<u32>,
    episode_title: Option<&str>,
    filename_hint: Option<&str>,
) -> f64 {
    let mut score = 0.0;

    // 1. Strict penalty for samples, trailers, extras
    if is_junk_path(raw_path) {
        score -= 5000.0;
    }

    // 2. File size weight: larger files are full releases, not short clips
    let size_gb = size_bytes as f64 / 1_073_741_824.0;
    score += (size_gb * 25.0).clamp(0.0, 100.0);

    // Only penalize small sizes when size was actually reported (> 0)
    if size_bytes > 0 && size_bytes < MIN_REAL_VIDEO_BYTES {
        score -= 2000.0;
    }

    // 3. Season & episode matching
    if let (Some(target_s), Some(target_e)) = (season.filter(|&s| s > 0), episode.filter(|&e| e > 0))
    {
        let parsed = parse_path(raw_path);
        let in_range = parsed
            .episode_range
            .is_some_and(|(start, end)| target_e >= start && target_e <= end);

        if parsed.season == Some(target_s) && parsed.episode == Some(target_e) {
            score += 1500.0;
        } else if parsed.season == Some(target_s) && in_range {
            score += 1400.0;
        } else if parsed.season.is_none() && parsed.episode == Some(target_e) {
            score += 1250.0;
        } else if parsed.season.is_none() && in_range {
            score += 1200.0;
        } else if parsed.season.is_none() && matches_fallback_patterns(raw_path, target_s, target_e) {
            score += 1100.0;
        }
    }

    // 4. Episode title semantic match
    if let Some(ep_title) = episode_title {
        let clean_ep = clean_words(ep_title);
        if clean_ep.len() >= 4 {
            let clean_path = clean_words(raw_path);
            if clean_path.contains(&clean_ep) {
                score += 600.0;
            }
        }
    }

    // 5. Filename hint match
    if let Some(hint) = filename_hint.map(str::trim).filter(|s| !s.is_empty()) {
        let lower_hint = hint.to_ascii_lowercase();
        let lower_path = raw_path.replace('\\', "/").to_ascii_lowercase();
        let hint_base = base_name(&lower_hint);
        let path_base = base_name(&lower_path);
        if lower_path == lower_hint || path_base == hint_base {
            score += 800.0;
        } else if lower_path.contains(&lower_hint) {
            score += 300.0;
        }
    }

    score
}

/// Checks whether a file path matches the requested season & episode and is not junk/sample.
pub fn is_file_match(
    raw_path: &str,
    size_bytes: u64,
    target_season: u32,
    target_episode: u32,
    episode_title: Option<&str>,
) -> bool {
    let effective_size = if size_bytes == 0 {
        1_024 * 1_024 * 1_000
    } else {
        size_bytes
    };
    compute_file_match_score(
        raw_path,
        effective_size,
        Some(target_season),
        Some(target_episode),
        episode_title,
        None,
    ) > SURE_SCORE
}

/// Whether a torrent's own title says it is strictly this single episode
/// (not a season pack or multi-episode range).
pub fn is_that_episode(torrent_name: Option<&str>, season: u32, episode: u32) -> bool {
    let Some(name) = torrent_name.map(str::trim).filter(|s| !s.is_empty()) else {
        return false;
    };
    let parsed = parse_segment(name);
    parsed.episode == Some(episode)
        && parsed.episode_range.is_none()
        && (parsed.season.is_none() || parsed.season == Some(season))
}

#[derive(Debug, Default, Clone)]
pub struct PickOptions<'a> {
    pub media_type: Option<&'a str>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub episode_title: Option<&'a str>,
    pub torrent_name: Option<&'a str>,
    pub file_id: Option<usize>,
    pub file_name: Option<&'a str>,
    /// True when resolving a stream directly (like VyseTV's `DebridMediaMatcher`),
    /// where a reasonable fallback is preferred over failing; false during
    /// pre-playback auto-assignment so ambiguous packs open `FileSelector`.
    pub allow_largest_fallback: bool,
}

fn score_cmp(score_a: f64, size_a: u64, score_b: f64, size_b: u64) -> std::cmp::Ordering {
    score_b
        .partial_cmp(&score_a)
        .unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| size_b.cmp(&size_a))
}

/// VyseTV-grade file picker over `MediaFile` slices. Returns the positional
/// offset inside `files` (NOT `f.index`!).
pub fn pick_media_file(files: &[MediaFile], opts: &PickOptions<'_>) -> Option<usize> {
    if files.is_empty() {
        return None;
    }

    let video_positions: Vec<usize> = files
        .iter()
        .enumerate()
        .filter(|(_, f)| is_video_file(f.full_path()))
        .map(|(i, _)| i)
        .collect();
    if video_positions.is_empty() {
        return None;
    }

    let is_tv_episode = opts.media_type != Some("movie")
        && opts.season.is_some_and(|s| s > 0)
        && opts.episode.is_some_and(|e| e > 0);

    let find_by_name = |hint: &str| -> Option<usize> {
        let norm_hint = hint.replace('\\', "/").trim().to_ascii_lowercase();
        if norm_hint.is_empty() {
            return None;
        }
        let hint_base = base_name(&norm_hint);
        // 1. Exact relative path match (ignoring junk unless nothing else exists)
        if let Some(&pos) = video_positions.iter().find(|&&i| {
            let p = files[i].full_path().replace('\\', "/").to_ascii_lowercase();
            p == norm_hint && !is_junk_path(&p)
        }) {
            return Some(pos);
        }
        // 2. Exact basename match (for when librqbit vs debrid formats folders differently)
        let base_matches: Vec<usize> = video_positions
            .iter()
            .copied()
            .filter(|&i| {
                let p = files[i].full_path();
                base_name(p).to_ascii_lowercase() == hint_base && !is_junk_path(p)
            })
            .collect();
        if base_matches.len() == 1 {
            return Some(base_matches[0]);
        }
        None
    };

    if !is_tv_episode {
        // Movie or unspecified media: honor explicit name/index if sane, otherwise largest non-junk video.
        if let Some(hint) = opts.file_name {
            if let Some(pos) = find_by_name(hint) {
                return Some(pos);
            }
        }
        let has_large = video_positions
            .iter()
            .any(|&i| !is_junk_path(files[i].full_path()) && files[i].size >= MIN_REAL_VIDEO_BYTES);
        if let Some(fid) = opts.file_id {
            if let Some(&pos) = video_positions.iter().find(|&&i| files[i].index == fid) {
                let f = &files[pos];
                let tiny_clip = has_large && f.size > 0 && f.size < MIN_REAL_VIDEO_BYTES;
                if !is_junk_path(f.full_path()) && !tiny_clip {
                    return Some(pos);
                }
            }
        }
        return video_positions
            .iter()
            .copied()
            .max_by(|&a, &b| {
                let fa = &files[a];
                let fb = &files[b];
                let sa = compute_file_match_score(
                    fa.full_path(),
                    fa.size,
                    None,
                    None,
                    None,
                    opts.file_name,
                );
                let sb = compute_file_match_score(
                    fb.full_path(),
                    fb.size,
                    None,
                    None,
                    None,
                    opts.file_name,
                );
                score_cmp(sb, fb.size, sa, fa.size)
            });
    }

    let season = opts.season.unwrap();
    let episode = opts.episode.unwrap();

    // 1. Saved or addon-supplied filename match
    if let Some(hint) = opts.file_name {
        if let Some(pos) = find_by_name(hint) {
            return Some(pos);
        }
    }

    // 2. Explicit file_id — ONLY honor it if it actually matches (season, episode) and isn't junk/sample!
    //    This mirrors VyseTV's DebridMediaMatcher: stale or buggy saved indices self-heal automatically.
    if let Some(fid) = opts.file_id {
        if let Some(&pos) = video_positions.iter().find(|&&i| files[i].index == fid) {
            let f = &files[pos];
            if is_file_match(f.full_path(), f.size, season, episode, opts.episode_title) {
                return Some(pos);
            }
        }
    }

    // 3. Score all video candidates
    let mut scored: Vec<(usize, f64)> = video_positions
        .iter()
        .map(|&i| {
            let f = &files[i];
            let s = compute_file_match_score(
                f.full_path(),
                f.size,
                Some(season),
                Some(episode),
                opts.episode_title,
                opts.file_name,
            );
            (i, s)
        })
        .collect();
    scored.sort_by(|&(ia, sa), &(ib, sb)| score_cmp(sa, files[ia].size, sb, files[ib].size));

    if let Some(&(best_pos, best_score)) = scored.first() {
        if best_score > SURE_SCORE {
            return Some(best_pos);
        }
    }

    // 4. Fallback rules (mirrors VyseTV's torrent_file_pick.dart)
    let real: Vec<usize> = scored
        .iter()
        .filter(|&&(_, s)| s > JUNK_SCORE)
        .map(|&(i, _)| i)
        .collect();

    if opts.allow_largest_fallback {
        // Respect manual FileSelector picks of unnumbered files when resolving an already-assigned item
        if let Some(fid) = opts.file_id {
            if let Some(&pos) = real.iter().find(|&&i| files[i].index == fid) {
                return Some(pos);
            }
        }
    }

    // Single real video in the torrent (the rest are samples/extras)
    if real.len() == 1 {
        return Some(real[0]);
    }

    // Torrent title itself names strictly this one episode (e.g. "Show.S01E05.mkv" wrapping "movie.mkv" + "sample.mkv")
    if !real.is_empty() && is_that_episode(opts.torrent_name, season, episode) {
        return real.iter().copied().max_by_key(|&i| files[i].size);
    }

    if opts.allow_largest_fallback {
        return if !real.is_empty() {
            real.iter().copied().max_by_key(|&i| files[i].size)
        } else {
            Some(scored[0].0)
        };
    }

    None
}

/// Position in `files` of the file holding the requested episode (or best video for movies).
pub fn find_episode_file(files: &[MediaFile], season: u32, episode: u32) -> Option<usize> {
    let media_type = if season == 0 && episode == 0 {
        Some("movie")
    } else {
        Some("tv")
    };
    pick_media_file(
        files,
        &PickOptions {
            media_type,
            season: (season > 0).then_some(season),
            episode: (episode > 0).then_some(episode),
            allow_largest_fallback: false,
            ..Default::default()
        },
    )
}

/// `(season, episode)` numbered in a path or filename. Files that only number the
/// episode (or live in an unseasoned folder) inherit `default_season`.
pub fn parse_episode_number(filename: &str, default_season: u32) -> Option<(u32, u32)> {
    let parsed = parse_path(filename);
    let ep = parsed.episode.filter(|&e| e > 0)?;
    let season = parsed.season.unwrap_or(default_season);
    Some((season, ep))
}

/// All `(season, episode)` entries covered by a file path (expands multi-episode
/// files like `S01E01-E03.mkv` into `[(1, 1), (1, 2), (1, 3)]`).
pub fn parse_episode_entries(path: &str, default_season: u32) -> Vec<(u32, u32)> {
    let parsed = parse_path(path);
    let season = parsed.season.unwrap_or(default_season);
    if let Some((start, end)) = parsed.episode_range {
        if start > 0 && end >= start {
            return (start..=end).map(|e| (season, e)).collect();
        }
    }
    if let Some(ep) = parsed.episode.filter(|&e| e > 0) {
        return vec![(season, ep)];
    }
    Vec::new()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn file(index: usize, name: &str) -> MediaFile {
        MediaFile {
            index,
            name: base_name(name).to_string(),
            size: 0,
            path: name.to_string(),
        }
    }

    fn sized_file(index: usize, path: &str, size_mb: u64) -> MediaFile {
        MediaFile {
            index,
            name: base_name(path).to_string(),
            size: size_mb * 1024 * 1024,
            path: path.to_string(),
        }
    }

    #[test]
    fn video_extensions() {
        assert!(is_video_file("Show.S01E01.MKV"));
        assert!(is_video_file("clip.webm"));
        assert!(is_video_file("stream.m2ts"));
        assert!(is_video_file("movie.ts"));
        assert!(!is_video_file("Show.S01E01.srt"));
    }

    #[test]
    fn finds_exact_then_loose_episode() {
        let files = vec![file(0, "Show.S01E01.mkv"), file(1, "Show.S01E02.mkv")];
        assert_eq!(find_episode_file(&files, 1, 2), Some(1));
        assert_eq!(find_episode_file(&files, 1, 3), None);

        let files = vec![
            file(4, "[Group] Show - 01 [1080p].mkv"),
            file(5, "[Group] Show - 02 [1080p].mkv"),
        ];
        assert_eq!(find_episode_file(&files, 1, 2), Some(1));

        let single = vec![file(7, "Movie.2019.1080p.mkv")];
        assert_eq!(find_episode_file(&single, 0, 0), Some(0));
    }

    #[test]
    fn pack_paths_and_lookalikes() {
        // torbox reports the whole path
        let files = vec![
            file(10, "Show.S01-S02.1080p/Season 1/Show.S01E01.mkv"),
            file(11, "Show.S01-S02.1080p/Season 1/Show.S01E010.mkv"),
            file(12, "Show.S01-S02.1080p/Season 2/Show.S02E01.mkv"),
        ];
        assert_eq!(find_episode_file(&files, 1, 1), Some(0));
        assert_eq!(find_episode_file(&files, 1, 10), Some(1));
        assert_eq!(find_episode_file(&files, 2, 1), Some(2));
        // season 2 episode 10 is not in the pack: no wrong-season guess
        assert_eq!(find_episode_file(&files, 2, 10), None);
        // 11x03 must not satisfy 1x03
        let files = vec![file(1, "Show 11x03.mkv"), file(2, "Show 1x03.mkv")];
        assert_eq!(find_episode_file(&files, 1, 3), Some(1));
        // folder name with a season tag does not leak into the match
        let files = vec![
            file(1, "Show.S02E05.pack/Show - 03 -.mkv"),
            file(2, "Show.S02E05.pack/Show - 04 -.mkv"),
        ];
        assert_eq!(find_episode_file(&files, 1, 4), Some(1));
    }

    #[test]
    fn parses_episode_numbers() {
        assert_eq!(parse_episode_number("Show.S02E05.mkv", 1), Some((2, 5)));
        assert_eq!(parse_episode_number("Show 2x07.mkv", 1), Some((2, 7)));
        assert_eq!(parse_episode_number("Show Episode 12.mkv", 3), Some((3, 12)));
        assert_eq!(
            parse_episode_number("[Group] Show - 08 [1080p].mkv", 1),
            Some((1, 8))
        );
        assert_eq!(parse_episode_number("Show.1920x1080.mkv", 1), None);
        assert_eq!(parse_episode_number("Extras.mkv", 1), None);
        // pack folder paths from debrid services must not override the file's own episode number
        assert_eq!(
            parse_episode_number("Show.S01E01-E08.1080p/Show.S01E05.mkv", 1),
            Some((1, 5))
        );
        assert_eq!(
            parse_episode_number(
                "[Group] Show - 01-24 (1080p)/[Group] Show - 05 (1080p).mkv",
                1
            ),
            Some((1, 5))
        );
    }

    #[test]
    fn movie_with_sample_and_extras_picks_main_feature() {
        let files = vec![
            sized_file(0, "Movie.2024.1080p/Sample/sample.mkv", 15),
            sized_file(1, "Movie.2024.1080p/Trailer/trailer.mp4", 35),
            sized_file(2, "Movie.2024.1080p/Featurettes/Behind.The.Scenes.mkv", 400),
            sized_file(3, "Movie.2024.1080p/Movie.2024.1080p.mkv", 4200),
        ];
        assert_eq!(find_episode_file(&files, 0, 0), Some(3));
    }

    #[test]
    fn sample_listed_before_real_episode_is_skipped() {
        let files = vec![
            sized_file(0, "Show.S01E01/Sample/Show.S01E01.sample.mkv", 18),
            sized_file(1, "Show.S01E01/Show.S01E01.1080p.mkv", 1400),
        ];
        assert_eq!(find_episode_file(&files, 1, 1), Some(1));
    }

    #[test]
    fn multi_season_folder_pack_uses_parent_folder_season() {
        let files = vec![
            sized_file(0, "Show.Complete/Season 01/05 - Pilot.mkv", 800),
            sized_file(1, "Show.Complete/Season 02/05 - Return.mkv", 850),
            sized_file(2, "Show.Complete/Temporada 3/05.mkv", 900),
        ];
        assert_eq!(find_episode_file(&files, 1, 5), Some(0));
        assert_eq!(find_episode_file(&files, 2, 5), Some(1));
        assert_eq!(find_episode_file(&files, 3, 5), Some(2));
        assert_eq!(
            parse_episode_number("Show.Complete/Season 02/05 - Return.mkv", 1),
            Some((2, 5))
        );
    }

    #[test]
    fn uncommon_vysetv_patterns_and_ranges() {
        assert_eq!(parse_episode_number("Show S01 E05.mkv", 1), Some((1, 5)));
        assert_eq!(parse_episode_number("Show.S01.E05.mkv", 1), Some((1, 5)));
        assert_eq!(parse_episode_number("Show 1x5.mkv", 1), Some((1, 5)));
        assert_eq!(parse_episode_number("05 - Pilot.mkv", 2), Some((2, 5)));
        assert_eq!(parse_episode_number("05 - Part 1.mkv", 2), Some((2, 5)));
        assert_eq!(parse_episode_number("Show - 05 Pilot.mkv", 1), Some((1, 5)));
        assert_eq!(
            parse_episode_number("Show - 05 In the Dark.mkv", 1),
            Some((1, 5))
        );
        assert_eq!(parse_episode_number("Show - 10bit.mkv", 1), None);
        assert_eq!(parse_episode_number("05.mkv", 2), Some((2, 5)));
        assert_eq!(
            parse_episode_number("Temporada 2/Capitulo 04.mp4", 1),
            Some((2, 4))
        );
        // Numbers inside show titles must not shadow the actual episode
        assert_eq!(parse_episode_number("The 100 - 03.mkv", 1), Some((1, 3)));
        assert_eq!(
            parse_episode_number("Mob Psycho 100 - 05 [1080p].mkv", 1),
            Some((1, 5))
        );
        assert_eq!(parse_episode_number("Deep.Space.9.mkv", 1), None);
        assert_eq!(parse_episode_number("2001.A.Space.Odyssey.mkv", 1), None);

        // Multi-episode ranges expand cleanly for batch assignment and lookup
        assert_eq!(
            parse_episode_entries("Show.S02E01-E03.mkv", 1),
            vec![(2, 1), (2, 2), (2, 3)]
        );
        let files = vec![sized_file(0, "Show.S01E01-E02.1080p.mkv", 2200)];
        assert_eq!(find_episode_file(&files, 1, 2), Some(0));
    }

    #[test]
    fn bad_stale_file_id_self_heals_like_vysetv() {
        let files = vec![
            sized_file(100, "Pack/Show.S01E01.mkv", 1200),
            sized_file(101, "Pack/Show.S01E05.mkv", 1250),
        ];
        // Saved history mistakenly pointed S01E05 to file_id=100 (Ep 1): picker overrides to 101!
        let picked = pick_media_file(
            &files,
            &PickOptions {
                media_type: Some("tv"),
                season: Some(1),
                episode: Some(5),
                file_id: Some(100),
                allow_largest_fallback: true,
                ..Default::default()
            },
        );
        assert_eq!(picked, Some(1));
    }

    #[test]
    fn saved_file_name_survives_index_shift_and_unnumbered_episode_uses_title() {
        let files = vec![
            sized_file(10, "Season 05/Fly.mkv", 900),
            sized_file(11, "Season 05/Ozymandias.mkv", 1100),
        ];
        let by_title = pick_media_file(
            &files,
            &PickOptions {
                media_type: Some("tv"),
                season: Some(5),
                episode: Some(14),
                episode_title: Some("Ozymandias"),
                allow_largest_fallback: false,
                ..Default::default()
            },
        );
        assert_eq!(by_title, Some(1));

        // Even when file_id points elsewhere, an exact saved file_name wins
        let by_name = pick_media_file(
            &files,
            &PickOptions {
                media_type: Some("tv"),
                season: Some(5),
                episode: Some(10),
                file_id: Some(11),
                file_name: Some("Season 05/Fly.mkv"),
                allow_largest_fallback: true,
                ..Default::default()
            },
        );
        assert_eq!(by_name, Some(0));
    }

    #[test]
    fn single_episode_torrent_name_unlocks_unnumbered_video() {
        let files = vec![
            sized_file(0, "release/sample.mkv", 15),
            sized_file(1, "release/video.mkv", 1600),
        ];
        let picked = pick_media_file(
            &files,
            &PickOptions {
                media_type: Some("tv"),
                season: Some(1),
                episode: Some(5),
                torrent_name: Some("Show.S01E05.1080p.WEB-DL"),
                allow_largest_fallback: false,
                ..Default::default()
            },
        );
        assert_eq!(picked, Some(1));
    }
}
