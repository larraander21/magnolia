// Platform detection via the Tauri OS plugin. UA sniffing is unreliable in
// this app: both macOS WKWebView and Linux WebKitGTK are WebKit, and WebKitGTK
// can report a Mac-like user agent, so feature/UA checks meant for macOS also
// pass on Linux. plugin-os reads the real OS from the backend and is
// synchronous in Tauri v2.
import { platform } from "@tauri-apps/plugin-os";

const current = platform();

export const isMacOS = current === "macos";
export const isWindows = current === "windows";
export const isLinux = current === "linux";
export const isIOS = current === "ios";
export const isAndroid = current === "android";
export const isMobile = isIOS || isAndroid;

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
// filesystem path (iOS returns percent-encoded file:// URIs).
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
