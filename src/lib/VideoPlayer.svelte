<script>
  import { onMount, onDestroy } from "svelte";
  import { getCurrentWindow, currentMonitor } from "@tauri-apps/api/window";
  import { LogicalSize, LogicalPosition } from "@tauri-apps/api/dpi";
  import { invoke } from "@tauri-apps/api/core";
  import { listen } from "@tauri-apps/api/event";
  import { open as openFileDialog, save as saveFileDialog } from "@tauri-apps/plugin-dialog";
  import { formatTime } from "./utils/timeUtils.js";
  import StreamStats from "./StreamStats.svelte";
  import { watchProgressStore } from "./stores/watchProgressStore.js";
  import { getImageUrl } from "./tmdb.js";
  import { getMediaDetails, getMediaSeasonDetails, resolveMediaIds } from "./catalog.js";
  import { randomSubtitlePreviewBackground } from "./subtitlePreviewBackgrounds.js";
  import { isWindows, isMacOS, isLinux, isIOS, isAndroid, isAndroidTV, isMobile, normalizeDialogPath } from "./utils/platform.js";
  import { parseSubtitleCues, findActiveCueText } from "./utils/subtitleParser.js";
 
  import { createEventDispatcher } from "svelte";
  import { fade, fly } from "svelte/transition";
 
  export let src = "";
  export let metadata = null;
  export let title = "";
  export let handleId = null;
  export let fileIndex = null;
  export let selectedFileName = null;
  export let initialEpisodeTitle = null;
  export let magnetLink = null;
  export let initialTimestamp = 0;
  
  let videoMetadata = null;
 
  export let mediaId = null;
  export let mediaType = null;
  export let seasonNum = null;
  export let episodeNum = null;
 
  let loading = true;
  let loadingPhase = "initializing";
  let loadingStatus = {
    progress: 0,
    total: 0,
    speed: 0,
    peers: 0,
    status: "Initializing stream...",
    state: "checking",
    phaseProgress: 0,
  };
  let pollInterval;
 
  const dispatch = createEventDispatcher();
 
  const SEEK_TIME_SHORT = 5;
  const SEEK_TIME_LONG = 10;
  const VOLUME_STEP_SMALL = 0.1;
  const VOLUME_STEP_LARGE = 0.2;
  const CONTROLS_HIDE_TIMEOUT = 2000;
  // readiness is checked often so playback starts as soon as the torrent is ready
  const STREAM_POLL_INTERVAL = 250;
  // pip window geometry (logical px, 16:9)
  const PIP_WIDTH = 480;
  const PIP_MIN_WIDTH = 320;
  const PIP_MARGIN = 24;
  const WINDOW_MIN_WIDTH = 1000;
  const WINDOW_MIN_HEIGHT = 700;
 
  // mpv container (no videoElement)
  let mpvContainer;
  let playing = false;
  let playbackRate = 1.0;
  let currentTime = 0;
  let duration = 0;
  let rawSeekableRanges = []; // [{start, end}] in seconds, from mpv's demuxer cache
  $: bufferedRanges = deriveBufferedRanges(rawSeekableRanges, duration);
  $: playPercent = duration > 0
    ? Math.min(100, Math.max(0, ((isSeeking ? seekPreviewTime : currentTime) / duration) * 100))
    : 0;
  $: seekSegments = buildSeekSegments(
    hideChapterMarkers ? [] : chapters,
    duration,
    bufferedRanges,
    torrentPieceRanges,
  );
  $: hoverSegmentIndex = hoverTime === null || duration <= 0
    ? -1
    : seekSegments.findIndex((seg) => (hoverTime / duration) * 100 < seg.end);
  let torrentProgress = 0;
  let torrentPieceRanges = []; // [{start, width}] in %, from the torrent's have-pieces bitfield
  let pieceRangeInterval = null;
  // torrent stream statistics, sampled every second while playing so the graph has history
  const STATS_HISTORY = 120;
  let streamIsTorrent = false;
  let streamStats = null;
  let statSamples = [];
  let statsInterval = null;
  let showStatsSubmenu = false;
  let statsSubmenuElement = null;
  let showScalingSubmenu = false;
  let scalingSubmenuElement = null;
  let scalingSubmenuX = 0;
  let scalingSubmenuY = 0;
  let scalingSubmenuWidth = 0;
  // linux: which renderer draws the video, shown in the statistics panel
  let rendererInfo = null;
  let rendererInterval = null;
  let statsSubmenuX = 0;
  let statsSubmenuY = 0;
  $: bufferAhead = (() => {
    const range = rawSeekableRanges.find((r) => r.start <= currentTime && r.end >= currentTime);
    return range ? range.end - currentTime : 0;
  })();
  let volume = 1;
  let muted = false;
  let fullscreen = false;
  let pipMode = false;
  let pipAlwaysOnTop = true;
  let preWindowState = null;
  let showControls = true;
  // Like VLC (it re-hides the system bars on every overlay change): whenever the controls
  // appear or disappear, ask Android to hide the status/navigation bars again, so a tap that
  // brought them back never leaves them stuck on screen.
  $: if (isAndroid && typeof showControls === "boolean") {
    invoke("set_status_bar_hidden", { hidden: true }).catch(() => {});
  }
  // When VLC plays with controls hidden and no HTML overlay subs active, throttle
  // JS progress events to 1s so Chromium WebView stops recompositing over video every 250ms.
  $: if (isAndroid && useVlc) {
    try {
      const needFast = showControls || isSeeking || loading || androidParsedSubCues.length > 0;
      window.MagnoliaAndroid?.vlcSetProgressFast?.(needFast);
    } catch {}
  }
  let justSeeked = false;
  let showBufferingIndicator = false;
  // mpv reports a stall right away, but a seek inside the cache resolves within a frame or
  // two, so the indicator only appears once the stall has lasted this long
  const BUFFERING_SHOW_DELAY = 280;
  let stalled = false;
  let stallTimer = null;
  let controlsTimeout;
  let isDragging = false;
  let progressBar;
  let videoContainer;
 
  let mpvUnlisteners = [];
 
  let showAudioMenu = false;
  let showSubtitleMenu = false;
  let showChaptersMenu = false;
  let showPlayerMenu = false;
  let showAudioSubmenu = false;
  let showSubtitleSubmenu = false;
  let showSubtitleSettings = false;
  let showZoomSubmenu = false;
  let zoomSubmenuElement = null;
  let zoomSubmenuX = 0;
  let zoomSubmenuY = 0;
  let videoZoomMode = "fit"; // "fit" | "original" | "fill" | "stretch"
  let videoAspectRatio = "auto"; // "auto" | "16:9" | "4:3" | "21:9"
  let videoPanscan = 0; // 0 .. 1
  let videoZoomPercent = 100; // 50 .. 200
  let streamLinkCopied = false;
  let streamLinkCopiedTimer = null;
  let subtitleResizeTimer = null;
  let subtitlePreviewBg = randomSubtitlePreviewBackground();
  let subtitleSettingsElement = null;
  let subtitleSettingsX = 0;
  let subtitleSettingsY = 0;
 
  $: zoomSummaryLabel = (() => {
    if (videoAspectRatio !== "auto") return videoAspectRatio;
    if (videoZoomPercent !== 100) return `${videoZoomPercent}%`;
    if (videoZoomMode === "original") return "100%";
    if (videoZoomMode === "fill") return "Fill";
    if (videoZoomMode === "stretch") return "Stretch";
    if (videoPanscan > 0) return `${Math.round(videoPanscan * 100)}%`;
    return "Fit";
  })();
  
  const defaultSubtitleSettings = {
    font: 'Geist',          // 'Geist' (bundled) | 'default' (mpv/system sans-serif)
    fontSize: 34,
    bold: false,
    color: '#ffffff',
    outlineSize: 2,         // black outline width (px)
    outlineColor: '#000000',
    backgroundColor: '#000000',
    backgroundOpacity: 0,
    windowMargin: 60,
    overrideAssStyles: false, // force these styles onto styled (ASS) subtitles
  };
  
  let subtitleSettings = { ...defaultSubtitleSettings };
 
  let selectedSubtitleLanguage = null;
 
  let playerMenuElement = null;
  let audioSubmenuElement = null;
  let subtitleSubmenuElement = null;
  let audioSubmenuX = 0;
  let audioSubmenuY = 0;
  let subtitleSubmenuX = 0;
  let subtitleSubmenuY = 0;
  let selectedAudioTrack = 0;
  let selectedSubtitleTrack = -1;
  let subtitleOffset = 0;
  let chapters = [];
  let externalSubtitles = [];
  let localSubtitlePath = null;
  let localSubtitleChecked = false;
  let loadedFileSubtitles = [];
  let vlcUsingOverlaySub = false;
  // source url -> file loaded into mpv, so a loaded sub shows as its menu entry instead of a new track
  let subtitleFiles = new Map();
  let addedSubTracks = [];
  let loadingExternalSubs = false;
  let loadingSubtitle = false;
  let loadingAudio = false;
  let lastSubtitleFetchKey = null;
  let playerFileLoaded = false;
  let userPickedAudio = false;
  let userPickedSubtitle = false;
  let loadedTrackPrefs = null;
  let loadedTrackPrefsKey = null;
  let audioPrefApplied = false;
  let subtitlePrefApplied = false;
  let offsetPrefApplied = false;
  let restoringTrackPrefs = false;
  let pendingTrackPrefsRestore = false;
  let triedManualExtForRestore = false;
  let activeSubtitleSelection = null;
  
  let playingInExternal = false;
  let showSkipPrompts = true;
  let autoplayNextEpisode = true;
  let clearCacheAfterWatch = false;
  let hideChapterMarkers = false;
  let forceStereoAudio = false;
  let keepAliveEnabled = false;
  // "gpu" | "sw" on the linux x11 video path, null elsewhere (no scaling menu)
  let scalingMode = null;
  let videoScaling = "balanced";
  const SCALING_LEVELS = ["fast", "balanced", "quality"];
  const SCALING_LABELS = { fast: "Fast", balanced: "Balanced", quality: "Quality" };
  const SCALING_HINTS = {
    gpu: { fast: "Bilinear", balanced: "Spline36", quality: "EWA Lanczos" },
    sw: { fast: "Bilinear", balanced: "Bicubic", quality: "Lanczos" },
  };
  // gpu: mpv's shader scalers (upscale, downscale, chroma); sw: zimg/swscale on the cpu
  const SCALING_OPTIONS = {
    fast: { scale: "bilinear", dscale: "bilinear", cscale: "bilinear", zimg: "bilinear", sws: "fast-bilinear" },
    balanced: { scale: "spline36", dscale: "mitchell", cscale: "spline36", zimg: "bicubic", sws: "bicubic" },
    quality: { scale: "ewa_lanczossharp", dscale: "mitchell", cscale: "ewa_lanczossharp", zimg: "lanczos", sws: "lanczos" },
  };
  let cacheCleared = false;
  
  let torrentSessionId = null;
  let torrentFileId = null;
  let torrentHttpPort = null;
  let watchHistoryAdded = false;
  let markedCompleted = false;
  let saveTimeout;
  
  function getStableCacheId() {
    if (magnetLink) {
      const match = magnetLink.match(/xt=urn:btih:([a-fA-F0-9]+)/);
      if (match && match[1]) {
        return match[1].toLowerCase();
      }
    }
    return handleId ? String(handleId) : '0';
  }
  
  async function saveCacheMetadata(cacheId) {
    if (mediaId && mediaType && cacheId) {
      try {
        await invoke('save_cache_metadata', {
          hash: cacheId,
          tmdbId: Number(mediaId),
          mediaType: mediaType
        });
      } catch (error) {
        console.error('[cache metadata] failed to save mapping:', error);
      }
    }
  }
 
  // mpv color strings are #AARRGGBB — the alpha byte comes FIRST. (The old
  // code appended it, which rotated the channels: red came out blue.)
  function mpvColor(hex, alpha = 1) {
    const a = Math.round(Math.max(0, Math.min(1, alpha)) * 255)
      .toString(16)
      .padStart(2, '0')
      .toUpperCase();
    return `#${a}${hex.replace(/^#/, '')}`;
  }
 
  // mpv scales sub-font-size linearly with window height (relative to 720p).
  // On mobile, portrait height is >2x landscape height, making subtitles tiny
  // in landscape and huge in portrait. Compensate using min(W, H) / H so
  // subtitles keep a consistent, readable size across both orientations.
  function computeEffectiveSubtitleMetrics(s) {
    if (!isMobile || typeof window === "undefined") {
      return { fontSize: s.fontSize, marginY: s.windowMargin };
    }
    const w = window.innerWidth || 1;
    const h = window.innerHeight || 1;
    const minDim = Math.min(w, h);
    const ratio = minDim / h;
    const phoneBoost = minDim < 550 ? 1.55 : 1.05;
    const fontSize = Math.max(14, Math.round(s.fontSize * phoneBoost * ratio));
    const marginY = Math.max(8, Math.round(s.windowMargin * ratio));
    return { fontSize, marginY };
  }
 
  async function applyAllSubtitleSettingsToMpv() {
    if (isVlcMode()) {
      try {
        window.MagnoliaAndroid?.vlcSetSubtitleSettings?.(JSON.stringify(subtitleSettings));
      } catch {}
      return;
    }
    const s = subtitleSettings;
    const { fontSize, marginY } = computeEffectiveSubtitleMetrics(s);
    const cmds = [
      ["sub-font", s.font === 'default' ? 'sans-serif' : s.font],
      ["sub-font-size", String(fontSize)],
      ["sub-bold", s.bold ? "yes" : "no"],
      ["sub-color", mpvColor(s.color)],
      // sub-outline-* needs mpv >= 0.36; sub-border-* covers older builds
      // (on new mpv it's an alias, so setting both is harmless).
      ["sub-outline-size", String(s.outlineSize)],
      ["sub-border-size", String(s.outlineSize)],
      ["sub-outline-color", mpvColor(s.outlineColor)],
      ["sub-border-color", mpvColor(s.outlineColor)],
      ["sub-shadow-offset", "0"],
      // The background box only renders under the "background-box" border style;
      // the default "outline-and-shadow" ignores sub-back-color entirely.
      ["sub-border-style", s.backgroundOpacity > 0 ? "background-box" : "outline-and-shadow"],
      ["sub-back-color", mpvColor(s.backgroundColor, s.backgroundOpacity)],
      ["sub-margin-y", String(marginY)],
      ["sub-ass-override", s.overrideAssStyles ? "force" : "yes"],
    ];
    for (const [name, value] of cmds) {
      await invoke("mpv_set_option_string", { name, value }).catch(() => {});
    }
  }
 
  function hexToRgba(hex, alpha) {
    const h = hex.replace('#', '');
    const r = parseInt(h.slice(0, 2), 16);
    const g = parseInt(h.slice(2, 4), 16);
    const b = parseInt(h.slice(4, 6), 16);
    return `rgba(${r}, ${g}, ${b}, ${alpha})`;
  }
 
  // Approximate libass's outline with stacked text-shadows for the settings
  // preview (CSS has no real text outline).
  function buildPreviewTextShadow(s) {
    const parts = [];
    const r = s.outlineSize * 0.8; // outline is in mpv's 720p-scaled px; shrink for the preview
    if (r > 0) {
      for (const radius of [r, r / 2]) {
        for (let i = 0; i < 16; i++) {
          const a = (i / 16) * Math.PI * 2;
          parts.push(
            `${(Math.cos(a) * radius).toFixed(1)}px ${(Math.sin(a) * radius).toFixed(1)}px 0 ${s.outlineColor}`
          );
        }
      }
    }
    return parts.length ? parts.join(', ') : 'none';
  }
 
  $: previewTextShadow = buildPreviewTextShadow(subtitleSettings);
  $: previewFontFamily =
    subtitleSettings.font === 'Geist'
      ? "'Geist Sans', sans-serif"
      : 'Helvetica, Arial, sans-serif';
 
  const fileName = (path) => (path || '').split(/[\\/]/).pop();
 
  // the menu entry (local pack or online sub) an mpv track was loaded from, if any
  function subtitleSourceUrl(track) {
    if (!track?.external || !track.external_filename) return null;
    const name = fileName(track.external_filename);
    for (const [url, path] of subtitleFiles) {
      if (fileName(path) === name) return url;
    }
    return null;
  }
 
  function displaySubtitleFileName(path) {
    let raw = String(path || "");
    try { raw = decodeURIComponent(raw); } catch {}
    raw = raw.split("?")[0];
    const name = raw.split(/[\\/]/).pop() || "Subtitle file";
    return name;
  }

  function subtitleFileBadge(path) {
    const clean = displaySubtitleFileName(path);
    const m = clean.match(/\.([a-z0-9]{2,5})$/i);
    return m ? m[1].toUpperCase() : "FILE";
  }

  // menu order is embedded tracks, then the local pack, then loaded files, then online subs
  function fileTrackIndex(i) {
    return (videoMetadata?.subtitle_tracks?.length || 0) + (localSubtitlePath ? 1 : 0) + i;
  }

  function externalTrackIndex(i) {
    return (videoMetadata?.subtitle_tracks?.length || 0) + (localSubtitlePath ? 1 : 0) + loadedFileSubtitles.length + i;
  }

  function menuIndexForSource(url) {
    if (url === localSubtitlePath) return videoMetadata?.subtitle_tracks?.length || 0;
    const fileIdx = loadedFileSubtitles.findIndex(s => s.url === url);
    if (fileIdx >= 0) return fileTrackIndex(fileIdx);
    const i = externalSubtitles.findIndex(s => s.url === url);
    return i >= 0 ? externalTrackIndex(i) : -1;
  }

  function getTrackPrefKey() {
    return magnetLink || (mediaId && mediaType ? `media:${mediaType}:${mediaId}` : null);
  }

  function getTrackPrefParams() {
    const prefKey = getTrackPrefKey();
    if (!prefKey) return null;
    return {
      magnetLink: prefKey,
      fileIndex: fileIndex != null ? Number(fileIndex) : null,
      season: mediaType === "tv" && seasonNum != null ? Number(seasonNum) : null,
      episode: mediaType === "tv" && episodeNum != null ? Number(episodeNum) : null,
    };
  }

  function resetTrackPrefsForNewLoad({ keepUserChoice = false } = {}) {
    playerFileLoaded = false;
    audioPrefApplied = false;
    subtitlePrefApplied = false;
    offsetPrefApplied = false;
    triedManualExtForRestore = false;
    if (!keepUserChoice) {
      userPickedAudio = false;
      userPickedSubtitle = false;
      activeSubtitleSelection = null;
    }
  }

  function matchesSubLang(sub, targetLower) {
    if (!targetLower) return false;
    return (
      (sub.lang || "").toLowerCase() === targetLower ||
      (sub.language || "").toLowerCase() === targetLower
    );
  }

  function findBestExternalSubtitleMatch(list, prefs) {
    if (!Array.isArray(list) || list.length === 0 || !prefs) return null;
    const targetLang = (prefs.subtitle_language || "").toLowerCase();
    const targetSource = (prefs.subtitle_source || "").toLowerCase();
    const targetName = (prefs.subtitle_name || "").toLowerCase();
    const targetRel = (prefs.subtitle_release_name || "").toLowerCase();

    if (targetSource && targetRel && targetLang) {
      const m = list.find(
        s =>
          (s.source || "").toLowerCase() === targetSource &&
          (s.release_name || "").toLowerCase() === targetRel &&
          matchesSubLang(s, targetLang)
      );
      if (m) return m;
    }
    if (targetSource && targetName && targetLang) {
      const m = list.find(
        s =>
          (s.source || "").toLowerCase() === targetSource &&
          (s.name || s.display || "").toLowerCase() === targetName &&
          matchesSubLang(s, targetLang)
      );
      if (m) return m;
    }
    if (targetSource && targetLang) {
      const m = list.find(
        s => (s.source || "").toLowerCase() === targetSource && matchesSubLang(s, targetLang)
      );
      if (m) return m;
    }
    if (targetName) {
      const m = list.find(
        s =>
          (s.name || s.display || "").toLowerCase() === targetName &&
          (!targetLang || matchesSubLang(s, targetLang))
      );
      if (m) return m;
    }
    if (targetLang) {
      return list.find(s => matchesSubLang(s, targetLang)) || null;
    }
    return null;
  }
 
  async function restoreAudioTrack(prefs) {
    const tracks = videoMetadata?.audio_tracks || [];
    let id = prefs?.audio_track_id ?? null;
    // track ids differ between releases, so a language picked on another torrent is matched by name
    const lang = prefs?.audio_language || (id == null ? localStorage.getItem('lastAudioLanguage') : null);
    if (lang && tracks.length > 0) {
      const saved = tracks.find(t => t.id === id);
      if (!saved || (saved.lang && saved.lang !== lang)) {
        id = tracks.find(t => t.lang === lang)?.id ?? (saved ? id : null);
      }
    }
    if (id == null || tracks.find(t => t.id === id)?.selected) return;
    if (isVlcMode()) {
      window.MagnoliaAndroid?.vlcSetAudioTrack?.(Number(id));
      return;
    }
    await invoke("mpv_run_command", { args: ["set", "aid", String(id)] }).catch(() => {});
  }
  async function restoreTrackPreferences() {
    if (!playerFileLoaded) return;
    if (restoringTrackPrefs) {
      pendingTrackPrefsRestore = true;
      return;
    }
    restoringTrackPrefs = true;
    try {
      let settings = null;
      try {
        settings = await invoke('get_settings');
      } catch (e) { /* ignore */ }
      const rememberPrefs = settings?.remember_preferences !== false;

      const params = getTrackPrefParams();
      let prefs = null;
      if (rememberPrefs && params) {
        const prefCacheKey = `${params.magnetLink}|${params.fileIndex}|${params.season}|${params.episode}`;
        if (loadedTrackPrefsKey !== prefCacheKey) {
          loadedTrackPrefs = await invoke('get_track_preference', params);
          loadedTrackPrefsKey = prefCacheKey;
        }
        prefs = loadedTrackPrefs;
      }

      if (!audioPrefApplied && !userPickedAudio) {
        const tracks = videoMetadata?.audio_tracks || [];
        if (tracks.length > 0) {
          if (rememberPrefs) {
            await restoreAudioTrack(prefs);
          }
          audioPrefApplied = true;
        }
      }

      if (!offsetPrefApplied) {
        if (rememberPrefs && prefs?.subtitle_offset != null) {
          subtitleOffset = prefs.subtitle_offset;
          if (isVlcMode()) {
            window.MagnoliaAndroid?.vlcSetSubtitleDelay?.(subtitleOffset);
          } else {
            await invoke("mpv_set_option_string", { name: "sub-delay", value: String(subtitleOffset) }).catch(() => {});
          }
        }
        offsetPrefApplied = true;
      }

      if (!subtitlePrefApplied && !userPickedSubtitle) {
        const mode = rememberPrefs
          ? (prefs?.subtitle_mode ||
              (prefs?.subtitle_track_id != null && prefs.subtitle_track_id >= 0
                ? "embedded"
                : (prefs?.subtitle_url || prefs?.subtitle_language ? "external" : null)))
          : null;

        if (mode === "off") {
          await disableSubtitles({ persist: false, userInitiated: false });
          subtitlePrefApplied = true;
        } else if (mode === "embedded") {
          const tracks = videoMetadata?.subtitle_tracks;
          if (videoMetadata && Array.isArray(tracks)) {
            const wantedId = prefs?.subtitle_track_id;
            const wantedLang = (prefs?.subtitle_language || "").toLowerCase();
            const wantedTitle = (prefs?.subtitle_track_title || "").toLowerCase();
            const wantedIdx = prefs?.subtitle_track_index;

            let idx = -1;
            if (wantedId != null) {
              const byId = tracks.findIndex(t => t.id === wantedId);
              if (byId >= 0) {
                const tLang = (tracks[byId].lang || "").toLowerCase();
                if (!wantedLang || !tLang || tLang === wantedLang) {
                  idx = byId;
                }
              }
            }
            if (idx < 0 && wantedLang) {
              if (wantedTitle) {
                idx = tracks.findIndex(
                  t =>
                    (t.lang || "").toLowerCase() === wantedLang &&
                    (t.title || "").toLowerCase() === wantedTitle
                );
              }
              if (idx < 0) {
                idx = tracks.findIndex(t => (t.lang || "").toLowerCase() === wantedLang);
              }
            }
            if (idx < 0 && wantedTitle) {
              idx = tracks.findIndex(t => (t.title || "").toLowerCase() === wantedTitle);
            }
            if (idx < 0 && wantedIdx != null && wantedIdx >= 0 && wantedIdx < tracks.length) {
              idx = wantedIdx;
            }
            if (idx < 0 && wantedId != null) {
              idx = tracks.findIndex(t => t.id === wantedId);
            }

            if (idx >= 0) {
              const ok = await selectSubtitle(tracks[idx], idx, { persist: false, userInitiated: false });
              if (ok) subtitlePrefApplied = true;
            } else if (wantedLang && externalSubtitles.length > 0) {
              const match = externalSubtitles.find(s => matchesSubLang(s, wantedLang));
              if (match) {
                const extIdx = externalSubtitles.indexOf(match);
                await selectSubtitle(match, externalTrackIndex(extIdx), { persist: false, userInitiated: false });
              }
              subtitlePrefApplied = true;
            } else if (!loadingExternalSubs) {
              subtitlePrefApplied = true;
            }
          }
        } else if (mode === "local") {
          const targetPath = localSubtitlePath || prefs?.subtitle_path || null;
          if (targetPath) {
            if (!localSubtitlePath) {
              localSubtitlePath = targetPath;
            }
            const localIdx = videoMetadata?.subtitle_tracks?.length || 0;
            const localTrack = { source: "local", url: localSubtitlePath, lang: null, language: null };
            const ok = await selectSubtitle(localTrack, localIdx, { persist: false, userInitiated: false });
            if (ok) subtitlePrefApplied = true;
          } else if (localSubtitleChecked) {
            subtitlePrefApplied = true;
          }
        } else if (mode === "file") {
          if (prefs?.subtitle_path) {
            let existingIdx = loadedFileSubtitles.findIndex(t => t.url === prefs.subtitle_path);
            let addedNow = false;
            if (existingIdx < 0) {
              loadedFileSubtitles = [
                ...loadedFileSubtitles,
                {
                  source: "file",
                  url: prefs.subtitle_path,
                  title: prefs.subtitle_name || displaySubtitleFileName(prefs.subtitle_path),
                  ext: subtitleFileBadge(prefs.subtitle_path),
                  lang: null,
                  language: null,
                },
              ];
              existingIdx = loadedFileSubtitles.length - 1;
              addedNow = true;
            }
            const ok = await selectSubtitle(
              loadedFileSubtitles[existingIdx],
              fileTrackIndex(existingIdx),
              { persist: false, userInitiated: false }
            );
            if (!ok && addedNow) {
              loadedFileSubtitles = loadedFileSubtitles.filter((_, i) => i !== existingIdx);
            }
          }
          subtitlePrefApplied = true;
        } else if (mode === "external") {
          let restored = false;
          let triedExact = false;

          if (prefs?.subtitle_url) {
            const exactIdx = externalSubtitles.findIndex(s => s.url === prefs.subtitle_url);
            if (exactIdx >= 0) {
              triedExact = true;
              const track = externalSubtitles[exactIdx];
              if (prefs.subtitle_path && !subtitleFiles.has(track.url)) {
                subtitleFiles.set(track.url, prefs.subtitle_path);
              }
              restored = await selectSubtitle(track, externalTrackIndex(exactIdx), {
                persist: false,
                userInitiated: false,
              });
              if (restored) {
                subtitlePrefApplied = true;
              }
            }
          }

          if (!restored && !triedExact && (prefs?.subtitle_path || prefs?.subtitle_url)) {
            const syntheticUrl = prefs.subtitle_url || `saved-file://${prefs.subtitle_path}`;
            const rememberedTrack = {
              id: `saved-${prefs.subtitle_source || "ext"}`,
              url: syntheticUrl,
              language: prefs.subtitle_language || "",
              lang: prefs.subtitle_language || "",
              display: prefs.subtitle_name || prefs.subtitle_language || "Saved Subtitle",
              name: prefs.subtitle_name || prefs.subtitle_language || "Saved Subtitle",
              source: prefs.subtitle_source || "external",
              release_name: prefs.subtitle_release_name || null,
            };
            if (prefs.subtitle_path) {
              subtitleFiles.set(syntheticUrl, prefs.subtitle_path);
            }
            let idx = externalSubtitles.findIndex(s => s.url === syntheticUrl);
            let addedNow = false;
            if (idx < 0) {
              const next = [...externalSubtitles, rememberedTrack];
              next.sort((a, b) =>
                (a.language || "").toLowerCase().localeCompare((b.language || "").toLowerCase())
              );
              externalSubtitles = next;
              idx = externalSubtitles.findIndex(s => s.url === syntheticUrl);
              addedNow = true;
            }
            if (idx >= 0) {
              restored = await selectSubtitle(externalSubtitles[idx], externalTrackIndex(idx), {
                persist: false,
                userInitiated: false,
              });
              if (restored) {
                subtitlePrefApplied = true;
              } else if (addedNow) {
                externalSubtitles = externalSubtitles.filter(s => s.url !== syntheticUrl);
              }
            }
          }

          if (!restored && !loadingExternalSubs) {
            let match = findBestExternalSubtitleMatch(externalSubtitles, prefs);
            if (
              !match &&
              prefs?.subtitle_source &&
              prefs.subtitle_source.toLowerCase() !== "subdl" &&
              !triedManualExtForRestore &&
              !extensionSubsFetched
            ) {
              if (manualSubtitleExtensions.length === 0) {
                await loadManualSubtitleExtensions();
              }
              if (manualSubtitleExtensions.length > 0) {
                triedManualExtForRestore = true;
                await fetchExtensionSubtitles();
                match = findBestExternalSubtitleMatch(externalSubtitles, prefs);
              }
            }
            if (match) {
              const idx = externalSubtitles.indexOf(match);
              const ok = await selectSubtitle(match, externalTrackIndex(idx), {
                persist: false,
                userInitiated: false,
              });
              if (ok) subtitlePrefApplied = true;
            } else {
              subtitlePrefApplied = true;
            }
          }
        } else {
          // No per-item/per-torrent pref: fall back to last-used or global setting
          const langToRestore =
            (rememberPrefs ? localStorage.getItem('lastSubtitleLanguage') : null) ||
            settings?.subtitle_language ||
            null;
          if (!langToRestore) {
            subtitlePrefApplied = true;
          } else if (externalSubtitles.length > 0) {
            const targetLower = langToRestore.toLowerCase();
            const match = externalSubtitles.find(s => matchesSubLang(s, targetLower));
            if (match) {
              const idx = externalSubtitles.indexOf(match);
              await selectSubtitle(match, externalTrackIndex(idx), {
                persist: false,
                userInitiated: false,
              });
            }
            if (!loadingExternalSubs || match) {
              subtitlePrefApplied = true;
            }
          } else if (!loadingExternalSubs) {
            subtitlePrefApplied = true;
          }
        }
      }
    } catch (error) {
      console.error('[track prefs] error loading preferences:', error);
    } finally {
      restoringTrackPrefs = false;
      if (pendingTrackPrefsRestore) {
        pendingTrackPrefsRestore = false;
        restoreTrackPreferences();
      }
    }
  }
 
  async function saveTrackPreferences() {
    const params = getTrackPrefParams();
    if (!params) return;
    try {
      const audioTrack = videoMetadata?.audio_tracks?.[selectedAudioTrack] ?? null;
      const audioTrackId = audioTrack?.id ?? loadedTrackPrefs?.audio_track_id ?? null;
      const audioLanguage = audioTrack?.lang || loadedTrackPrefs?.audio_language || null;

      let subFields;
      if (activeSubtitleSelection) {
        const sel = activeSubtitleSelection;
        if (sel.mode === "off") {
          subFields = {
            subtitle_mode: "off",
            subtitle_track_id: null,
            subtitle_track_index: null,
            subtitle_track_title: null,
            subtitle_language: null,
            subtitle_url: null,
            subtitle_source: null,
            subtitle_name: null,
            subtitle_release_name: null,
            subtitle_path: null,
          };
        } else if (sel.mode === "embedded") {
          subFields = {
            subtitle_mode: "embedded",
            subtitle_track_id: sel.trackId ?? null,
            subtitle_track_index: sel.trackIndex ?? null,
            subtitle_track_title: sel.title || null,
            subtitle_language: sel.lang || null,
            subtitle_url: null,
            subtitle_source: null,
            subtitle_name: null,
            subtitle_release_name: null,
            subtitle_path: null,
          };
        } else if (sel.mode === "local") {
          subFields = {
            subtitle_mode: "local",
            subtitle_track_id: null,
            subtitle_track_index: null,
            subtitle_track_title: null,
            subtitle_language: null,
            subtitle_url: null,
            subtitle_source: "local",
            subtitle_name: "Local Pack",
            subtitle_release_name: null,
            subtitle_path: sel.path || null,
          };
        } else if (sel.mode === "file") {
          subFields = {
            subtitle_mode: "file",
            subtitle_track_id: null,
            subtitle_track_index: null,
            subtitle_track_title: null,
            subtitle_language: null,
            subtitle_url: null,
            subtitle_source: "file",
            subtitle_name: sel.name || null,
            subtitle_release_name: null,
            subtitle_path: sel.path || null,
          };
        } else {
          if (sel.language) {
            try { localStorage.setItem('lastSubtitleLanguage', sel.language); } catch {}
          }
          subFields = {
            subtitle_mode: "external",
            subtitle_track_id: null,
            subtitle_track_index: null,
            subtitle_track_title: null,
            subtitle_language: sel.language || null,
            subtitle_url: sel.url || null,
            subtitle_source: sel.source || null,
            subtitle_name: sel.name || null,
            subtitle_release_name: sel.releaseName || null,
            subtitle_path: sel.path || null,
          };
        }
      } else {
        subFields = {
          subtitle_mode: loadedTrackPrefs?.subtitle_mode ?? null,
          subtitle_track_id: loadedTrackPrefs?.subtitle_track_id ?? null,
          subtitle_track_index: loadedTrackPrefs?.subtitle_track_index ?? null,
          subtitle_track_title: loadedTrackPrefs?.subtitle_track_title ?? null,
          subtitle_language: loadedTrackPrefs?.subtitle_language ?? null,
          subtitle_url: loadedTrackPrefs?.subtitle_url ?? null,
          subtitle_source: loadedTrackPrefs?.subtitle_source ?? null,
          subtitle_name: loadedTrackPrefs?.subtitle_name ?? null,
          subtitle_release_name: loadedTrackPrefs?.subtitle_release_name ?? null,
          subtitle_path: loadedTrackPrefs?.subtitle_path ?? null,
        };
      }

      const preference = {
        audio_track_id: audioTrackId,
        audio_language: audioLanguage,
        ...subFields,
        subtitle_offset: subtitleOffset !== 0 ? subtitleOffset : null,
      };

      const savedPref = await invoke('save_track_preference', {
        ...params,
        preference,
      });
      const prefCacheKey = `${params.magnetLink}|${params.fileIndex}|${params.season}|${params.episode}`;
      loadedTrackPrefs = savedPref || preference;
      loadedTrackPrefsKey = prefCacheKey;
    } catch (error) {
      console.error('[track prefs] error saving preferences:', error);
    }
  }
 
  let isSeeking = false;
  let seekPreviewTime = 0;
  let seekTimeout;
  let hoverTime = null;
  let hoverX = 0;
 
  // Visual indicators for shortcuts
  let showIndicator = false;
  let indicatorType = ""; // 'seek-forward', 'seek-backward', 'volume', 'play', 'pause', 'fullscreen', 'mute', 'unmute'
  let indicatorValue = "";
  let indicatorIcon = "";
  let indicatorTimeout;
  let indicatorAnimationKey = 0;
  let indicatorNudgeKey = 0; // Separate key for nudge animations
  let seekAccumulator = 0; // Accumulates seek time for stacking
  let lastSeekDirection = null; // 'forward' or 'backward'
  let lastIndicatorType = null; // Track last indicator for nudge detection
  let isExiting = false;
  let exitTimeout;
  let indicatorPosition = 'center';
  let progressTrackingInterval = null;
  let hasAddedToHistory = false;
  let hasSeekedToInitial = false;
  let skipSectionCheckInterval = null;
 
let currentSkipSection = null;
  let showSkipButton = false;
  let skipButtonTimeout = null;
  let skipTimeRemaining = 8;
  let skipTimerInterval = null;
  let skipTimerActive = false;
  let skipAnimationKey = 0;
  let showNextEpisodeButton = false;
 
  // Episode picker panel
  let showEpisodesPanel = false;
  let episodesPanelSeason = null;
  let episodesData = {};
  let loadingEpisodesPanel = false;
  // split anime episodes that play from one file, by `${season}-${episode}` of each part
  let episodeGroups = {};
 
  // Episode name for player header
  let episodeName = null;
 
  // Seek/volume throttle to avoid IPC flooding when holding arrow keys
  let lastSeekTime = 0;
  let lastVolumeTime = 0;
 
  $: hasNextEpisode = (() => {
    if (!metadata || !metadata.seasons || seasonNum === null || episodeNum === null) return false;
    
    const currentSeason = metadata.seasons.find(s => s.season_number === seasonNum);
    if (!currentSeason) return false;
    
    if (episodeNum < currentSeason.episode_count) {
      return true;
    }
    
    // Check next season
    const nextSeason = metadata.seasons.find(s => s.season_number === seasonNum + 1);
    return !!nextSeason;
  })();
 
  // Fetch full TV metadata (including seasons) if playing from a source that
  // only provides a basic TMDB item (e.g. home page carousel)
  $: if (mediaType === 'tv' && mediaId && !metadata?.seasons) {
    getMediaDetails({ ...(metadata || {}), id: mediaId, media_type: 'tv' }).then(details => {
      if (details?.seasons) metadata = { ...metadata, ...details };
    }).catch(() => {});
  }
 
  $: seekChapter = chapters
    .filter((ch) => ch.start_time <= seekPreviewTime)
    .sort((a, b) => b.start_time - a.start_time)[0];
 
  // Sync mpv / libVLC volume & mute when changed
  $: if (useVlc) {
    try { window.MagnoliaAndroid?.vlcSetVolume?.(muted ? 0 : Math.round(volume * 100)); } catch {}
  } else {
    invoke("mpv_set_option_string", { name: "volume", value: String(Math.round(volume * 100)) }).catch(() => {});
    invoke("mpv_set_option_string", { name: "mute", value: muted ? "yes" : "no" }).catch(() => {});
  }
 
  // "auto-safe" is mpv's default: only use the layout the output device
  // reports as safe. Setting this reinitialises the audio chain, so the
  // toggle applies to the current file as well as later ones.
  $: invoke("mpv_set_option_string", {
    name: "audio-channels",
    value: forceStereoAudio ? "stereo" : "auto-safe",
  }).catch(() => {});
 
  async function refreshRendererInfo() {
    const info = await invoke("video_renderer_info").catch(() => null);
    if (isVlcMode()) {
      rendererInfo = {
        renderer: "VLC (libVLC)",
        gpu: info?.gpu ?? null,
        hwdec: "MediaCodec / Auto",
      };
      return;
    }
    rendererInfo = info;
  }
 
  // the decoder can change per file, so refresh while the panel is visible
  $: if ((isLinux || isAndroid) && showStatsSubmenu && !rendererInterval) {
    refreshRendererInfo();
    rendererInterval = setInterval(refreshRendererInfo, 2000);
  } else if (!showStatsSubmenu && rendererInterval) {
    clearInterval(rendererInterval);
    rendererInterval = null;
  }
 
  $: if (scalingMode) {
    const opts = SCALING_OPTIONS[videoScaling] ?? SCALING_OPTIONS.balanced;
    const names = scalingMode === "gpu"
      ? { scale: opts.scale, dscale: opts.dscale, cscale: opts.cscale }
      : { "zimg-scaler": opts.zimg, "sws-scaler": opts.sws };
    for (const [name, value] of Object.entries(names)) {
      invoke("mpv_set_option_string", { name, value }).catch(() => {});
    }
  }
 
  // Fetch external subtitles when media info is available
  $: {
    if (mediaId && mediaType) {
      const fetchKey = `${mediaId}-${mediaType}-${seasonNum}-${episodeNum}`;
      if (fetchKey !== lastSubtitleFetchKey) {
        loadExternalSubtitles(fetchKey);
      }
    }
  }
 
  // Check for a local subtitle pack for this episode
  $: {
    if (mediaId && mediaType === "tv" && seasonNum != null && episodeNum != null) {
      localSubtitleChecked = false;
      invoke("get_subtitle_pack_for_episode", {
        showId: Number(mediaId),
        season: Number(seasonNum),
        episode: Number(episodeNum),
      })
        .then(path => {
          localSubtitlePath = path || null;
          localSubtitleChecked = true;
          if (activeSubtitleSelection?.mode === "external" && activeSubtitleSelection.track?.url) {
            const syncedIdx = menuIndexForSource(activeSubtitleSelection.track.url);
            if (syncedIdx >= 0) selectedSubtitleTrack = syncedIdx;
          }
          if (playerFileLoaded && !subtitlePrefApplied && !userPickedSubtitle) {
            restoreTrackPreferences();
          }
        })
        .catch(() => {
          localSubtitlePath = null;
          localSubtitleChecked = true;
        });
    } else {
      localSubtitlePath = null;
      localSubtitleChecked = true;
    }
  }
 
  async function fetchEpisodeName() {
    if (!mediaId || seasonNum == null || episodeNum == null) return;
    try {
      const seasonData = await getMediaSeasonDetails({ ...(metadata || {}), id: mediaId, media_type: 'tv' }, seasonNum);
      const ep = seasonData?.episodes?.find(e => e.episode_number === episodeNum);
      episodeName = ep?.name || null;
    } catch (e) {
      // non-critical, ignore
    }
  }
  let resolvedIdsCache = { key: null, ids: null };

  // Subtitle sources/extensions need real TMDB & IMDb IDs, even when playing from
  // custom catalogs (whose synthetic IDs are >= 0x80000000) or with TMDB disabled.
  async function getResolvedSubtitleIds() {
    const key = `${mediaType}-${mediaId}`;
    if (resolvedIdsCache.key === key && resolvedIdsCache.ids) return resolvedIdsCache.ids;
    const cleanTitle =
      metadata?.title ||
      metadata?.name ||
      String(title || "").replace(/\s*-\s*S\d+E\d+$/i, "").trim();
    let ids = { tmdbId: "", imdbId: null };
    try {
      ids = await resolveMediaIds({
        ...(metadata || {}),
        id: mediaId,
        media_type: mediaType,
        title: cleanTitle,
      });
    } catch (e) {
      console.warn("failed to resolve external IDs for subtitles:", e);
    }
    if (ids.tmdbId || ids.imdbId) {
      resolvedIdsCache = { key, ids };
    }
    return ids;
  }

  function subtitleEpisodeParams() {
    const subSeason =
      mediaType === "tv" && seasonNum != null && Number(seasonNum) > 0
        ? Number(seasonNum)
        : null;
    const subEpisode =
      mediaType === "tv" && episodeNum != null && Number(episodeNum) > 0
        ? Number(episodeNum)
        : null;
    return { subSeason, subEpisode };
  }
 
  async function loadExternalSubtitles(fetchKey) {
    if (loadingExternalSubs) return;
    loadingExternalSubs = true;
    lastSubtitleFetchKey = fetchKey;
    extensionSubsFetched = false;

    const ids = await getResolvedSubtitleIds();
    const { subSeason, subEpisode } = subtitleEpisodeParams();

    let subs = [];
    if (ids.tmdbId || ids.imdbId) {
      try {
        subs = await invoke('fetch_subtitles', {
          tmdbId: ids.tmdbId || "",
          imdbId: ids.imdbId || null,
          mediaType,
          season: subSeason,
          episode: subEpisode,
        });
      } catch (error) {
        console.error("failed to load external subtitles:", error);
      }
    }
 
    // Auto-fetch subtitle extensions run alongside the built-in source
    try {
      const extSubs = await invoke('fetch_extension_subtitles', {
        tmdbId: ids.tmdbId || "",
        imdbId: ids.imdbId || null,
        mediaType,
        season: subSeason,
        episode: subEpisode,
        autoOnly: true,
      });
      subs = subs.concat(extSubs);
    } catch (error) {
      console.error("failed to load extension subtitles:", error);
    }
 
    try {
      let finalSubs = subs;
      if (activeSubtitleSelection?.mode === "external" && activeSubtitleSelection.track?.url) {
        const activeUrl = activeSubtitleSelection.track.url;
        if (!finalSubs.some(s => s.url === activeUrl)) {
          finalSubs = [...finalSubs, activeSubtitleSelection.track];
        }
      }
      // Sort subtitles alphabetically by language
      finalSubs.sort((a, b) => {
        const langA = (a.language || "").toLowerCase();
        const langB = (b.language || "").toLowerCase();
        return langA.localeCompare(langB);
      });
      externalSubtitles = finalSubs;
      if (activeSubtitleSelection?.mode === "external" && activeSubtitleSelection.track?.url) {
        const syncedIdx = menuIndexForSource(activeSubtitleSelection.track.url);
        if (syncedIdx >= 0) selectedSubtitleTrack = syncedIdx;
      }
      console.log("loaded external subtitles:", externalSubtitles.length);
    } finally {
      loadingExternalSubs = false;
    }

    if (playerFileLoaded && !subtitlePrefApplied && !userPickedSubtitle) {
      restoreTrackPreferences();
    }
  }
 
  // Subtitle extensions that require a manual "Fetch Subtitles" trigger
  let manualSubtitleExtensions = [];
  let fetchingExtensionSubs = false;
  let extensionSubsFetched = false;
 
  async function loadManualSubtitleExtensions() {
    try {
      const exts = await invoke('list_extensions');
      manualSubtitleExtensions = exts.filter(
        e => e.enabled && e.manifest.type === 'subtitles' && !e.manifest.can_auto_fetch
      );
    } catch (e) {
      manualSubtitleExtensions = [];
    }
  }
  loadManualSubtitleExtensions();
 
  async function fetchExtensionSubtitles() {
    if (fetchingExtensionSubs) return;
    fetchingExtensionSubs = true;
    try {
      const ids = await getResolvedSubtitleIds();
      const { subSeason, subEpisode } = subtitleEpisodeParams();
      const extSubs = await invoke('fetch_extension_subtitles', {
        tmdbId: ids.tmdbId || "",
        imdbId: ids.imdbId || null,
        mediaType,
        season: subSeason,
        episode: subEpisode,
        autoOnly: false,
      });
      // Merge, dropping duplicates by URL
      const seen = new Set(externalSubtitles.map(s => s.url));
      const merged = externalSubtitles.concat(extSubs.filter(s => !seen.has(s.url)));
      if (activeSubtitleSelection?.mode === "external" && activeSubtitleSelection.track?.url) {
        const activeUrl = activeSubtitleSelection.track.url;
        if (!merged.some(s => s.url === activeUrl)) {
          merged.push(activeSubtitleSelection.track);
        }
      }
      merged.sort((a, b) => {
        const langA = (a.language || "").toLowerCase();
        const langB = (b.language || "").toLowerCase();
        return langA.localeCompare(langB);
      });
      externalSubtitles = merged;
      if (activeSubtitleSelection?.mode === "external" && activeSubtitleSelection.track?.url) {
        const syncedIdx = menuIndexForSource(activeSubtitleSelection.track.url);
        if (syncedIdx >= 0) selectedSubtitleTrack = syncedIdx;
      }
      extensionSubsFetched = true;
    } catch (error) {
      console.error("failed to fetch extension subtitles:", error);
    } finally {
      fetchingExtensionSubs = false;
    }

    if (playerFileLoaded && !subtitlePrefApplied && !userPickedSubtitle) {
      restoreTrackPreferences();
    }
  }
 
  async function playerSeek(seconds) {
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcSeek?.(seconds); } catch {}
      return;
    }
    await invoke("seek_video", { seconds }).catch(e => console.error("seek_video failed:", e));
  }

  async function togglePlay() {
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcTogglePlay?.(); } catch {}
      return;
    }
    await invoke("cycle_pause").catch(e => console.error("cycle_pause failed:", e));
  }
 
  async function setSpeed(rate) {
    playbackRate = rate;
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcSetRate?.(rate); } catch {}
      return;
    }
    await invoke("mpv_set_option_string", { name: "speed", value: String(rate) }).catch(() => {});
  }
 
  // the debrid extension chosen as streaming client, or null for the built-in
  // torrent pipeline (also when the chosen extension is missing or disabled)
  async function resolveStreamingClient() {
    try {
      return await invoke("get_streaming_client");
    } catch (e) {
      console.error("Failed to resolve streaming client:", e);
      return null;
    }
  }
 
  // Stream a magnet through a debrid extension instead of the local torrent
  // pipeline: resolve a remote HTTP URL and hand it straight to mpv. The file
  // was already chosen by Magnolia's selection (fileIndex is the debrid file
  // id from list_debrid_files), so the extension just resolves that id.
  async function startDebridStream(debridExt) {
    loading = true;
    loadingPhase = "initializing";
    loadingStatus.status = `Resolving via ${debridExt.manifest.debrid_name || debridExt.manifest.name}...`;
    loadingStatus.phaseProgress = 30;
 
    try {
      const url = await invoke("resolve_debrid_stream", {
        extId: debridExt.id,
        magnet: magnetLink,
        fileId: fileIndex !== null ? Number(fileIndex) : null,
        fileName: selectedFileName ?? null,
        season: seasonNum ?? null,
        episode: episodeNum ?? null,
        episodeTitle: mediaType === "movie" ? null : (initialEpisodeTitle || episodeName || null),
        mediaType: mediaType ?? null,
      });
      src = url;
      loadingStatus.status = "Starting player...";
      loadingStatus.phaseProgress = 90;
      await loadIntoPlayer(src);
      // loading = false is set by the file_loaded mpv event listener
    } catch (error) {
      // Keep the loading overlay up so the error text + Cancel button stay
      // visible (matches the built-in pipeline's poll-error behaviour).
      console.error("Debrid resolve failed:", error);
      loadingStatus.status = `${debridExt.manifest.debrid_name || debridExt.manifest.name}: ${error}`;
      loadingPhase = "error";
    }
  }
 
  // how far into the file playback resumes (0 to 1), from the duration saved with the
  // watch progress. lets the backend fetch that part of the file before mpv asks for it
  function resumeFraction() {
    if (!(initialTimestamp > 0) || !mediaId || !mediaType) return null;
    const key = seasonNum != null && episodeNum != null
      ? `${mediaId}-${mediaType}-S${seasonNum}-E${episodeNum}`
      : `${mediaId}-${mediaType}`;
    const saved = $watchProgressStore[key];
    if (!saved?.duration || saved.duration <= 0) return null;
    const fraction = initialTimestamp / saved.duration;
    return fraction > 0 && fraction < 1 ? fraction : null;
  }
 
  // mpv opens directly at the resume point, so nothing from the start of the file is
  // fetched or decoded first
  async function loadIntoPlayer(path) {
    resetTrackPrefsForNewLoad();
    const resumePosition = initialTimestamp > 0 && !hasSeekedToInitial ? initialTimestamp : null;
    if (resumePosition !== null) hasSeekedToInitial = true;
    if (isVlcMode()) {
      chapters = [];
      loadedFileSubtitles = [];
      vlcUsingOverlaySub = false;
      loadingStatus.status = "Starting VLC...";
      await stopMpvBriefly();
      await applyAllSubtitleSettingsToMpv();
      if (!window.MagnoliaAndroid?.vlcLoad) {
        loadingStatus.status = "VLC bridge unavailable in this build.";
        loadingPhase = "error";
        return;
      }
      if (resumePosition && resumePosition > 0) {
        currentTime = resumePosition;
      }
      window.MagnoliaAndroid.vlcLoad(path, resumePosition ?? 0);
      applyVideoZoomToMpv();
      return;
    }
    if (isAndroid) {
      try { window.MagnoliaAndroid?.vlcSetActive?.(false); } catch {}
    }
    await invoke("load_file", { path, resumePosition });
  }
 
  async function startStreamProcess() {
    if (handleId === null || fileIndex === null) {
      // No torrent handle, but a debrid client may still resolve a bare magnet.
      const debridExt = await resolveStreamingClient();
      if (debridExt && magnetLink) {
        await startDebridStream(debridExt);
      } else {
        loading = false;
      }
      return;
    }
 
    const debridExt = await resolveStreamingClient();
    if (debridExt) {
      await startDebridStream(debridExt);
      return;
    }
 
    const numericHandle = Number(handleId);
    const numericFile = Number(fileIndex);
 
    loading = true;
    loadingPhase = "initializing";
    loadingStatus.status = "Preparing torrent stream...";
    loadingStatus.phaseProgress = 10;
 
    try {
      await invoke("prepare_stream", {
        handleId: numericHandle,
        fileIndex: numericFile,
        resumeFraction: resumeFraction(),
      });
    } catch (error) {
      console.error("Failed to prepare stream:", error);
      loadingStatus.status = "Error preparing stream";
      loading = false;
      return;
    }
 
    streamIsTorrent = true;
    if (!statsInterval) {
      statsInterval = setInterval(async () => {
        try {
          streamStats = await invoke("get_stream_stats", {
            handleId: numericHandle,
            fileIndex: numericFile,
          });
          statSamples = [
            ...statSamples.slice(-(STATS_HISTORY - 1)),
            { down: streamStats.download_speed, up: streamStats.upload_speed },
          ];
        } catch {
          // the torrent isn't in the session yet
        }
      }, 1000);
    }
 
    let pollInFlight = false;
    const pollStatus = async () => {
      // a slow backend reply must not stack up overlapping polls
      if (pollInFlight) return;
      pollInFlight = true;
      try {
        const status = await invoke("get_stream_status", {
          handleId: numericHandle,
          fileIndex: numericFile,
        });
 
        loadingStatus.progress = status.progress_bytes || 0;
        loadingStatus.total = status.total_bytes || 0;
        
        if (loadingStatus.total > 0) {
            torrentProgress = (loadingStatus.progress / loadingStatus.total) * 100;
        }
 
        loadingStatus.peers = status.peers || 0;
        loadingStatus.speed = status.download_speed
          ? status.download_speed * 125000
          : 0;
 
        if (status.status === "ready" && status.stream_info?.url && !src) {
          src = status.stream_info.url;
          if (pollInterval) {
            clearInterval(pollInterval);
            pollInterval = null;
          }
          // Hand off to mpv
          loadingStatus.status = "Starting player...";
          loadingStatus.phaseProgress = 90;
          await loadIntoPlayer(src);
          // loading = false will be set by the file_loaded mpv event listener
        } else {
          loadingPhase = "buffering";
          const mb = ((loadingStatus.progress || 0) / (1024 * 1024)).toFixed(1);
          const peers = loadingStatus.peers || 0;
          loadingStatus.status =
            peers > 0 || loadingStatus.progress > 0
              ? `Buffering stream... (${peers} peers · ${mb} MB)`
              : "Buffering stream... (connecting to peers)";
          loadingStatus.phaseProgress = 50;
        }
      } catch (error) {
        console.error("Failed to poll stream status:", error);
        loadingStatus.status = "Error loading stream";
      } finally {
        pollInFlight = false;
      }
    };
 
    await pollStatus();
    if (!pollInterval) {
      pollInterval = setInterval(pollStatus, STREAM_POLL_INTERVAL);
    }
  }
 
  // librqbit stops a torrent for good on fatal errors (a full disk, say), and mpv only sees
  // the stream die, which would leave a see-through hole where the video was
  async function checkStreamError() {
    if (!streamIsTorrent || handleId === null || loadingPhase === "error") return;
    const error = await invoke("get_stream_error", { handleId: Number(handleId) }).catch(() => null);
    if (!error || loadingPhase === "error") return;
    console.error("torrent stopped with an error:", error);
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcStop?.(); } catch {}
    }
    await invoke("mpv_run_command", { args: ["stop"] }).catch(() => {});
    playing = false;
    loadingStatus.status = describeStreamError(error);
    loadingPhase = "error";
    loading = true;
  }
 
  function describeStreamError(error) {
    if (/not enough space|no space left|os error (112|28)\b/i.test(error)) {
      return "Your disk is full, so the stream had to stop. Free up some space and try again.";
    }
    return `The stream stopped: ${error}`;
  }
 
  function toggleMute() {
    muted = !muted;
    // Mute/unmute will be synced via reactive statements
  }
 
  function changeVolume(e) {
    volume = parseFloat(e.target.value);
    if (volume > 0) {
      muted = false;
      // HTML5 Audio syncs via reactive statements, no setMuted method
    }
    // Volume will be synced via reactive statements
  }
 
  let wasMaximizedBeforeFullscreen = false;
 
  async function toggleFullscreen() {
    const appWindow = getCurrentWindow();
    if (pipMode) await exitPip();
    try {
      if (!fullscreen) {
        // Windows WebView2 glitches when fullscreening a maximized window —
        // restore it first, then fullscreen (and re-maximize on exit).
        wasMaximizedBeforeFullscreen = false;
        if (isWindows && (await appWindow.isMaximized())) {
          wasMaximizedBeforeFullscreen = true;
          await appWindow.unmaximize();
        }
        await appWindow.setFullscreen(true);
        fullscreen = true;
      } else {
        await appWindow.setFullscreen(false);
        fullscreen = false;
        if (isWindows && wasMaximizedBeforeFullscreen) {
          wasMaximizedBeforeFullscreen = false;
          await appWindow.maximize();
        }
      }
    } catch (err) {
      console.error("Fullscreen error:", err);
    }
  }
 
  // menus leave the way they came, unless the system asks for less motion
  const reducedMotion = window.matchMedia?.("(prefers-reduced-motion: reduce)").matches;
  const menuOut = { duration: reducedMotion ? 0 : 120 };
  const submenuOut = { x: 14, duration: reducedMotion ? 0 : 150 };
 
  // the short edge never goes under this, so the menus keep room to open
  const PIP_MIN_SHORT_EDGE = 180;
 
  // width / height of the video, which the mini player window keeps as it is resized
  let videoAspect = 16 / 9;
  let pipResizeUnlisten = null;
  let pipResizeTimer = null;
 
  // the mini player's size for a given long edge, in the video's shape
  function pipSize(longEdge) {
    return videoAspect >= 1
      ? { width: longEdge, height: Math.round(longEdge / videoAspect) }
      : { width: Math.round(longEdge * videoAspect), height: longEdge };
  }
 
  // macos locks the ratio natively while the window is dragged. elsewhere the height is
  // put back in line with the width once a resize settles
  async function lockPipAspect() {
    await invoke("set_mini_player_window", { active: true, aspect: videoAspect }).catch(() => {});
    if (isMacOS || pipResizeUnlisten) return;
    const appWindow = getCurrentWindow();
    pipResizeUnlisten = await appWindow.onResized(() => {
      clearTimeout(pipResizeTimer);
      pipResizeTimer = setTimeout(async () => {
        if (!pipMode) return;
        const scale = await appWindow.scaleFactor();
        const size = (await appWindow.innerSize()).toLogical(scale);
        const height = Math.round(size.width / videoAspect);
        if (Math.abs(height - size.height) > 1) {
          await appWindow.setSize(new LogicalSize(size.width, height));
        }
      }, 150);
    });
  }
 
  async function unlockPipAspect() {
    clearTimeout(pipResizeTimer);
    pipResizeUnlisten?.();
    pipResizeUnlisten = null;
    await invoke("set_mini_player_window", { active: false, aspect: null }).catch(() => {});
  }
 
  // a new file can have a different shape: keep the width, fix the height
  async function refitPipWindow() {
    const appWindow = getCurrentWindow();
    try {
      const scale = await appWindow.scaleFactor();
      const size = (await appWindow.innerSize()).toLogical(scale);
      const min = pipMinSize();
      const width = Math.max(size.width, min.width);
      await appWindow.setMinSize(new LogicalSize(min.width, min.height));
      await appWindow.setSize(new LogicalSize(width, Math.round(width / videoAspect)));
      await invoke("set_mini_player_window", { active: true, aspect: videoAspect });
    } catch (err) {
      console.error("PiP refit error:", err);
    }
  }
 
  function pipMinSize() {
    const size = pipSize(PIP_MIN_WIDTH);
    const shortEdge = Math.min(size.width, size.height);
    if (shortEdge >= PIP_MIN_SHORT_EDGE) return size;
    const grow = PIP_MIN_SHORT_EDGE / shortEdge;
    return { width: Math.round(size.width * grow), height: Math.round(size.height * grow) };
  }
 
  function notifyPipMode() {
    window.dispatchEvent(new CustomEvent("videoPipMode", { detail: { active: pipMode } }));
  }
 
  async function enterPip() {
    const appWindow = getCurrentWindow();
    try {
      if (fullscreen) {
        await appWindow.setFullscreen(false);
        fullscreen = false;
        wasMaximizedBeforeFullscreen = false;
      }
      const scale = await appWindow.scaleFactor();
      const maximized = await appWindow.isMaximized();
      const size = (await appWindow.innerSize()).toLogical(scale);
      const position = (await appWindow.outerPosition()).toLogical(scale);
      preWindowState = { maximized, size, position };
      if (maximized) await appWindow.unmaximize();
 
      // the configured min size is larger than the pip window, so drop it first
      const pipMin = pipMinSize();
      const pip = pipSize(PIP_WIDTH);
      if (pip.width < pipMin.width) Object.assign(pip, pipMin);
      await appWindow.setMinSize(new LogicalSize(pipMin.width, pipMin.height));
      await appWindow.setSize(new LogicalSize(pip.width, pip.height));
 
      const monitor = await currentMonitor();
      if (monitor) {
        const area = monitor.workArea ?? { position: monitor.position, size: monitor.size };
        const origin = area.position.toLogical(monitor.scaleFactor);
        const bounds = area.size.toLogical(monitor.scaleFactor);
        await appWindow.setPosition(new LogicalPosition(
          Math.round(origin.x + bounds.width - pip.width - PIP_MARGIN),
          Math.round(origin.y + bounds.height - pip.height - PIP_MARGIN)
        ));
      }
 
      await lockPipAspect();
 
      await appWindow.setAlwaysOnTop(pipAlwaysOnTop);
      pipMode = true;
      closeAllMenus();
      notifyPipMode();
    } catch (err) {
      console.error("Enter PiP error:", err);
    }
  }
 
  async function exitPip() {
    const appWindow = getCurrentWindow();
    try {
      // the ratio lock has to go before the window gets its old shape back
      await unlockPipAspect();
      await appWindow.setAlwaysOnTop(false);
      await appWindow.setMinSize(new LogicalSize(WINDOW_MIN_WIDTH, WINDOW_MIN_HEIGHT));
      if (preWindowState) {
        const { maximized, size, position } = preWindowState;
        await appWindow.setSize(new LogicalSize(
          Math.max(size.width, WINDOW_MIN_WIDTH),
          Math.max(size.height, WINDOW_MIN_HEIGHT)
        ));
        await appWindow.setPosition(new LogicalPosition(position.x, position.y));
        if (maximized) await appWindow.maximize();
      }
    } catch (err) {
      console.error("Exit PiP error:", err);
    } finally {
      preWindowState = null;
      pipMode = false;
      notifyPipMode();
    }
  }
 
  function togglePip() {
    return pipMode ? exitPip() : enterPip();
  }
 
  async function togglePipAlwaysOnTop() {
    pipAlwaysOnTop = !pipAlwaysOnTop;
    try {
      await getCurrentWindow().setAlwaysOnTop(pipMode && pipAlwaysOnTop);
    } catch (err) {
      console.error("Always on top error:", err);
    }
  }
 
  function closeAllMenus() {
    showAudioMenu = false;
    showSubtitleMenu = false;
    showChaptersMenu = false;
    showPlayerMenu = false;
    showAudioSubmenu = false;
    showSubtitleSubmenu = false;
    showSubtitleSettings = false;
    showStatsSubmenu = false;
    showScalingSubmenu = false;
    showZoomSubmenu = false;
    showEpisodesPanel = false;
  }
 
  function getClientX(event) {
    if (event.touches && event.touches.length > 0) {
      return event.touches[0].clientX;
    }
    if (event.changedTouches && event.changedTouches.length > 0) {
      return event.changedTouches[0].clientX;
    }
    return event.clientX;
  }
 
  function handleProgressHover(event) {
    if (!progressBar || !isFinite(duration)) return;
    const clientX = getClientX(event);
    if (!isFinite(clientX)) return;
    const rect = progressBar.getBoundingClientRect();
    if (!rect.width) return;
    const ratio = Math.min(Math.max((clientX - rect.left) / rect.width, 0), 1);
    hoverTime = ratio * duration;
    hoverX = Math.min(Math.max(clientX - rect.left, 0), rect.width);
    if (isSeeking) {
      seekPreviewTime = hoverTime;
    }
  }
 
  function handleProgressLeave() {
    hoverTime = null;
    hoverX = 0;
  }
 
  function startDrag(event) {
    isSeeking = true;
    document.body.style.userSelect = "none";
    handleProgressHover(event);
  }
 
  function handleDrag(event) {
    if (!isSeeking) return;
    handleProgressHover(event);
  }
 
  function stopDrag(event) {
    if (!isSeeking) return;
    isSeeking = false;
    document.body.style.userSelect = "";
    handleProgressHover(event);
    if (hoverTime !== null && isFinite(duration)) {
      const newTime = Math.min(Math.max(hoverTime, 0), duration);
      currentTime = newTime;
      playerSeek(newTime);
    }
    justSeeked = true;
    setTimeout(() => {
      justSeeked = false;
    }, 500);
  }
 
  function handleProgressTouchStart(event) {
    if (!progressBar || !isFinite(duration) || duration <= 0) return;
    event.preventDefault();
    event.stopPropagation();
    clearTimeout(controlsTimeout);
    isSeeking = true;
    handleProgressHover(event);
  }
 
  function handleProgressTouchMove(event) {
    if (!isSeeking) return;
    event.preventDefault();
    event.stopPropagation();
    handleProgressHover(event);
  }
 
  function handleProgressTouchEnd(event) {
    if (!isSeeking) return;
    event.stopPropagation();
    handleProgressHover(event);
    isSeeking = false;
    const targetTime = hoverTime !== null ? hoverTime : seekPreviewTime;
    if (isFinite(targetTime) && isFinite(duration) && duration > 0) {
      const newTime = Math.min(Math.max(targetTime, 0), duration);
      currentTime = newTime;
      playerSeek(newTime);
    }
    hoverTime = null;
    justSeeked = true;
    setTimeout(() => {
      justSeeked = false;
    }, 500);
    if (isMobile) scheduleControlsHide();
  }
 
  // Convert mpv's seekable ranges (seconds) into clamped, merged percent
  // segments for the seek bar. Merging close ranges and dropping sub-pixel
  // slivers keeps the bar from flickering as the cache state updates.
  function deriveBufferedRanges(ranges, dur) {
    if (!dur || !isFinite(dur) || dur <= 0 || !ranges || ranges.length === 0) return [];
    const sorted = ranges
      .map((r) => ({
        start: Math.max(0, Math.min(r.start, dur)),
        end: Math.max(0, Math.min(r.end, dur)),
      }))
      .filter((r) => r.end > r.start)
      .sort((a, b) => a.start - b.start);
    const merged = [];
    for (const r of sorted) {
      const last = merged[merged.length - 1];
      if (last && r.start <= last.end + 0.5) {
        last.end = Math.max(last.end, r.end);
      } else {
        merged.push({ ...r });
      }
    }
    return merged
      .map((r) => ({
        start: (r.start / dur) * 100,
        width: ((r.end - r.start) / dur) * 100,
      }))
      .filter((r) => r.width >= 0.15);
  }
 
  // the parts of `ranges` ({start, width} in % of the bar) inside one segment, in % of
  // that segment
  function clipRanges(ranges, segStart, segEnd) {
    const span = segEnd - segStart;
    const out = [];
    for (const r of ranges) {
      const start = Math.max(r.start, segStart);
      const end = Math.min(r.start + r.width, segEnd);
      if (end > start) out.push({ left: ((start - segStart) / span) * 100, width: ((end - start) / span) * 100 });
    }
    return out;
  }
 
  // the seek bar as one segment per chapter (a single one without chapters), each
  // carrying its own slice of what is already available
  function buildSeekSegments(chapterList, dur, buffered, pieces) {
    const bounds = [0];
    if (dur > 0) {
      for (const ch of chapterList || []) {
        const pct = (ch.start_time / dur) * 100;
        // chapters too short to draw fold into the one before
        if (pct - bounds[bounds.length - 1] < 0.6 || pct > 99.4) continue;
        bounds.push(pct);
      }
    }
    return bounds.map((start, i) => {
      const end = i + 1 < bounds.length ? bounds[i + 1] : 100;
      return {
        start,
        end,
        // downloaded to disk or held in the player's cache, drawn as a single layer
        available: clipRanges([...pieces, ...buffered], start, end),
      };
    });
  }
 
  // the backend owns every watch rule; this only reports where playback is.
  // media details go along once per session so the title lands in watch history
  async function saveProgress({ withHistory = false } = {}) {
    if (!mediaId || !mediaType) return;
    // Never overwrite a saved resume point with 0 if the player closes before loading finishes
    if (loading && currentTime <= 0 && initialTimestamp > 0) return;
    const update = {
      mediaId: Number(mediaId),
      mediaType,
      season: seasonNum,
      episode: episodeNum,
      position: currentTime,
      duration,
      completed: markedCompleted,
      media: withHistory ? await historyMedia() : null,
    };
    await watchProgressStore.recordProgress(update);
  }
 
  // mpv reached the credits or the end of the file, as decided by the backend
  function markCompleted() {
    if (markedCompleted) return;
    markedCompleted = true;
    saveProgress();
  }
 
  // quick play hands over the stored history item, which has no season list
  async function historyMedia() {
    if (mediaType !== 'tv' || metadata?.seasons) return metadata;
    try {
      const series = await getMediaDetails({ ...(metadata || {}), id: mediaId, media_type: 'tv' });
      return { ...metadata, seasons: series.seasons, number_of_seasons: series.number_of_seasons };
    } catch (e) {
      console.warn('failed to fetch series info for watch history:', e);
      return metadata;
    }
  }
 
  // the credit is plain html, and following its links inside the webview would replace the
  // whole app, so they go to the system browser instead
  async function openAttributionLink(event) {
    const link = event.target.closest("a[href]");
    if (!link) return;
    event.preventDefault();
    try {
      const { open } = await import("@tauri-apps/plugin-shell");
      await open(link.href);
    } catch (e) {
      console.error("failed to open link:", e);
    }
  }
 
  function setStalled(next) {
    if (next === stalled) return;
    stalled = next;
    clearTimeout(stallTimer);
    if (next) {
      stallTimer = setTimeout(() => { showBufferingIndicator = true; }, BUFFERING_SHOW_DELAY);
    } else {
      showBufferingIndicator = false;
    }
  }
 
  function handleMpvProgress(payload) {
    if (payload.time_pos !== undefined && payload.time_pos !== null) {
      currentTime = payload.time_pos;
    }
    if (payload.duration !== undefined && payload.duration !== null && payload.duration > 0) {
      duration = payload.duration;
    }
    playing = payload.is_playing;
    setStalled(!!payload.is_buffering || !!payload.is_seeking);
 
    // Check for cache clearing on completion
    if (duration > 0 && currentTime / duration > 0.9 && clearCacheAfterWatch && !cacheCleared && mediaId) {
      cacheCleared = true;
      invoke('clear_cache_item', { id: mediaId.toString() }).catch(e => console.error('Failed to clear cache', e));
    }
 
    checkSkipSections();
 
    // Track progress periodically (every 10 seconds)
    if (playing && !loading && currentTime > 0 && mediaId && mediaType) {
      if (!progressTrackingInterval) {
        progressTrackingInterval = setInterval(() => {
          if (playing && !loading && currentTime > 0 && mediaId && mediaType) {
            const withHistory = !watchHistoryAdded && !!metadata;
            if (withHistory) watchHistoryAdded = true;
            saveProgress({ withHistory });
          }
        }, 10000);
      }
    } else if (progressTrackingInterval && !playing) {
      clearInterval(progressTrackingInterval);
      progressTrackingInterval = null;
    }
  }
 
  function checkSkipSections() {
    if (!chapters || chapters.length === 0 || !duration) return;
 
    // Find current chapter (using start_time property)
    let currentChapter = null;
    for (let i = 0; i < chapters.length; i++) {
      const chapter = chapters[i];
      const nextChapter = chapters[i + 1];
      const chapterStart = chapter.start_time;
      const chapterEnd = nextChapter ? nextChapter.start_time : duration;
      
      if (currentTime >= chapterStart && currentTime < chapterEnd) {
        currentChapter = { ...chapter, end_time: chapterEnd };
        break;
      }
    }
 
// Check for skippable section
    if (currentChapter && currentChapter.title) {
      // chapters arrive from the backend already classified
      if (currentChapter.is_skippable && currentSkipSection?.title !== currentChapter.title && showSkipPrompts) {
        // New skippable section detected
        console.log('Skip section detected:', currentChapter.title);
        currentSkipSection = currentChapter;
        showSkipButton = true;
        skipTimerActive = true;
        skipTimeRemaining = 8;
        skipAnimationKey++; // Force animation restart
        
        // Clear existing timers
        if (skipButtonTimeout) clearTimeout(skipButtonTimeout);
        if (skipTimerInterval) clearInterval(skipTimerInterval);
        
        // Start countdown timer
        skipTimerInterval = setInterval(() => {
          skipTimeRemaining--;
          if (skipTimeRemaining <= 0) {
            clearInterval(skipTimerInterval);
            skipTimerInterval = null;
            skipTimerActive = false;
          }
        }, 1000);
        
        // Auto-hide button after 8 seconds (only if controls aren't shown)
        skipButtonTimeout = setTimeout(() => {
          if (!showControls) {
            showSkipButton = false;
          }
          skipButtonTimeout = null;
        }, 8000);
      }
    } else if (currentSkipSection) {
      // Left the skip section - always hide button
      currentSkipSection = null;
      showSkipButton = false;
      skipTimerActive = false;
      if (skipButtonTimeout) {
        clearTimeout(skipButtonTimeout);
        skipButtonTimeout = null;
      }
      if (skipTimerInterval) {
        clearInterval(skipTimerInterval);
        skipTimerInterval = null;
      }
    }
 
    // Check for next episode button (ending section)
    if (duration > 0 && seasonNum !== null && episodeNum !== null) {
      let shouldShowNext = false;
 
      // Check if current chapter indicates ending
      if (currentChapter?.is_ending) {
        shouldShowNext = true;
      }
 
      // Fallback to existing logic: last chapter is short and at the end
      if (!shouldShowNext) {
        const endingThreshold = duration * 0.85; // Last 15% of video
        const lastChapter = chapters[chapters.length - 1];
        
        // Check if last chapter is in ending section AND duration is less than 15% of total
        if (lastChapter && lastChapter.start_time >= endingThreshold) {
          const lastChapterDuration = duration - lastChapter.start_time;
          const isShortEnding = lastChapterDuration <= (duration * 0.15);
          
          if (isShortEnding && currentTime >= lastChapter.start_time) {
            shouldShowNext = true;
          }
        }
      }
      
      if (shouldShowNext) {
        if (!showNextEpisodeButton) {
          showNextEpisodeButton = true;
        }
      } else if (showNextEpisodeButton) {
        showNextEpisodeButton = false;
      }
    }
  }
 
  function skipSection() {
    if (currentSkipSection) {
      playerSeek(currentSkipSection.end_time);
      showSkipButton = false;
      skipTimerActive = false;
      currentSkipSection = null;
      if (skipButtonTimeout) clearTimeout(skipButtonTimeout);
      if (skipTimerInterval) clearInterval(skipTimerInterval);
    }
  }
 
  async function goToNextEpisode() {
    if (seasonNum === null || episodeNum === null) return;
 
    // moving on to the next episode means this one is done
    markedCompleted = true;
    saveProgress();
 
    await openNextEpisode();
  }
 
  async function openNextEpisode() {
    // split anime episodes share a file, so the backend skips past the rest of this one
    const nextEpisode = await invoke('get_next_episode', {
      mediaId: Number(mediaId),
      mediaType,
      season: seasonNum,
      episode: episodeNum,
    }).catch(() => episodeNum + 1);
    const openDetailForNext = () => {
      dispatch('close');
      window.dispatchEvent(new CustomEvent('openMediaDetail', {
        detail: {
          ...metadata,
          id: Number(mediaId),
          media_type: mediaType,
          autoPlay: true,
          resumeProgress: {
            currentSeason: seasonNum,
            currentEpisode: nextEpisode,
            currentTimestamp: 0
          }
        }
      }));
    };
 
    // the backend readies the next episode's saved torrent, if one was picked
    try {
      const plan = await invoke('prepare_saved_playback', {
        mediaId: Number(mediaId),
        mediaType,
        season: seasonNum,
        episode: nextEpisode,
      });
 
      if (!plan) {
        // no saved torrent, so let the user pick one for the next episode
        console.log('No saved torrent found, opening media detail for torrent selection');
        openDetailForNext();
        return;
      }
 
      console.log('Found saved torrent for next episode:', plan);
      // Close current player before loading next episode
      dispatch('close');
 
      const nextEpTitle =
        episodesData[seasonNum]?.episodes?.find((e) => e.episode_number === nextEpisode)?.name ||
        null;
      const showName = metadata?.name || metadata?.title || title;
      // VideoPlayer will handle stream preparation and show proper loading phases
      window.dispatchEvent(
        new CustomEvent('openVideoPlayer', {
          detail: {
            src: null, // Let VideoPlayer fetch the stream URL
            title: `${showName} - S${seasonNum}E${nextEpisode}`,
            metadata: metadata,
            handleId: plan.handle_id,
            fileIndex: plan.file_index,
            selectedFileName: plan.file_name ?? null,
            initialEpisodeTitle: nextEpTitle,
            magnetLink: plan.magnet_link,
            initialTimestamp: plan.initial_timestamp,
            mediaId: mediaId,
            mediaType: mediaType,
            seasonNum: seasonNum,
            episodeNum: nextEpisode,
          },
        }),
      );
    } catch (error) {
      console.error('Error navigating to next episode:', error);
      openDetailForNext();
    }
  }
 
  async function syncFullscreenState() {
    if (isMobile) return;
    try {
      const appWindow = getCurrentWindow();
      fullscreen = await appWindow.isFullscreen();
    } catch {
      // ignore on platforms without desktop fullscreen API
    }
  }
 
  function close() {
    dispatch("close");
  }
 
  // formatTime moved to src/lib/utils/timeUtils.js
 
  function hasAnyMenuOpen() {
    return (
      showPlayerMenu ||
      showChaptersMenu ||
      showAudioSubmenu ||
      showSubtitleSubmenu ||
      showSubtitleSettings ||
      showStatsSubmenu ||
      showScalingSubmenu ||
      showZoomSubmenu ||
      showEpisodesPanel
    );
  }
 
  $: anyMenuOpen =
    showPlayerMenu ||
    showChaptersMenu ||
    showAudioSubmenu ||
    showSubtitleSubmenu ||
    showSubtitleSettings ||
    showStatsSubmenu ||
    showScalingSubmenu ||
    showZoomSubmenu ||
    showEpisodesPanel;
 
  $: hasMobileSubmenu =
    isMobile &&
    (showAudioSubmenu ||
      showSubtitleSubmenu ||
      showSubtitleSettings ||
      showStatsSubmenu ||
      showZoomSubmenu);
 
  function scheduleControlsHide() {
    clearTimeout(controlsTimeout);
    const delay = isMobile ? 3500 : CONTROLS_HIDE_TIMEOUT;
    controlsTimeout = setTimeout(() => {
      // Don't hide controls if any menu is open
      if (playing && !isSeeking && !hasAnyMenuOpen()) {
        showControls = false;
        window.dispatchEvent(new CustomEvent("videoControlsVisibility", { detail: { visible: false } }));
      }
    }, delay);
  }
 
  function handleMouseMove() {
    // Ignore synthetic mousemove fired after touch events on iOS/mobile
    if (isMobile) return;
    if (!showControls) {
      showControls = true;
      window.dispatchEvent(new CustomEvent("videoControlsVisibility", { detail: { visible: true } }));
    }
    scheduleControlsHide();
  }
 
  function handleVideoSurfaceClick() {
    if (!isMobile) {
      togglePlay();
      return;
    }
    if (hasAnyMenuOpen()) {
      closeAllMenus();
      scheduleControlsHide();
      return;
    }
    showControls = !showControls;
    window.dispatchEvent(new CustomEvent("videoControlsVisibility", { detail: { visible: showControls } }));
    if (showControls) {
      scheduleControlsHide();
    } else {
      clearTimeout(controlsTimeout);
    }
  }
 
  function seekRelative(delta) {
    if (!isFinite(currentTime)) return;
    const maxTime = isFinite(duration) && duration > 0 ? duration : currentTime + Math.max(0, delta);
    const newTime = Math.min(Math.max(0, currentTime + delta), maxTime);
    currentTime = newTime;
    playerSeek(newTime);
    showShortcutIndicator(
      delta < 0 ? "seek-backward" : "seek-forward",
      `${delta > 0 ? "+" : ""}${delta}s`,
      delta < 0 ? "ri-rewind-fill" : "ri-speed-fill",
      delta
    );
    if (isMobile) scheduleControlsHide();
  }
 
  async function handleMobilePlayToggle() {
    await togglePlay();
    if (isMobile) scheduleControlsHide();
  }
 
 
  function getCountryCode(languageCode) {
    if (!languageCode) return null;
    const code = languageCode.toLowerCase();
    const map = {
      'en': 'US', 'eng': 'US',
      'ja': 'JP', 'jpn': 'JP',
      'fr': 'FR', 'fra': 'FR', 'fre': 'FR',
      'de': 'DE', 'deu': 'DE', 'ger': 'DE',
      'es': 'ES', 'spa': 'ES',
      'it': 'IT', 'ita': 'IT',
      'pt': 'PT', 'por': 'PT',
      'ru': 'RU', 'rus': 'RU',
      'zh': 'CN', 'zho': 'CN', 'chi': 'CN',
      'ko': 'KR', 'kor': 'KR',
      'hi': 'IN', 'hin': 'IN',
      'ar': 'SA', 'ara': 'SA',
      'tr': 'TR', 'tur': 'TR',
      'pl': 'PL', 'pol': 'PL',
      'nl': 'NL', 'nld': 'NL', 'dut': 'NL',
      'sv': 'SE', 'swe': 'SE',
      'no': 'NO', 'nor': 'NO',
      'da': 'DK', 'dan': 'DK',
      'fi': 'FI', 'fin': 'FI',
      'vi': 'VN', 'vie': 'VN',
      'th': 'TH', 'tha': 'TH',
      'id': 'ID', 'ind': 'ID',
      'ms': 'MY', 'msa': 'MY', 'may': 'MY',
      'uk': 'UA', 'ukr': 'UA',
      'cs': 'CZ', 'ces': 'CZ', 'cze': 'CZ',
      'hu': 'HU', 'hun': 'HU',
      'ro': 'RO', 'ron': 'RO', 'rum': 'RO',
      'bg': 'BG', 'bul': 'BG',
      'el': 'GR', 'ell': 'GR', 'gre': 'GR',
      'he': 'IL', 'heb': 'IL',
      'fa': 'IR', 'fas': 'IR', 'per': 'IR',
      'ur': 'PK', 'urd': 'PK',
      'bn': 'BD', 'ben': 'BD',
      'ta': 'IN', 'tam': 'IN',
      'te': 'IN', 'tel': 'IN',
      'mr': 'IN', 'mar': 'IN',
      'gu': 'IN', 'guj': 'IN',
      'kn': 'IN', 'kan': 'IN',
      'ml': 'IN', 'mal': 'IN',
      'pa': 'IN', 'pan': 'IN',
      'sr': 'RS', 'srp': 'RS',
      'hr': 'HR', 'hrv': 'HR',
      'sl': 'SI', 'slv': 'SI',
      'sk': 'SK', 'slk': 'SK', 'slo': 'SK',
      'et': 'EE', 'est': 'EE',
      'lv': 'LV', 'lav': 'LV',
      'lt': 'LT', 'lit': 'LT',
      'ca': 'ES', 'cat': 'ES',
      'eu': 'ES', 'eus': 'ES', 'baq': 'ES',
      'gl': 'ES', 'glg': 'ES',
      'tl': 'PH', 'tgl': 'PH',
      'is': 'IS', 'isl': 'IS', 'ice': 'IS',
      'ga': 'IE', 'gle': 'IE',
      'cy': 'GB', 'cym': 'GB', 'wel': 'GB',
      'sq': 'AL', 'sqi': 'AL', 'alb': 'AL',
      'mk': 'MK', 'mkd': 'MK', 'mac': 'MK',
      'bs': 'BA', 'bos': 'BA',
      'az': 'AZ', 'aze': 'AZ',
      'kk': 'KZ', 'kaz': 'KZ',
      'uz': 'UZ', 'uzb': 'UZ',
      'hy': 'AM', 'hye': 'AM', 'arm': 'AM',
      'ka': 'GE', 'kat': 'GE', 'geo': 'GE',
      'be': 'BY', 'bel': 'BY',
      'mn': 'MN', 'mon': 'MN',
      'ne': 'NP', 'nep': 'NP',
      'si': 'LK', 'sin': 'LK',
      'km': 'KH', 'khm': 'KH',
      'lo': 'LA', 'lao': 'LA',
      'my': 'MM', 'mya': 'MM', 'bur': 'MM',
      'am': 'ET', 'amh': 'ET',
      'sw': 'TZ', 'swa': 'TZ',
      'af': 'ZA', 'afr': 'ZA',
      'zu': 'ZA', 'zul': 'ZA',
      'xh': 'ZA', 'xho': 'ZA',
      'st': 'ZA', 'sot': 'ZA',
      'tn': 'ZA', 'tsn': 'ZA',
      'ts': 'ZA', 'tso': 'ZA',
      'ss': 'ZA', 'ssw': 'ZA',
      've': 'ZA', 'ven': 'ZA',
      'nr': 'ZA', 'nbl': 'ZA',
      'ny': 'MW', 'nya': 'MW',
      'mg': 'MG', 'mlg': 'MG',
      'so': 'SO', 'som': 'SO',
      'ha': 'NG', 'hau': 'NG',
      'ig': 'NG', 'ibo': 'NG',
      'yo': 'NG', 'yor': 'NG',
      'rw': 'RW', 'kin': 'RW',
      'lg': 'UG', 'lug': 'UG',
      'ln': 'CD', 'lin': 'CD',
      'wo': 'SN', 'wol': 'SN',
      'ff': 'SN', 'ful': 'SN',
      'bm': 'ML', 'bam': 'ML',
      'dy': 'SN', 'dyu': 'SN',
      'ak': 'GH', 'aka': 'GH',
      'ee': 'GH', 'ewe': 'GH',
      'gaa': 'GH',
      'kri': 'SL',
      'men': 'SL',
      'tem': 'SL',
      'vai': 'LR',
      'kpe': 'LR',
      'man': 'GM',
      'sus': 'GN',
      'pulaar': 'SN',
      'soninke': 'ML',
      'zarma': 'NE',
      'hausa': 'NG',
      'kanuri': 'NG',
      'fulfulde': 'NG',
      'tamasheq': 'ML',
      'songhay': 'ML',
      'dogon': 'ML',
      'bambara': 'ML',
      'malinke': 'ML',
      'senufo': 'CI',
      'baoule': 'CI',
      'bete': 'CI',
      'dioula': 'CI',
      'yacouba': 'CI',
      'gueres': 'CI',
      'dida': 'CI',
      'abey': 'CI',
      'abidji': 'CI',
      'adoukrou': 'CI',
      'alladian': 'CI',
      'attie': 'CI',
      'ebrie': 'CI',
      'nzima': 'CI',
      'agni': 'CI',
      'abron': 'CI',
      'kulango': 'CI',
      'lobi': 'CI',
      'birifor': 'CI',
      'djimini': 'CI',
      'tagbana': 'CI',
      'jamala': 'CI',
      'nafana': 'CI',
      'koulango': 'CI',
      'ligbi': 'CI',
      'numu': 'CI',
      'humburi': 'ML',
      'koroboro': 'ML',
      'koyraboro': 'ML',
      'koyra': 'ML',
      'chiini': 'ML',
      'tasawaq': 'NE',
      'tedaga': 'TD',
      'dazaga': 'TD',
      'buduma': 'TD',
      'kotoko': 'CM',
      'mousgoum': 'CM',
      'massa': 'CM',
      'tupuri': 'CM',
      'mundang': 'CM',
      'gidar': 'CM',
      'fali': 'CM',
      'daba': 'CM',
      'guiziga': 'CM',
      'mofu': 'CM',
      'mafa': 'CM',
      'kapsiki': 'CM',
      'bana': 'CM',
      'zizilivakan': 'CM',
      'podoko': 'CM',
      'mandara': 'CM',
      'glavda': 'NG',
      'guduf': 'NG',
      'lamang': 'NG',
      'hide': 'NG',
      'vizik': 'NG',
      'vemgo': 'NG',
      'mabas': 'NG',
      'xedi': 'NG',
      'hdi': 'CM',
      'marga': 'NG',
      'kilba': 'NG',
      'bura': 'NG',
      'pabir': 'NG',
      'cibak': 'NG',
      'kamwe': 'NG',
      'margi': 'NG',
      'nggam': 'TD',
      'sar': 'TD',
      'mbay': 'TD',
      'ngambay': 'TD',
      'laka': 'TD',
      'kaba': 'TD',
      'gula': 'TD',
      'tumak': 'TD',
      'nancere': 'TD',
      'gabri': 'TD',
      'kwang': 'TD',
      'lele': 'TD',
      'kim': 'TD',
      'besme': 'TD',
      'mesme': 'TD',
      'masa': 'TD',
      'musey': 'TD',
      'marba': 'TD',
      'monogoy': 'TD',
      'kera': 'TD',
      'wina': 'CM',
      'giziga': 'CM',
      'north': 'CM',
      'south': 'CM',
      'baldemu': 'CM',
      'zulgwa': 'CM',
      'gemzek': 'CM',
      'minew': 'CM',
      'dugwor': 'CM',
      'mikiri': 'CM',
      'cuvok': 'CM',
      'merey': 'CM',
      'dugwur': 'CM',
      'mofu-gudur': 'CM',
      'mofu-north': 'CM',
      'mofu-south': 'CM',
      'tshang': 'CM',
      'gude': 'NG',
      'nzanyi': 'NG',
      'holma': 'NG',
      'bacama': 'NG',
      'bata': 'NG',
      'fali-mubi': 'NG',
      'fali-kiria': 'NG',
      'fali-jilbu': 'NG',
      'fali-gili': 'NG',
      'fali-bwahara': 'NG',
      'higi': 'NG',
      'bana': 'CM',
      'hya': 'CM',
      'psikye': 'CM',
      'kamwe': 'NG',
      'guduf-gava': 'NG',
      'glavda': 'NG',
      'cineni': 'NG',
      'dghwede': 'NG',
      'guduf': 'NG',
      'gava': 'NG',
      'cikide': 'NG',
      'chinene': 'NG',
      'nakatsa': 'NG',
      'gvoko': 'NG',
      'htan': 'NG',
      'tur': 'NG',
      'vemgo-mabas': 'NG',
      'lamang': 'NG',
      'hdi': 'CM',
      'mafa': 'CM',
      'matakam': 'CM',
      'mofu': 'CM',
      'cuvok': 'CM',
      'merey': 'CM',
      'dugwor': 'CM',
      'zulgwa': 'CM',
      'gemzek': 'CM',
      'minew': 'CM',
      'mikiri': 'CM',
      'dugwur': 'CM',
      'giziga': 'CM',
      'north': 'CM',
      'south': 'CM',
      'baldemu': 'CM',
      'wina': 'CM',
      'kera': 'TD',
      'kwang': 'TD',
      'lele': 'TD',
      'nancere': 'TD',
      'gabri': 'TD',
      'kim': 'TD',
      'besme': 'TD',
      'mesme': 'TD',
      'masa': 'TD',
      'musey': 'TD',
      'marba': 'TD',
      'monogoy': 'TD',
      'tupuri': 'CM',
      'mundang': 'CM',
      'gidar': 'CM',
      'fali': 'CM',
      'daba': 'CM',
      'guiziga': 'CM',
      'mofu': 'CM',
      'mafa': 'CM',
      'kapsiki': 'CM',
      'bana': 'CM',
      'zizilivakan': 'CM',
      'podoko': 'CM',
      'mandara': 'CM',
      'glavda': 'NG',
      'guduf': 'NG',
      'lamang': 'NG',
      'hide': 'NG',
      'vizik': 'NG',
      'vemgo': 'NG',
      'mabas': 'NG',
      'xedi': 'NG',
      'hdi': 'CM',
      'marga': 'NG',
      'kilba': 'NG',
      'bura': 'NG',
      'pabir': 'NG',
      'cibak': 'NG',
      'kamwe': 'NG',
      'margi': 'NG',
      'nggam': 'TD',
      'sar': 'TD',
      'mbay': 'TD',
      'ngambay': 'TD',
      'laka': 'TD',
      'kaba': 'TD',
      'gula': 'TD',
      'tumak': 'TD',
    };
    return map[code] || null;
  }
 
  async function selectAudioTrack(index) {
    const track = videoMetadata?.audio_tracks?.[index];
    if (!track) return;
    selectedAudioTrack = index;
    userPickedAudio = true;
    audioPrefApplied = true;
    loadingAudio = true;
    try {
      if (isVlcMode()) {
        window.MagnoliaAndroid?.vlcSetAudioTrack?.(Number(track.id));
      } else {
        await invoke("mpv_run_command", { args: ["set", "aid", String(track.id)] });
      }
      if (track.lang) localStorage.setItem('lastAudioLanguage', track.lang);
    } catch (e) {
      console.error("Failed to switch audio track:", e);
    } finally {
      loadingAudio = false;
      showAudioMenu = false;
      showAudioSubmenu = false;
    }
    saveTrackPreferences();
  }
 
  async function loadAndroidParsedSubCues(path) {
    if (!isAndroid || !path) {
      androidParsedSubCues = [];
      return;
    }
    try {
      const rawText = await invoke("read_subtitle_text", { path });
      androidParsedSubCues = parseSubtitleCues(rawText);
    } catch (e) {
      console.warn("Failed to parse subtitle cues for Android overlay:", e);
      androidParsedSubCues = [];
    }
  }
 
  // picks the mpv track a source was already loaded into, so choosing it again doesn't add another
  async function loadSubtitleSource(url, getPath) {
    const existing = addedSubTracks.find(t => subtitleSourceUrl(t) === url);
    if (existing) {
      await invoke("mpv_run_command", { args: ["set", "sid", String(existing.id)] });
      const cachedPath = subtitleFiles.get(url) || existing.external_filename || url;
      await loadAndroidParsedSubCues(cachedPath);
      return cachedPath;
    }
    const cached = subtitleFiles.get(url);
    if (cached) {
      try {
        await invoke("mpv_run_command", { args: ["sub-add", cached, "select"] });
        await loadAndroidParsedSubCues(cached);
        return cached;
      } catch {
        subtitleFiles.delete(url);
      }
    }
    const path = await getPath();
    subtitleFiles.set(url, path);
    await loadAndroidParsedSubCues(path);
    await invoke("mpv_run_command", { args: ["sub-add", path, "select"] });
    return path;
  }
  let downloadingSubUrl = null;
  let downloadedSubUrls = new Set();

  function buildSubtitleFilename(track, sourcePath) {
    const extMatch = String(sourcePath || "").match(/\.([a-z0-9]{2,5})$/i);
    const ext = (extMatch ? extMatch[1] : "srt").toLowerCase();
    const baseTitle = (title || "subtitle")
      .replace(/[\\/:*?"<>|]+/g, " ")
      .replace(/\s+/g, " ")
      .trim();
    const epTag =
      mediaType === "tv" && seasonNum != null && episodeNum != null
        ? ` S${String(seasonNum).padStart(2, "0")}E${String(episodeNum).padStart(2, "0")}`
        : "";
    const langTag = (track.lang || track.language || "").trim();
    const langPart = langTag ? ` [${langTag.toUpperCase()}]` : "";
    return `${baseTitle}${epTag}${langPart}.${ext}`;
  }

  async function downloadExternalSubtitle(track) {
    if (!track?.url || downloadingSubUrl) return;
    downloadingSubUrl = track.url;
    try {
      let cachedPath = subtitleFiles.get(track.url);
      if (!cachedPath) {
        cachedPath = await invoke("download_subtitle", { url: track.url });
        subtitleFiles.set(track.url, cachedPath);
      }

      const suggestedName = buildSubtitleFilename(track, cachedPath);
      const extMatch = suggestedName.match(/\.([a-z0-9]{2,5})$/i);
      const ext = (extMatch ? extMatch[1] : "srt").toLowerCase();

      let destinationPath = null;
      if (!isMobile && !isAndroid) {
        const picked = await saveFileDialog({
          defaultPath: suggestedName,
          filters: [{ name: "Subtitles", extensions: [ext, "srt", "ass", "vtt", "sub"] }],
        });
        if (!picked) return;
        destinationPath = normalizeDialogPath(picked) || picked;
      }

      await invoke("save_subtitle_file", {
        sourcePath: cachedPath,
        destinationPath,
        suggestedName,
      });

      downloadedSubUrls = new Set([...downloadedSubUrls, track.url]);
      showShortcutIndicator("play", isIOS ? "Export Subtitle" : "Subtitle Saved", "ri-download-2-line");
      setTimeout(() => {
        const next = new Set(downloadedSubUrls);
        next.delete(track.url);
        downloadedSubUrls = next;
      }, 2500);
    } catch (error) {
      console.error("Failed to download subtitle:", error);
    } finally {
      downloadingSubUrl = null;
    }
  }
  async function selectSubtitle(track, trackIndex, { persist = true, userInitiated = true } = {}) {
    if (!track) return false;
    const prevTrack = selectedSubtitleTrack;
    const prevLang = selectedSubtitleLanguage;
    const prevSelection = activeSubtitleSelection;
    selectedSubtitleTrack = trackIndex;
    loadingSubtitle = true;
    try {
      if (isVlcMode()) {
        const isFileOrLocal = track.source === "file" || track.source === "local";
        const isSavedFileUrl = Boolean(track.url && track.url.startsWith("saved-file://"));
        const isHttpUrl = Boolean(track.url && /^https?:/i.test(track.url));
        if (isFileOrLocal || isSavedFileUrl || isHttpUrl) {
          let path = null;
          let rawText = null;
          if (isFileOrLocal) {
            path = track.url;
            try {
              rawText = await invoke("read_subtitle_text", { path });
            } catch {
              rawText = null;
            }
          } else if (isSavedFileUrl) {
            path = track.url.slice("saved-file://".length);
            try {
              rawText = await invoke("read_subtitle_text", { path });
            } catch {
              rawText = null;
            }
          } else {
            const cached = subtitleFiles.get(track.url);
            if (cached) {
              try {
                rawText = await invoke("read_subtitle_text", { path: cached });
                path = cached;
              } catch {
                subtitleFiles.delete(track.url);
              }
            }
            if (!path) {
              path = await invoke("download_subtitle", { url: track.url });
              try {
                rawText = await invoke("read_subtitle_text", { path });
              } catch {
                rawText = null;
              }
            }
          }
          subtitleFiles.set(track.url, path);

          const isStyledAss = /\.(ass|ssa)$/i.test(displaySubtitleFileName(path)) && !subtitleSettings.overrideAssStyles;
          if (isStyledAss) {
            vlcUsingOverlaySub = false;
            androidParsedSubCues = [];
            window.MagnoliaAndroid?.vlcAddSubtitle?.(path);
          } else {
            androidParsedSubCues = rawText ? parseSubtitleCues(rawText) : [];
            if (androidParsedSubCues.length > 0) {
              vlcUsingOverlaySub = true;
              window.MagnoliaAndroid?.vlcSetSubtitleTrack?.(-1);
            } else {
              // Fallback to native libVLC rendering if cue parsing returned nothing (e.g. binary .sub or content:// URI)
              vlcUsingOverlaySub = false;
              window.MagnoliaAndroid?.vlcAddSubtitle?.(path);
            }
          }

          if (track.source === "local") {
            selectedSubtitleLanguage = null;
            activeSubtitleSelection = { mode: "local", path };
          } else if (track.source === "file") {
            selectedSubtitleLanguage = null;
            activeSubtitleSelection = {
              mode: "file",
              path,
              name: track.title || displaySubtitleFileName(path),
            };
          } else {
            const lang = track.lang || track.language || null;
            selectedSubtitleLanguage = lang;
            activeSubtitleSelection = {
              mode: "external",
              track,
              url: isSavedFileUrl ? null : track.url,
              source: track.source || null,
              name: track.name || track.display || null,
              language: lang,
              releaseName: track.release_name || null,
              path,
            };
          }
        } else {
          vlcUsingOverlaySub = false;
          androidParsedSubCues = [];
          const subTrack = videoMetadata?.subtitle_tracks?.[trackIndex] ?? track;
          if (!subTrack || subTrack.id == null) {
            throw new Error("Embedded subtitle track unavailable");
          }
          window.MagnoliaAndroid?.vlcSetSubtitleTrack?.(Number(subTrack.id));
          selectedSubtitleLanguage = null;
          activeSubtitleSelection = {
            mode: "embedded",
            trackId: subTrack.id,
            trackIndex,
            lang: subTrack.lang || null,
            title: subTrack.title || null,
          };
        }
      } else if (track.source === "local") {
        // Local subtitle pack file — load directly from disk
        const path = await loadSubtitleSource(track.url, async () => track.url);
        selectedSubtitleLanguage = null;
        activeSubtitleSelection = { mode: "local", path };
      } else if (track.source === "file") {
        // User-selected subtitle file from disk
        const path = await loadSubtitleSource(track.url, async () => track.url);
        selectedSubtitleLanguage = null;
        activeSubtitleSelection = {
          mode: "file",
          path,
          name: track.title || displaySubtitleFileName(path),
        };
      } else if (track.url && (/^https?:/i.test(track.url) || track.url.startsWith("saved-file://"))) {
        // External subtitle (SubDL, extension source, or cached copy)
        const path = await loadSubtitleSource(track.url, () =>
          track.url.startsWith("saved-file://")
            ? Promise.resolve(track.url.slice("saved-file://".length))
            : invoke("download_subtitle", { url: track.url })
        );
        const lang = track.lang || track.language || null;
        selectedSubtitleLanguage = lang;
        activeSubtitleSelection = {
          mode: "external",
          track,
          url: track.url.startsWith("saved-file://") ? null : track.url,
          source: track.source || null,
          name: track.name || track.display || null,
          language: lang,
          releaseName: track.release_name || null,
          path,
        };
      } else {
        // Embedded subtitle — use mpv track id
        androidParsedSubCues = [];
        const subTrack = videoMetadata?.subtitle_tracks?.[trackIndex] ?? track;
        if (!subTrack || subTrack.id == null) {
          throw new Error("Embedded subtitle track unavailable");
        }
        await invoke("mpv_run_command", { args: ["set", "sid", String(subTrack.id)] });
        selectedSubtitleLanguage = null;
        activeSubtitleSelection = {
          mode: "embedded",
          trackId: subTrack.id,
          trackIndex,
          lang: subTrack.lang || null,
          title: subTrack.title || null,
        };
      }
      if (userInitiated) {
        userPickedSubtitle = true;
        subtitlePrefApplied = true;
      }
      if (persist) {
        await saveTrackPreferences();
      }
      return true;
    } catch (error) {
      console.error("Failed to load subtitle:", error);
      selectedSubtitleTrack = prevTrack;
      selectedSubtitleLanguage = prevLang;
      activeSubtitleSelection = prevSelection;
      return false;
    } finally {
      loadingSubtitle = false;
      if (userInitiated) {
        showSubtitleMenu = false;
        showSubtitleSubmenu = false;
      }
    }
  }

  async function loadSubtitleFromFile() {
    showSubtitleSubmenu = false;
    const selected = await openFileDialog({
      multiple: false,
      filters: [{ name: "Subtitles", extensions: ["srt", "ass", "ssa", "vtt", "sub"] }],
    });
    if (!selected) return;
    const path = normalizeDialogPath(selected);
    if (!path) return;
    let existingIdx = loadedFileSubtitles.findIndex(t => t.url === path);
    let addedNow = false;
    if (existingIdx < 0) {
      loadedFileSubtitles = [
        ...loadedFileSubtitles,
        {
          source: "file",
          url: path,
          title: displaySubtitleFileName(path),
          ext: subtitleFileBadge(path),
          lang: null,
          language: null,
        },
      ];
      existingIdx = loadedFileSubtitles.length - 1;
      addedNow = true;
    }
    const ok = await selectSubtitle(loadedFileSubtitles[existingIdx], fileTrackIndex(existingIdx));
    if (!ok && addedNow) {
      loadedFileSubtitles = loadedFileSubtitles.filter((_, i) => i !== existingIdx);
    }
  }

  async function disableSubtitles({ persist = true, userInitiated = true } = {}) {
    selectedSubtitleTrack = -1;
    selectedSubtitleLanguage = null;
    loadingSubtitle = false;
    vlcUsingOverlaySub = false;
    androidParsedSubCues = [];
    androidSubText = "";
    activeSubtitleSelection = { mode: "off" };
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcSetSubtitleTrack?.(-1); } catch {}
    } else {
      await invoke("mpv_run_command", { args: ["set", "sid", "no"] }).catch(() => {});
    }
    if (userInitiated) {
      userPickedSubtitle = true;
      subtitlePrefApplied = true;
      showSubtitleMenu = false;
      showSubtitleSubmenu = false;
    }
    if (persist) {
      await saveTrackPreferences();
    }
  }
 
  async function jumpToChapter(startTime) {
    if (isFinite(startTime)) {
      const newTime = duration > 0 ? Math.min(startTime, duration) : startTime;
      currentTime = newTime;
      playerSeek(newTime);
    }
    showChaptersMenu = false;
  }
 
  async function openInExternalPlayer() {
    try {
      const settings = await invoke('get_settings');
      const externalPlayer = settings.external_player || 'mpv';
      const customPath = settings.external_player_custom_path || '';
      const installed = await invoke('check_external_player', { player: externalPlayer, customPath });
      if (!installed) {
        if (externalPlayer === 'custom') {
          alert('No custom player program is set, or it could not be found. Choose one in Settings → External video player.');
        } else {
          alert(`${externalPlayer.toUpperCase()} is not installed or not in PATH. Please install it to use external playback.`);
        }
        return;
      }
      await invoke('open_in_external_player', {
        player: externalPlayer,
        streamUrl: src,
        title: title,
        customPath
      });
      playingInExternal = true;
      // Pause mpv when switching to external
      if (playing) {
        await invoke("cycle_pause").catch(() => {});
      }
      showPlayerMenu = false;
    } catch (error) {
      console.error('Failed to open in external player:', error);
      alert(`Failed to open external player: ${error}`);
    }
  }
 
  function restoreInternalPlayer() {
    playingInExternal = false;
    // Video will auto-resume if it was playing
  }
 
  async function openInVLC() {
    if (!src) return;
    try {
      if (playing) {
        await invoke("cycle_pause").catch(() => {});
      }
      const vlcUrl = `vlc-x-callback://x-callback-url/stream?url=${encodeURIComponent(src)}`;
      await invoke("open_external_url", { url: vlcUrl });
      closeAllMenus();
    } catch (error) {
      console.error("Failed to open in VLC:", error);
    }
  }
 
  async function openInOutplayer() {
    if (!src) return;
    try {
      if (playing) {
        await invoke("cycle_pause").catch(() => {});
      }
      const outplayerUrl = `outplayer://${src.replace(/ /g, "%20")}`;
      await invoke("open_external_url", { url: outplayerUrl });
      closeAllMenus();
    } catch (error) {
      console.error("Failed to open in Outplayer:", error);
    }
  }
 
  async function toggleKeepAlive() {
    keepAliveEnabled = !keepAliveEnabled;
    try {
      await invoke("set_background_keep_alive", { enabled: keepAliveEnabled });
    } catch (error) {
      console.error("Failed to toggle background keep alive:", error);
    }
  }
 
  async function openInAndroidPlayer(player) {
    if (!src) return;
    try {
      if (playing) {
        if (isVlcMode()) {
          window.MagnoliaAndroid?.vlcPause?.();
        } else {
          await invoke("cycle_pause").catch(() => {});
        }
      }
      await invoke("open_android_external_video", {
        url: src,
        player,
        title: title || "Magnolia",
      });
      closeAllMenus();
    } catch (error) {
      console.error(`Failed to open in Android player (${player}):`, error);
    }
  }
 
  async function copyStreamLink() {
    if (!src) return;
    try {
      if (isIOS || isAndroid) {
        await invoke("copy_to_clipboard", { text: src });
      }
      if (navigator.clipboard?.writeText) {
        await navigator.clipboard.writeText(src).catch(() => {});
      }
      streamLinkCopied = true;
      clearTimeout(streamLinkCopiedTimer);
      streamLinkCopiedTimer = setTimeout(() => {
        streamLinkCopied = false;
      }, 2000);
    } catch (error) {
      console.error("Failed to copy stream link:", error);
    }
  }
 
  async function applyVideoZoomToMpv() {
    const unscaled = videoZoomMode === "original" ? "yes" : "no";
    const keepaspect = videoZoomMode === "stretch" ? "no" : "yes";
    let panscan = "0";
    if (videoZoomMode === "fill") {
      panscan = "1";
    } else if (videoZoomMode === "fit") {
      panscan = String(Number(videoPanscan.toFixed(2)));
    }
    const aspectOverride = videoAspectRatio === "auto" ? "-1" : videoAspectRatio;
    const zoomLog2 =
      videoZoomPercent === 100
        ? "0"
        : String(Number(Math.log2(videoZoomPercent / 100).toFixed(4)));
 
    // Direct HW (mediacodec_embed) and libVLC bypass mpv's scaler; apply zoom/aspect
    // natively on the Android video view instead.
    if (isAndroid && (androidVideoMode === "direct" || androidVideoMode === "direct_surface" || androidVideoMode === "vlc")) {
      let aspectNum = 0;
      if (videoAspectRatio !== "auto") {
        const [a, b] = String(videoAspectRatio).split(":").map(Number);
        if (a > 0 && b > 0) aspectNum = a / b;
      }
      try {
        window.MagnoliaAndroid?.setDirectScaling?.(
          videoZoomMode,
          videoPanscan,
          aspectNum,
          Math.round(videoZoomPercent)
        );
      } catch {}
      if (isVlcMode()) return;
    }
 
    const opts = [
      ["video-unscaled", unscaled],
      ["keepaspect", keepaspect],
      ["panscan", panscan],
      ["video-aspect-override", aspectOverride],
      ["video-zoom", zoomLog2],
    ];
    for (const [name, value] of opts) {
      await invoke("mpv_set_option_string", { name, value }).catch(() => {});
    }
  }
 
  function setVideoZoomMode(mode) {
    videoZoomMode = mode;
    if (mode === "fill") {
      videoPanscan = 1;
    } else if (mode === "fit") {
      videoPanscan = 0;
    } else {
      videoPanscan = 0;
      if (mode === "stretch") {
        videoAspectRatio = "auto";
      }
    }
    videoZoomPercent = 100;
    applyVideoZoomToMpv();
  }
 
  function setVideoAspectRatio(ratio) {
    videoAspectRatio = ratio;
    if (videoZoomMode === "stretch" || videoZoomMode === "original") {
      videoZoomMode = "fit";
    }
    applyVideoZoomToMpv();
  }
 
  function setVideoPanscan(percent) {
    const clamped = Math.max(0, Math.min(100, Number(percent) || 0));
    videoPanscan = clamped / 100;
    videoZoomMode = clamped >= 100 ? "fill" : "fit";
    applyVideoZoomToMpv();
  }
 
  function setVideoZoomPercent(percent) {
    const clamped = Math.max(50, Math.min(200, Number(percent) || 100));
    videoZoomPercent = clamped;
    if (videoZoomMode === "original") {
      videoZoomMode = "fit";
    }
    applyVideoZoomToMpv();
  }
 
  function resetVideoZoom() {
    videoZoomMode = "fit";
    videoAspectRatio = "auto";
    videoPanscan = 0;
    videoZoomPercent = 100;
    applyVideoZoomToMpv();
  }
 
  function togglePlayerMenu() {
    showPlayerMenu = !showPlayerMenu;
    if (showPlayerMenu) showChaptersMenu = false;
    showAudioSubmenu = false;
    showSubtitleSubmenu = false;
    showSubtitleSettings = false;
    showStatsSubmenu = false;
    showScalingSubmenu = false;
    showZoomSubmenu = false;
  }
 
  function toggleZoomSubmenu(event) {
    showZoomSubmenu = !showZoomSubmenu;
    showAudioSubmenu = false;
    showSubtitleSubmenu = false;
    showSubtitleSettings = false;
    showStatsSubmenu = false;
    showScalingSubmenu = false;
    if (!showZoomSubmenu) return;
 
    const buttonRect = event.currentTarget.getBoundingClientRect();
    zoomSubmenuX = buttonRect.left - 336;
    zoomSubmenuY = buttonRect.top - 8;
    setTimeout(() => {
      if (!zoomSubmenuElement) return;
      const maxY = Math.max(16, window.innerHeight - zoomSubmenuElement.offsetHeight - 20);
      zoomSubmenuX = Math.max(16, buttonRect.left - zoomSubmenuElement.offsetWidth - 16);
      zoomSubmenuY = Math.max(16, Math.min(buttonRect.top - 8, maxY));
    }, 0);
  }
 
  function toggleStatsSubmenu(event) {
    showStatsSubmenu = !showStatsSubmenu;
    showScalingSubmenu = false;
    showZoomSubmenu = false;
    showAudioSubmenu = false;
    showSubtitleSubmenu = false;
    showSubtitleSettings = false;
    if (!showStatsSubmenu) return;
 
    const buttonRect = event.currentTarget.getBoundingClientRect();
    statsSubmenuX = buttonRect.left - 396;
    statsSubmenuY = Math.max(16, buttonRect.top - 8);
    // place it beside the menu once its real size is known
    setTimeout(() => {
      if (!statsSubmenuElement) return;
      const maxY = Math.max(16, window.innerHeight - statsSubmenuElement.offsetHeight - 20);
      statsSubmenuX = Math.max(16, buttonRect.left - statsSubmenuElement.offsetWidth - 16);
      statsSubmenuY = Math.max(16, Math.min(buttonRect.top - 8, maxY));
    }, 0);
  }
 
  function toggleAudioSubmenu(event) {
    const wasOpen = showAudioSubmenu;
    showAudioSubmenu = !showAudioSubmenu;
    showSubtitleSubmenu = false;
    showStatsSubmenu = false;
    showScalingSubmenu = false;
    showZoomSubmenu = false;
    
    if (showAudioSubmenu) {
      const button = event.currentTarget;
      const buttonRect = button.getBoundingClientRect();
      
      // Store button position for initial render
      audioSubmenuX = Math.max(16, buttonRect.left - 316);
      audioSubmenuY = Math.max(16, buttonRect.top - 8);
      
      // Wait for submenu to render, then position it accurately
      setTimeout(() => {
        if (audioSubmenuElement) {
          const submenuWidth = audioSubmenuElement.offsetWidth;
          const submenuHeight = audioSubmenuElement.offsetHeight;
          
          // Position submenu to the left of the button with gap
          audioSubmenuX = Math.max(16, buttonRect.left - submenuWidth - 16);
          
          // Align with button top, constrained to viewport
          const minY = 16;
          const maxY = Math.max(minY, window.innerHeight - submenuHeight - 20);
          audioSubmenuY = Math.max(minY, Math.min(buttonRect.top - 8, maxY));
          
          console.log('Audio submenu position:', { x: audioSubmenuX, y: audioSubmenuY, submenuWidth, buttonLeft: buttonRect.left });
        }
      }, 0);
    }
  }
 
  function toggleSubtitleSubmenu(event) {
    const wasOpen = showSubtitleSubmenu;
    showSubtitleSubmenu = !showSubtitleSubmenu;
    showAudioSubmenu = false;
    showStatsSubmenu = false;
    showScalingSubmenu = false;
    showZoomSubmenu = false;
    showSubtitleSettings = false;
    
    if (showSubtitleSubmenu) {
      const button = event.currentTarget;
      const buttonRect = button.getBoundingClientRect();
      
      // Store button position for initial render
      subtitleSubmenuX = Math.max(16, buttonRect.left - 316);
      subtitleSubmenuY = Math.max(16, buttonRect.top - 8);
      
      // Wait for submenu to render, then position it accurately
      setTimeout(() => {
        if (subtitleSubmenuElement) {
          const submenuWidth = subtitleSubmenuElement.offsetWidth;
          const submenuHeight = subtitleSubmenuElement.offsetHeight;
          
          // Position submenu to the left of the button with gap
          subtitleSubmenuX = Math.max(16, buttonRect.left - submenuWidth - 16);
          
          // Align with button top, constrained to viewport
          const minY = 16;
          const maxY = Math.max(minY, window.innerHeight - submenuHeight - 20);
          subtitleSubmenuY = Math.max(minY, Math.min(buttonRect.top - 8, maxY));
          
          console.log('Subtitle submenu position:', { x: subtitleSubmenuX, y: subtitleSubmenuY, submenuWidth, buttonLeft: buttonRect.left });
        }
      }, 0);
    }
  }
 
  function toggleSubtitleSettings(event) {
    showSubtitleSettings = !showSubtitleSettings;
 
    if (showSubtitleSettings) {
      subtitlePreviewBg = randomSubtitlePreviewBackground();
      const button = event.currentTarget;
      const buttonRect = button.getBoundingClientRect();
      
      // Initial position
      subtitleSettingsX = buttonRect.left - 436; // Adjusted for wider menu (420px + padding)
      subtitleSettingsY = buttonRect.top - 8;
      
      setTimeout(() => {
        if (subtitleSettingsElement) {
          const width = subtitleSettingsElement.offsetWidth;
          const height = subtitleSettingsElement.offsetHeight;
          
          // keep the panel inside the screen (TV viewports are narrow)
          subtitleSettingsX = Math.max(16, Math.min(buttonRect.left - width - 16, window.innerWidth - width - 16));
          
          const minY = 20;
          const maxY = window.innerHeight - height - 20;
          subtitleSettingsY = Math.max(minY, Math.min(buttonRect.top, maxY)) - 8;
        }
      }, 0);
    }
  }
 
  function handleGlobalClick(event) {
    if (showSubtitleSettings && subtitleSettingsElement && !subtitleSettingsElement.contains(event.target)) {
      showSubtitleSettings = false;
    }
    if (showEpisodesPanel && !event.target.closest('.episodes-panel') && !event.target.closest('.episodes-btn')) {
      showEpisodesPanel = false;
    }
  }
 
  function updateSubtitleSettings(key, value) {
    subtitleSettings = { ...subtitleSettings, [key]: value };
    localStorage.setItem('subtitleSettings', JSON.stringify(subtitleSettings));
    applyAllSubtitleSettingsToMpv();
  }
 
  function updateSubtitleOffset(delta) {
    subtitleOffset = parseFloat((subtitleOffset + delta).toFixed(1));
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcSetSubtitleDelay?.(subtitleOffset); } catch {}
    } else {
      invoke("mpv_set_option_string", { name: "sub-delay", value: String(subtitleOffset) }).catch(() => {});
    }
    if (saveTimeout) clearTimeout(saveTimeout);
    saveTimeout = setTimeout(() => saveTrackPreferences(), 1000);
  }
 
  function resetSubtitleOffset() {
    subtitleOffset = 0;
    if (isVlcMode()) {
      try { window.MagnoliaAndroid?.vlcSetSubtitleDelay?.(0); } catch {}
    } else {
      invoke("mpv_set_option_string", { name: "sub-delay", value: "0" }).catch(() => {});
    }
    saveTrackPreferences();
  }
 
  function resetSubtitleSetting(key) {
    updateSubtitleSettings(key, defaultSubtitleSettings[key]);
  }
 
  async function toggleHideChapters() {
    hideChapterMarkers = !hideChapterMarkers;
    try {
      const settings = await invoke('get_settings');
      settings.hide_chapter_markers = hideChapterMarkers;
      await invoke('save_settings', { settings });
    } catch (error) {
      console.error('failed to save hideChapterMarkers:', error);
    }
  }
 
  const ANDROID_VIDEO_MODES = ["gpu", "direct", "direct_surface", "software", "vlc"];
  const ANDROID_VIDEO_MODE_LABELS = {
    gpu: "GPU",
    direct: "Direct HW",
    direct_surface: "Direct HW+",
    software: "Safe SW",
    vlc: "VLC",
  };
  let androidVideoMode = "gpu";
  $: useVlc = isAndroid && androidVideoMode === "vlc";
  function isVlcMode() {
    return isAndroid && androidVideoMode === "vlc";
  }
  async function stopMpvBriefly() {
    await Promise.race([
      invoke("mpv_run_command", { args: ["stop"] }).catch(() => {}),
      new Promise((resolve) => setTimeout(resolve, 400)),
    ]);
  }
  let androidSubText = "";
  let androidParsedSubCues = [];
 
  $: cleanedMpvSubText = androidSubText
    ? androidSubText
        .replace(/\{[^}]*\}/g, "")
        .replace(/<br\s*\/?>/gi, "\n")
        .replace(/<\/?[a-z][^>]*>/gi, "")
        .trim()
    : "";
 
  $: androidOverlaySubText =
    selectedSubtitleTrack === -1 && !(useVlc && androidParsedSubCues.length > 0)
      ? ""
      : cleanedMpvSubText ||
        (androidParsedSubCues.length > 0
          ? findActiveCueText(androidParsedSubCues, currentTime, subtitleOffset)
          : "");
 
  function handleVlcEvent(event) {
    if (!isVlcMode()) return;
    const { type, payload } = event.detail || {};
    if (type === "status") {
      if (loading && payload?.message) {
        loadingStatus.status = payload.message;
      }
    } else if (type === "vout") {
      loading = false;
      loadingPhase = "ready";
      if (isMobile) scheduleControlsHide();
    } else if (type === "progress") {
      if (loading && (payload?.is_playing || (payload?.time_pos ?? 0) > 0)) {
        loading = false;
        loadingPhase = "ready";
        if (isMobile) scheduleControlsHide();
      }
      handleMpvProgress(payload);
    } else if (type === "loaded") {
      loading = false;
      playing = true;
      loadingPhase = "ready";
      if (isMobile) scheduleControlsHide();
      if (!playerFileLoaded) {
        playerFileLoaded = true;
        setTimeout(() => {
          restoreTrackPreferences();
        }, 300);
      }
    } else if (type === "tracks") {
      const prevEmbeddedCount = videoMetadata?.subtitle_tracks?.length || 0;
      const audioTracks = payload?.audio_tracks || [];
      const subtitleTracks = payload?.subtitle_tracks || [];
      videoMetadata = {
        audio_tracks: audioTracks,
        subtitle_tracks: subtitleTracks,
      };
      const audioIdx = audioTracks.findIndex(t => t.selected);
      if (audioIdx >= 0) selectedAudioTrack = audioIdx;
      if (!loadingSubtitle) {
        const subIdx = subtitleTracks.findIndex(t => t.selected);
        if (vlcUsingOverlaySub) {
          // Keep the external/file subtitle selected in the menu and adjust if embedded count shifted
          if (selectedSubtitleTrack >= prevEmbeddedCount) {
            selectedSubtitleTrack += subtitleTracks.length - prevEmbeddedCount;
          }
        } else if (subIdx >= 0) {
          selectedSubtitleTrack = subIdx;
        } else if (selectedSubtitleTrack < prevEmbeddedCount) {
          selectedSubtitleTrack = -1;
        }
      }
      if (playerFileLoaded && (!audioPrefApplied || !subtitlePrefApplied)) {
        setTimeout(() => restoreTrackPreferences(), 50);
      }
    } else if (type === "chapters") {
      const raw = Array.isArray(payload?.chapters) ? payload.chapters : [];
      chapters = raw.map((ch, i) => ({
        ...ch,
        start_time: ch.time ?? ch.start_time ?? 0,
        index: i,
      }));
    } else if (type === "eof") {
      playing = false;
      if (!autoplayNextEpisode || !hasNextEpisode) return;
      checkStreamError().then(() => {
        if (loadingPhase !== "error") goToNextEpisode();
      });
    } else if (type === "error") {
      playing = false;
      loadingStatus.status = payload?.message || "VLC playback error";
      loadingPhase = "error";
      loading = true;
      console.error("libVLC playback error:", payload?.message);
    }
  }

  // Low-end phones (Unisoc / old Motorola) often can't decode HEVC with MediaCodec in mpv,
  // so Direct HW gives audio with no picture. Switch this video to libVLC automatically while
  // keeping Safe SW as a manual option and leaving the saved engine untouched.
  let hevcFallbackDone = false;
  async function maybeFallbackHevcToSoftware(tracks) {
    if (hevcFallbackDone || !isAndroid) return;
    if (androidVideoMode !== "direct" && androidVideoMode !== "direct_surface") return;
    let lowEnd = false;
    try { lowEnd = window.MagnoliaAndroid?.isLowEndHevcDevice?.() === true; } catch {}
    if (!lowEnd) return;
    const video = tracks.find(t => t.track_type === "video" && t.selected)
      || tracks.find(t => t.track_type === "video");
    if (!/hevc|h\.?265/i.test(video?.codec || "")) return;
    hevcFallbackDone = true;
    androidVideoMode = "vlc";
    if (loading) loadingStatus.status = "Switching HEVC to VLC...";
    await stopMpvBriefly();
    await applyAllSubtitleSettingsToMpv();
    if (src) {
      resetTrackPrefsForNewLoad();
      loadedTrackPrefsKey = null;
      const resumeAt = currentTime > 1 ? currentTime : (initialTimestamp > 0 ? initialTimestamp : 0);
      if (resumeAt > 0) currentTime = resumeAt;
      window.MagnoliaAndroid?.vlcLoad?.(src, resumeAt);
    }
    applyVideoZoomToMpv();
    refreshRendererInfo();
  }

  async function cycleAndroidVideoMode() {
    const prev = androidVideoMode;
    const idx = ANDROID_VIDEO_MODES.indexOf(androidVideoMode);
    const next = ANDROID_VIDEO_MODES[(idx + 1) % ANDROID_VIDEO_MODES.length];
    androidVideoMode = next;
    try {
      localStorage.setItem("androidVideoMode", next);
    } catch {}
    const resumeAt = currentTime > 1 ? currentTime : (initialTimestamp > 0 ? initialTimestamp : 0);
    if (next === "vlc") {
      await stopMpvBriefly();
      await applyAllSubtitleSettingsToMpv();
      if (src) {
        resetTrackPrefsForNewLoad();
        loadedTrackPrefsKey = null;
        if (resumeAt > 0) currentTime = resumeAt;
        window.MagnoliaAndroid?.vlcLoad?.(src, resumeAt);
      } else {
        window.MagnoliaAndroid?.vlcSetActive?.(true);
      }
      applyVideoZoomToMpv();
    } else {
      if (prev === "vlc") {
        try { window.MagnoliaAndroid?.vlcSetActive?.(false); } catch {}
      }
      await invoke("set_android_video_mode", { mode: next }).catch(() => {});
      if (prev === "vlc" && src) {
        resetTrackPrefsForNewLoad();
        loadedTrackPrefsKey = null;
        await invoke("load_file", { path: src, resumePosition: resumeAt > 0 ? resumeAt : null });
      }
      // re-apply the current zoom/aspect for the new engine (native for Direct HW, mpv otherwise)
      applyVideoZoomToMpv();
    }
    refreshRendererInfo();
  }
 
  async function toggleForceStereo() {
    forceStereoAudio = !forceStereoAudio;
    try {
      const settings = await invoke('get_settings');
      settings.force_stereo_audio = forceStereoAudio;
      await invoke('save_settings', { settings });
    } catch (error) {
      console.error('failed to save forceStereoAudio:', error);
    }
  }
 
  function toggleScalingSubmenu(event) {
    showScalingSubmenu = !showScalingSubmenu;
    showAudioSubmenu = false;
    showSubtitleSubmenu = false;
    showStatsSubmenu = false;
    showSubtitleSettings = false;
    if (!showScalingSubmenu) return;
 
    // a real dropdown: drop down from the button, matching its right edge
    const rect = event.currentTarget.getBoundingClientRect();
    scalingSubmenuWidth = rect.width;
    scalingSubmenuX = rect.right - scalingSubmenuWidth;
    scalingSubmenuY = rect.bottom + 4;
    setTimeout(() => {
      if (!scalingSubmenuElement) return;
      // flip above the button when it would run off the bottom
      const height = scalingSubmenuElement.offsetHeight;
      if (rect.bottom + 4 + height > window.innerHeight - 12) {
        scalingSubmenuY = rect.top - height - 4;
      }
    }, 0);
  }
 
  async function selectVideoScaling(level) {
    videoScaling = level;
    showScalingSubmenu = false;
    try {
      const settings = await invoke('get_settings');
      settings.video_scaling = videoScaling;
      await invoke('save_settings', { settings });
    } catch (error) {
      console.error('failed to save videoScaling:', error);
    }
  }
 
  async function toggleSkipPrompts() {
    showSkipPrompts = !showSkipPrompts;
    try {
      const settings = await invoke('get_settings');
      settings.show_skip_prompts = showSkipPrompts;
      await invoke('save_settings', { settings });
      console.log('saved showSkipPrompts to backend:', showSkipPrompts);
    } catch (error) {
      console.error('failed to save showSkipPrompts:', error);
    }
  }
 
  async function goToNextEpisodeMenu() {
    if (seasonNum === null || episodeNum === null) return;
    await openNextEpisode();
  }
 
  function showShortcutIndicator(type, value, icon, seekAmount = 0, volumeDirection = null) {
    // Clear existing timeouts
    if (indicatorTimeout) clearTimeout(indicatorTimeout);
    if (exitTimeout) clearTimeout(exitTimeout);
    
    // Determine if this is a repeated action (nudge) or new action (appear)
    const isRepeatedAction = showIndicator && lastIndicatorType === type && !isExiting;
    
    // Handle seek stacking
    if (type === 'seek-forward' || type === 'seek-backward') {
      const direction = type === 'seek-forward' ? 'forward' : 'backward';
      
      // Reset accumulator if direction changed or indicator was hidden
      if (!showIndicator || lastSeekDirection !== direction || isExiting) {
        seekAccumulator = 0;
        lastSeekDirection = direction;
      }
      
      seekAccumulator += seekAmount;
      value = `${seekAccumulator >= 0 ? '+' : ''}${seekAccumulator}s`;
      
      // Set position for seek indicators
      indicatorPosition = type === 'seek-backward' ? 'left' : 'right';
    } else {
      // Reset seek accumulator for non-seek indicators
      seekAccumulator = 0;
      lastSeekDirection = null;
      indicatorPosition = 'center';
    }
    
    // For volume, use direction-specific type for proper animation
    if (type === 'volume' && volumeDirection) {
      indicatorType = volumeDirection === 'up' ? 'volume-up' : 'volume-down';
    } else {
      indicatorType = type;
    }
    
    indicatorValue = value;
    indicatorIcon = icon;
    lastIndicatorType = type;
    
    // Reset exiting state if we're showing a new indicator
    isExiting = false;
    showIndicator = true;
    
    if (isRepeatedAction) {
      // Just nudge, don't restart appear animation
      indicatorNudgeKey++;
    } else {
      // New action, restart full animation
      indicatorAnimationKey++;
    }
    
    // Start exit animation after delay
    indicatorTimeout = setTimeout(() => {
      isExiting = true;
      
      // Remove from DOM after exit animation completes
      exitTimeout = setTimeout(() => {
        showIndicator = false;
        isExiting = false;
        seekAccumulator = 0;
        lastSeekDirection = null;
        lastIndicatorType = null;
      }, 200); // Match CSS animation duration
    }, 600);
  }
 
  function handleAndroidBack(event) {
    if (!isAndroid) return;
    event?.preventDefault?.();
 
    if (showSubtitleSettings) {
      showSubtitleSettings = false;
      return;
    }
    if (
      showZoomSubmenu ||
      showStatsSubmenu ||
      showAudioSubmenu ||
      showSubtitleSubmenu ||
      showScalingSubmenu
    ) {
      showZoomSubmenu = false;
      showStatsSubmenu = false;
      showAudioSubmenu = false;
      showSubtitleSubmenu = false;
      showScalingSubmenu = false;
      return;
    }
    if (showPlayerMenu || showChaptersMenu) {
      closeAllMenus();
      return;
    }
    if (showEpisodesPanel) {
      showEpisodesPanel = false;
      return;
    }
    if (isAndroidTV && showControls) {
      showControls = false;
      return;
    }
    close();
  }
 
  function handleAndroidMediaKey(event) {
    const action = event?.detail;
    if (!action) return;
    if (action === "play_pause") {
      togglePlay();
      showShortcutIndicator(
        playing ? "pause" : "play",
        playing ? "Pause" : "Play",
        playing ? "ri-pause-fill" : "ri-play-fill"
      );
    } else if (action === "play" && !playing) {
      togglePlay();
      showShortcutIndicator("play", "Play", "ri-play-fill");
    } else if (action === "pause" && playing) {
      togglePlay();
      showShortcutIndicator("pause", "Pause", "ri-pause-fill");
    } else if (action === "fast_forward" && isFinite(currentTime) && isFinite(duration)) {
      const newTime = Math.min(duration, currentTime + SEEK_TIME_LONG);
      currentTime = newTime;
      playerSeek(newTime);
      showShortcutIndicator("seek-forward", "+10s", "ri-speed-fill", 10);
    } else if (action === "rewind" && isFinite(currentTime)) {
      const newTime = Math.max(0, currentTime - SEEK_TIME_LONG);
      currentTime = newTime;
      playerSeek(newTime);
      showShortcutIndicator("seek-backward", "-10s", "ri-rewind-fill", -10);
    } else if (action === "next" && hasNextEpisode) {
      goToNextEpisode();
    }
  }
 
  // D-Pad Left/Right while the progress bar is focused (Android TV). Steps grow
  // the longer the button is held: 10s, then 30s, then 60s.
  let tvSeekStreak = 0;
  let tvSeekLastAt = 0;
  function handleTvSeek(event) {
    if (!isFinite(currentTime) || !isFinite(duration) || duration <= 0) return;
    const now = Date.now();
    tvSeekStreak = now - tvSeekLastAt < 400 ? tvSeekStreak + 1 : 0;
    tvSeekLastAt = now;
    const step = tvSeekStreak < 4 ? 10 : tvSeekStreak < 10 ? 30 : 60;
    const dir = event.detail?.direction === "left" ? -1 : 1;
    const newTime = Math.min(duration, Math.max(0, currentTime + dir * step));
    currentTime = newTime;
    if (now - lastSeekTime >= 80) {
      lastSeekTime = now;
      playerSeek(newTime);
    }
    showShortcutIndicator(
      dir < 0 ? "seek-backward" : "seek-forward",
      `${dir < 0 ? "-" : "+"}${step}s`,
      dir < 0 ? "ri-rewind-fill" : "ri-speed-fill",
      dir * step
    );
    scheduleControlsHide();
  }

  function handleKeyPress(event) {
    // Don't handle if user is typing in an input
    if (
      event.target.tagName === "INPUT" ||
      event.target.tagName === "TEXTAREA"
    ) {
      return;
    }
 
    if (isAndroidTV) {
      const hasOpenOverlay =
        showPlayerMenu ||
        showChaptersMenu ||
        showAudioSubmenu ||
        showSubtitleSubmenu ||
        showSubtitleSettings ||
        showStatsSubmenu ||
        showZoomSubmenu ||
        showScalingSubmenu ||
        showEpisodesPanel;
 
      if (event.key === "ContextMenu") {
        event.preventDefault();
        showControls = true;
        togglePlayerMenu();
        scheduleControlsHide();
        return;
      }
 
      if (showControls || hasOpenOverlay) {
        // Keep controls alive while navigating menus/buttons with the TV remote,
        // and let tvNavigation.js move focus with Arrow keys / activate with Enter.
        scheduleControlsHide();
        if (
          event.key === "ArrowUp" ||
          event.key === "ArrowDown" ||
          event.key === "ArrowLeft" ||
          event.key === "ArrowRight" ||
          event.key === "Enter"
        ) {
          return;
        }
      } else {
        // Controls & menus are hidden: direct TV remote playback shortcuts
        if (event.key === "ArrowUp" || event.key === "ArrowDown") {
          event.preventDefault();
          showControls = true;
          scheduleControlsHide();
          requestAnimationFrame(() => {
            document.querySelector(".video-player .play-btn")?.focus();
          });
          return;
        }
        if (event.key === "Enter") {
          event.preventDefault();
          togglePlay();
          showControls = true;
          scheduleControlsHide();
          showShortcutIndicator(
            playing ? "pause" : "play",
            playing ? "Pause" : "Play",
            playing ? "ri-pause-fill" : "ri-play-fill"
          );
          return;
        }
      }
    }
 
    if (event.key === "Escape" && showEpisodesPanel) {
      event.preventDefault();
      showEpisodesPanel = false;
      return;
    }
 
    switch (event.key.toLowerCase()) {
      case " ":
      case "k":
        event.preventDefault();
        togglePlay();
        showShortcutIndicator(
          playing ? "pause" : "play",
          playing ? "Pause" : "Play",
          playing ? "ri-pause-fill" : "ri-play-fill"
        );
        break;
      case "arrowleft":
        event.preventDefault();
        if (isFinite(currentTime)) {
          const newTime = Math.max(0, currentTime - SEEK_TIME_SHORT);
          currentTime = newTime;
          const _now1 = Date.now();
          if (!event.repeat || _now1 - lastSeekTime >= 80) {
            lastSeekTime = _now1;
            playerSeek(newTime);
          }
          showShortcutIndicator("seek-backward", "-5s", "ri-rewind-fill", -5);
        }
        break;
      case "arrowright":
        event.preventDefault();
        if (isFinite(currentTime) && isFinite(duration)) {
          const newTime = Math.min(duration, currentTime + SEEK_TIME_SHORT);
          currentTime = newTime;
          const _now2 = Date.now();
          if (!event.repeat || _now2 - lastSeekTime >= 80) {
            lastSeekTime = _now2;
            playerSeek(newTime);
          }
          showShortcutIndicator("seek-forward", "+5s", "ri-speed-fill", 5);
        }
        break;
      case "j":
        event.preventDefault();
        if (isFinite(currentTime)) {
          const newTime = Math.max(0, currentTime - SEEK_TIME_LONG);
          currentTime = newTime;
          const _now3 = Date.now();
          if (!event.repeat || _now3 - lastSeekTime >= 80) {
            lastSeekTime = _now3;
            playerSeek(newTime);
          }
          showShortcutIndicator("seek-backward", "-10s", "ri-rewind-fill", -10);
        }
        break;
      case "l":
        event.preventDefault();
        if (isFinite(currentTime) && isFinite(duration)) {
          const newTime = Math.min(duration, currentTime + SEEK_TIME_LONG);
          currentTime = newTime;
          const _now4 = Date.now();
          if (!event.repeat || _now4 - lastSeekTime >= 80) {
            lastSeekTime = _now4;
            playerSeek(newTime);
          }
          showShortcutIndicator("seek-forward", "+10s", "ri-speed-fill", 10);
        }
        break;
      case "arrowup":
        event.preventDefault(); {
          const _vt = Date.now();
          if (!event.repeat || _vt - lastVolumeTime >= 50) {
            lastVolumeTime = _vt;
            volume = Math.min(1, volume + VOLUME_STEP_SMALL);
            if (volume > 0 && muted) muted = false;
          }
          const iconUp = volume === 0 ? "ri-volume-mute-fill" : volume < 0.5 ? "ri-volume-down-fill" : "ri-volume-up-fill";
          showShortcutIndicator("volume", `${Math.round(volume * 100)}%`, iconUp, 0, 'up');
        }
        break;
      case "arrowdown":
        event.preventDefault(); {
          const _vt2 = Date.now();
          if (!event.repeat || _vt2 - lastVolumeTime >= 50) {
            lastVolumeTime = _vt2;
            volume = Math.max(0, volume - VOLUME_STEP_SMALL);
          }
          const iconDown = volume === 0 ? "ri-volume-mute-fill" : volume < 0.5 ? "ri-volume-down-fill" : "ri-volume-up-fill";
          showShortcutIndicator("volume", `${Math.round(volume * 100)}%`, iconDown, 0, 'down');
        }
        break;
      case "u":
        event.preventDefault(); {
          const _vt3 = Date.now();
          if (!event.repeat || _vt3 - lastVolumeTime >= 50) {
            lastVolumeTime = _vt3;
            volume = Math.max(0, volume - VOLUME_STEP_LARGE);
          }
          const iconU = volume === 0 ? "ri-volume-mute-fill" : volume < 0.5 ? "ri-volume-down-fill" : "ri-volume-up-fill";
          showShortcutIndicator("volume", `${Math.round(volume * 100)}%`, iconU, 0, 'down');
        }
        break;
      case "m":
        event.preventDefault();
        toggleMute();
        showShortcutIndicator(
          muted ? "mute" : "unmute",
          muted ? "Muted" : "Unmuted",
          muted ? "ri-volume-mute-fill" : "ri-volume-up-fill"
        );
        break;
      case "f":
        event.preventDefault();
        toggleFullscreen();
        showShortcutIndicator(
          fullscreen ? "exit-fullscreen" : "fullscreen",
          fullscreen ? "Exit Fullscreen" : "Fullscreen",
          fullscreen ? "ri-fullscreen-exit-fill" : "ri-fullscreen-fill"
        );
        break;
      case "p":
        event.preventDefault();
        togglePip();
        showShortcutIndicator(
          pipMode ? "exit-pip" : "pip",
          pipMode ? "Exit Mini Player" : "Mini Player",
          "ri-picture-in-picture-line"
        );
        break;
      case "t":
        if (!pipMode) break;
        event.preventDefault();
        togglePipAlwaysOnTop();
        showShortcutIndicator(
          "pin",
          pipAlwaysOnTop ? "Pinned" : "Unpinned",
          pipAlwaysOnTop ? "ri-pushpin-fill" : "ri-pushpin-line"
        );
        break;
      case "a":
        event.preventDefault();
        updateSubtitleOffset(-0.1);
        showShortcutIndicator(
          "subtitle-offset",
          `${subtitleOffset > 0 ? '+' : ''}${subtitleOffset.toFixed(1)}s`,
          "ri-closed-captioning-line"
        );
        break;
      case "d":
        event.preventDefault();
        updateSubtitleOffset(0.1);
        showShortcutIndicator(
          "subtitle-offset",
          `${subtitleOffset > 0 ? '+' : ''}${subtitleOffset.toFixed(1)}s`,
          "ri-closed-captioning-line"
        );
        break;
      case "enter":
        event.preventDefault();
        if (showSkipButton && currentSkipSection) {
          skipSection();
        } else if (showNextEpisodeButton) {
          goToNextEpisode();
        }
        break;
    }
  }
 
  async function toggleEpisodesPanel() {
    showEpisodesPanel = !showEpisodesPanel;
    if (showEpisodesPanel) {
      // Close other menus
      showAudioMenu = false;
      showSubtitleMenu = false;
      showChaptersMenu = false;
      showPlayerMenu = false;
      // Default to current season
      const targetSeason = episodesPanelSeason ?? seasonNum ?? metadata?.seasons?.find(s => s.season_number > 0)?.season_number;
      if (targetSeason && !episodesData[targetSeason]) {
        await loadSeasonEpisodes(targetSeason);
      } else {
        episodesPanelSeason = targetSeason;
      }
      loadEpisodeGroups();
    }
  }
 
  // brings the episode being played into view when the panel opens
  function scrollToCurrent(node, isCurrent) {
    if (isCurrent) node.scrollIntoView({ block: "center" });
  }
 
  function formatAirDate(date) {
    const parsed = new Date(date);
    if (isNaN(parsed)) return "";
    return parsed.toLocaleDateString(undefined, { month: "short", day: "numeric" });
  }
 
  async function loadEpisodeGroups() {
    if (!mediaId || mediaType !== "tv") return;
    try {
      const groups = await invoke("get_episode_groups", { mediaId: Number(mediaId) });
      const byEpisode = {};
      for (const group of groups || []) {
        for (const [s, e] of group) byEpisode[`${s}-${e}`] = group;
      }
      episodeGroups = byEpisode;
    } catch (e) {
      console.error("[episode panel] failed to load episode groups:", e);
    }
  }
 
  // the episodes to list: a split episode shows once, under its first part
  function listedEpisodes(season, episodes, groups) {
    return (episodes || []).filter((ep) => {
      const group = groups[`${season}-${ep.episode_number}`];
      return !group || (group[0][0] === season && group[0][1] === ep.episode_number);
    });
  }
 
  // "28-30" for a split episode, "28" otherwise
  function episodeLabel(season, episode, groups) {
    const group = groups[`${season}-${episode}`];
    return group ? `${group[0][1]}-${group[group.length - 1][1]}` : `${episode}`;
  }
 
  function episodeTitle(season, ep, groups) {
    const group = groups[`${season}-${ep.episode_number}`];
    if (!group) return ep.name || `Episode ${ep.episode_number}`;
    const names = group
      .map(([s, e]) => episodesData[s]?.episodes?.find((x) => x.episode_number === e)?.name)
      .filter(Boolean);
    return names.join(" / ") || ep.name || `Episode ${ep.episode_number}`;
  }
 
  // whether the episode being played is this one or shares its file
  function isPlayingEpisode(season, episode, groups) {
    if (season === seasonNum && episode === episodeNum) return true;
    const group = groups[`${season}-${episode}`];
    return !!group && group.some(([s, e]) => s === seasonNum && e === episodeNum);
  }
 
  async function loadSeasonEpisodes(sNum) {
    if (!mediaId || !sNum) return;
    episodesPanelSeason = sNum;
    if (episodesData[sNum]) return;
    loadingEpisodesPanel = true;
    try {
      const data = await getMediaSeasonDetails({ ...(metadata || {}), id: mediaId, media_type: 'tv' }, sNum);
      episodesData = { ...episodesData, [sNum]: data };
    } catch (e) {
      console.error('[episode panel] failed to load season:', e);
    } finally {
      loadingEpisodesPanel = false;
    }
  }
 
  async function playEpisodeFromPanel(targetSeason, targetEpisode) {
    showEpisodesPanel = false;
 
    // Update progress for current episode before switching
    saveProgress();
 
    try {
      const plan = await invoke('prepare_saved_playback', {
        mediaId: Number(mediaId),
        mediaType,
        season: targetSeason,
        episode: targetEpisode,
      });
 
      if (plan) {
        dispatch('close');
        const panelEpTitle =
          episodesData[targetSeason]?.episodes?.find((e) => e.episode_number === targetEpisode)?.name ||
          null;
        const showName= metadata?.name || metadata?.title || title;
        window.dispatchEvent(new CustomEvent('openVideoPlayer', {
          detail: {
            src: null,
            title: `${showName} - S${targetSeason}E${targetEpisode}`,
            metadata,
            handleId: plan.handle_id,
            fileIndex: plan.file_index,
            selectedFileName: plan.file_name ?? null,
            initialEpisodeTitle: panelEpTitle,
            magnetLink: plan.magnet_link,
            initialTimestamp: plan.initial_timestamp,
            mediaId,
            mediaType,
            seasonNum: targetSeason,
            episodeNum: targetEpisode,
          },
        }));
      } else {
        // No saved torrent — open MediaDetail to select one
        dispatch('close');
        window.dispatchEvent(new CustomEvent('openMediaDetail', {
          detail: {
            id: Number(mediaId),
            media_type: mediaType,
            name: metadata?.name,
            title: metadata?.title,
            poster_path: metadata?.poster_path,
            autoPlay: true,
            resumeProgress: { currentSeason: targetSeason, currentEpisode: targetEpisode, currentTimestamp: 0 },
          },
        }));
      }
    } catch (err) {
      console.error('[episode panel] error switching episode:', err);
    }
  }
 
  function handleMobileSubtitleResize() {
    clearTimeout(subtitleResizeTimer);
    subtitleResizeTimer = setTimeout(() => {
      applyAllSubtitleSettingsToMpv();
    }, 150);
  }
 
  onMount(async () => {
    console.log("VideoPlayer mounted");
    if (isIOS || isAndroid) {
      invoke("set_status_bar_hidden", { hidden: true }).catch(() => {});
    }
    
    // Load settings from backend
    try {
      const settings = await invoke('get_settings');
      showSkipPrompts = settings.show_skip_prompts;
      autoplayNextEpisode = settings.autoplay_next_episode ?? true;
      clearCacheAfterWatch = settings.clear_cache_after_watch;
      hideChapterMarkers = settings.hide_chapter_markers ?? false;
      forceStereoAudio = settings.force_stereo_audio ?? false;
      if (SCALING_LEVELS.includes(settings.video_scaling)) videoScaling = settings.video_scaling;
    } catch (error) {
      console.error('Failed to load settings:', error);
    }
    scalingMode = await invoke('video_scaling_mode').catch(() => null);
    
    // Sync fullscreen state when the native window changes (e.g. macOS green traffic light)
    if (!isMobile && !isAndroid) {
      const appWindow = getCurrentWindow();
      mpvUnlisteners.push(await appWindow.listen("tauri://resize", syncFullscreenState));
    } else if (isMobile) {
      window.addEventListener("resize", handleMobileSubtitleResize);
      window.addEventListener("orientationchange", handleMobileSubtitleResize);
    }
    if (isAndroid) {
      window.addEventListener("magnolia-android-back", handleAndroidBack);
      window.addEventListener("magnolia-media-key", handleAndroidMediaKey);
      window.addEventListener("magnolia-tv-activity", scheduleControlsHide);
      window.addEventListener("magnolia-tv-seek", handleTvSeek);
      window.addEventListener("magnolia-vlc-event", handleVlcEvent);
      try {
        const savedMode = localStorage.getItem("androidVideoMode");
        if (savedMode && ANDROID_VIDEO_MODES.includes(savedMode)) {
          androidVideoMode = savedMode;
          if (savedMode === "vlc") {
            window.MagnoliaAndroid?.vlcSetActive?.(true);
          } else {
            window.MagnoliaAndroid?.vlcSetActive?.(false);
            await invoke("set_android_video_mode", { mode: savedMode }).catch(() => {});
          }
        } else {
          const nativeMode = await invoke("get_android_video_mode").catch(() => "gpu");
          if (ANDROID_VIDEO_MODES.includes(nativeMode)) {
            androidVideoMode = nativeMode;
          }
        }
      } catch {}
      // fresh player = default scaling (the native side keeps the last value otherwise)
      try { window.MagnoliaAndroid?.setDirectScaling?.("fit", 0, 0, 100); } catch {}
    }
    window.addEventListener("mousemove", handleDrag);
    window.addEventListener("mouseup", stopDrag);
    window.addEventListener("keydown", handleKeyPress);
    window.addEventListener("click", handleGlobalClick);
 
    // Load global subtitle settings
    const savedSubtitleSettings = localStorage.getItem('subtitleSettings');
    if (savedSubtitleSettings) {
      try {
        const saved = JSON.parse(savedSubtitleSettings);
        // Migration: the old schema (pre backgroundColor) stored a background
        // opacity that never rendered — the mpv color string was built wrong,
        // making the box invisible. Drop it so fixing the format doesn't
        // suddenly draw a box nobody had before.
        if (!('backgroundColor' in saved)) delete saved.backgroundOpacity;
        // The shadow setting was removed; drop any persisted values.
        delete saved.textShadow;
        delete saved.textShadowColor;
        subtitleSettings = { ...defaultSubtitleSettings, ...saved };
      } catch (e) {
        console.error('Failed to parse saved subtitle settings:', e);
      }
    }
 
    // Listen to mpv events
    mpvUnlisteners.push(await listen("mpv-progress-update", (event) => {
      if (isVlcMode()) return;
      handleMpvProgress(event.payload);
    }));
 
    if (isAndroid) {
      mpvUnlisteners.push(await listen("mpv-sub-text", (event) => {
        androidSubText = typeof event.payload === "string" ? event.payload : "";
      }));
    }
 
    // the video's pixel size, sent when a file's dimensions are known
    mpvUnlisteners.push(await listen("resize_window", (event) => {
      const [width, height] = event.payload || [];
      if (!(width > 0 && height > 0)) return;
      const aspect = width / height;
      if (Math.abs(aspect - videoAspect) < 0.005) return;
      videoAspect = aspect;
      if (pipMode) refitPipWindow();
    }));
 
    mpvUnlisteners.push(await listen("mpv-seekable-ranges", (event) => {
      rawSeekableRanges = event.payload?.ranges || [];
    }));
 
    mpvUnlisteners.push(await listen("mpv-tracks-update", (event) => {
      if (isVlcMode()) return;
      const tracks = event.payload.tracks || [];
      const allSubs = tracks.filter(t => t.track_type === "sub");
      // subs loaded from a menu entry stay under that entry instead of listing as tracks of their own
      addedSubTracks = allSubs.filter(t => subtitleSourceUrl(t));
      const subtitleTracks = allSubs.filter(t => !subtitleSourceUrl(t));
      const audioTracks = tracks.filter(t => t.track_type === "audio");
      maybeFallbackHevcToSoftware(tracks);
      videoMetadata = {
        audio_tracks: audioTracks,
        subtitle_tracks: subtitleTracks,
      };
      // sync selection from mpv so saved preferences never go stale
      const audioIdx = audioTracks.findIndex(t => t.selected);
      if (audioIdx >= 0) selectedAudioTrack = audioIdx;
      // while a sub loads, keep the index selectSubtitle already set
      if (!loadingSubtitle) {
        const selectedSub = allSubs.find(t => t.selected);
        const sourceUrl = subtitleSourceUrl(selectedSub);
        selectedSubtitleTrack = !selectedSub ? -1
          : sourceUrl ? menuIndexForSource(sourceUrl)
          : subtitleTracks.indexOf(selectedSub);
      }
      if (playerFileLoaded && (!audioPrefApplied || !subtitlePrefApplied)) {
        setTimeout(() => restoreTrackPreferences(), 50);
      }
    }));
 
    mpvUnlisteners.push(await listen("mpv-chapters-update", (event) => {
      if (isVlcMode()) return;
      const raw = Array.isArray(event.payload) ? event.payload : [];
      chapters = raw.map((ch, i) => ({
        ...ch,
        start_time: ch.time ?? ch.start_time ?? 0,
        index: i,
      }));
    }));
 
    mpvUnlisteners.push(await listen("file_loaded", async () => {
      if (isVlcMode()) return;
      loading = false;
      playing = true;
      loadingPhase = "ready";
      playerFileLoaded = true;
      rawSeekableRanges = []; // stale ranges from the previous file
      if (isMobile) scheduleControlsHide();
      setTimeout(async () => {
        await applyAllSubtitleSettingsToMpv();
        await restoreTrackPreferences();
      }, 250);
    }));
 
    mpvUnlisteners.push(await listen("mpv-end-file", async (event) => {
      if (isVlcMode()) return;
      playing = false;
      // only a natural end counts, not a stop, an error or a file swap
      if (event.payload?.reason !== "eof" || !autoplayNextEpisode || !hasNextEpisode) return;
      // a torrent that died mid-file also looks like an eof to mpv
      await checkStreamError();
      if (loadingPhase !== "error") goToNextEpisode();
    }));
 
    // the backend saw playback reach the credits or finish near the end
    mpvUnlisteners.push(await listen("mpv-playback-completed", markCompleted));
 
    // Periodic skip section check
    skipSectionCheckInterval = setInterval(() => {
      if (currentSkipSection) {
        const stillInSection = currentTime >= currentSkipSection.start_time &&
                               currentTime < currentSkipSection.end_time;
        if (!stillInSection) {
          currentSkipSection = null;
          showSkipButton = false;
          skipTimerActive = false;
          if (skipButtonTimeout) { clearTimeout(skipButtonTimeout); skipButtonTimeout = null; }
          if (skipTimerInterval) { clearInterval(skipTimerInterval); skipTimerInterval = null; }
        }
      }
    }, 500);
 
    fetchEpisodeName();
 
    // Poll the torrent's piece bitfield so the seek bar can show what's
    // already on disk (the faint layer under mpv's demuxer-cache segments).
    pieceRangeInterval = setInterval(async () => {
      if (handleId === null || fileIndex === null) return;
      checkStreamError();
      try {
        const ranges = await invoke("get_torrent_piece_ranges", {
          handleId: Number(handleId),
          fileIndex: Number(fileIndex),
        });
        torrentPieceRanges = ranges
          .map(([s, e]) => ({ start: s * 100, width: (e - s) * 100 }))
          .filter((r) => r.width >= 0.1);
        // File fully downloaded — no point polling further.
        if (torrentPieceRanges.length === 1 && torrentPieceRanges[0].width >= 99.9) {
          clearInterval(pieceRangeInterval);
          pieceRangeInterval = null;
        }
      } catch {
        // Torrent not in session yet (still preparing) — keep polling.
      }
    }, 2000);
 
    if ((handleId !== null && fileIndex !== null) || magnetLink) {
      startStreamProcess();
    } else {
      loading = false;
    }
  });
 
  onDestroy(async () => {
    if (isIOS || isAndroid) {
      invoke("set_status_bar_hidden", { hidden: false }).catch(() => {});
      if (keepAliveEnabled) {
        invoke("set_background_keep_alive", { enabled: false }).catch(() => {});
      }
    }
    clearTimeout(stallTimer);
    if (saveTimeout) {
      clearTimeout(saveTimeout);
      saveTimeout = null;
      saveTrackPreferences();
    }
    // the interval only saves every 10s, so flush the final position on close
    saveProgress();
    clearInterval(pollInterval);
    if (pieceRangeInterval) clearInterval(pieceRangeInterval);
    if (statsInterval) clearInterval(statsInterval);
    if (rendererInterval) clearInterval(rendererInterval);
    if (progressTrackingInterval) clearInterval(progressTrackingInterval);
    if (skipButtonTimeout) clearTimeout(skipButtonTimeout);
    if (skipTimerInterval) clearInterval(skipTimerInterval);
    if (skipSectionCheckInterval) clearInterval(skipSectionCheckInterval);
    skipTimerActive = false;
 
    window.removeEventListener("mousemove", handleDrag);
    window.removeEventListener("mouseup", stopDrag);
    window.removeEventListener("keydown", handleKeyPress);
    window.removeEventListener("click", handleGlobalClick);
    if (isMobile) {
      window.removeEventListener("resize", handleMobileSubtitleResize);
      window.removeEventListener("orientationchange", handleMobileSubtitleResize);
    }
    if (isAndroid) {
      window.removeEventListener("magnolia-android-back", handleAndroidBack);
      window.removeEventListener("magnolia-media-key", handleAndroidMediaKey);
      window.removeEventListener("magnolia-tv-activity", scheduleControlsHide);
      window.removeEventListener("magnolia-tv-seek", handleTvSeek);
      window.removeEventListener("magnolia-vlc-event", handleVlcEvent);
      try { window.MagnoliaAndroid?.vlcSetActive?.(false); } catch {}
    }
    clearTimeout(controlsTimeout);
    clearTimeout(indicatorTimeout);
    clearTimeout(streamLinkCopiedTimer);
    clearTimeout(subtitleResizeTimer);
    resetVideoZoom();
    // Remove mpv event listeners
    for (const unlisten of mpvUnlisteners) unlisten();
    mpvUnlisteners = [];
    // Restore the window before the player goes away, or it stays tiny and pinned
    if (pipMode) await exitPip();
    // Stop mpv playback so the native layer goes dark
    await invoke("mpv_run_command", { args: ["stop"] }).catch(() => {});
  });
</script>
 
<!-- svelte-ignore a11y-no-static-element-interactions -->
<div
  class="video-player"
  bind:this={videoContainer}
  on:mousemove={handleMouseMove}
  class:fullscreen
  class:pip={pipMode}
  class:hide-cursor={!showControls && playing}
>
  <!-- mpv renders into native view below this transparent WebView -->
  <div
    bind:this={mpvContainer}
    class="mpv-container"
    on:click={handleVideoSurfaceClick}
  ></div>
 
  {#if isAndroid && (androidVideoMode === "direct" || androidVideoMode === "direct_surface" || androidVideoMode === "vlc") && androidOverlaySubText}
    <div
      class="android-direct-subtitles"
      style="
        bottom: {Math.max(10, Math.round((subtitleSettings?.windowMargin ?? 60) * 0.45))}px;
        font-family: {previewFontFamily};
        font-size: {Math.max(14, Math.min(48, Math.round((subtitleSettings?.fontSize || 34) * 0.65)))}px;
        font-weight: {subtitleSettings?.bold ? 700 : 400};
        color: {subtitleSettings?.color || '#ffffff'};
        text-shadow: {previewTextShadow};
      "
    >
      <span
        class="android-direct-subtitles-text"
        style="background: {subtitleSettings?.backgroundOpacity > 0 ? hexToRgba(subtitleSettings.backgroundColor, subtitleSettings.backgroundOpacity) : 'transparent'};"
      >{androidOverlaySubText}</span>
    </div>
  {/if}
 
  {#if isMobile && !loading}
    <div
      class="center-touch-controls"
      class:visible={showControls && !anyMenuOpen}
    >
      <button
        type="button"
        class="center-ctrl-btn seek-btn"
        on:click|stopPropagation={() => seekRelative(-10)}
        aria-label="Rewind 10 seconds"
      >
        <i class="ri-replay-10-line"></i>
      </button>
      <button
        type="button"
        class="center-ctrl-btn play-pause-btn"
        on:click|stopPropagation={handleMobilePlayToggle}
        aria-label={playing ? "Pause" : "Play"}
      >
        <i class={playing ? "ri-pause-fill" : "ri-play-fill"}></i>
      </button>
      <button
        type="button"
        class="center-ctrl-btn seek-btn"
        on:click|stopPropagation={() => seekRelative(10)}
        aria-label="Forward 10 seconds"
      >
        <i class="ri-forward-10-line"></i>
      </button>
    </div>
  {/if}
 
  {#if pipMode && showControls}
    <!-- svelte-ignore a11y-no-static-element-interactions -->
    <div class="pip-drag-strip" data-tauri-drag-region title="Drag to move">
      <span class="pip-drag-grip"></span>
    </div>
  {/if}
 
  {#if loading}
    <div class="loading-overlay">
      {#if metadata?.backdrop_path}
        <img src={getImageUrl(metadata.backdrop_path, 'w1280')} alt="" class="loading-backdrop-img" aria-hidden="true" />
        <img src={getImageUrl(metadata.backdrop_path, 'w1280')} alt="" class="loading-backdrop-img clone" aria-hidden="true" />
      {/if}
      <div class="loading-card">
        {#if metadata?.poster_path}
          <img src={getImageUrl(metadata.poster_path, 'w185')} alt="" class="loading-poster" />
        {/if}
        <div class="loading-info">
          <div class="loading-title">{metadata?.title || metadata?.name || title}</div>
          {#if seasonNum != null && episodeNum != null}
            <div class="loading-episode-label">Season {seasonNum} &bull; Episode {episodeNum}</div>
          {/if}
          <div class="loading-progress-row">
            <div class="loading-bar"></div>
          </div>
          <div class="loading-status-text">{loadingStatus.status}</div>
          <button class="cancel-loading-btn" on:click={close}>Cancel</button>
        </div>
      </div>
    </div>
  {/if}
 
  <!-- Buffering indicator -->
  {#if showBufferingIndicator && !loading}
    <div class="buffering-indicator" role="status" aria-label="Buffering" transition:fade={{ duration: 160 }}>
      <div class="buffering-ring"></div>
    </div>
  {/if}
 
  <div class="player-header" class:visible={showControls}>
    <button class="back-btn" on:click={close} aria-label="Back">
      <i class="ri-arrow-left-line"></i>
    </button>
    <div class="player-title">
      <span class="player-title-main">{metadata?.title || metadata?.name || title}</span>
      {#if episodeName}
        <span class="player-title-sub">S{String(seasonNum).padStart(2,'0')}E{String(episodeNum).padStart(2,'0')} &bull; {episodeName}</span>
      {:else if seasonNum != null && episodeNum != null}
        <span class="player-title-sub">S{String(seasonNum).padStart(2,'0')}E{String(episodeNum).padStart(2,'0')}</span>
      {/if}
    </div>
  </div>
 
  <!-- SubtitlesOctopus automatically creates and manages its own canvas as a sibling of the video element -->
 
  <!-- Keyboard shortcut indicator -->
  {#if showIndicator}
    <div class="shortcut-indicator {indicatorType} {indicatorPosition}" class:exiting={isExiting}>
      {#key indicatorAnimationKey}
        <div class="indicator-content">
          {#key indicatorNudgeKey}
            <div class="indicator-icon">
              <i class="{indicatorIcon}"></i>
            </div>
          {/key}
          <div class="indicator-value">{indicatorValue}</div>
        </div>
      {/key}
    </div>
  {/if}
 
  <!-- Skip Section Button -->
  {#if showSkipPrompts && chapters && chapters.length > 0 && currentSkipSection && (skipTimerActive || showControls)}
    <button class="skip-button" on:click={skipSection}>
      <span class="skip-text">Skip {currentSkipSection.title}</span>
      {#if !isMobile}
        <kbd class="skip-kbd">
          <i class="ri-corner-down-left-line"></i>
        </kbd>
      {/if}
      {#if skipTimerActive}
        {#key skipAnimationKey}
          <div class="skip-timer">
            <svg class="skip-timer-spinner" viewBox="0 0 20 20">
              <circle
                class="skip-timer-circle"
                cx="10"
                cy="10"
                r="8"
              />
            </svg>
          </div>
        {/key}
      {/if}
    </button>
  {/if}
 
  <!-- Next Episode Button -->
  {#if chapters && chapters.length > 0 && showNextEpisodeButton && seasonNum !== null && episodeNum !== null && hasNextEpisode}
    <button class="skip-button next-episode" on:click={goToNextEpisode}>
      <span class="skip-text">Next Episode</span>
      {#if !isMobile}
        <kbd class="skip-kbd">
          <i class="ri-corner-down-left-line"></i>
        </kbd>
      {/if}
    </button>
  {/if}
 
  <div class="controls" class:visible={showControls}>
    <!-- svelte-ignore a11y-no-static-element-interactions -->
    <div
      class="progress-bar"
      bind:this={progressBar}
      tabindex={isAndroidTV ? 0 : undefined}
      class:scrubbing={isSeeking}
      on:mousedown={startDrag}
      on:mousemove={handleProgressHover}
      on:mouseleave={handleProgressLeave}
      on:touchstart|nonpassive={handleProgressTouchStart}
      on:touchmove|nonpassive={handleProgressTouchMove}
      on:touchend={handleProgressTouchEnd}
      on:touchcancel={handleProgressTouchEnd}
    >
      <div class="seek-track">
        {#each seekSegments as seg, i (i)}
          <div
            class="seek-segment"
            class:hovered={seekSegments.length > 1 && i === hoverSegmentIndex}
            style="left: {seg.start}%; width: {seg.end - seg.start}%"
          >
            <div class="seek-segment-bar">
              <div class="seek-segment-available">
                {#each seg.available as range}
                  <div class="progress-buffered" style="left: {range.left}%; width: {range.width}%"></div>
                {/each}
              </div>
              <!-- spans from the start of the whole bar to the playhead and is clipped by its
                   segment, so the gradient runs unbroken across the chapter gaps -->
              <div
                class="progress-filled"
                style="left: {(-seg.start / (seg.end - seg.start)) * 100}%; width: {(playPercent / (seg.end - seg.start)) * 100}%"
              ></div>
            </div>
          </div>
        {/each}
      </div>
      <div class="progress-handle" style="left: {playPercent}%"></div>
 
      <!-- Hover preview tooltip -->
      {#if hoverTime !== null && !isSeeking && !isMobile}
        {@const hoverChapter = chapters
          .filter((ch) => ch.start_time <= hoverTime)
          .sort((a, b) => b.start_time - a.start_time)[0]}
        <div class="time-tooltip" style="left: {hoverX}px">
          <div class="tooltip-time">{formatTime(hoverTime)}</div>
          {#if hoverChapter}
            <div class="tooltip-chapter">
              {hoverChapter.title || `Chapter ${hoverChapter.index + 1}`}
            </div>
          {/if}
        </div>
      {/if}
 
      <!-- Seeking preview tooltip -->
      {#if isSeeking}
        {@const seekChapterMatch = chapters
          .filter((ch) => ch.start_time <= seekPreviewTime)
          .sort((a, b) => b.start_time - a.start_time)[0]}
        <div
          class="time-tooltip"
          style="left: {(seekPreviewTime / duration) *
            progressBar?.getBoundingClientRect().width || 0}px"
        >
          <div class="tooltip-time">{formatTime(seekPreviewTime)}</div>
          {#if seekChapterMatch}
            <div class="tooltip-chapter">
              {seekChapterMatch.title ||
                `Chapter ${seekChapterMatch.index + 1}`}
            </div>
          {/if}
        </div>
      {/if}
    </div>
 
    <div class="control-buttons">
      <button on:click={handleMobilePlayToggle} class="play-btn" aria-label={playing ? "Pause" : "Play"}>
        <i class={playing ? "ri-pause-fill" : "ri-play-fill"}></i>
      </button>
 
      <span class="time"
        >{formatTime(currentTime)} / {formatTime(duration)}</span
      >
 
      <div class="spacer"></div>
 
      {#if !isMobile}
        <div class="volume-control">
          <button on:click={toggleMute} class="volume-btn control-btn" aria-label={muted ? "Unmute" : "Mute"}>
            {#if muted || volume === 0}
              <i class="ri-volume-mute-fill"></i>
            {:else if volume < 0.5}
              <i class="ri-volume-down-fill"></i>
            {:else}
              <i class="ri-volume-up-fill"></i>
            {/if}
          </button>
          <div class="volume-slider-wrapper">
            <div class="volume-slider-track">
              <div
                class="volume-slider-fill"
                style="height: {volume * 100}%"
              ></div>
              <div
                class="volume-slider-thumb"
                style="bottom: {volume * 100}%"
              ></div>
            </div>
            <input
              type="range"
              min="0"
              max="1"
              step="0.01"
              value={volume}
              on:input={changeVolume}
              orient="vertical"
              class="volume-slider-input"
            />
          </div>
        </div>
      {/if}
 
      {#if metadata && metadata.seasons && metadata.seasons.length > 0}
        <button
          class="episodes-btn control-btn"
          on:click|stopPropagation={toggleEpisodesPanel}
          title="Episodes"
          aria-label="Episodes"
        >
          <i class="ri-film-line"></i>
        </button>
      {/if}
 
      {#if chapters && chapters.length > 0}
        <div class="player-track-menu-container">
          <button
            on:click={() => {
              showChaptersMenu = !showChaptersMenu;
              if (showChaptersMenu) {
                showAudioMenu = false;
                showSubtitleMenu = false;
                showPlayerMenu = false;
              }
            }}
            class="chapters-btn control-btn"
            aria-label="Chapters"
          >
            <i class="ri-list-check"></i>
          </button>
          {#if showChaptersMenu}
            <div class="player-track-dropdown chapters-menu">
              {#each chapters as chapter}
                <button
                  class="player-track-option"
                  on:click={() => jumpToChapter(chapter.start_time)}
                >
                  <span class="chapter-time"
                    >{formatTime(chapter.start_time)}</span
                  >
                  <span class="chapter-title"
                    >{chapter.title || `Chapter ${chapter.index + 1}`}</span
                  >
                </button>
              {/each}
            </div>
          {/if}
        </div>
      {/if}
 
      <div class="player-track-menu-container">
        <button
          on:click={togglePlayerMenu}
          class="menu-btn control-btn"
          aria-label="Player settings"
        >
          <i class="ri-settings-3-line"></i>
        </button>
        {#if showPlayerMenu}
          <div class="player-track-dropdown player-menu" class:mobile-submenu-behind={hasMobileSubmenu} bind:this={playerMenuElement} out:fade={menuOut}>
            <!-- Audio Submenu -->
            {#if videoMetadata?.audio_tracks && videoMetadata.audio_tracks.length > 0}
              <div class="submenu-container">
                <button
                  class="player-track-option menu-item submenu-trigger"
                  on:click={toggleAudioSubmenu}
                >
                  <span class="player-track-info">
                    <i class="ri-music-2-line"></i> Audio Track
                  </span>
                  <i class="ri-arrow-right-s-line"></i>
                </button>
              </div>
            {/if}
 
            <!-- Subtitle Submenu -->
              <div class="submenu-container">
                <button
                  class="player-track-option menu-item submenu-trigger"
                  on:click={toggleSubtitleSubmenu}
                >
                  <span class="player-track-info">
                    <i class="ri-closed-captioning-line"></i> Subtitles
                  </span>
                  <i class="ri-arrow-right-s-line"></i>
                </button>
              </div>
 
            <!-- Speed -->
            <div class="player-track-option menu-item speed-item">
              <div class="speed-item-header">
                <span class="player-track-info">
                  <i class="ri-speed-line"></i> Speed
                </span>
                <span class="menu-speed-value">{playbackRate}x</span>
              </div>
              <input
                type="range"
                class="speed-slider"
                min="0.25"
                max="3"
                step="0.25"
                value={playbackRate}
                on:input={(e) => setSpeed(parseFloat(e.target.value))}
              />
            </div>
 
            <div class="menu-divider"></div>
 
            <!-- Audio options -->
            <button class="player-track-option menu-item" on:click={toggleForceStereo}>
              <span class="player-track-info">
                <i class="ri-headphone-line"></i> Force stereo
              </span>
              <span class="menu-toggle-indicator" class:on={forceStereoAudio}></span>
            </button>
 
            {#if isAndroid}
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={cycleAndroidVideoMode}
              >
                <span class="player-track-info">
                  <i class="ri-cpu-line"></i> Video engine
                </span>
                <span class="menu-speed-value">
                  {ANDROID_VIDEO_MODE_LABELS[androidVideoMode] ?? "GPU"}
                </span>
              </button>
            {/if}
 
            {#if scalingMode}
              <button
                class="player-track-option menu-item scaling-item"
                class:open={showScalingSubmenu}
                type="button"
                on:click|stopPropagation={toggleScalingSubmenu}
              >
                <span class="player-track-info">
                  <i class="ri-aspect-ratio-line"></i> Scaling
                </span>
                <span class="scaling-value">
                  <span class="menu-speed-value">{SCALING_LABELS[videoScaling]}</span>
                  <i class="ri-arrow-down-s-line scaling-chevron"></i>
                </span>
              </button>
            {/if}
 
            <!-- Zoom & Aspect Submenu -->
            <div class="submenu-container">
              <button
                class="player-track-option menu-item submenu-trigger"
                on:click|stopPropagation={toggleZoomSubmenu}
              >
                <span class="player-track-info">
                  <i class="ri-aspect-ratio-line"></i> Zoom & Aspect
                </span>
                <span class="scaling-value">
                  <span class="menu-speed-value">{zoomSummaryLabel}</span>
                  <i class="ri-arrow-right-s-line"></i>
                </span>
              </button>
            </div>
 
            <!-- Chapter options -->
            {#if chapters && chapters.length > 0}
              <button class="player-track-option menu-item" on:click={toggleHideChapters}>
                <span class="player-track-info">
                  <i class="ri-bookmark-line"></i> Chapter markers
                </span>
                <span class="menu-toggle-indicator" class:on={!hideChapterMarkers}></span>
              </button>
            {/if}
 
            <!-- Actions -->
            {#if isIOS || isAndroid}
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={toggleKeepAlive}
              >
                <span class="player-track-info">
                  <i class="ri-radio-line"></i> Keep alive
                </span>
                <span class="menu-toggle-indicator" class:on={keepAliveEnabled}></span>
              </button>
            {/if}
 
            {#if isIOS && src}
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={openInVLC}
              >
                <span class="player-track-info">
                  <i class="ri-external-link-line"></i> Open in VLC
                </span>
              </button>
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={openInOutplayer}
              >
                <span class="player-track-info">
                  <i class="ri-play-circle-line"></i> Open in Outplayer
                </span>
              </button>
            {:else if isAndroid && src}
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={() => openInAndroidPlayer("vlc")}
              >
                <span class="player-track-info">
                  <i class="ri-external-link-line"></i> Open in VLC
                </span>
              </button>
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={() => openInAndroidPlayer("mx")}
              >
                <span class="player-track-info">
                  <i class="ri-play-circle-line"></i> Open in MX Player
                </span>
              </button>
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={() => openInAndroidPlayer("chooser")}
              >
                <span class="player-track-info">
                  <i class="ri-external-link-line"></i> Open in external player
                </span>
              </button>
            {:else if !isMobile && !isAndroid}
              <button
                class="player-track-option menu-item"
                on:click={openInExternalPlayer}
              >
                <span class="player-track-info">
                  <i class="ri-external-link-line"></i> Open in external player
                </span>
              </button>
            {/if}
 
            {#if src}
              <button
                class="player-track-option menu-item"
                class:copied-feedback={streamLinkCopied}
                on:click|stopPropagation={copyStreamLink}
              >
                <span class="player-track-info">
                  <i class={streamLinkCopied ? "ri-check-line" : "ri-link"}></i>
                  {streamLinkCopied ? "Link copied!" : "Copy stream link"}
                </span>
              </button>
            {/if}
 
            {#if streamIsTorrent || isLinux}
              <button
                class="player-track-option menu-item submenu-trigger"
                on:click|stopPropagation={toggleStatsSubmenu}
              >
                <span class="player-track-info">
                  <i class="ri-line-chart-line"></i> Statistics
                </span>
                <i class="ri-arrow-right-s-line"></i>
              </button>
            {/if}
          </div>
        {/if}
 
        <!-- Zoom & Aspect Submenu (floating) -->
        {#if showZoomSubmenu}
          <div class="submenu zoom-submenu" style="left: {zoomSubmenuX}px; top: {zoomSubmenuY}px;" bind:this={zoomSubmenuElement} out:fly={submenuOut}>
            {#if pipMode || isMobile}
              <button class="submenu-back" on:click|stopPropagation={() => (showZoomSubmenu = false)}>
                <i class="ri-arrow-left-s-line"></i> Zoom & Aspect
              </button>
            {/if}
 
            <div class="zoom-section">
              <div class="zoom-section-header">
                <span>Mode</span>
              </div>
              <div class="zoom-mode-grid">
                <button
                  type="button"
                  class="zoom-choice-btn"
                  class:active={videoZoomMode === "fit" && videoPanscan === 0}
                  on:click|stopPropagation={() => setVideoZoomMode("fit")}
                >
                  Fit
                </button>
                <button
                  type="button"
                  class="zoom-choice-btn"
                  class:active={videoZoomMode === "original"}
                  on:click|stopPropagation={() => setVideoZoomMode("original")}
                >
                  Original (100%)
                </button>
                <button
                  type="button"
                  class="zoom-choice-btn"
                  class:active={videoZoomMode === "fill"}
                  on:click|stopPropagation={() => setVideoZoomMode("fill")}
                >
                  Fill / Crop
                </button>
                <button
                  type="button"
                  class="zoom-choice-btn"
                  class:active={videoZoomMode === "stretch"}
                  on:click|stopPropagation={() => setVideoZoomMode("stretch")}
                >
                  Stretch
                </button>
              </div>
            </div>
 
            <div class="zoom-section">
              <div class="zoom-section-header">
                <span>Aspect Ratio</span>
              </div>
              <div class="zoom-pill-row">
                {#each ["auto", "16:9", "4:3", "21:9"] as ratio}
                  <button
                    type="button"
                    class="zoom-choice-btn"
                    class:active={videoAspectRatio === ratio}
                    on:click|stopPropagation={() => setVideoAspectRatio(ratio)}
                  >
                    {ratio === "auto" ? "Auto" : ratio}
                  </button>
                {/each}
              </div>
            </div>
 
            <div class="zoom-section">
              <div class="zoom-section-header">
                <span>Pan & Scan</span>
                <span class="zoom-section-val">{Math.round(videoPanscan * 100)}%</span>
              </div>
              <input
                type="range"
                class="speed-slider"
                min="0"
                max="100"
                step="5"
                value={Math.round(videoPanscan * 100)}
                on:input={(e) => setVideoPanscan(e.target.value)}
              />
            </div>
 
            <div class="zoom-section">
              <div class="zoom-section-header">
                <span>Custom Zoom</span>
                <span class="zoom-section-val">{videoZoomPercent}%</span>
              </div>
              <input
                type="range"
                class="speed-slider"
                min="50"
                max="200"
                step="5"
                value={videoZoomPercent}
                on:input={(e) => setVideoZoomPercent(e.target.value)}
              />
            </div>
 
            <button
              type="button"
              class="zoom-reset-btn"
              on:click|stopPropagation={resetVideoZoom}
            >
              <i class="ri-refresh-line"></i> Reset
            </button>
          </div>
        {/if}
 
        <!-- Statistics Submenu (floating) -->
        {#if showStatsSubmenu}
          <div class="submenu stats-submenu" style="left: {statsSubmenuX}px; top: {statsSubmenuY}px;" bind:this={statsSubmenuElement} out:fly={submenuOut}>
            {#if pipMode || isMobile}
              <button class="submenu-back" on:click|stopPropagation={() => (showStatsSubmenu = false)}>
                <i class="ri-arrow-left-s-line"></i> Statistics
              </button>
            {/if}
            <StreamStats
              compact={pipMode || isMobile}
              samples={statSamples}
              stats={streamStats}
              renderer={isLinux || isAndroid ? rendererInfo : null}
              torrent={streamIsTorrent}
              {bufferAhead}
              span={STATS_HISTORY}
            />
          </div>
        {/if}
 
        {#if showScalingSubmenu && scalingMode}
          <div
            class="submenu scaling-dropdown"
            style="left: {scalingSubmenuX}px; top: {scalingSubmenuY}px; width: {scalingSubmenuWidth}px;"
            bind:this={scalingSubmenuElement}
          >
            {#each SCALING_LEVELS as level}
              <button
                class="dropdown-option scaling-option"
                class:selected={videoScaling === level}
                type="button"
                on:click|stopPropagation={() => selectVideoScaling(level)}
              >
                <span class="scaling-option-label">{SCALING_LABELS[level]}</span>
                <span class="scaling-option-hint">{SCALING_HINTS[scalingMode][level]}</span>
                <i class="ri-check-line" class:hidden-check={videoScaling !== level}></i>
              </button>
            {/each}
          </div>
        {/if}
 
        <!-- Audio Submenu (floating) -->
        {#if showAudioSubmenu && videoMetadata?.audio_tracks}
          <div class="submenu" style="left: {audioSubmenuX}px; top: {audioSubmenuY}px;" bind:this={audioSubmenuElement} out:fly={submenuOut}>
            {#if pipMode || isMobile}
              <button class="submenu-back" on:click|stopPropagation={() => (showAudioSubmenu = false)}>
                <i class="ri-arrow-left-s-line"></i> Audio Track
              </button>
            {/if}
            {#each videoMetadata.audio_tracks as track, i}
              <button
                class="player-track-option menu-item"
                class:active={selectedAudioTrack === i}
                disabled={loadingAudio && selectedAudioTrack !== i}
                on:click={() => selectAudioTrack(i)}
              >
                <span class="player-track-info">
                  {#if track.lang}
                    {@const countryCode = getCountryCode(track.lang)}
                    {#if countryCode}
                      <img 
                        src="https://flagcdn.com/w40/{countryCode.toLowerCase()}.png" 
                        alt={track.lang}
                        class="track-flag"
                      />
                    {/if}
                    <span class="player-track-lang">{track.lang.toUpperCase()}</span>
                  {:else}
                    Track {i + 1}
                  {/if}
                  {#if track.title}
                    <span class="player-track-detail">({track.title})</span>
                  {/if}
                </span>
                {#if loadingAudio && selectedAudioTrack === i}
                  <div class="loading-spinner-small"></div>
                {:else if track.codec}
                  <span class="player-track-badge">{track.codec}</span>
                {/if}
              </button>
            {/each}
          </div>
        {/if}
 
        <!-- Subtitle Submenu (floating) -->
        {#if showSubtitleSubmenu}
          <div class="submenu" class:mobile-submenu-behind={isMobile && showSubtitleSettings} style="left: {subtitleSubmenuX}px; top: {subtitleSubmenuY}px;" bind:this={subtitleSubmenuElement} out:fly={submenuOut}>
            {#if pipMode || isMobile}
              <button class="submenu-back" on:click|stopPropagation={() => (showSubtitleSubmenu = false)}>
                <i class="ri-arrow-left-s-line"></i> Subtitles
              </button>
            {/if}
            <button
              class="player-track-option menu-item submenu-trigger"
              on:click|stopPropagation={toggleSubtitleSettings}
            >
              <span class="player-track-info">
                <i class="ri-settings-4-line"></i> Customize
              </span>
              <i class="ri-arrow-right-s-line"></i>
            </button>
            <button
              class="player-track-option menu-item"
              on:click={loadSubtitleFromFile}
            >
              <span class="player-track-info">
                <i class="ri-folder-open-line"></i> Load from file...
              </span>
            </button>
            {#if manualSubtitleExtensions.length > 0}
              <button
                class="player-track-option menu-item"
                on:click|stopPropagation={fetchExtensionSubtitles}
                disabled={fetchingExtensionSubs}
              >
                <span class="player-track-info">
                  {#if extensionSubsFetched && !fetchingExtensionSubs}
                    <i class="ri-check-line"></i> Subtitles fetched
                  {:else}
                    <i class="ri-download-cloud-line"></i> Fetch subtitles
                  {/if}
                </span>
                {#if fetchingExtensionSubs}
                  <span class="loading-spinner-small"></span>
                {/if}
              </button>
            {/if}
            <div class="menu-divider"></div>
 
            <button
              class="player-track-option menu-item"
              class:active={selectedSubtitleTrack === -1}
              on:click={() => disableSubtitles()}
            >
              <span class="player-track-info">Off</span>
            </button>
            {#if videoMetadata?.subtitle_tracks && videoMetadata.subtitle_tracks.length > 0}
              {#each videoMetadata.subtitle_tracks as track, i}
                <button
                  class="player-track-option menu-item"
                  class:active={selectedSubtitleTrack === i}
                  on:click={() => selectSubtitle(track, i)}
                  disabled={loadingSubtitle && selectedSubtitleTrack !== i}
                >
                  <span class="player-track-info">
                    {#if track.lang}
                      {@const countryCode = getCountryCode(track.lang)}
                      {#if countryCode}
                        <img
                          src="https://flagcdn.com/w40/{countryCode.toLowerCase()}.png"
                          alt={track.lang}
                          class="track-flag"
                        />
                      {/if}
                      <span class="player-track-lang">{track.lang.toUpperCase()}</span>
                    {:else}
                      <span class="player-track-lang">Subtitle {i + 1}</span>
                    {/if}
                    {#if track.title}
                      <span class="player-track-detail">{track.title}</span>
                    {/if}
                  </span>
                  <span class="player-track-badge">{(track.codec || '').toLowerCase() === 'hdmv_pgs_subtitle' ? 'PGS' : (track.codec || 'MKV')}</span>
                  {#if loadingSubtitle && selectedSubtitleTrack === i}
                    <span class="loading-spinner-small"></span>
                  {/if}
                </button>
              {/each}
            {/if}
            {#if localSubtitlePath}
              {@const embeddedCount = videoMetadata?.subtitle_tracks?.length || 0}
              {@const localTrackIndex = embeddedCount}
              {@const localTrack = { source: "local", url: localSubtitlePath, lang: null, language: null }}
              <button
                class="player-track-option menu-item"
                class:active={selectedSubtitleTrack === localTrackIndex}
                on:click={() => selectSubtitle(localTrack, localTrackIndex)}
                disabled={loadingSubtitle && selectedSubtitleTrack !== localTrackIndex}
              >
                <span class="player-track-info">
                  <i class="ri-closed-captioning-fill" style="color: var(--accent-color); font-size: 14px;"></i>
                  <span class="player-track-lang">Local Pack</span>
                </span>
                <span class="player-track-badge local-badge">LOCAL</span>
                {#if loadingSubtitle && selectedSubtitleTrack === localTrackIndex}
                  <span class="loading-spinner-small"></span>
                {/if}
              </button>
            {/if}
            {#if loadedFileSubtitles.length > 0}
              {#each loadedFileSubtitles as track, i}
                {@const trackIndex = fileTrackIndex(i)}
                <button
                  class="player-track-option menu-item"
                  class:active={selectedSubtitleTrack === trackIndex}
                  on:click={() => selectSubtitle(track, trackIndex)}
                  disabled={loadingSubtitle && selectedSubtitleTrack !== trackIndex}
                >
                  <span class="player-track-info">
                    <i class="ri-file-text-line" style="color: var(--accent-color); font-size: 14px;"></i>
                    <span class="player-track-lang">{track.title}</span>
                  </span>
                  <span class="player-track-badge local-badge">{track.ext}</span>
                  {#if loadingSubtitle && selectedSubtitleTrack === trackIndex}
                    <span class="loading-spinner-small"></span>
                  {/if}
                </button>
              {/each}
            {/if}
            {#if externalSubtitles.length > 0}
              {#each externalSubtitles as track, i}
                {@const trackIndex = externalTrackIndex(i)}
                <div class="player-track-row">
                  <button
                    class="player-track-option menu-item"
                    class:active={selectedSubtitleTrack === trackIndex}
                    on:click={() => selectSubtitle(track, trackIndex)}
                    disabled={loadingSubtitle && selectedSubtitleTrack !== trackIndex}
                  >
                    <span class="player-track-info">
                      {#if track.lang || track.language}
                        {@const countryCode = getCountryCode(track.lang || track.language)}
                        {#if countryCode}
                          <img 
                            src="https://flagsapi.com/{countryCode}/flat/64.png" 
                            alt={track.language}
                            class="track-flag"
                          />
                        {/if}
                        <span class="player-track-lang">{(track.lang || track.language).toUpperCase()}</span>
                      {:else}
                        <span class="player-track-lang">External {i + 1}</span>
                      {/if}
                    </span>
                    {#if track.source}
                      <span class="player-track-badge subdl-badge">{track.source.toUpperCase().slice(0, 10)}</span>
                    {:else}
                      <span class="player-track-badge">SRT</span>
                    {/if}
                  </button>
                  <button
                    class="sub-download-btn"
                    class:downloaded={downloadedSubUrls.has(track.url)}
                    title="Download subtitle"
                    aria-label="Download subtitle"
                    on:click|stopPropagation={() => downloadExternalSubtitle(track)}
                    disabled={downloadingSubUrl !== null}
                  >
                    {#if downloadingSubUrl === track.url}
                      <span class="loading-spinner-small"></span>
                    {:else if downloadedSubUrls.has(track.url)}
                      <i class="ri-check-line"></i>
                    {:else}
                      <i class="ri-download-2-line"></i>
                    {/if}
                  </button>
                </div>
              {/each}
            {/if}
          </div>
        {/if}
 
        <!-- Subtitle Settings Submenu -->
        {#if showSubtitleSettings}
          <div class="submenu settings-submenu" style="left: {subtitleSettingsX}px; top: {subtitleSettingsY}px;" bind:this={subtitleSettingsElement} out:fly={submenuOut}>
            {#if pipMode || isMobile}
              <button class="submenu-back" on:click|stopPropagation={() => (showSubtitleSettings = false)}>
                <i class="ri-arrow-left-s-line"></i> Customize
              </button>
            {/if}
            <div class="settings-preview-container" style="background-image: url('{subtitlePreviewBg.src}');">
              <div class="settings-preview-sub" style="bottom: {6 + subtitleSettings.windowMargin * 0.2}px;">
                <span class="settings-preview-line" style="
                  font-family: {previewFontFamily};
                  font-size: {Math.min(28, Math.max(11, Math.round(subtitleSettings.fontSize * 0.55)))}px;
                  font-weight: {subtitleSettings.bold ? 700 : 400};
                  color: {subtitleSettings.color};
                  text-shadow: {previewTextShadow};
                  background: {subtitleSettings.backgroundOpacity > 0 ? hexToRgba(subtitleSettings.backgroundColor, subtitleSettings.backgroundOpacity) : 'transparent'};
                ">
                  Subtitles will look like this
                </span>
              </div>
            </div>
            {#if subtitlePreviewBg.attribution}
              <!-- svelte-ignore a11y-click-events-have-key-events -->
              <!-- svelte-ignore a11y-no-static-element-interactions -->
              <div class="settings-preview-attribution" on:click={openAttributionLink}>{@html subtitlePreviewBg.attribution}</div>
            {/if}
 
            <div class="settings-group">
              <label>Font</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button
                    class="settings-btn seg-btn"
                    class:active={subtitleSettings.font === 'Geist'}
                    on:click|stopPropagation={() => updateSubtitleSettings('font', 'Geist')}
                  >Geist</button>
                  <button
                    class="settings-btn seg-btn"
                    class:active={subtitleSettings.font === 'default'}
                    on:click|stopPropagation={() => updateSubtitleSettings('font', 'default')}
                  >System</button>
                  <button
                    class="settings-btn bold-btn"
                    class:active={subtitleSettings.bold}
                    title="Bold"
                    on:click|stopPropagation={() => updateSubtitleSettings('bold', !subtitleSettings.bold)}
                  >B</button>
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => {
                  resetSubtitleSetting('font');
                  resetSubtitleSetting('bold');
                }}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label>Size</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('fontSize', Math.max(12, subtitleSettings.fontSize - 2))}>-</button>
                  <span class="settings-value">{subtitleSettings.fontSize}px</span>
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('fontSize', Math.min(96, subtitleSettings.fontSize + 2))}>+</button>
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => resetSubtitleSetting('fontSize')}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
            
            <div class="settings-group">
              <label>Color</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <input 
                    type="color" 
                    class="settings-color-input"
                    value={subtitleSettings.color} 
                    on:input={(e) => updateSubtitleSettings('color', e.target.value)}
                  />
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => resetSubtitleSetting('color')}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label>Outline</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('outlineSize', Math.max(0, subtitleSettings.outlineSize - 1))}>-</button>
                  <span class="settings-value">{subtitleSettings.outlineSize}px</span>
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('outlineSize', Math.min(8, subtitleSettings.outlineSize + 1))}>+</button>
                  {#if subtitleSettings.outlineSize > 0}
                    <input
                      type="color"
                      class="settings-color-input"
                      value={subtitleSettings.outlineColor}
                      on:input={(e) => updateSubtitleSettings('outlineColor', e.target.value)}
                    />
                  {/if}
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => {
                  resetSubtitleSetting('outlineSize');
                  resetSubtitleSetting('outlineColor');
                }}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label>Background</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('backgroundOpacity', Math.max(0, parseFloat((subtitleSettings.backgroundOpacity - 0.1).toFixed(1))))}>-</button>
                  <span class="settings-value">{Math.round(subtitleSettings.backgroundOpacity * 100)}%</span>
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('backgroundOpacity', Math.min(1, parseFloat((subtitleSettings.backgroundOpacity + 0.1).toFixed(1))))}>+</button>
                  {#if subtitleSettings.backgroundOpacity > 0}
                    <input
                      type="color"
                      class="settings-color-input"
                      value={subtitleSettings.backgroundColor}
                      on:input={(e) => updateSubtitleSettings('backgroundColor', e.target.value)}
                    />
                  {/if}
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => {
                  resetSubtitleSetting('backgroundOpacity');
                  resetSubtitleSetting('backgroundColor');
                }}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label>Offset</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button class="settings-btn wide-btn" on:click|stopPropagation={() => updateSubtitleOffset(-0.1)}>
                    <i class="ri-subtract-line"></i> Audio First
                  </button>
                  <span class="settings-value" style="min-width: 50px;">
                    {Math.abs(subtitleOffset).toFixed(1)}s
                  </span>
                  <button class="settings-btn wide-btn" on:click|stopPropagation={() => updateSubtitleOffset(0.1)}>
                    Sub First <i class="ri-add-line"></i>
                  </button>
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => resetSubtitleOffset()}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label>Position</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('windowMargin', Math.max(0, subtitleSettings.windowMargin - 10))}>↓</button>
                  <span class="settings-value">{subtitleSettings.windowMargin}px</span>
                  <button class="settings-btn" on:click|stopPropagation={() => updateSubtitleSettings('windowMargin', Math.min(200, subtitleSettings.windowMargin + 10))}>↑</button>
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => resetSubtitleSetting('windowMargin')}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
 
            <div class="settings-group">
              <label title="Apply these styles even to subtitles with their own styling (ASS)">Override styled subs</label>
              <div class="settings-controls-wrapper">
                <div class="settings-controls">
                  <button
                    class="settings-btn toggle-btn"
                    class:active={subtitleSettings.overrideAssStyles}
                    on:click|stopPropagation={() => updateSubtitleSettings('overrideAssStyles', !subtitleSettings.overrideAssStyles)}
                  >
                    <i class={subtitleSettings.overrideAssStyles ? "ri-checkbox-circle-fill" : "ri-checkbox-blank-circle-line"}></i>
                  </button>
                </div>
                <button class="settings-reset-btn" title="Reset" on:click|stopPropagation={() => resetSubtitleSetting('overrideAssStyles')}>
                  <i class="ri-refresh-line"></i>
                </button>
              </div>
            </div>
          </div>
        {/if}
      </div>
 
      {#if !isMobile && !isAndroid}
        {#if pipMode}
          <button
            on:click={togglePipAlwaysOnTop}
            class="control-btn pip-pin-btn"
            class:active={pipAlwaysOnTop}
            title={pipAlwaysOnTop ? "Unpin from top (T)" : "Pin on top (T)"}
          >
            <i class={pipAlwaysOnTop ? "ri-pushpin-fill" : "ri-pushpin-line"}></i>
          </button>
        {/if}
 
        <button
          on:click={togglePip}
          class="pip-toggle-btn control-btn"
          class:active={pipMode}
          title={pipMode ? "Exit mini player (P)" : "Mini player (P)"}
        >
          <i class={pipMode ? "ri-picture-in-picture-exit-line" : "ri-picture-in-picture-line"}></i>
        </button>
 
        <button on:click={toggleFullscreen} class="fullscreen-btn control-btn" aria-label={fullscreen ? "Exit fullscreen" : "Fullscreen"}>
          <i class={fullscreen ? "ri-fullscreen-exit-line" : "ri-fullscreen-line"}
          ></i>
        </button>
      {/if}
    </div>
  </div>
 
  <!-- Episodes Panel -->
  {#if showEpisodesPanel && metadata && metadata.seasons}
    {@const panelSeasons = metadata.seasons.filter(s => s.season_number > 0)}
    {@const panelEpisodes = episodesData[episodesPanelSeason]
      ? listedEpisodes(episodesPanelSeason, episodesData[episodesPanelSeason].episodes, episodeGroups)
      : null}
    <!-- svelte-ignore a11y-click-events-have-key-events -->
    <!-- svelte-ignore a11y-no-static-element-interactions -->
    <div class="episodes-island-backdrop" transition:fade={{ duration: 300 }} on:click={() => showEpisodesPanel = false}></div>
    <!-- svelte-ignore a11y-click-events-have-key-events -->
    <!-- svelte-ignore a11y-no-static-element-interactions -->
    <div class="episodes-island" role="dialog" aria-label="Episodes" on:click|stopPropagation out:fade={{ duration: 300 }}>
      <div class="episodes-panel-header">
        <span class="episodes-panel-title">{metadata.name || metadata.title}</span>
        <button class="episodes-panel-close" on:click={() => showEpisodesPanel = false} title="Close" aria-label="Close episodes">
          <i class="ri-close-line"></i>
        </button>
      </div>
 
      <!-- Season tabs -->
      {#if panelSeasons.length > 1}
        <div class="episodes-season-tabs" role="tablist">
          {#each panelSeasons as season}
            <button
              class="episodes-season-tab"
              class:active={episodesPanelSeason === season.season_number}
              role="tab"
              aria-selected={episodesPanelSeason === season.season_number}
              on:click={() => loadSeasonEpisodes(season.season_number)}
            >Season {season.season_number}</button>
          {/each}
        </div>
      {/if}
 
      <!-- Episode grid -->
      <div class="episodes-list-scroll">
        {#if loadingEpisodesPanel}
          <div class="episodes-grid-cards" aria-hidden="true">
            {#each Array(6) as _}
              <div class="episodes-card skeleton">
                <div class="episodes-panel-still"></div>
                <span class="episodes-skeleton-line"></span>
              </div>
            {/each}
          </div>
        {:else if panelEpisodes}
          <div class="episodes-grid-cards">
            {#each panelEpisodes as ep (ep.episode_number)}
              {@const epKey = `${mediaId}-${mediaType}-S${episodesPanelSeason}-E${ep.episode_number}`}
              {@const epProgress = $watchProgressStore[epKey]}
              {@const epPct = epProgress?.duration ? (epProgress.currentTimestamp / epProgress.duration) * 100 : 0}
              {@const isCurrent = isPlayingEpisode(episodesPanelSeason, ep.episode_number, episodeGroups)}
              {@const isWatched = !isCurrent && (epProgress?.watched || epPct > 85)}
              {@const isUnaired = !!ep.air_date && new Date(ep.air_date) > new Date()}
              {@const minutesLeft = epProgress?.duration ? Math.max(1, Math.round((epProgress.duration - epProgress.currentTimestamp) / 60)) : 0}
              {@const epTitle = episodeTitle(episodesPanelSeason, ep, episodeGroups)}
              <button
                class="episodes-card"
                class:current={isCurrent}
                class:watched={isWatched}
                disabled={isUnaired}
                title={epTitle}
                aria-current={isCurrent ? "true" : undefined}
                use:scrollToCurrent={isCurrent}
                on:click={() => { if (isCurrent) showEpisodesPanel = false; else playEpisodeFromPanel(episodesPanelSeason, ep.episode_number); }}
              >
                <div class="episodes-panel-still">
                  {#if ep.still_path}
                    <img src={getImageUrl(ep.still_path, 'w300')} alt="" loading="lazy" />
                  {:else}
                    <div class="episodes-panel-still-placeholder"><i class="ri-film-line"></i></div>
                  {/if}
                  <span class="episodes-card-num">{episodeLabel(episodesPanelSeason, ep.episode_number, episodeGroups)}</span>
                  {#if isCurrent}
                    <div class="episodes-panel-now-playing"><i class="ri-play-fill"></i></div>
                  {:else if isWatched}
                    <div class="episodes-panel-watched"><i class="ri-check-line"></i></div>
                  {/if}
                  {#if isCurrent || (!isWatched && epPct > 0)}
                    <div class="episodes-panel-progress-bar"><div style="width:{isCurrent && duration > 0 ? (currentTime / duration) * 100 : epPct}%"></div></div>
                  {/if}
                </div>
                <span class="episodes-panel-name">{epTitle}</span>
                <span class="episodes-panel-meta">
                  {#if isCurrent}
                    <span class="episodes-panel-status">Now playing</span>
                  {:else if isUnaired}
                    Airs {formatAirDate(ep.air_date)}
                  {:else if !isWatched && epPct > 0}
                    <span class="episodes-panel-status">{minutesLeft}m left</span>
                  {:else if ep.runtime}
                    {ep.runtime}m
                  {/if}
                </span>
              </button>
            {/each}
          </div>
        {:else}
          <div class="episodes-panel-empty">
            <span>Couldn't load this season.</span>
            <button class="episodes-panel-retry" on:click={() => loadSeasonEpisodes(episodesPanelSeason)}>Try again</button>
          </div>
        {/if}
      </div>
    </div>
  {/if}
 
  <!-- External Player Overlay -->
  {#if playingInExternal}    <div class="external-player-overlay">
      <div class="external-player-content">
        <i class="ri-external-link-line external-icon"></i>
        <h2>Playing in External Player</h2>
        <p>Video is being played in your external media player</p>
        <div class="external-actions">
          <button class="btn-standard" on:click={restoreInternalPlayer}>
            <i class="ri-play-circle-line"></i> Restore Integrated Player
          </button>
          <button class="btn-standard" on:click={goToNextEpisodeMenu} disabled={!seasonNum || !episodeNum}>
            <i class="ri-skip-forward-line"></i> Next Episode
          </button>
        </div>
      </div>
    </div>
  {/if}
</div>
 
<!-- styles moved to src/styles/main.css -->
 
