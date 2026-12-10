import { writable, get } from 'svelte/store';
import { invoke } from '@tauri-apps/api/core';
import {
  searchMulti,
  getMovieDetails,
  getTVDetails,
  getSeasonDetails,
  getMovieExternalIds,
  getTVExternalIds,
} from './tmdb.js';

// Built-in TMDB catalog toggle (controlled by the preinstalled "tmdb" catalog extension)
export const tmdbEnabledStore = writable(true);
// Home rows provided by enabled custom catalog extensions
export const catalogHomeRowsStore = writable([]);
// Monotonic version bumped whenever catalog extensions or TMDB toggle change
export const catalogVersionStore = writable(0);

let initialized = false;
let initPromise = null;

export function isTmdbEnabled() {
  return get(tmdbEnabledStore);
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

export async function getMediaDetails(media) {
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
        return {
          ...media,
          ...extDetails,
          id: media.id ?? extDetails.id,
          media_type: mediaType,
          catalog_id: media.catalog_id,
          catalog_item_id: itemId,
        };
      }
    } catch (err) {
      console.warn(`catalog ${media.catalog_id} get_details failed:`, err);
    }

    // If the catalog extension didn't implement get_details, enrich via TMDB
    // when a real tmdb_id is present and TMDB is enabled.
    if (media.tmdb_id && isTmdbEnabled()) {
      const tmdbDetails =
        mediaType === 'movie'
          ? await getMovieDetails(media.tmdb_id)
          : await getTVDetails(media.tmdb_id);
      return {
        ...media,
        ...tmdbDetails,
        id: media.id,
        tmdb_id: media.tmdb_id,
        catalog_id: media.catalog_id,
        catalog_item_id: itemId,
      };
    }

    return synthesizeDetailsFromItem(media);
  }

  if (!isTmdbEnabled()) {
    return synthesizeDetailsFromItem(media);
  }

  return mediaType === 'movie'
    ? await getMovieDetails(media.id)
    : await getTVDetails(media.id);
}

export async function getMediaSeasonDetails(media, seasonNumber) {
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

    if (media.tmdb_id && isTmdbEnabled()) {
      return await getSeasonDetails(media.tmdb_id, seasonNumber);
    }
    return { season_number: Number(seasonNumber), episodes: [] };
  }

  if (!isTmdbEnabled()) {
    return { season_number: Number(seasonNumber), episodes: [] };
  }

  return await getSeasonDetails(media.id, seasonNumber);
}

export async function getMediaExternalIds(media) {
  const inlineImdb = media?.imdb_id || media?.external_ids?.imdb_id || null;
  if (inlineImdb) {
    return { ...(media?.external_ids || {}), imdb_id: inlineImdb };
  }

  if (!isTmdbEnabled()) return {};

  const tmdbId = isCustomCatalogItem(media) ? media.tmdb_id : media?.id;
  if (!tmdbId) return {};

  const mediaType = media?.media_type === 'tv' ? 'tv' : 'movie';
  return mediaType === 'tv'
    ? await getTVExternalIds(tmdbId)
    : await getMovieExternalIds(tmdbId);
}
