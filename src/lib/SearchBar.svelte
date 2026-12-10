<script>
  import { getImageUrl } from './tmdb.js';
  import { searchCatalogs } from './catalog.js';
  import { onMount } from 'svelte';
  import { getRatingColor } from './utils/colorUtils.js';
  import { isMacOS as isMac, isMobile, isAndroidTV } from './utils/platform.js';

  export let searchActive = false;
  let searchQuery = '';
  let searchResults = [];
  let searching = false;
  let searchTimeout;
  let searchWrapper;
  let searchInput;
  let selectedIndex = -1;
  let recentSearches = [];
  let showRecent = false;
  let searchResultsContainer;
  let searchPage = 1;
  let searchTotalPages = 1;
  let loadingMore = false;
  
  // On Fire TV / Android TV the dropdown is opened explicitly (native text prompt submit)
  // and closed explicitly (Back, opening a result), never derived from leftover query text,
  // so a past search can't keep `.search-wrapper.expanded` alive as a focus trap.
  $: if (!isAndroidTV) searchActive = searchQuery.length > 0 || showRecent;
  
  $: if (selectedIndex >= 0 && searchResultsContainer) {
    scrollToSelected();
  }
  
  function scrollToSelected() {
    const items = searchResultsContainer?.querySelectorAll('.search-result-item');
    if (items && items[selectedIndex]) {
      const item = items[selectedIndex];
      const container = searchResultsContainer;
      const itemTop = item.offsetTop;
      const itemBottom = itemTop + item.offsetHeight;
      const containerTop = container.scrollTop;
      const containerBottom = containerTop + container.clientHeight;
      
      if (itemTop < containerTop) {
        container.scrollTop = itemTop;
      } else if (itemBottom > containerBottom) {
        container.scrollTop = itemBottom - container.clientHeight;
      }
    }
  }
  
  onMount(() => {
    const saved = localStorage.getItem('recentSearches');
    if (saved) {
      recentSearches = JSON.parse(saved);
    }

    const handleKeyDown = (e) => {
      if ((e.ctrlKey || e.metaKey) && (e.key === 'k' || e.key === 'K')) {
        e.preventDefault();
        try { searchInput?.focus({ preventScroll: true }); }
        catch (err) { searchInput?.focus(); }
      }
    };
    window.addEventListener('keydown', handleKeyDown);
    return () => window.removeEventListener('keydown', handleKeyDown);
  });
  
  async function performSearch() {
    if (searchQuery.length < 2) {
      searchResults = [];
      selectedIndex = -1;
      searchPage = 1;
      searchTotalPages = 1;
      return;
    }
    
    searching = true;
    try {
      const response = await searchCatalogs(searchQuery, 1);
      searchResults = (response.results || [])
        .filter(item => item.media_type !== 'person')
        .sort((a, b) => (b.popularity || 0) - (a.popularity || 0));
      searchPage = 1;
      searchTotalPages = response.total_pages || 1;
      selectedIndex = -1;
      if (isAndroidTV && searchActive && searchResults.length > 0) {
        requestAnimationFrame(() => {
          const first = searchResultsContainer?.querySelector('.search-result-item');
          try {
            first?.focus({ preventScroll: true });
          } catch {
            first?.focus?.();
          }
        });
      }
    } catch (err) {
      console.error('Search error:', err);
      searchResults = [];
    }
    searching = false;
  }

  async function loadMoreSearchResults() {
    if (loadingMore || searchPage >= searchTotalPages || searchQuery.length < 2) return;
    loadingMore = true;
    try {
      const nextPage = searchPage + 1;
      const response = await searchCatalogs(searchQuery, nextPage);
      const newResults = (response.results || [])
        .filter(item => item.media_type !== 'person');
      const seen = new Set(searchResults.map(r => `${r.id}-${r.media_type}`));
      searchResults = [...searchResults, ...newResults.filter(r => !seen.has(`${r.id}-${r.media_type}`))];
      searchPage = nextPage;
    } catch (err) {
      console.error('Load more search error:', err);
    }
    loadingMore = false;
  }

  function handleSearchScroll(e) {
    const el = e.currentTarget;
    if (el.scrollHeight - el.scrollTop - el.clientHeight < 150) {
      loadMoreSearchResults();
    }
  }
  
  function handleInput() {
    showRecent = false;
    if (isAndroidTV) {
      searchActive = (searchInput?.value ?? searchQuery).trim().length > 0;
    }
    clearTimeout(searchTimeout);
    searchTimeout = setTimeout(performSearch, 150);
  }

  function handleMouseDown(e) {
    // On mobile/iOS, calling preventDefault() on mousedown blocks the soft keyboard.
    if (isMobile) return;
    // Prevent the browser from scrolling the page to the input when clicked
    // (especially important for sticky/floating header layouts)
    e.preventDefault();
    // Use preventScroll when available to avoid scrolling the page
    try {
      searchInput?.focus({ preventScroll: true });
    } catch (err) {
      // Older browsers may not support preventScroll - fallback to normal focus
      searchInput?.focus();
    }
  }

  function handleFocus() {
    // On Fire TV / Android TV, passing D-Pad focus across the search bar must NOT
    // pop open the search overlay and trap navigation. Only open when the user
    // explicitly presses Select / submits text.
    if (isAndroidTV) return;
    if (searchQuery.length === 0 && recentSearches.length > 0) {
      showRecent = true;
    } else if (searchQuery.length > 0) {
      searchActive = true;
      if (searchQuery.length >= 2) {
        performSearch();
      }
    }
  }

  function handleKeyDown(e) {
    if (isAndroidTV) {
      if (e.key === 'Escape') {
        clearSearch();
      }
      return;
    }
    const itemCount = searchResults.length || recentSearches.length;
    
    if (e.key === 'ArrowDown') {
      e.preventDefault();
      selectedIndex = Math.min(selectedIndex + 1, itemCount - 1);
    } else if (e.key === 'ArrowUp') {
      e.preventDefault();
      selectedIndex = Math.max(selectedIndex - 1, -1);
    } else if (e.key === 'Enter' && selectedIndex >= 0) {
      e.preventDefault();
      const item = showRecent ? recentSearches[selectedIndex] : searchResults[selectedIndex];
      // Blur the input so it's deselected when opening via keyboard
      try { searchInput?.blur(); } catch (err) { /* ignore */ }
      openDetail(item);
    } else if (e.key === 'Escape') {
      searchActive = false;
      showRecent = false;
      searchInput?.blur();
    }
  }
  
  function handleClickOutside(event) {
    if (searchWrapper && !searchWrapper.contains(event.target)) {
      searchActive = false;
      showRecent = false;
    }
  }
  
  function getMediaType(item) {
    if (item.media_type === 'movie') return 'Movie';
    if (item.media_type === 'tv') return 'TV Show';
    return 'Unknown';
  }
  
  function formatRating(rating) {
    return rating ? rating.toFixed(1) : 'N/A';
  }
  

  function openDetail(item) {
    const exists = recentSearches.findIndex(s => s.id === item.id && s.media_type === item.media_type);
    if (exists >= 0) {
      recentSearches.splice(exists, 1);
    }
    recentSearches.unshift(item);
    recentSearches = recentSearches.slice(0, 5);
    localStorage.setItem('recentSearches', JSON.stringify(recentSearches));

    try { searchInput?.blur(); } catch (err) { /* ignore */ }

    // window opens detail; to avoid layout shift when selecting via keyboard
    // delay hiding the results until navigation works in the parent. This avoids
    // the 'floating' results bar and content jump when openMediaDetail triggers.
    window.dispatchEvent(new CustomEvent('openMediaDetail', { detail: item }));
    if (isAndroidTV) {
      // the D-Pad focus engine treats `.search-wrapper.expanded` as a modal scope; clear
      // immediately so focus lands in MediaDetail and no clear-button tab stop lingers
      clearTimeout(searchTimeout);
      searchQuery = '';
      searchResults = [];
      searchActive = false;
      showRecent = false;
      selectedIndex = -1;
      return;
    }
    // Hide search after the event has been handled by listeners (most notably App.svelte)
    // We use requestAnimationFrame twice to allow DOM updates to flush and avoid a measured
    // reflow that could cause the search results to float.
    requestAnimationFrame(() => requestAnimationFrame(() => {
      searchActive = false;
      showRecent = false;
      selectedIndex = -1;
    }));
  }

  function clearSearch() {
    clearTimeout(searchTimeout);
    searchQuery = '';
    searchResults = [];
    selectedIndex = -1;
    showRecent = false;
    searchActive = false;
    try { searchInput?.blur(); } catch (err) { /* ignore */ }
  }

  function clearRecentSearches() {
    recentSearches = [];
    localStorage.removeItem('recentSearches');
    showRecent = false;
  }
</script>

<svelte:window
  on:click={handleClickOutside}
  on:magnolia-android-back={(e) => {
    if (searchActive && !e.defaultPrevented) {
      e.preventDefault();
      clearSearch();
    }
  }}
/>

<div class="search-wrapper" class:expanded={searchActive} bind:this={searchWrapper}>
  <div class="search-container">
    <input 
      type="text" 
      inputmode="search"
      enterkeyhint="search"
      autocomplete="off"
      autocorrect="off"
      placeholder="Search..." 
      readonly={isAndroidTV}
      bind:value={searchQuery}
      bind:this={searchInput}
      on:input={handleInput}
      on:focus={handleFocus}
      on:keydown={handleKeyDown}
      on:mousedown={handleMouseDown}
      class="search-input"
    />
    {#if (searchQuery.length > 0 && (!isAndroidTV || searchActive)) || (isMobile && searchActive)}
      <button
        type="button"
        class="search-clear-btn"
        tabindex={isAndroidTV ? -1 : undefined}
        on:click|stopPropagation={clearSearch}
        aria-label="Clear search"
      >
        <i class="ri-close-line"></i>
      </button>
    {:else if !isMobile && !isAndroidTV && !searchActive && searchQuery.length === 0}
      <div class="search-shortcut">
        {#if isMac}
          <kbd style="font-size-adjust: 0.8; " >⌘</kbd><kbd>K</kbd>
        {:else}
          <kbd>Ctrl</kbd>+<kbd>K</kbd>
        {/if}
      </div>
    {/if}
  </div>
  <div class="search-results" bind:this={searchResultsContainer} class:visible={searchActive} aria-hidden={!searchActive} on:scroll={handleSearchScroll}>
      {#if showRecent && recentSearches.length > 0}
        <div class="results-header">
          <span>Recent Searches</span>
          <button class="clear-recent-btn" on:click={clearRecentSearches} title="Clear recent searches">
            <i class="ri-close-line"></i>
            Clear
          </button>
        </div>
        {#each recentSearches as result, index}
          <!-- svelte-ignore a11y-click-events-have-key-events -->
          <!-- svelte-ignore a11y-no-static-element-interactions -->
          <div 
            class="search-result-item" 
            class:selected={selectedIndex === index}
            on:click={() => openDetail(result)}
          >
            {#if result.poster_path || result.profile_path}
              <img src={getImageUrl(result.poster_path || result.profile_path, 'w92')} alt={result.title || result.name} />
            {:else}
              <div class="no-image">?</div>
            {/if}
            <div class="result-info">
              <div class="result-title">{result.title || result.name}</div>
              <div class="result-meta">
                <span>{getMediaType(result)}</span>
                {#if result.release_date || result.first_air_date}
                  <span class="separator">•</span>
                  <span>{(result.release_date || result.first_air_date).split('-')[0]}</span>
                {/if}
                {#if result.vote_average}
                  <span class="rating-badge" style="background: {getRatingColor(result.vote_average)}">
                    {formatRating(result.vote_average)}
                  </span>
                {/if}
              </div>
            </div>
          </div>
        {/each}
      {:else if searching}
        <div class="results-placeholder">Searching...</div>
      {:else if searchResults.length > 0}
        {#each searchResults as result, index}
          <!-- svelte-ignore a11y-click-events-have-key-events -->
          <!-- svelte-ignore a11y-no-static-element-interactions -->
          <div 
            class="search-result-item" 
            class:selected={selectedIndex === index}
            on:click={() => openDetail(result)}
          >
            {#if result.poster_path || result.profile_path}
              <img src={getImageUrl(result.poster_path || result.profile_path, 'w92')} alt={result.title || result.name} />
            {:else}
              <div class="no-image">?</div>
            {/if}
            <div class="result-info">
              <div class="result-title">{result.title || result.name}</div>
              <div class="result-meta">
                <span>{getMediaType(result)}</span>
                {#if result.release_date || result.first_air_date}
                  <span class="separator">•</span>
                  <span>{(result.release_date || result.first_air_date).split('-')[0]}</span>
                {/if}
                {#if result.vote_average}
                  <span class="rating-badge" style="background: {getRatingColor(result.vote_average)}">
                    {formatRating(result.vote_average)}
                  </span>
                {/if}
              </div>
            </div>
          </div>
        {/each}
      {:else if searchQuery.length >= 2}
        <div class="results-placeholder">No results found</div>
      {/if}
      {#if loadingMore}
        <div class="results-placeholder">Loading...</div>
      {/if}
    </div>
</div>
