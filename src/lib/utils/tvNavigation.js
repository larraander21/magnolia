// Spatial D-Pad / remote-control navigation engine for Android TV (html.tv).
// Handles ArrowUp/ArrowDown/ArrowLeft/ArrowRight focus movement, automatic
// tabindex assignment on clickable cards, modal focus trapping, smooth
// scrolling into view, and Enter/Center activation.

const CLICKABLE_CARD_SELECTOR = [
  ".media-card",
  ".carousel-item",
  ".episode-card",
  ".episode-item",
  ".torrent-item",
  ".torrent-row",
  ".season-card",
  ".search-result-item",
  ".result-card",
  ".cast-card",
  ".genre-tag",
  ".file-row",
  ".extension-card",
  ".rec-dot",
].join(",");

const FOCUSABLE_SELECTOR = [
  "button:not([disabled])",
  "a[href]",
  "input:not([disabled])",
  "select:not([disabled])",
  "textarea:not([disabled])",
  "[tabindex]:not([tabindex='-1'])",
  "[role='button']:not([aria-disabled='true'])",
].join(",");

// Ordered from highest-priority topmost overlay down to normal page views.
const MODAL_SCOPE_SELECTORS = [
  ".confirm-modal",
  ".error-modal",
  ".settings-submenu",
  ".zoom-submenu",
  ".stats-submenu",
  ".submenu:not(.mobile-submenu-behind)",
  ".player-track-dropdown:not(.mobile-submenu-behind)",
  ".episodes-island",
  ".subtitle-search-modal",
  ".torrent-selector-modal",
  ".torrent-manager-modal",
  ".subtitle-pack-modal",
  ".extension-manager-modal",
  ".file-selector-modal",
  ".settings-panel",
  ".search-results",
  ".video-player",
  ".detail-overlay",
  ".view-all-page",
];

function isElementVisible(el) {
  if (!el || !el.isConnected) return false;
  if (el.hasAttribute("disabled") || el.getAttribute("aria-hidden") === "true") {
    return false;
  }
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
  const nodes = root.querySelectorAll(CLICKABLE_CARD_SELECTOR);
  for (const el of nodes) {
    if (!el.hasAttribute("tabindex")) {
      el.setAttribute("tabindex", "0");
    }
  }
}

function getFocusableCandidates(scope) {
  const raw = Array.from(scope.querySelectorAll(FOCUSABLE_SELECTOR));
  // Avoid selecting a container if its own focusable children are inside the same card
  return raw.filter((el) => {
    if (!isElementVisible(el)) return false;
    // Skip hidden video controls when controls bar is faded out
    const controls = el.closest(".controls, .player-header");
    if (controls && !controls.classList.contains("visible")) {
      return false;
    }
    return true;
  });
}

function findNextFocusable(current, dir, candidates) {
  const curRect = current.getBoundingClientRect();
  const curCx = curRect.left + curRect.width / 2;
  const curCy = curRect.top + curRect.height / 2;

  let best = null;
  let bestScore = Infinity;

  for (const cand of candidates) {
    if (cand === current) continue;
    // Don't jump from a parent to its own descendant or vice versa when both match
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

    // Strongly prefer items aligned on the same row/column
    const perpWeight = overlapsPerp ? 1.2 : 3.2;
    const score = primary + secondary * perpWeight;
    if (score < bestScore) {
      bestScore = score;
      best = cand;
    }
  }

  return best;
}

function focusElement(el) {
  if (!el) return;
  try {
    el.focus({ preventScroll: true });
  } catch {
    el.focus();
  }
  try {
    el.scrollIntoView({
      behavior: "smooth",
      block: "nearest",
      inline: "nearest",
    });
  } catch {
    el.scrollIntoView();
  }
}

export function focusFirstInActiveScope() {
  const scope = getActiveScope();
  const candidates = getFocusableCandidates(scope);
  if (candidates.length > 0) {
    focusElement(candidates[0]);
  }
}

export function initTvNavigation() {
  if (typeof window === "undefined" || typeof document === "undefined") {
    return;
  }

  tagClickableCards(document);

  const observer = new MutationObserver((mutations) => {
    for (const m of mutations) {
      for (const node of m.addedNodes) {
        if (node.nodeType === Node.ELEMENT_NODE) {
          tagClickableCards(node);
        }
      }
    }
  });
  observer.observe(document.documentElement, { childList: true, subtree: true });

  window.addEventListener(
    "keydown",
    (e) => {
      const key = e.key;
      const isArrow =
        key === "ArrowUp" ||
        key === "ArrowDown" ||
        key === "ArrowLeft" ||
        key === "ArrowRight";

      // Let VideoPlayer handle playback shortcuts when player controls/menus are hidden
      const videoPlayer = document.querySelector(".video-player");
      if (videoPlayer && isElementVisible(videoPlayer)) {
        const hasVisibleControls = Boolean(
          videoPlayer.querySelector(".controls.visible") ||
            videoPlayer.querySelector(
              ".player-track-dropdown, .submenu, .settings-submenu, .zoom-submenu, .stats-submenu, .episodes-island, .subtitle-search-modal"
            )
        );
        if (!hasVisibleControls) {
          return;
        }
      }

      const active = document.activeElement;
      const tag = active?.tagName;

      // Allow horizontal cursor movement in text inputs and value changes in range sliders
      if (tag === "INPUT" || tag === "TEXTAREA") {
        const inputType = (active.getAttribute("type") || "text").toLowerCase();
        if (
          (key === "ArrowLeft" || key === "ArrowRight") &&
          (tag === "TEXTAREA" ||
            inputType === "text" ||
            inputType === "search" ||
            inputType === "url" ||
            inputType === "password" ||
            inputType === "range")
        ) {
          return;
        }
      }

      if (isArrow) {
        const scope = getActiveScope();
        const candidates = getFocusableCandidates(scope);
        if (candidates.length === 0) return;

        e.preventDefault();

        if (!active || active === document.body || !scope.contains(active) || !isElementVisible(active)) {
          focusElement(candidates[0]);
          return;
        }

        const next = findNextFocusable(active, key, candidates);
        if (next) {
          focusElement(next);
        }
        return;
      }

      if (key === "Enter" || key === " ") {
        if (
          active &&
          active !== document.body &&
          tag !== "BUTTON" &&
          tag !== "A" &&
          tag !== "INPUT" &&
          tag !== "TEXTAREA" &&
          tag !== "SELECT"
        ) {
          e.preventDefault();
          active.click();
        }
      }
    },
    true
  );

  // Place initial focus once the dashboard renders
  setTimeout(() => {
    if (!document.activeElement || document.activeElement === document.body) {
      focusFirstInActiveScope();
    }
  }, 600);
}
