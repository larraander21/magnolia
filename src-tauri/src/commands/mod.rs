//! tauri commands, thin wrappers over magnolia-core.

pub mod extensions;
pub mod library;
pub mod search;
pub mod subtitles;
pub mod torrents;

use magnolia_core::Core;
use std::sync::Arc;
use tauri::{AppHandle, Emitter};

pub type CoreState<'a> = tauri::State<'a, Arc<Core>>;

/// tells the frontend stores to reload watch progress and history.
pub fn notify_watch_state_changed(app: &AppHandle) {
    if let Err(e) = app.emit("watch-state-changed", ()) {
        log::warn!("failed to emit watch-state-changed: {}", e);
    }
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}

/// Convert a percent-encoded `file://` URI (iOS) or Android SAF `content://` URI
/// into a plain local filesystem path for `std::fs` and `libmpv`.
pub fn normalize_local_path(raw: &str) -> String {
    #[cfg(target_os = "android")]
    if raw.starts_with("content://") {
        if let Ok(c_uri) = std::ffi::CString::new(raw) {
            unsafe {
                let ptr = crate::mpv::ffi::magnolia_android_stage_content_uri(c_uri.as_ptr());
                if !ptr.is_null() {
                    let staged = std::ffi::CStr::from_ptr(ptr).to_string_lossy().into_owned();
                    crate::mpv::ffi::magnolia_android_free_str(ptr);
                    if !staged.is_empty() {
                        return staged;
                    }
                }
            }
        }
    }

    let stripped = if let Some(rest) = raw.strip_prefix("file://localhost") {
        rest
    } else if let Some(rest) = raw.strip_prefix("file://") {
        rest
    } else {
        return raw.to_string();
    };

    let bytes = stripped.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%' && i + 2 < bytes.len() {
            if let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2])) {
                out.push((hi << 4) | lo);
                i += 3;
                continue;
            }
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| stripped.to_string())
}
