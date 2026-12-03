// Platform detection via the Tauri OS plugin + native Android TV detection.
// UA sniffing is unreliable in this app: both macOS WKWebView and Linux WebKitGTK
// are WebKit, and WebKitGTK can report a Mac-like user agent. plugin-os reads
// the real OS from the backend synchronously in Tauri v2.
import { invoke } from "@tauri-apps/api/core";
import { platform } from "@tauri-apps/plugin-os";

const current = platform();

export const isMacOS = current === "macos";
export const isWindows = current === "windows";
export const isLinux = current === "linux";
export const isIOS = current === "ios";
export const isAndroid = current === "android";

// Resolved once before mounting <App /> via initPlatform().
// On Android TV, isAndroidTV = true and isMobile = false so the TV uses the
// widescreen 10-foot layout instead of the compact phone layout.
export let isAndroidTV = false;
export let isMobile = isIOS || isAndroid;

export async function initPlatform() {
  if (isAndroid) {
    try {
      const tv = await Promise.race([
        invoke("is_android_tv"),
        new Promise((resolve) => setTimeout(() => resolve(false), 1500)),
      ]);
      isAndroidTV = Boolean(tv);
      isMobile = !isAndroidTV;
    } catch {
      isAndroidTV = false;
      isMobile = true;
    }
  }
}

let openMobileModals = 0;

// Ref-counted Svelte action that marks <html> while any full-screen modal is
// mounted on mobile, so the fixed TitleBar hides cleanly instead of painting
// above modals trapped in WebKit's scroll stacking context.
export function mobileModalLayer() {
  if (!isMobile || typeof document === "undefined") {
    return {};
  }
  openMobileModals += 1;
  document.documentElement.classList.add("mobile-modal-open");
  return {
    destroy() {
      openMobileModals = Math.max(0, openMobileModals - 1);
      if (openMobileModals === 0) {
        document.documentElement.classList.remove("mobile-modal-open");
      }
    },
  };
}

// Normalize a value returned by @tauri-apps/plugin-dialog into a local POSIX
// filesystem path (iOS returns percent-encoded file:// URIs; Android content://
// URIs are passed through and staged to a local temp file by Rust).
export function normalizeDialogPath(selected) {
  if (!selected) return "";
  const raw = typeof selected === "string" ? selected : selected.path || "";
  if (!raw) return "";
  if (raw.startsWith("file://")) {
    const stripped = raw.replace(/^file:\/\/(?:localhost)?/, "");
    try {
      return decodeURIComponent(stripped);
    } catch {
      return stripped;
    }
  }
  return raw;
}
