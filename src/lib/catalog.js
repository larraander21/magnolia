import { writable, get } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import {
  searchMulti,
  searchMovies,
  searchTV,
  findByExternalId,
  getMovieDetails,
  getTVDetails,
  getSeasonDetails,
  getMovieExternalIds,
  getTVExternalIds,
} from './tmdb.js';

const SYNTHETIC_ID_MIN = 0x80000000;

// Built-in TMDB catalog toggle (controlled by the preinstalled "tmdb" catalog extension)
export const tmdbEnabledStore = writable(true);
// Home rows provided by enabled custom catalog extensions
export const catalogHomeRowsStore = writable([]);
// Monotonic version bumped whenever catalog extensions or TMDB toggle change
export const catalogVersionStore = writable(0);

let initialized = false;
let initPromise = null;
let initialLoadDone = false;

const resolvedIdsCache = new Map();

export function isTmdbEnabled() {
  return get(tmdbEnabledStore);
}

export function isSyntheticId(id) {
  return Number(id) >= SYNTHETIC_ID_MIN;
}

function isValidTmdbResponse(data) {
  return Boolean(data && data.success !== false && (data.id || data.title || data.name));
}

function normalizeTitle(s) {
  return String(s || '')
    .toLowerCase()
    .replace(/[^\p{L}\p{N}]+/gu, ' ')
    .replace(/\s+/g, ' ')
    .trim();
}

function extractYear(item) {
  const raw = item?.release_date || item?.first_air_date || item?.year;
  if (!raw) return null;
  const m = String(raw).match(/(\d{4})/);
  if (!m) return null;
  const y = Number(m[1]);
  return Number.isFinite(y) && y > 1800 ? y : null;
}

function mergeCatalogDetails(base, fetched, extra = {}) {
  const merged = { ...base, ...fetched, ...extra };
  const preserveIfEmpty = [
    'poster_path',
    'backdrop_path',
    'overview',
    'release_date',
    'first_air_date',
    'vote_average',
    'imdb_id',
    'tmdb_id',
  ];
  for (const key of preserveIfEmpty) {
    if ((merged[key] === undefined || merged[key] === null || merged[key] === '') && base?.[key]) {
      merged[key] = base[key];
    }
  }
  if (!merged.title && (fetched?.name || base?.title || base?.name)) {
    merged.title = fetched?.name || base?.title || base?.name;
  }
  if (!merged.name && (fetched?.title || base?.name || base?.title)) {
    merged.name = fetched?.title || base?.name || base?.title;
  }
  return merged;
}

export async function refreshCatalogState() {
  try {
    const exts = await invoke('list_extensions');
    const tmdbExt = exts.find((e) => e.id === 'tmdb');
    const tmdbOn = tmdbExt ? Boolean(tmdbExt.enabled) : true;
    tmdbEnabledStore.set(tmdbOn);

    const hasCustomCatalogs = exts.some(
      (e) => e.enabled && e.manifest?.type === 'catalog' && e.id !== 'tmdb',
    );
    if (hasCustomCatalogs) {
      const rows = await invoke('get_catalog_home_rows').catch((err) => {
        console.warn('get_catalog_home_rows failed:', err);
        return [];
      });
      catalogHomeRowsStore.set(Array.isArray(rows) ? rows : []);
    } else {
      catalogHomeRowsStore.set([]);
    }
  } catch (err) {
    console.warn('refreshCatalogState failed:', err);
  }
  initialLoadDone = true;
  catalogVersionStore.update((v) => v + 1);
}

export function initCatalogState() {
  if (!initialized && typeof window !== 'undefined') {
    initialized = true;
    window.addEventListener('extensionsChanged', () => {
      refreshCatalogState();
    });
  }
  if (!initPromise) {
    initPromise = refreshCatalogState().finally(() => {
      initPromise = null;
    });
  }
  return initPromise;
}

async function ensureCatalogReady() {
  if (initialLoadDone) return;
  await initCatalogState();
}

export async function fetchCatalogRowItems(extId, rowId, page = 1) {
  const response = await invoke('fetch_catalog_row', {
    extId,
    rowId,
    page,
  });
  return {
    results: response?.results || [],
    total_pages: response?.total_pages || 1,
  };
}

export async function searchCatalogs(query, page = 1) {
  await ensureCatalogReady();
  const tmdbOn = isTmdbEnabled();
  const tasks = [
    invoke('search_catalog_extensions', { query, page }).catch((err) => {
      console.warn('search_catalog_extensions failed:', err);
      return { results: [], total_pages: 1 };
    }),
  ];

  if (tmdbOn) {
    tasks.unshift(
      searchMulti(query, page).catch((err) => {
        console.warn('TMDB search failed:', err);
        return { results: [], total_pages: 1 };
      }),
    );
  }

  const responses = await Promise.all(tasks);
  let tmdbResults = [];
  let customResults = [];
  let totalPages = 1;

  if (tmdbOn) {
    const [tmdbResp, customResp] = responses;
    tmdbResults = (tmdbResp?.results || []).filter((item) => item.media_type !== 'person');
    customResults = customResp?.results || [];
    totalPages = Math.max(tmdbResp?.total_pages || 1, customResp?.total_pages || 1);
  } else {
    const [customResp] = responses;
    customResults = customResp?.results || [];
    totalPages = customResp?.total_pages || 1;
  }

  // Merge custom + TMDB results, deduplicating by (id, media_type) while preferring
  // custom catalog metadata when both refer to the same item.
  const seen = new Set();
  const merged = [];
  for (const item of [...customResults, ...tmdbResults]) {
    const key = `${item.id}-${item.media_type || 'movie'}`;
    if (seen.has(key)) continue;
    seen.add(key);
    merged.push(item);
  }

  return { results: merged, total_pages: totalPages };
}

function isCustomCatalogItem(media) {
  return Boolean(media?.catalog_id && media.catalog_id !== 'tmdb');
}

function synthesizeDetailsFromItem(media) {
  const mediaType = media?.media_type === 'tv' ? 'tv' : 'movie';
  return {
    ...media,
    media_type: mediaType,
    title: media?.title || media?.name || 'Unknown',
    name: media?.name || media?.title || 'Unknown',
    overview: media?.overview || '',
    genres: Array.isArray(media?.genres) ? media.genres : [],
    seasons: Array.isArray(media?.seasons) ? media.seasons : [],
  };
}

async function recoverCustomCatalogDetails(media) {
  const query = String(media?.title || media?.name || '').trim();
  if (!query) return null;

  const mediaType = media?.media_type === 'tv' ? 'tv' : 'movie';
  let resp = null;
  try {
    resp = await invoke('search_catalog_extensions', { query, page: 1 });
  } catch (err) {
    console.warn('recoverCustomCatalogDetails search failed:', err);
    return null;
  }

  const candidates = (resp?.results || []).filter(
    (r) => (r.media_type || 'movie') === mediaType,
  );
  if (candidates.length === 0) return null;

  const targetId = Number(media?.id);
  const targetNorm = normalizeTitle(query);
  const targetYear = extractYear(media);

  let match =
    candidates.find((r) => Number(r.id) === targetId) ||
    (!isSyntheticId(media?.id) &&
      candidates.find((r) => Number(r.tmdb_id) === targetId));

  if (!match && targetNorm) {
    const titleMatches = candidates.filter(
      (r) => normalizeTitle(r.title || r.name) === targetNorm,
    );
    if (titleMatches.length > 0) {
      match =
        (targetYear &&
          titleMatches.find((r) => {
            const y = extractYear(r);
            return y && Math.abs(y - targetYear) <= 1;
          })) ||
        titleMatches[0];
    }
  }

  if (!match || !match.catalog_id) return null;

  const itemId = String(match.catalog_item_id ?? match.id);
  let extDetails = null;
  try {
    extDetails = await invoke('get_catalog_details', {
      extId: match.catalog_id,
      itemId,
      mediaType,
    });
  } catch (err) {
    console.warn(`recoverCustomCatalogDetails get_details (${match.catalog_id}) failed:`, err);
  }

  return mergeCatalogDetails(media, extDetails || match, {
    id: media.id ?? (extDetails || match).id,
    media_type: mediaType,
    catalog_id: match.catalog_id,
    catalog_item_id: itemId,
  });
}

export async function getMediaDetails(media) {
  if (!media) return null;
  await ensureCatalogReady();

  const mediaType = media?.media_type === 'tv' ? 'tv' : 'movie';

  if (isCustomCatalogItem(media)) {
    const itemId = String(media.catalog_item_id ?? media.id);
    try {
      const extDetails = await invoke('get_catalog_details', {
        extId: media.catalog_id,
        itemId,
        mediaType,
      });
      if (extDetails) {
        return mergeCatalogDetails(media, extDetails, {
          id: media.id ?? extDetails.id,
          media_type: mediaType,
          catalog_id: media.catalog_id,
          catalog_item_id: itemId,
        });
      }
    } catch (err) {
      console.warn(`catalog ${media.catalog_id} get_details failed:`, err);
    }

    // If the catalog extension didn't implement get_details, enrich via TMDB
    // when a real tmdb_id is present and TMDB is enabled.
    if (media.tmdb_id && !isSyntheticId(media.tmdb_id) && isTmdbEnabled()) {
      try {
        const tmdbDetails =
          mediaType === 'movie'
            ? await getMovieDetails(media.tmdb_id)
            : await getTVDetails(media.tmdb_id);
        if (isValidTmdbResponse(tmdbDetails)) {
          return mergeCatalogDetails(media, tmdbDetails, {
            id: media.id,
            tmdb_id: media.tmdb_id,
            catalog_id: media.catalog_id,
            catalog_item_id: itemId,
          });
        }
      } catch (err) {
        console.warn('TMDB enrichment failed:', err);
      }
    }

    return synthesizeDetailsFromItem(media);
  }

  if (isSyntheticId(media.id) || !isTmdbEnabled()) {
    const recovered = await recoverCustomCatalogDetails(media);
    return recovered || synthesizeDetailsFromItem(media);
  }

  try {
    const tmdbDetails =
      mediaType === 'movie'
        ? await getMovieDetails(media.id)
        : await getTVDetails(media.id);
    if (isValidTmdbResponse(tmdbDetails)) {
      return tmdbDetails;
    }
  } catch (err) {
    console.warn('TMDB getMediaDetails failed:', err);
  }

  const recovered = await recoverCustomCatalogDetails(media);
  return recovered || synthesizeDetailsFromItem(media);
}

export async function getMediaSeasonDetails(media, seasonNumber) {
  if (!media) return { season_number: Number(seasonNumber), episodes: [] };
  await ensureCatalogReady();

  if (isCustomCatalogItem(media)) {
    const itemId = String(media.catalog_item_id ?? media.id);
    try {
      const extSeason = await invoke('get_catalog_season', {
        extId: media.catalog_id,
        itemId,
        season: Number(seasonNumber),
      });
      if (extSeason) return extSeason;
    } catch (err) {
      console.warn(`catalog ${media.catalog_id} get_season failed:`, err);
    }

    if (media.tmdb_id && !isSyntheticId(media.tmdb_id) && isTmdbEnabled()) {
      try {
        const res = await getSeasonDetails(media.tmdb_id, seasonNumber);
        if (res && res.success !== false && Array.isArray(res.episodes)) {
          return res;
        }
      } catch (err) {
        console.warn('TMDB season fallback failed:', err);
      }
    }
    return { season_number: Number(seasonNumber), episodes: [] };
  }

  if (isSyntheticId(media.id) || !isTmdbEnabled()) {
    return { season_number: Number(seasonNumber), episodes: [] };
  }

  try {
    const res = await getSeasonDetails(media.id, seasonNumber);
    if (res && res.success !== false && Array.isArray(res.episodes)) {
      return res;
    }
  } catch (err) {
    console.warn('TMDB getSeasonDetails failed:', err);
  }
  return { season_number: Number(seasonNumber), episodes: [] };
}

function extractInlineImdbId(media) {
  const direct = media?.imdb_id || media?.external_ids?.imdb_id;
  if (typeof direct === 'string' && /^tt\d{4,}$/i.test(direct.trim())) {
    return direct.trim().toLowerCase();
  }
  const rawId = media?.catalog_item_id;
  if (typeof rawId === 'string') {
    const candidate = rawId.split(':')[0].trim();
    if (/^tt\d{4,}$/i.test(candidate)) {
      return candidate.toLowerCase();
    }
  }
  return null;
}

function extractInlineTmdbId(media) {
  const fromField = Number(media?.tmdb_id);
  if (Number.isInteger(fromField) && fromField > 0 && !isSyntheticId(fromField)) {
    return fromField;
  }
  if (!isCustomCatalogItem(media)) {
    const fromId = Number(media?.id);
    if (Number.isInteger(fromId) && fromId > 0 && !isSyntheticId(fromId)) {
      return fromId;
    }
  }
  return null;
}

/**
 * Always resolves real external IDs (`{ tmdbId: string, imdbId: string|null }`)
 * for subtitle & tracker extensions even when the TMDB catalog is disabled or the
 * item uses a synthetic custom catalog ID.
 */
export async function resolveMediaIds(media) {
  if (!media) return { tmdbId: '', imdbId: null };

  const mediaType = media?.media_type === 'tv' ? 'tv' : 'movie';
  const cacheKey = `${mediaType}:${media?.catalog_id || 'tmdb'}:${media?.catalog_item_id || media?.id || ''}`;
  if (resolvedIdsCache.has(cacheKey)) {
    return resolvedIdsCache.get(cacheKey);
  }

  let imdbId = extractInlineImdbId(media);
  let tmdbId = extractInlineTmdbId(media);

  // 3. If custom catalog item is missing an ID, inspect full catalog details once
  if (isCustomCatalogItem(media) && (!imdbId || !tmdbId)) {
    const itemId = String(media.catalog_item_id ?? media.id);
    try {
      const extDetails = await invoke('get_catalog_details', {
        extId: media.catalog_id,
        itemId,
        mediaType,
      });
      if (extDetails) {
        if (!imdbId) imdbId = extractInlineImdbId(extDetails);
        if (!tmdbId) {
          const detTmdb = Number(extDetails.tmdb_id);
          if (Number.isInteger(detTmdb) && detTmdb > 0 && !isSyntheticId(detTmdb)) {
            tmdbId = detTmdb;
          }
        }
      }
    } catch (err) {
      console.warn(`resolveMediaIds get_catalog_details failed:`, err);
    }
  }

  // 4. Lookup TMDB ID via IMDb ID if we only have IMDb
  if (imdbId && !tmdbId) {
    try {
      const found = await findByExternalId(imdbId, 'imdb_id');
      const primary = mediaType === 'tv' ? found?.tv_results : found?.movie_results;
      const fallback = mediaType === 'tv' ? found?.movie_results : found?.tv_results;
      const hit = (primary && primary[0]) || (fallback && fallback[0]);
      if (hit?.id && !isSyntheticId(hit.id)) {
        tmdbId = Number(hit.id);
      }
    } catch (err) {
      console.warn(`findByExternalId(${imdbId}) failed:`, err);
    }
  }

  // 5. Lookup IMDb ID via TMDB ID if we only have TMDB
  if (tmdbId && !imdbId) {
    try {
      const ids =
        mediaType === 'tv'
          ? await getTVExternalIds(tmdbId)
          : await getMovieExternalIds(tmdbId);
      if (ids?.imdb_id && /^tt\d{4,}$/i.test(ids.imdb_id.trim())) {
        imdbId = ids.imdb_id.trim().toLowerCase();
      }
    } catch (err) {
      console.warn(`getExternalIds(${tmdbId}) failed:`, err);
    }
  }

  // 6. Fallback: search TMDB by clean title + year if neither ID is known
  if (!tmdbId && !imdbId) {
    const cleanTitle = String(media?.title || media?.name || '')
      .replace(/\s*-\s*S\d+E\d+$/i, '')
      .trim();
    if (cleanTitle.length >= 1) {
      try {
        const searchResp =
          mediaType === 'tv'
            ? await searchTV(cleanTitle, 1)
            : await searchMovies(cleanTitle, 1);
        const candidates = searchResp?.results || [];
        const normTarget = normalizeTitle(cleanTitle);
        const targetYear = extractYear(media);

        let match = null;
        if (normTarget) {
          const exact = candidates.filter(
            (c) => normalizeTitle(c.title || c.name) === normTarget,
          );
          if (exact.length > 0) {
            match =
              (targetYear &&
                exact.find((c) => {
                  const y = extractYear(c);
                  return y && Math.abs(y - targetYear) <= 1;
                })) ||
              exact[0];
          } else {
            const fuzzy = candidates.find((c) => {
              const normC = normalizeTitle(c.title || c.name);
              const titleClose =
                normC &&
                (normC.startsWith(normTarget) || normTarget.startsWith(normC));
              if (!titleClose) return false;
              if (!targetYear) return true;
              const y = extractYear(c);
              return y && Math.abs(y - targetYear) <= 1;
            });
            if (fuzzy) match = fuzzy;
          }
        }

        if (match?.id && !isSyntheticId(match.id)) {
          tmdbId = Number(match.id);
          try {
            const ids =
              mediaType === 'tv'
                ? await getTVExternalIds(tmdbId)
                : await getMovieExternalIds(tmdbId);
            if (ids?.imdb_id && /^tt\d{4,}$/i.test(ids.imdb_id.trim())) {
              imdbId = ids.imdb_id.trim().toLowerCase();
            }
          } catch (err) {
            console.warn(`getExternalIds after title search (${tmdbId}) failed:`, err);
          }
        }
      } catch (err) {
        console.warn(`TMDB title lookup (${cleanTitle}) failed:`, err);
      }
    }
  }

  const resolved = {
    tmdbId: tmdbId ? String(tmdbId) : '',
    imdbId: imdbId || null,
  };
  if (resolved.tmdbId || resolved.imdbId) {
    resolvedIdsCache.set(cacheKey, resolved);
  }
  return resolved;
}

export async function getMediaExternalIds(media) {
  const resolved = await resolveMediaIds(media);
  return {
    ...(media?.external_ids || {}),
    imdb_id: resolved.imdbId,
    tmdb_id: resolved.tmdbId ? Number(resolved.tmdbId) : undefined,
  };
}
