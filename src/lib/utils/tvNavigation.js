// Spatial D-Pad / remote-control navigation engine for Fire TV & Android TV (html.tv).
// Driven both by native Android MainActivity -> window.__magnoliaTvKey(key) AND
// standard DOM keydown events (for Bluetooth keyboards / BlueStacks / emulators).

const CLICKABLE_CARD_SELECTOR = [
  ".tile",
  ".search-result-item",
  ".section-header.clickable",
  ".episode-card",
  ".episode-item",
  ".torrent-header",
  ".rec-dot",
].join(",");

const FOCUSABLE_SELECTOR = [
  ".tile",
  ".search-result-item",
  ".section-header.clickable",
  "button:not([disabled]):not([tabindex='-1'])",
  "a[href]:not([tabindex='-1'])",
  "input:not([disabled]):not([type='hidden']):not([tabindex='-1'])",
  "select:not([disabled]):not([tabindex='-1'])",
  "textarea:not([disabled]):not([tabindex='-1'])",
  "[role='button']:not([aria-disabled='true']):not([tabindex='-1'])",
  "[tabindex]:not([tabindex='-1'])",
].join(",");

// Ordered from highest-priority topmost overlay down to normal page views.
const MODAL_SCOPE_SELECTORS = [
  ".alert-card",
  ".preview-modal",
  ".episode-modal",
  ".more-menu",
  ".sort-menu",
  ".settings-submenu",
  ".zoom-submenu",
  ".stats-submenu",
  ".submenu:not(.mobile-submenu-behind)",
  ".player-track-dropdown:not(.mobile-submenu-behind)",
  ".episodes-island",
  ".spm-modal",
  ".torrent-manager-modal",
  ".modal-content",
  ".settings-panel",
  ".video-player",
  ".search-wrapper.expanded",
  ".detail-overlay",
  ".view-all-overlay",
];

// Hover-only overlay buttons and decorative/window chrome that should NOT steal TV focus
// (pressing Select on a tile opens MediaDetail with big TV actions; Back returns Home on TV).
const TV_SKIP_SELECTOR =
  ".logo-btn, .search-clear-btn, .recommendations-indicators .indicator, .tile .tile-icon, .tile .tile-play, .carousel-arrow, .window-controls button";

function isElementVisible(el) {
  if (!el || !el.isConnected) return false;
  if (el.hasAttribute("disabled") || el.getAttribute("aria-hidden") === "true") {
    return false;
  }
  const hiddenAncestor = el.closest("[aria-hidden='true']");
  if (hiddenAncestor) return false;

  const style = window.getComputedStyle(el);
  if (
    style.display === "none" ||
    style.visibility === "hidden" ||
    style.pointerEvents === "none" ||
    parseFloat(style.opacity) === 0
  ) {
    return false;
  }
  const rect = el.getBoundingClientRect();
  return rect.width > 2 && rect.height > 2;
}

function getActiveScope() {
  for (const sel of MODAL_SCOPE_SELECTORS) {
    const matches = Array.from(document.querySelectorAll(sel));
    for (let i = matches.length - 1; i >= 0; i -= 1) {
      if (isElementVisible(matches[i])) {
        return matches[i];
      }
    }
  }
  return document.getElementById("app") || document.body;
}

function tagClickableCards(root = document) {
  if (!root || typeof root.querySelectorAll !== "function") return;
  if (root.matches && root.matches(CLICKABLE_CARD_SELECTOR)) {
    if (!root.hasAttribute("tabindex")) {
      root.setAttribute("tabindex", "0");
    }
  }
  const nodes = root.querySelectorAll(CLICKABLE_CARD_SELECTOR);
  for (const el of nodes) {
    if (!el.hasAttribute("tabindex")) {
      el.setAttribute("tabindex", "0");
    }
  }
}

function getFocusableCandidates(scope) {
  const seen = new Set();
  const result = [];
  const raw = scope.querySelectorAll(FOCUSABLE_SELECTOR);

  for (const el of raw) {
    if (seen.has(el)) continue;
    seen.add(el);
    if (el.matches(TV_SKIP_SELECTOR)) continue;
    if (!isElementVisible(el)) continue;

    // Skip hidden video controls when controls bar is faded out
    const controls = el.closest(".controls, .player-header");
    if (controls && !controls.classList.contains("visible")) {
      continue;
    }
    // Skip hidden sticky ViewAll header when it is not visible
    const sticky = el.closest(".view-all-sticky-header");
    if (sticky && !sticky.classList.contains("visible")) {
      continue;
    }
    result.push(el);
  }
  return result;
}

function pickPreferredInitialElement(scope, candidates) {
  if (!candidates.length) return null;

  if (scope?.matches?.(".search-wrapper.expanded")) {
    const firstResult = candidates.find((el) => el.matches(".search-result-item"));
    if (firstResult) return firstResult;
    const input = candidates.find((el) => el.matches(".search-input"));
    if (input) return input;
  }

  // Prefer non-titlebar content over the fixed top header bar. If the page has no
  // content yet (still loading), do NOT fall back to the titlebar: that parked focus
  // on Search/Settings and made the bar look "selected all the time". The titlebar is
  // only reachable on purpose (D-Pad Up from the first row), unless the scope itself
  // lives inside the titlebar (search dropdown / settings panel).
  const scopeInTitlebar = Boolean(scope?.closest?.(".titlebar"));
  const contentCandidates = candidates.filter((el) => !el.closest(".titlebar"));
  if (contentCandidates.length === 0 && !scopeInTitlebar) return null;
  const pool = contentCandidates.length > 0 ? contentCandidates : candidates;

  // Prefer primary CTA buttons or media tiles inside detail / modals / player / dashboard
  const preferredSelectors = [
    ".alert-primary",
    ".btn-standard.primary",
    ".play-btn",
    ".result",
    ".tile",
  ];
  for (const sel of preferredSelectors) {
    const match = pool.find((el) => el.matches(sel));
    if (match) return match;
  }
  return pool[0];
}

function focusElement(el, opts = {}) {
  if (!el || !el.isConnected) return;
  try {
    el.focus({ preventScroll: true });
  } catch {
    el.focus();
  }

  const isTile = el.classList.contains("tile");
  try {
    el.scrollIntoView({
      behavior: opts.instant ? "auto" : "smooth",
      block: isTile ? "center" : "nearest",
      inline: isTile ? "center" : "nearest",
    });
  } catch {
    try {
      el.scrollIntoView();
    } catch {
      // ignore
    }
  }
}

function tryCarouselSibling(current, dir) {
  if (dir !== "ArrowLeft" && dir !== "ArrowRight") return null;
  const tile = current.closest(".tile");
  if (!tile) return null;
  const track = tile.closest(".scroller-track");
  if (!track) return null;

  const tiles = Array.from(track.querySelectorAll(":scope > .tile")).filter(isElementVisible);
  const idx = tiles.indexOf(tile);
  if (idx === -1) return null;

  const nextIdx = dir === "ArrowRight" ? idx + 1 : idx - 1;
  if (nextIdx >= 0 && nextIdx < tiles.length) {
    return tiles[nextIdx];
  }
  return null;
}

function scoreCandidates(current, dir, pool, curRect, curCx, curCy, vw) {
  let best = null;
  let bestScore = Infinity;

  for (const cand of pool) {
    if (cand === current) continue;
    if (current.contains(cand) || cand.contains(current)) continue;

    const r = cand.getBoundingClientRect();
    const cx = r.left + r.width / 2;
    const cy = r.top + r.height / 2;
    const dx = cx - curCx;
    const dy = cy - curCy;

    let primary = 0;
    let secondary = 0;
    let overlapsPerp = false;

    if (dir === "ArrowRight") {
      if (dx <= 4) continue;
      primary = dx;
      secondary = Math.abs(dy);
      overlapsPerp = r.top < curRect.bottom && r.bottom > curRect.top;
    } else if (dir === "ArrowLeft") {
      if (dx >= -4) continue;
      primary = -dx;
      secondary = Math.abs(dy);
      overlapsPerp = r.top < curRect.bottom && r.bottom > curRect.top;
    } else if (dir === "ArrowDown") {
      if (dy <= 4) continue;
      primary = dy;
      secondary = Math.abs(dx);
      overlapsPerp = r.left < curRect.right && r.right > curRect.left;
    } else if (dir === "ArrowUp") {
      if (dy >= -4) continue;
      primary = -dy;
      secondary = Math.abs(dx);
      overlapsPerp = r.left < curRect.right && r.right > curRect.left;
    }

    // When moving vertically across rows, heavily penalize tiles scrolled horizontally off-screen
    // so Up/Down lands on a visible poster directly above/below instead of card #20 off to the right.
    let offscreenPenalty = 0;
    if (dir === "ArrowUp" || dir === "ArrowDown") {
      if (r.right < 0 || r.left > vw) {
        offscreenPenalty = 4000;
      }
    }

    const perpWeight = overlapsPerp ? 1.15 : 3.4;
    const score = primary + secondary * perpWeight + offscreenPenalty;
    if (score < bestScore) {
      bestScore = score;
      best = cand;
    }
  }

  return best;
}

// Settings is a plain vertical list (label left, control right, controls of different widths),
// so geometry-based scoring jumps between rows. Walk it in document order instead: Up/Down go
// to the previous/next control, Left/Right only move between controls on the same row.
function findNextInList(current, dir, candidates, curRect, curCx, curCy, vw) {
  const list = candidates.filter((el) => el === current || !el.contains(current));
  const idx = list.indexOf(current);
  if (idx === -1) return null;

  if (dir === "ArrowDown") return list[idx + 1] || null;
  if (dir === "ArrowUp") return list[idx - 1] || null;

  const sameRow = list.filter((el) => {
    if (el === current) return false;
    const r = el.getBoundingClientRect();
    return r.top < curRect.bottom && r.bottom > curRect.top;
  });
  if (sameRow.length === 0) return null;
  return scoreCandidates(current, dir, sameRow, curRect, curCx, curCy, vw);
}

function findNextFocusable(current, dir, candidates) {
  // 1. Inside a horizontal movie/show carousel, Left/Right always steps strictly along the row.
  const siblingTile = tryCarouselSibling(current, dir);
  if (siblingTile) return siblingTile;

  const curRect = current.getBoundingClientRect();
  const curCx = curRect.left + curRect.width / 2;
  const curCy = curRect.top + curRect.height / 2;
  const vw = window.innerWidth || 1280;
  const currentInTitlebar = Boolean(current.closest(".titlebar"));
  const inExpandedSearch = Boolean(current.closest(".search-wrapper.expanded"));

  // Inside expanded search dropdown, allow normal navigation across all candidates in scope.
  if (inExpandedSearch) {
    return scoreCandidates(current, dir, candidates, curRect, curCx, curCy, vw);
  }

  if (current.closest(".settings-panel")) {
    const settingsPool = candidates.filter((el) => Boolean(el.closest(".settings-panel")));
    return findNextInList(current, dir, settingsPool, curRect, curCx, curCy, vw);
  }

  const titlebarPool = candidates.filter((el) => Boolean(el.closest(".titlebar")));
  const contentPool = candidates.filter((el) => !el.closest(".titlebar"));

  if (currentInTitlebar) {
    if (dir === "ArrowLeft" || dir === "ArrowRight") {
      return scoreCandidates(current, dir, titlebarPool, curRect, curCx, curCy, vw);
    }
    if (dir === "ArrowDown") {
      return (
        scoreCandidates(current, dir, contentPool, curRect, curCx, curCy, vw) ||
        pickPreferredInitialElement(document.getElementById("app") || document.body, contentPool)
      );
    }
    return null;
  }

  // From page content: never let the fixed top .titlebar hijack Down, Left, or Right.
  if (dir === "ArrowDown" || dir === "ArrowLeft" || dir === "ArrowRight") {
    return scoreCandidates(current, dir, contentPool, curRect, curCx, curCy, vw);
  }

  // On ArrowUp from page content: always move to page content above first;
  // only jump up into the top .titlebar (Search / Settings) once scrolled to the very top.
  const aboveInContent = scoreCandidates(current, dir, contentPool, curRect, curCx, curCy, vw);
  if (aboveInContent) return aboveInContent;

  const mainContent = document.getElementById("main-content");
  if (mainContent && mainContent.scrollTop > 32) {
    mainContent.scrollTo({ top: 0, behavior: "smooth" });
    return null;
  }
  return scoreCandidates(current, dir, titlebarPool, curRect, curCx, curCy, vw);
}

let pendingTextInputEl = null;

function applyNativeTextSubmit(text) {
  const el = pendingTextInputEl;
  pendingTextInputEl = null;
  if (!el || !el.isConnected) return;

  const proto =
    el.tagName === "TEXTAREA"
      ? window.HTMLTextAreaElement?.prototype
      : window.HTMLInputElement?.prototype;
  const nativeSetter = proto
    ? Object.getOwnPropertyDescriptor(proto, "value")?.set
    : null;
  if (nativeSetter) {
    nativeSetter.call(el, text);
  } else {
    el.value = text;
  }

  el.dispatchEvent(new Event("input", { bubbles: true }));
  el.dispatchEvent(new Event("change", { bubbles: true }));

  if (el.matches?.(".search-input") && String(text || "").trim().length === 0) {
    try {
      el.blur();
    } catch {
      // ignore
    }
    focusFirstInActiveScope(true);
    return;
  }
  focusElement(el, { instant: true });
}

function activateElement(el) {
  if (!el || !el.isConnected) return;
  const tag = el.tagName;

  if (tag === "INPUT" || tag === "TEXTAREA") {
    const inputType = (el.getAttribute("type") || "text").toLowerCase();
    if (inputType === "checkbox" || inputType === "radio" || inputType === "button" || inputType === "submit") {
      el.click();
      return;
    }
    // On Fire TV / Android TV, WebView <input> often refuses to open the remote IME keyboard.
    // Use our native Android AlertDialog + EditText prompt which always opens the Fire TV
    // on-screen keyboard and Alexa voice dictation reliably.
    if (window.MagnoliaAndroid?.promptTextInput) {
      pendingTextInputEl = el;
      const label =
        el.getAttribute("aria-label") ||
        el.getAttribute("placeholder") ||
        "Enter text";
      try {
        window.MagnoliaAndroid.promptTextInput(label, el.value || "");
        return;
      } catch {
        pendingTextInputEl = null;
      }
    }
    el.focus();
    el.click();
    try {
      window.MagnoliaAndroid?.showKeyboard?.();
    } catch {
      // ignore
    }
    return;
  }

  if (tag === "SELECT") {
    el.focus();
    el.click();
    return;
  }

  // Trigger standard click (works on <button>, <a>, .tile, .search-result-item, etc.)
  el.click();
}

function isVideoPlayerIdleOverlay() {
  const videoPlayer = document.querySelector(".video-player");
  if (!videoPlayer || !isElementVisible(videoPlayer)) {
    return { inPlayer: false, controlsHidden: false };
  }
  const hasVisibleControls = Boolean(
    videoPlayer.querySelector(".controls.visible") ||
      videoPlayer.querySelector(
        ".player-track-dropdown:not(.mobile-submenu-behind), .submenu:not(.mobile-submenu-behind), .settings-submenu, .zoom-submenu, .stats-submenu, .episodes-island, .alert-card, .modal-content"
      )
  );
  return { inPlayer: true, controlsHidden: !hasVisibleControls };
}

function handleTvCommand(key, fromNative = false) {
  const isArrow =
    key === "ArrowUp" ||
    key === "ArrowDown" ||
    key === "ArrowLeft" ||
    key === "ArrowRight";

  const { inPlayer, controlsHidden } = isVideoPlayerIdleOverlay();

  // Keep player controls alive on any TV remote activity when visible
  if (inPlayer && !controlsHidden) {
    window.dispatchEvent(new CustomEvent("magnolia-tv-activity"));
  }

  // ContextMenu / Menu button on Fire TV remote inside VideoPlayer opens the settings menu
  if (key === "ContextMenu" && inPlayer) {
    window.dispatchEvent(
      new KeyboardEvent("keydown", { key: "ContextMenu", bubbles: true, cancelable: true })
    );
    return true;
  }

  // When VideoPlayer controls are hidden, let VideoPlayer handle direct remote shortcuts
  if (inPlayer && controlsHidden) {
    if (fromNative) {
      window.dispatchEvent(
        new KeyboardEvent("keydown", { key, bubbles: true, cancelable: true })
      );
      return true;
    }
    return false;
  }

  const active = document.activeElement;
  const tag = active?.tagName;

  // Focused player progress bar: Left/Right seek instead of moving focus
  if (
    active?.classList?.contains("progress-bar") &&
    (key === "ArrowLeft" || key === "ArrowRight")
  ) {
    window.dispatchEvent(
      new CustomEvent("magnolia-tv-seek", {
        detail: { direction: key === "ArrowLeft" ? "left" : "right" },
      })
    );
    return true;
  }

  // Handle range sliders (volume / subtitle size / zoom pan) with Left/Right on TV remote
  if (tag === "INPUT" && (active.getAttribute("type") || "").toLowerCase() === "range") {
    if (key === "ArrowLeft" || key === "ArrowRight") {
      if (fromNative) {
        const step = parseFloat(active.step) || 1;
        const min = active.min !== "" ? parseFloat(active.min) : 0;
        const max = active.max !== "" ? parseFloat(active.max) : 100;
        const cur = parseFloat(active.value) || 0;
        const next = Math.min(max, Math.max(min, cur + (key === "ArrowRight" ? step : -step)));
        if (next !== cur) {
          active.value = String(next);
          active.dispatchEvent(new Event("input", { bubbles: true }));
          active.dispatchEvent(new Event("change", { bubbles: true }));
        }
        return true;
      }
      return false;
    }
  }

  if (isArrow) {
    // Allow horizontal caret movement in text inputs ONLY for physical keyboard events
    if (
      !fromNative &&
      (tag === "INPUT" || tag === "TEXTAREA") &&
      (key === "ArrowLeft" || key === "ArrowRight")
    ) {
      const inputType = (active.getAttribute("type") || "text").toLowerCase();
      if (
        tag === "TEXTAREA" ||
        inputType === "text" ||
        inputType === "search" ||
        inputType === "url" ||
        inputType === "password"
      ) {
        return false;
      }
    }

    const scope = getActiveScope();
    const candidates = getFocusableCandidates(scope);
    if (candidates.length === 0) return true;

    // Hide keyboard when leaving a text input with Up/Down
    if ((tag === "INPUT" || tag === "TEXTAREA") && (key === "ArrowUp" || key === "ArrowDown")) {
      try {
        window.MagnoliaAndroid?.hideKeyboard?.();
      } catch {
        // ignore
      }
    }

    if (
      !active ||
      active === document.body ||
      !scope.contains(active) ||
      !isElementVisible(active) ||
      active.matches(TV_SKIP_SELECTOR)
    ) {
      const initial = pickPreferredInitialElement(scope, candidates);
      focusElement(initial);
      return true;
    }

    const next = findNextFocusable(active, key, candidates);
    if (next) {
      focusElement(next);
    }
    return true;
  }

  if (key === "Enter" || key === "Select" || key === "Accept" || key === " ") {
    const scope = getActiveScope();
    if (
      !active ||
      active === document.body ||
      !scope.contains(active) ||
      !isElementVisible(active)
    ) {
      const candidates = getFocusableCandidates(scope);
      if (candidates.length > 0) {
        focusElement(pickPreferredInitialElement(scope, candidates));
      }
      return true;
    }

    // For physical keyboard events, let native buttons/inputs handle Space/Enter unless it's a div/tile
    if (
      !fromNative &&
      (tag === "BUTTON" ||
        tag === "A" ||
        tag === "INPUT" ||
        tag === "TEXTAREA" ||
        tag === "SELECT")
    ) {
      return false;
    }

    activateElement(active);
    return true;
  }

  return false;
}

export function focusFirstInActiveScope(instant = false) {
  const scope = getActiveScope();
  const candidates = getFocusableCandidates(scope);
  if (candidates.length > 0) {
    focusElement(pickPreferredInitialElement(scope, candidates), { instant });
  }
}

export function initTvNavigation() {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return;
  }

  tagClickableCards(document);

  let lastScope = null;
  let syncTimer = null;

  const scheduleFocusSync = () => {
    if (syncTimer) clearTimeout(syncTimer);
    syncTimer = setTimeout(() => {
      syncTimer = null;
      const scope = getActiveScope();
      const active = document.activeElement;
      lastScope = scope;

      const { inPlayer, controlsHidden } = isVideoPlayerIdleOverlay();
      if (inPlayer && controlsHidden) {
        return;
      }

      // Only move focus when the current element is really gone / outside the scope.
      // A scope flicker alone (menu animating, hover class toggling) must not yank focus
      // away from an element the user is already on.
      const activeStillValid =
        active &&
        active !== document.body &&
        scope.contains(active) &&
        isElementVisible(active);
      if (!activeStillValid) {
        const candidates = getFocusableCandidates(scope);
        if (candidates.length > 0) {
          focusElement(pickPreferredInitialElement(scope, candidates), { instant: true });
        }
      }
    }, 90);
  };

  const observer = new MutationObserver((mutations) => {
    for (const m of mutations) {
      for (const node of m.addedNodes) {
        if (node.nodeType === Node.ELEMENT_NODE) {
          tagClickableCards(node);
        }
      }
    }
    scheduleFocusSync();
  });
  observer.observe(document.documentElement, {
    childList: true,
    subtree: true,
    attributes: true,
    attributeFilter: ["class", "aria-hidden"],
  });

  // Primary entry points called natively from MainActivity on Fire TV / Android TV
  window.__magnoliaNativeTextSubmit = (text) => {
    try {
      applyNativeTextSubmit(String(text ?? ""));
    } catch (err) {
      console.error("[tvNavigation] error applying native text input", err);
    }
  };

  window.__magnoliaTvKey = (key) => {
    try {
      handleTvCommand(key, true);
    } catch (err) {
      console.error("[tvNavigation] error handling key", key, err);
    }
  };

  // Fallback for Bluetooth keyboards, BlueStacks, and emulators sending DOM keydown
  window.addEventListener(
    "keydown",
    (e) => {
      let key = e.key;
      if (e.keyCode === 23 || key === "Select" || key === "Accept") {
        key = "Enter";
      }
      if (
        key === "ArrowUp" ||
        key === "ArrowDown" ||
        key === "ArrowLeft" ||
        key === "ArrowRight" ||
        key === "Enter" ||
        key === " " ||
        key === "ContextMenu"
      ) {
        const handled = handleTvCommand(key, false);
        if (handled) {
          e.preventDefault();
          e.stopPropagation();
        }
      }
    },
    true
  );

  // Place initial focus once the dashboard renders
  setTimeout(() => {
    focusFirstInActiveScope(true);
  }, 450);
  setTimeout(() => {
    const active = document.activeElement;
    if (!active || active === document.body) {
      focusFirstInActiveScope(true);
    }
  }, 1400);
}
