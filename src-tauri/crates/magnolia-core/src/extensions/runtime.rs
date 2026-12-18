//! Rhai engine setup and script execution for extensions.
//!
//! Scripts are sandboxed: they have no filesystem or process access, only the
//! host functions registered here (HTTP, regex, JSON, small utilities).
//! All execution is blocking (libRhai is sync, and HTTP uses reqwest::blocking),
//! so callers must run these functions inside `spawn_blocking`.

use super::{ExtensionManifest, FieldDef};
use crate::search::ranking::parse_size;
use crate::search::release::normalize_resolution;
use crate::search::{magnet, parse_release, SearchResult, Subtitles};
use crate::subtitles::Subtitle;
use regex::Regex;
use rhai::{Array, Dynamic, Engine, Map as RhaiMap, Scope, AST};
use serde::{Deserialize, Serialize};
use std::collections::hash_map::DefaultHasher;
use std::collections::HashMap;
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, OnceLock};

const HTTP_TIMEOUT_SECS: u64 = 30;
const HTTP_CONNECT_TIMEOUT_SECS: u64 = 8;
/// how many requests one `http_get_all` call runs at a time
const HTTP_PARALLEL: usize = 8;
/// public trackers added to magnets built from a bare info hash
const DEFAULT_TRACKERS: &[&str] = &[
    "udp://tracker.opentrackr.org:1337/announce",
    "udp://open.stealth.si:80/announce",
    "udp://tracker.torrent.eu.org:451/announce",
    "udp://exodus.desync.com:6969/announce",
    "udp://open.demonii.com:1337/announce",
    "udp://tracker.dler.org:6969/announce",
];
const DEFAULT_USER_AGENT: &str =
    "Mozilla/5.0 (Windows NT 10.0; Win64; x64) AppleWebKit/537.36 (KHTML, like Gecko) Chrome/131.0.0.0 Safari/537.36";

fn http_client() -> &'static reqwest::blocking::Client {
    static CLIENT: OnceLock<reqwest::blocking::Client> = OnceLock::new();
    CLIENT.get_or_init(|| {
        reqwest::blocking::Client::builder()
            .user_agent(DEFAULT_USER_AGENT)
            .timeout(std::time::Duration::from_secs(HTTP_TIMEOUT_SECS))
            .connect_timeout(std::time::Duration::from_secs(HTTP_CONNECT_TIMEOUT_SECS))
            .pool_max_idle_per_host(8)
            .build()
            .expect("failed to build http client for extensions")
    })
}

fn cached_regex(pattern: &str) -> Result<Regex, String> {
    static CACHE: OnceLock<Mutex<HashMap<String, Regex>>> = OnceLock::new();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    let mut guard = cache.lock().map_err(|e| e.to_string())?;
    if let Some(re) = guard.get(pattern) {
        return Ok(re.clone());
    }
    let re = Regex::new(pattern).map_err(|e| format!("invalid regex '{}': {}", pattern, e))?;
    guard.insert(pattern.to_string(), re.clone());
    Ok(re)
}

type ScriptResult<T> = Result<T, Box<rhai::EvalAltResult>>;

/// requests one site gets at a time, across every running search. trackers like nyaa answer
/// a burst with 429 and drop those queries.
const HTTP_PER_HOST: usize = 3;
/// tries of a request a site turned away for going too fast
const HTTP_RATE_LIMIT_TRIES: u32 = 4;

/// a slot to make a request to one site; dropping it frees the slot.
struct HostSlot {
    host: String,
}

fn host_slots() -> &'static (Mutex<HashMap<String, usize>>, std::sync::Condvar) {
    static SLOTS: OnceLock<(Mutex<HashMap<String, usize>>, std::sync::Condvar)> = OnceLock::new();
    SLOTS.get_or_init(|| (Mutex::new(HashMap::new()), std::sync::Condvar::new()))
}

impl HostSlot {
    fn take(url: &str) -> Self {
        let host = url.split("://").nth(1).unwrap_or(url).split('/').next().unwrap_or("").to_string();
        let (lock, freed) = host_slots();
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        while busy.get(&host).copied().unwrap_or(0) >= HTTP_PER_HOST {
            busy = freed.wait(busy).unwrap_or_else(|e| e.into_inner());
        }
        *busy.entry(host.clone()).or_default() += 1;
        Self { host }
    }
}

impl Drop for HostSlot {
    fn drop(&mut self) {
        let (lock, freed) = host_slots();
        let mut busy = lock.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(n) = busy.get_mut(&self.host) {
            *n = n.saturating_sub(1);
        }
        freed.notify_all();
    }
}

struct RawHttpResponse {
    status: u16,
    ok: bool,
    body: String,
}

fn http_request(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: Option<&RhaiMap>,
) -> ScriptResult<String> {
    let raw = http_request_raw_impl(method, url, body, headers)?;
    if !raw.ok {
        let snippet: String = raw.body.trim().chars().take(240).collect();
        if snippet.is_empty() {
            return Err(format!("http: {} returned status {}", url, raw.status).into());
        }
        return Err(format!("http: {} returned status {} ({})", url, raw.status, snippet).into());
    }
    Ok(raw.body)
}

fn http_request_raw(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: Option<&RhaiMap>,
) -> ScriptResult<RhaiMap> {
    let raw = http_request_raw_impl(method, url, body, headers)?;
    let mut map = RhaiMap::new();
    map.insert("status".into(), Dynamic::from_int(raw.status as i64));
    map.insert("ok".into(), raw.ok.into());
    map.insert("body".into(), raw.body.into());
    Ok(map)
}

fn http_request_raw_impl(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: Option<&RhaiMap>,
) -> ScriptResult<RawHttpResponse> {
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!("http: invalid url '{}'", url).into());
    }
    let mut tries = 1;
    loop {
        let slot = HostSlot::take(url);
        match http_request_once(method, url, body, headers) {
            Err(RequestError::RateLimited(wait)) if tries < HTTP_RATE_LIMIT_TRIES => {
                drop(slot);
                let wait = wait.unwrap_or(tries as u64).min(5);
                log::info!("[extension] {} is rate limited, retrying in {}s", url, wait);
                std::thread::sleep(std::time::Duration::from_secs(wait));
                tries += 1;
            }
            Err(RequestError::RateLimited(_)) => {
                return Err(format!("http: {} kept answering 429 Too Many Requests", url).into())
            }
            Err(RequestError::Failed(e)) => return Err(e.into()),
            Ok(resp) => return Ok(resp),
        }
    }
}

enum RequestError {
    /// the site asked to slow down, maybe saying for how many seconds
    RateLimited(Option<u64>),
    Failed(String),
}

fn http_request_once(
    method: &str,
    url: &str,
    body: Option<&str>,
    headers: Option<&RhaiMap>,
) -> Result<RawHttpResponse, RequestError> {
    let client = http_client();
    let mut req = match method {
        "GET" => client.get(url),
        "POST" => client.post(url),
        _ => return Err(RequestError::Failed(format!("http: unsupported method '{}'", method))),
    };
    if let Some(headers) = headers {
        for (k, v) in headers.iter() {
            req = req.header(k.as_str(), v.to_string());
        }
    }
    if let Some(body) = body {
        req = req.body(body.to_string());
    }
    let resp = req
        .send()
        .map_err(|e| RequestError::Failed(format!("http: request to {} failed: {}", url, e)))?;
    let status = resp.status();
    if status == reqwest::StatusCode::TOO_MANY_REQUESTS {
        let wait = resp
            .headers()
            .get(reqwest::header::RETRY_AFTER)
            .and_then(|v| v.to_str().ok())
            .and_then(|v| v.trim().parse().ok());
        return Err(RequestError::RateLimited(wait));
    }
    let text = resp
        .text()
        .map_err(|e| RequestError::Failed(format!("http: failed to read body from {}: {}", url, e)))?;
    Ok(RawHttpResponse {
        status: status.as_u16(),
        ok: status.is_success(),
        body: text,
    })
}

fn dynamic_to_i64(value: &Dynamic, default: i64) -> i64 {
    if let Ok(i) = value.as_int() {
        return i;
    }
    if let Ok(f) = value.as_float() {
        return f as i64;
    }
    if let Some(s) = value.read_lock::<rhai::ImmutableString>() {
        return s.trim().parse::<i64>().unwrap_or(default);
    }
    default
}

fn format_size_impl(bytes: i64) -> String {
    let bytes = bytes.max(0) as f64;
    if bytes >= 1_073_741_824.0 {
        format!("{:.2} GB", bytes / 1_073_741_824.0)
    } else if bytes >= 1_048_576.0 {
        format!("{:.2} MB", bytes / 1_048_576.0)
    } else {
        format!("{:.2} KB", bytes / 1024.0)
    }
}

fn html_unescape_impl(s: &str) -> String {
    s.replace("&amp;", "&")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
}

/// fetches every url at once (a few at a time), in order. a failed request
/// gives an empty string, so one dead detail page can't sink a whole search.
fn http_get_all_impl(urls: Array, headers: Option<&RhaiMap>) -> Array {
    let urls: Vec<String> = urls.into_iter().map(|u| u.to_string()).collect();
    let mut bodies: Vec<String> = vec![String::new(); urls.len()];
    for (chunk_urls, chunk_bodies) in urls.chunks(HTTP_PARALLEL).zip(bodies.chunks_mut(HTTP_PARALLEL)) {
        std::thread::scope(|scope| {
            for (url, body) in chunk_urls.iter().zip(chunk_bodies.iter_mut()) {
                scope.spawn(move || match http_request("GET", url, None, headers) {
                    Ok(text) => *body = text,
                    Err(e) => log::info!("[extension] {}", e),
                });
            }
        });
    }
    bodies.into_iter().map(Dynamic::from).collect()
}

pub(crate) fn days_from_civil(year: i64, month: i64, day: i64) -> i64 {
    let y = if month <= 2 { year - 1 } else { year };
    let era = if y >= 0 { y } else { y - 399 } / 400;
    let yoe = y - era * 400;
    let mp = (month + 9) % 12;
    let doy = (153 * mp + 2) / 5 + day - 1;
    let doe = yoe * 365 + yoe / 4 - yoe / 100 + doy;
    era * 146097 + doe - 719468
}

/// unix seconds for the dates trackers print: rfc 2822 ("Sat, 17 Oct 2026
/// 15:42:41 -0000"), iso 8601 ("2026-10-17 15:42:41" or with a t), or a bare number.
pub fn parse_date_impl(text: &str) -> Option<i64> {
    let text = text.trim();
    if let Ok(n) = text.parse::<i64>() {
        return Some(n);
    }
    static RFC: OnceLock<Regex> = OnceLock::new();
    static ISO: OnceLock<Regex> = OnceLock::new();
    let rfc = RFC.get_or_init(|| {
        Regex::new(r"(?i)(\d{1,2})\s+(jan|feb|mar|apr|may|jun|jul|aug|sep|oct|nov|dec)\w*\s+(\d{4})(?:\s+(\d{1,2}):(\d{2})(?::(\d{2}))?)?(?:\s*([+-])(\d{2}):?(\d{2}))?").unwrap()
    });
    let iso = ISO.get_or_init(|| {
        Regex::new(r"(\d{4})-(\d{2})-(\d{2})(?:[T\s](\d{2}):(\d{2})(?::(\d{2}))?)?(?:\s*(?:Z|([+-])(\d{2}):?(\d{2})))?").unwrap()
    });
    let num = |c: &regex::Captures, i: usize| c.get(i).and_then(|m| m.as_str().parse::<i64>().ok()).unwrap_or(0);
    let (y, mo, d, c) = if let Some(c) = rfc.captures(text) {
        const MONTHS: [&str; 12] = ["jan", "feb", "mar", "apr", "may", "jun", "jul", "aug", "sep", "oct", "nov", "dec"];
        let mo = MONTHS.iter().position(|m| c[2].eq_ignore_ascii_case(m))? as i64 + 1;
        (num(&c, 3), mo, num(&c, 1), c)
    } else {
        let c = iso.captures(text)?;
        (num(&c, 1), num(&c, 2), num(&c, 3), c)
    };
    let mut secs = days_from_civil(y, mo, d) * 86400 + num(&c, 4) * 3600 + num(&c, 5) * 60 + num(&c, 6);
    if let Some(sign) = c.get(7) {
        let offset = num(&c, 8) * 3600 + num(&c, 9) * 60;
        secs += if sign.as_str() == "-" { offset } else { -offset };
    }
    Some(secs)
}

/// a magnet for a bare info hash, named and with public trackers.
pub fn magnet_from_hash(hash: &str, name: &str) -> String {
    let mut link = format!("magnet:?xt=urn:btih:{}", hash.trim());
    if !name.is_empty() {
        link.push_str("&dn=");
        link.push_str(&urlencoding::encode(name));
    }
    for tracker in DEFAULT_TRACKERS {
        link.push_str("&tr=");
        link.push_str(&urlencoding::encode(tracker));
    }
    link
}

/// one engine for every script; building it registers the whole host api.
fn shared_engine() -> &'static Engine {
    static ENGINE: OnceLock<Engine> = OnceLock::new();
    ENGINE.get_or_init(build_engine)
}

/// scripts compile once per source text, not on every search.
fn compiled(source: &str) -> Result<Arc<AST>, String> {
    static CACHE: OnceLock<Mutex<HashMap<u64, Arc<AST>>>> = OnceLock::new();
    let mut hasher = DefaultHasher::new();
    source.hash(&mut hasher);
    let key = hasher.finish();
    let cache = CACHE.get_or_init(|| Mutex::new(HashMap::new()));
    if let Some(ast) = cache.lock().map_err(|e| e.to_string())?.get(&key) {
        return Ok(ast.clone());
    }
    let ast = Arc::new(
        shared_engine()
            .compile(source)
            .map_err(|e| format!("script compile error: {}", e))?,
    );
    cache.lock().map_err(|e| e.to_string())?.insert(key, ast.clone());
    Ok(ast)
}

/// Build a sandboxed engine with the extension host API registered.
pub fn build_engine() -> Engine {
    let mut engine = Engine::new();

    // Guard against runaway scripts. HTTP calls count as single operations,
    // so this only bounds script-side compute.
    engine.set_max_operations(50_000_000);
    engine.set_max_expr_depths(256, 256);
    engine.set_max_call_levels(64);
    engine.set_max_string_size(32 * 1024 * 1024);
    engine.set_max_array_size(200_000);
    engine.set_max_map_size(50_000);

    engine.on_print(|s| log::info!("[extension] {}", s));
    engine.on_debug(|s, _, pos| log::debug!("[extension] {} @ {:?}", s, pos));

    // ── HTTP ──────────────────────────────────────────────────────────
    engine.register_fn("http_get", |url: &str| http_request("GET", url, None, None));
    engine.register_fn("http_get", |url: &str, headers: RhaiMap| {
        http_request("GET", url, None, Some(&headers))
    });
    engine.register_fn("http_get_raw", |url: &str| http_request_raw("GET", url, None, None));
    engine.register_fn("http_get_raw", |url: &str, headers: RhaiMap| {
        http_request_raw("GET", url, None, Some(&headers))
    });
    engine.register_fn("http_get_all", |urls: Array| http_get_all_impl(urls, None));
    engine.register_fn("http_get_all", |urls: Array, headers: RhaiMap| {
        http_get_all_impl(urls, Some(&headers))
    });
    engine.register_fn("http_post", |url: &str, body: &str| {
        http_request("POST", url, Some(body), None)
    });
    engine.register_fn("http_post", |url: &str, body: &str, headers: RhaiMap| {
        http_request("POST", url, Some(body), Some(&headers))
    });
    engine.register_fn("http_post_raw", |url: &str, body: &str| {
        http_request_raw("POST", url, Some(body), None)
    });
    engine.register_fn("http_post_raw", |url: &str, body: &str, headers: RhaiMap| {
        http_request_raw("POST", url, Some(body), Some(&headers))
    });

    // ── JSON ──────────────────────────────────────────────────────────
    engine.register_fn("json_parse", |s: &str| -> ScriptResult<Dynamic> {
        let value: serde_json::Value =
            serde_json::from_str(s).map_err(|e| format!("json_parse: {}", e))?;
        rhai::serde::to_dynamic(value).map_err(|e| format!("json_parse: {}", e).into())
    });
    engine.register_fn("json_stringify", |d: Dynamic| -> ScriptResult<String> {
        let value: serde_json::Value =
            rhai::serde::from_dynamic(&d).map_err(|e| format!("json_stringify: {}", e))?;
        serde_json::to_string(&value).map_err(|e| format!("json_stringify: {}", e).into())
    });

    // ── Regex ─────────────────────────────────────────────────────────
    engine.register_fn("regex_matches", |pattern: &str, text: &str| -> ScriptResult<bool> {
        Ok(cached_regex(pattern)?.is_match(text))
    });
    // First match: array of [whole, group1, group2, ...]; empty array if no match.
    engine.register_fn("regex_capture", |pattern: &str, text: &str| -> ScriptResult<Array> {
        let re = cached_regex(pattern)?;
        let mut out = Array::new();
        if let Some(caps) = re.captures(text) {
            for i in 0..caps.len() {
                out.push(caps.get(i).map(|m| m.as_str()).unwrap_or("").into());
            }
        }
        Ok(out)
    });
    // All matches: array of capture arrays.
    engine.register_fn(
        "regex_capture_all",
        |pattern: &str, text: &str| -> ScriptResult<Array> {
            let re = cached_regex(pattern)?;
            let mut out = Array::new();
            for caps in re.captures_iter(text).take(2000) {
                let mut groups = Array::new();
                for i in 0..caps.len() {
                    groups.push(caps.get(i).map(|m| m.as_str()).unwrap_or("").into());
                }
                out.push(groups.into());
            }
            Ok(out)
        },
    );
    // Convenience: first capture group of the first match ("" if none).
    engine.register_fn("regex_group", |pattern: &str, text: &str| -> ScriptResult<String> {
        let re = cached_regex(pattern)?;
        Ok(re
            .captures(text)
            .and_then(|c| c.get(1).or_else(|| c.get(0)))
            .map(|m| m.as_str().to_string())
            .unwrap_or_default())
    });
    engine.register_fn(
        "regex_replace_all",
        |pattern: &str, text: &str, rep: &str| -> ScriptResult<String> {
            Ok(cached_regex(pattern)?.replace_all(text, rep).into_owned())
        },
    );

    // ── Utilities ─────────────────────────────────────────────────────
    engine.register_fn("url_encode", |s: &str| {
        urlencoding::encode(s).into_owned()
    });
    engine.register_fn("html_unescape", |s: &str| html_unescape_impl(s));
    engine.register_fn("format_size", |bytes: i64| format_size_impl(bytes));
    engine.register_fn("parse_int_or", |value: Dynamic, default: i64| {
        dynamic_to_i64(&value, default)
    });
    engine.register_fn("log", |s: &str| log::info!("[extension] {}", s));
    // Bounded sleep — debrid extensions poll their service while a torrent is
    // being cached. Capped so a script can't hang the blocking thread pool.
    engine.register_fn("sleep_ms", |ms: i64| {
        let capped = ms.clamp(0, 15_000) as u64;
        std::thread::sleep(std::time::Duration::from_millis(capped));
    });

    engine.register_fn("parse_size", |s: &str| parse_size(s) as i64);
    engine.register_fn("parse_date", |s: &str| match parse_date_impl(s) {
        Some(secs) => Dynamic::from_int(secs),
        None => Dynamic::UNIT,
    });
    engine.register_fn("info_hash", |magnet: &str| {
        opt_string_to_dynamic(magnet::extract_info_hash(magnet))
    });
    engine.register_fn("magnet_from_hash", |hash: &str, name: &str| magnet_from_hash(hash, name));
    engine.register_fn("magnet_from_hash", |hash: &str| magnet_from_hash(hash, ""));
    engine.register_fn("pick_debrid_file", |files: Array, opts: RhaiMap| {
        pick_debrid_file_impl(&files, &opts)
    });

    // the same release parser magnolia runs on every result, for scripts that
    // want to filter on it. results are parsed anyway, so scripts needn't call it.
    engine.register_fn("parse_release", |title: &str| -> Dynamic {
        rhai::serde::to_dynamic(parse_release(title)).unwrap_or(Dynamic::UNIT)
    });
    // the older, smaller form of parse_release
    engine.register_fn("parse_title_meta", |title: &str| -> RhaiMap {
        let info = parse_release(title);
        let mut map = RhaiMap::new();
        map.insert("season".into(), opt_u32_to_dynamic(info.season));
        map.insert("episode".into(), opt_u32_to_dynamic(info.episode));
        map.insert("quality".into(), opt_string_to_dynamic(info.resolution));
        map.insert("encode".into(), opt_string_to_dynamic(info.video_codec));
        map.insert("is_batch".into(), info.is_batch.into());
        map.insert("audio_codec".into(), opt_string_to_dynamic(info.audio_codec));
        map
    });

    engine
}

fn map_opt_str(map: &RhaiMap, key: &str) -> Option<String> {
    let val = map.get(key)?;
    if val.is_unit() {
        return None;
    }
    let s = val.clone().into_string().ok()?;
    let trimmed = s.trim();
    if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    }
}

fn map_opt_i64(map: &RhaiMap, key: &str) -> Option<i64> {
    let val = map.get(key)?;
    if val.is_unit() {
        return None;
    }
    if let Ok(i) = val.as_int() {
        return Some(i);
    }
    if let Ok(f) = val.as_float() {
        return Some(f as i64);
    }
    val.clone()
        .into_string()
        .ok()
        .and_then(|s| s.trim().parse::<i64>().ok())
}

fn map_opt_u32(map: &RhaiMap, key: &str) -> Option<u32> {
    map_opt_i64(map, key).and_then(|i| u32::try_from(i).ok())
}

fn pick_debrid_file_impl(files: &[Dynamic], opts: &RhaiMap) -> Dynamic {
    let mut orig_ids: Vec<i64> = Vec::with_capacity(files.len());
    let mut media_files: Vec<crate::files::MediaFile> = Vec::with_capacity(files.len());

    for item in files {
        let Some(map) = item.read_lock::<RhaiMap>() else {
            continue;
        };
        let Some(id) = map_opt_i64(&map, "id") else {
            continue;
        };
        let path_val = map_opt_str(&map, "path");
        let name_val = map_opt_str(&map, "name");
        let short_val = map_opt_str(&map, "short_name");
        let full_path = path_val
            .or_else(|| name_val.clone())
            .or_else(|| short_val.clone())
            .unwrap_or_default();
        if full_path.is_empty() {
            continue;
        }
        let base = short_val
            .as_deref()
            .map(crate::files::base_name)
            .filter(|s| !s.is_empty())
            .unwrap_or_else(|| crate::files::base_name(&full_path))
            .to_string();
        let size = map_opt_i64(&map, "size").unwrap_or(0).max(0) as u64;
        let pos = media_files.len();
        orig_ids.push(id);
        media_files.push(crate::files::MediaFile {
            index: pos,
            name: base,
            size,
            path: full_path,
        });
    }

    if media_files.is_empty() {
        return Dynamic::UNIT;
    }

    let wanted_id = map_opt_i64(opts, "file_id");
    let mapped_file_id = wanted_id.and_then(|fid| orig_ids.iter().position(|&id| id == fid));
    let media_type = map_opt_str(opts, "media_type");
    let file_name = map_opt_str(opts, "file_name");
    let episode_title = map_opt_str(opts, "episode_title");
    let torrent_name = map_opt_str(opts, "torrent_name");
    let allow_largest_fallback = opts
        .get("allow_largest_fallback")
        .and_then(|d| d.as_bool().ok())
        .unwrap_or(true);

    let picked_pos = crate::files::pick_media_file(
        &media_files,
        &crate::files::PickOptions {
            media_type: media_type.as_deref(),
            season: map_opt_u32(opts, "season"),
            episode: map_opt_u32(opts, "episode"),
            episode_title: episode_title.as_deref(),
            torrent_name: torrent_name.as_deref(),
            file_id: mapped_file_id,
            file_name: file_name.as_deref(),
            allow_largest_fallback,
        },
    );

    picked_pos
        .and_then(|pos| orig_ids.get(pos).copied())
        .map(Dynamic::from_int)
        .unwrap_or(Dynamic::UNIT)
}

fn opt_u32_to_dynamic(v: Option<u32>) -> Dynamic {
    match v {
        Some(v) => Dynamic::from_int(v as i64),
        None => Dynamic::UNIT,
    }
}

fn opt_string_to_dynamic(v: Option<String>) -> Dynamic {
    match v {
        Some(v) => v.into(),
        None => Dynamic::UNIT,
    }
}

/// Run `manifest()` from a script and validate the result.
pub fn parse_manifest(source: &str) -> Result<ExtensionManifest, String> {
    let ast = compiled(source)?;
    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "manifest", ())
        .map_err(|e| format!("failed to call manifest(): {}", e))?;
    let manifest: ExtensionManifest = rhai::serde::from_dynamic(&result)
        .map_err(|e| format!("invalid manifest: {}", e))?;
    manifest.validate()?;
    Ok(manifest)
}

/// Convert stored field values to typed Rhai values according to the field
/// definitions (checkbox → bool, number → int, everything else → string).
fn build_fields_map(defs: &[FieldDef], values: &HashMap<String, String>) -> RhaiMap {
    let mut map = RhaiMap::new();
    for def in defs {
        let raw = values
            .get(&def.key)
            .cloned()
            .or_else(|| def.default.as_ref().map(json_value_to_string))
            .unwrap_or_default();
        let value: Dynamic = match def.field_type.as_str() {
            "checkbox" => (raw == "true").into(),
            "number" => raw.trim().parse::<i64>().unwrap_or(0).into(),
            _ => raw.into(),
        };
        map.insert(def.key.as_str().into(), value);
    }
    map
}

pub fn json_value_to_string(v: &serde_json::Value) -> String {
    match v {
        serde_json::Value::String(s) => s.clone(),
        other => other.to_string(),
    }
}

pub struct TrackerSearchContext {
    /// the query for this pass, ready to send
    pub query: String,
    /// which pass this is: "episode", "season", "show" or "movie"
    pub kind: String,
    /// the bare show or movie name, for trackers that build their own queries
    pub title: String,
    /// where the episode falls in anilist's numbering, for anime
    pub anime: Option<crate::anime_db::AnimeEpisode>,
    pub year: Option<u32>,
    pub media_type: Option<String>,
    pub imdb_id: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawSearchResult {
    title: String,
    #[serde(default)]
    magnet_link: Option<String>,
    /// enough on its own: magnolia builds the magnet
    #[serde(default)]
    info_hash: Option<String>,
    /// http(s) link to the .torrent file, used before resolving the magnet
    #[serde(default)]
    torrent_url: Option<String>,
    #[serde(default)]
    size: Option<String>,
    #[serde(default)]
    size_bytes: Option<i64>,
    #[serde(default)]
    seeds: Option<i64>,
    #[serde(default)]
    peers: Option<i64>,
    #[serde(default)]
    season: Option<i64>,
    #[serde(default)]
    episode: Option<i64>,
    #[serde(default)]
    quality: Option<String>,
    #[serde(default)]
    encode: Option<String>,
    #[serde(default)]
    is_batch: Option<bool>,
    #[serde(default)]
    audio_codec: Option<String>,
    /// "english", "multi", "foreign", "hardcoded" or "none"
    #[serde(default)]
    subtitles: Option<String>,
    #[serde(default)]
    languages: Option<Vec<String>>,
    #[serde(default)]
    hdr: Option<Vec<String>>,
    #[serde(default)]
    group: Option<String>,
    /// unix seconds, or any date `parse_date` reads
    #[serde(default)]
    uploaded: Option<Dynamic>,
    #[serde(default)]
    file_count: Option<i64>,
    #[serde(default)]
    trusted: Option<bool>,
}

fn call_entry_point(
    source: &str,
    fn_name: &str,
    ctx_map: RhaiMap,
) -> Result<Array, String> {
    let ast = compiled(source)?;
    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, fn_name, (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("{}() failed: {}", fn_name, e))?;
    result
        .into_array()
        .map_err(|t| format!("{}() must return an array, got {}", fn_name, t))
}

/// Execute a tracker extension's `search(ctx)`. Blocking — call from
/// `spawn_blocking`.
pub fn run_tracker_search(
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    ctx: &TrackerSearchContext,
) -> Result<Vec<SearchResult>, String> {
    let provider = manifest
        .tracker_name
        .clone()
        .unwrap_or_else(|| manifest.name.clone());

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("query".into(), ctx.query.clone().into());
    ctx_map.insert("kind".into(), ctx.kind.clone().into());
    ctx_map.insert("title".into(), ctx.title.clone().into());
    ctx_map.insert("year".into(), opt_u32_to_dynamic(ctx.year));
    ctx_map.insert(
        "anime".into(),
        ctx.anime
            .as_ref()
            .and_then(|a| rhai::serde::to_dynamic(a).ok())
            .unwrap_or(Dynamic::UNIT),
    );
    ctx_map.insert(
        "media_type".into(),
        opt_string_to_dynamic(ctx.media_type.clone()),
    );
    ctx_map.insert("imdb_id".into(), opt_string_to_dynamic(ctx.imdb_id.clone()));
    ctx_map.insert("season".into(), opt_u32_to_dynamic(ctx.season));
    ctx_map.insert("episode".into(), opt_u32_to_dynamic(ctx.episode));
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let array = call_entry_point(source, "search", ctx_map)?;

    let mut results = Vec::new();
    for item in array {
        let raw: RawSearchResult = match rhai::serde::from_dynamic(&item) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("[extension {}] skipping invalid search result: {}", provider, e);
                continue;
            }
        };
        if let Some(result) = search_result_from_raw(raw, &provider) {
            results.push(result);
        }
    }
    Ok(results)
}

/// a script's result with everything it left out read from the title.
fn search_result_from_raw(raw: RawSearchResult, provider: &str) -> Option<SearchResult> {
    let title = html_unescape_impl(raw.title.trim());
    if title.is_empty() {
        return None;
    }
    let hash = raw
        .info_hash
        .map(|h| h.trim().to_lowercase())
        .filter(|h| h.len() >= 32 && h.chars().all(|c| c.is_ascii_alphanumeric()));
    let magnet_link = match (raw.magnet_link.filter(|m| m.starts_with("magnet:")), &hash) {
        (Some(link), _) => link,
        (None, Some(hash)) => magnet_from_hash(hash, &title),
        (None, None) => return None,
    };
    let info_hash = hash.or_else(|| magnet::extract_info_hash(&magnet_link));

    let mut release = parse_release(&title);
    let positive = |v: Option<i64>| v.filter(|v| *v > 0).map(|v| v as u32);
    if let Some(season) = positive(raw.season) {
        release.season = Some(season);
    }
    if let Some(episode) = positive(raw.episode) {
        release.episode = Some(episode);
    }
    if let Some(is_batch) = raw.is_batch {
        release.is_batch = is_batch;
    }
    if let Some(resolution) = raw.quality.as_deref().and_then(normalize_resolution) {
        release.resolution = Some(resolution);
    }
    release.video_codec = release.video_codec.or(raw.encode);
    release.audio_codec = release.audio_codec.or(raw.audio_codec);
    if let Some(subs) = raw.subtitles.as_deref().and_then(Subtitles::parse) {
        // a tracker's own category beats a guess from the name, except burned in subtitles
        if release.subtitles != Some(Subtitles::Hardcoded) {
            release.subtitles = Some(subs);
        }
    }
    for lang in raw.languages.unwrap_or_default() {
        if !release.languages.contains(&lang) {
            release.languages.push(lang);
        }
    }
    if let Some(hdr) = raw.hdr.filter(|h| !h.is_empty()) {
        release.hdr = hdr;
    }
    if raw.group.is_some() {
        release.group = raw.group;
    }

    let size_bytes = raw.size_bytes.filter(|b| *b > 0).map(|b| b as u64);
    let size = match (raw.size.filter(|s| !s.trim().is_empty()), size_bytes) {
        (Some(size), _) => size,
        (None, Some(bytes)) => format_size_impl(bytes as i64),
        (None, None) => "Unknown".to_string(),
    };
    let uploaded = raw.uploaded.and_then(|d| {
        if let Ok(n) = d.as_int() {
            return Some(n);
        }
        parse_date_impl(&d.into_string().ok()?)
    });

    Some(SearchResult {
        size_bytes: size_bytes.unwrap_or_else(|| parse_size(&size)),
        size,
        seeds: raw.seeds.unwrap_or(0).max(0) as u32,
        peers: raw.peers.unwrap_or(0).max(0) as u32,
        magnet_link,
        torrent_url: raw
            .torrent_url
            .map(|u| u.trim().to_string())
            .filter(|u| u.starts_with("https://") || u.starts_with("http://")),
        info_hash,
        provider: provider.to_string(),
        providers: vec![provider.to_string()],
        uploaded: uploaded.filter(|t| *t > 0),
        file_count: positive(raw.file_count),
        trusted: raw.trusted.unwrap_or(false),
        release,
        title,
        ..Default::default()
    })
}

pub struct SubtitleFetchContext {
    pub tmdb_id: String,
    /// the movie's or show's imdb id ("tt..."), not the episode's
    pub imdb_id: Option<String>,
    pub media_type: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
}

#[derive(Debug, Deserialize)]
struct RawSubtitle {
    url: String,
    #[serde(default)]
    id: Option<String>,
    #[serde(default)]
    language: Option<String>,
    #[serde(default)]
    lang: Option<String>,
    #[serde(default)]
    display: Option<String>,
    #[serde(default)]
    name: Option<String>,
    #[serde(default)]
    release_name: Option<String>,
    #[serde(default)]
    is_hearing_impaired: Option<bool>,
}

/// Execute a subtitle extension's `fetch_subtitles(ctx)`. Blocking — call
/// from `spawn_blocking`.
pub fn run_subtitle_fetch(
    ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    ctx: &SubtitleFetchContext,
) -> Result<Vec<Subtitle>, String> {
    let source_name = manifest
        .subtitle_source_name
        .clone()
        .unwrap_or_else(|| manifest.name.clone());

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("tmdb_id".into(), ctx.tmdb_id.clone().into());
    ctx_map.insert("imdb_id".into(), opt_string_to_dynamic(ctx.imdb_id.clone()));
    ctx_map.insert("media_type".into(), ctx.media_type.clone().into());
    ctx_map.insert("season".into(), opt_u32_to_dynamic(ctx.season));
    ctx_map.insert("episode".into(), opt_u32_to_dynamic(ctx.episode));
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let array = call_entry_point(source, "fetch_subtitles", ctx_map)?;

    let mut results = Vec::new();
    for (i, item) in array.into_iter().enumerate() {
        let raw: RawSubtitle = match rhai::serde::from_dynamic(&item) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("[extension {}] skipping invalid subtitle: {}", ext_id, e);
                continue;
            }
        };
        if raw.url.is_empty() {
            continue;
        }
        let lang = raw.lang.or_else(|| raw.language.clone()).unwrap_or_default();
        let language = raw.language.unwrap_or_else(|| lang.clone());
        let hi = raw.is_hearing_impaired.unwrap_or(false);
        let display = raw.display.unwrap_or_else(|| {
            if language.is_empty() {
                lang.clone()
            } else {
                language.clone()
            }
        });
        let name = raw.name.unwrap_or_else(|| {
            if hi {
                format!("{} (HI)", display)
            } else {
                display.clone()
            }
        });
        results.push(Subtitle {
            id: raw.id.unwrap_or_else(|| format!("{}-{}", ext_id, i)),
            language,
            lang,
            display,
            url: raw.url,
            is_hearing_impaired: hi,
            source: source_name.clone(),
            name,
            release_name: raw.release_name,
        });
    }
    Ok(results)
}

fn debrid_service_name(manifest: &ExtensionManifest) -> String {
    manifest
        .debrid_name
        .clone()
        .unwrap_or_else(|| manifest.name.clone())
}

pub struct DebridListContext {
    pub magnet: String,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub media_type: Option<String>,
}

/// A file inside a debrid torrent, as reported by the extension's
/// `list_files(ctx)`. Shaped to feed Magnolia's existing (torrent) file
/// selector: `index` is the id the extension wants back in `resolve(ctx)`.
#[derive(Debug, Clone, Serialize)]
pub struct DebridFile {
    pub index: i64,
    pub name: String,
    pub size: u64,
    pub path: String,
}

#[derive(Debug, Deserialize)]
struct RawDebridFile {
    id: i64,
    name: String,
    #[serde(default)]
    size: Option<i64>,
    #[serde(default)]
    path: Option<String>,
}

/// Execute a debrid extension's `list_files(ctx)`: given a magnet, return the
/// files in that torrent. Magnolia runs its own automatic/manual file selection
/// over this list — the script must NOT pick a file itself. Blocking — call
/// from `spawn_blocking`.
pub fn run_debrid_list_files(
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    ctx: &DebridListContext,
) -> Result<Vec<DebridFile>, String> {
    let service = debrid_service_name(manifest);

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("magnet".into(), ctx.magnet.clone().into());
    ctx_map.insert("season".into(), opt_u32_to_dynamic(ctx.season));
    ctx_map.insert("episode".into(), opt_u32_to_dynamic(ctx.episode));
    ctx_map.insert(
        "media_type".into(),
        opt_string_to_dynamic(ctx.media_type.clone()),
    );
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let array = call_entry_point(source, "list_files", ctx_map)
        .map_err(|e| format!("[{}] {}", service, e))?;

    let mut files = Vec::new();
    for item in array {
        let raw: RawDebridFile = match rhai::serde::from_dynamic(&item) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("[debrid {}] skipping invalid file entry: {}", service, e);
                continue;
            }
        };
        if raw.name.is_empty() {
            continue;
        }
        let path = raw.path.unwrap_or_else(|| raw.name.clone());
        files.push(DebridFile {
            index: raw.id,
            size: raw.size.unwrap_or(0).max(0) as u64,
            name: raw.name,
            path,
        });
    }
    Ok(files)
}

pub struct DebridResolveContext {
    pub magnet: String,
    /// The id (from `list_files`) of the file Magnolia's selection chose.
    pub file_id: Option<i64>,
    pub file_name: Option<String>,
    pub season: Option<u32>,
    pub episode: Option<u32>,
    pub episode_title: Option<String>,
    pub media_type: Option<String>,
}

#[derive(Debug, Deserialize)]
struct RawDebridStream {
    url: String,
}

/// Execute a debrid extension's `resolve(ctx)`, which turns the file Magnolia
/// already selected (`ctx.file_id`) into a directly-playable HTTP URL. The
/// script may return either a bare URL string or a map `#{ url: "..." }`.
/// Blocking — call from `spawn_blocking`.
pub fn run_debrid_resolve(
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    ctx: &DebridResolveContext,
) -> Result<String, String> {
    let service = debrid_service_name(manifest);

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("magnet".into(), ctx.magnet.clone().into());
    ctx_map.insert(
        "file_id".into(),
        match ctx.file_id {
            Some(i) => Dynamic::from_int(i),
            None => Dynamic::UNIT,
        },
    );
    ctx_map.insert("file_name".into(), opt_string_to_dynamic(ctx.file_name.clone()));
    ctx_map.insert("season".into(), opt_u32_to_dynamic(ctx.season));
    ctx_map.insert("episode".into(), opt_u32_to_dynamic(ctx.episode));
    ctx_map.insert(
        "episode_title".into(),
        opt_string_to_dynamic(ctx.episode_title.clone()),
    );
    ctx_map.insert(
        "torrent_name".into(),
        opt_string_to_dynamic(magnet::display_name(&ctx.magnet)),
    );
    ctx_map.insert(
        "media_type".into(),
        opt_string_to_dynamic(ctx.media_type.clone()),
    );
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let ast = compiled(source)?;
    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "resolve", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] resolve() failed: {}", service, e))?;

    // Accept a bare URL string or a map with a `url` field.
    let url = if result.is_string() {
        result.into_string().unwrap_or_default()
    } else {
        let raw: RawDebridStream = rhai::serde::from_dynamic(&result)
            .map_err(|e| format!("[{}] resolve() must return a url string or #{{ url }}: {}", service, e))?;
        raw.url
    };

    let url = url.trim().to_string();
    if !url.starts_with("http://") && !url.starts_with("https://") {
        return Err(format!(
            "[{}] resolve() returned an invalid stream url: '{}'",
            service, url
        ));
    }
    Ok(url)
}

// ── Catalog extensions ───────────────────────────────────────────────────────

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogRowDef {
    pub id: String,
    pub ext_id: String,
    pub catalog_name: String,
    pub title: String,
    #[serde(default)]
    pub media_type: Option<String>,
    #[serde(default)]
    pub accent_color: Option<String>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct CatalogPage {
    pub results: Vec<serde_json::Value>,
    pub total_pages: u32,
}

#[derive(Debug, Deserialize)]
struct RawCatalogRow {
    id: String,
    title: String,
    #[serde(default)]
    media_type: Option<String>,
    #[serde(default)]
    accent_color: Option<String>,
}

fn catalog_display_name(manifest: &ExtensionManifest) -> String {
    manifest
        .catalog_name
        .clone()
        .unwrap_or_else(|| manifest.name.clone())
}

fn ast_has_fn(ast: &rhai::AST, name: &str) -> bool {
    ast.iter_functions().any(|f| f.name == name)
}

/// Deterministic non-TMDB 32-bit ID in `[0x8000_0000, 0xFFFF_FFFF]` so custom
/// catalog items work seamlessly with watch history, My List, saved progress,
/// and torrent selections without colliding with real TMDB IDs.
fn deterministic_catalog_id(ext_id: &str, raw_id: &str) -> u32 {
    let mut hash: u32 = 0x811c_9dc5;
    for b in ext_id.bytes().chain([b':']).chain(raw_id.bytes()) {
        hash ^= b as u32;
        hash = hash.wrapping_mul(0x0100_0193);
    }
    0x8000_0000 | (hash & 0x7FFF_FFFF)
}

fn json_str_field(obj: &serde_json::Map<String, serde_json::Value>, keys: &[&str]) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            match v {
                serde_json::Value::String(s) if !s.trim().is_empty() => return Some(s.trim().to_string()),
                serde_json::Value::Number(n) => return Some(n.to_string()),
                _ => {}
            }
        }
    }
    None
}

fn normalize_media_type(raw: Option<&str>, fallback: Option<&str>) -> String {
    let candidate = raw.or(fallback).unwrap_or("movie").trim().to_lowercase();
    match candidate.as_str() {
        "tv" | "series" | "show" | "anime" | "tvshow" => "tv".to_string(),
        _ => "movie".to_string(),
    }
}

fn normalize_genres(val: &serde_json::Value) -> Option<serde_json::Value> {
    let arr = val.as_array()?;
    let out: Vec<serde_json::Value> = arr
        .iter()
        .filter_map(|g| match g {
            serde_json::Value::Object(m) if m.get("name").and_then(|v| v.as_str()).is_some() => {
                Some(serde_json::Value::Object(m.clone()))
            }
            serde_json::Value::String(s) if !s.trim().is_empty() => {
                Some(serde_json::json!({ "id": 0, "name": s.trim() }))
            }
            _ => None,
        })
        .collect();
    Some(serde_json::Value::Array(out))
}

fn normalize_catalog_item(
    ext_id: &str,
    catalog_name: &str,
    value: serde_json::Value,
    fallback_media_type: Option<&str>,
) -> Option<serde_json::Value> {
    let mut obj = match value {
        serde_json::Value::Object(m) => m,
        _ => return None,
    };

    let title = json_str_field(&obj, &["title", "name"])?;
    let raw_id = json_str_field(&obj, &["catalog_item_id", "id", "imdb_id", "tmdb_id"])
        .unwrap_or_else(|| title.clone());

    let tmdb_id = obj
        .get("tmdb_id")
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.trim().parse::<u64>().ok()))
        })
        .and_then(|n| u32::try_from(n).ok())
        .filter(|&n| n > 0)
        .or_else(|| {
            let lower = raw_id.trim().to_ascii_lowercase();
            let rest = lower
                .strip_prefix("tmdb:")
                .or_else(|| lower.strip_prefix("tmdb-"))?;
            rest.split(':')
                .next()
                .and_then(|digits| digits.trim().parse::<u32>().ok())
                .filter(|&n| n > 0)
        });

    let numeric_id = tmdb_id.unwrap_or_else(|| deterministic_catalog_id(ext_id, &raw_id));

    let media_type = normalize_media_type(
        obj.get("media_type")
            .or_else(|| obj.get("type"))
            .and_then(|v| v.as_str()),
        fallback_media_type,
    );

    obj.insert("id".into(), serde_json::json!(numeric_id));
    obj.insert("media_type".into(), serde_json::json!(media_type));
    obj.insert("catalog_id".into(), serde_json::json!(ext_id));
    obj.insert("catalog_name".into(), serde_json::json!(catalog_name));
    obj.insert("catalog_item_id".into(), serde_json::json!(raw_id));
    if let Some(tid) = tmdb_id {
        obj.insert("tmdb_id".into(), serde_json::json!(tid));
    }

    // Ensure both title and name are populated for movie & tv components.
    if !obj.contains_key("title") {
        obj.insert("title".into(), serde_json::json!(title));
    }
    if !obj.contains_key("name") {
        obj.insert("name".into(), serde_json::json!(title));
    }

    // Friendly aliases for images, overview, year, rating, and imdb_id.
    if !obj.contains_key("poster_path") {
        if let Some(p) = json_str_field(&obj, &["poster", "image", "cover"]) {
            obj.insert("poster_path".into(), serde_json::json!(p));
        }
    }
    if !obj.contains_key("backdrop_path") {
        if let Some(b) = json_str_field(&obj, &["backdrop", "banner", "background"]) {
            obj.insert("backdrop_path".into(), serde_json::json!(b));
        }
    }
    if !obj.contains_key("overview") {
        if let Some(desc) = json_str_field(&obj, &["description", "synopsis"]) {
            obj.insert("overview".into(), serde_json::json!(desc));
        }
    }
    if !obj.contains_key("vote_average") {
        if let Some(rating) = obj.get("rating").and_then(|v| v.as_f64()) {
            obj.insert("vote_average".into(), serde_json::json!(rating));
        }
    }
    if !obj.contains_key("release_date") && !obj.contains_key("first_air_date") {
        if let Some(year) = json_str_field(&obj, &["year"]) {
            let date = if year.len() == 4 {
                format!("{}-01-01", year)
            } else {
                year
            };
            let key = if media_type == "tv" {
                "first_air_date"
            } else {
                "release_date"
            };
            obj.insert(key.into(), serde_json::json!(date));
        }
    }
    if let Some(imdb) = json_str_field(&obj, &["imdb_id"]) {
        obj.insert("imdb_id".into(), serde_json::json!(imdb));
    } else if let Some(imdb) = obj
        .get("external_ids")
        .and_then(|v| v.get("imdb_id"))
        .and_then(|v| v.as_str())
        .filter(|s| !s.trim().is_empty())
        .map(|s| s.trim().to_string())
    {
        obj.insert("imdb_id".into(), serde_json::json!(imdb));
    } else {
        let candidate = raw_id.split(':').next().unwrap_or(&raw_id).trim();
        let lower = candidate.to_ascii_lowercase();
        if lower.starts_with("tt")
            && lower.len() >= 6
            && lower[2..].chars().all(|c| c.is_ascii_digit())
        {
            obj.insert("imdb_id".into(), serde_json::json!(lower));
        }
    }

    if let Some(genres) = obj.get("genres").and_then(normalize_genres) {
        obj.insert("genres".into(), genres);
    }

    // Normalize nested recommendations / similar lists if present in details.
    for key in ["recommendations", "similar"] {
        if let Some(nested) = obj.get(key).cloned() {
            let items = if let Some(arr) = nested.as_array() {
                Some(arr.clone())
            } else {
                nested.get("results").and_then(|v| v.as_array()).cloned()
            };
            if let Some(arr) = items {
                let norm: Vec<serde_json::Value> = arr
                    .into_iter()
                    .filter_map(|item| {
                        normalize_catalog_item(ext_id, catalog_name, item, Some(&media_type))
                    })
                    .collect();
                obj.insert(key.into(), serde_json::json!({ "results": norm }));
            }
        }
    }

    // Normalize seasons list in TV details so episode counts & season numbers are clean.
    if let Some(seasons) = obj.get("seasons").and_then(|v| v.as_array()).cloned() {
        let norm_seasons: Vec<serde_json::Value> = seasons
            .into_iter()
            .enumerate()
            .filter_map(|(i, s)| {
                let mut m = s.as_object()?.clone();
                let snum = m
                    .get("season_number")
                    .or_else(|| m.get("season"))
                    .or_else(|| m.get("number"))
                    .and_then(|v| v.as_u64())
                    .unwrap_or((i + 1) as u64);
                m.insert("season_number".into(), serde_json::json!(snum));
                if !m.contains_key("name") {
                    m.insert("name".into(), serde_json::json!(format!("Season {}", snum)));
                }
                if !m.contains_key("poster_path") {
                    if let Some(p) = json_str_field(&m, &["poster", "image"]) {
                        m.insert("poster_path".into(), serde_json::json!(p));
                    }
                }
                Some(serde_json::Value::Object(m))
            })
            .collect();
        if !obj.contains_key("number_of_seasons") {
            let count = norm_seasons
                .iter()
                .filter(|s| s.get("season_number").and_then(|v| v.as_u64()).unwrap_or(0) > 0)
                .count();
            obj.insert("number_of_seasons".into(), serde_json::json!(count));
        }
        obj.insert("seasons".into(), serde_json::Value::Array(norm_seasons));
    }

    Some(serde_json::Value::Object(obj))
}

fn parse_catalog_page(
    ext_id: &str,
    catalog_name: &str,
    result: Dynamic,
    fallback_media_type: Option<&str>,
) -> Result<CatalogPage, String> {
    let val: serde_json::Value = rhai::serde::from_dynamic(&result)
        .map_err(|e| format!("failed to decode catalog result: {}", e))?;

    let (raw_items, total_pages) = match val {
        serde_json::Value::Array(arr) => (arr, 1),
        serde_json::Value::Object(mut map) => {
            let total = map
                .get("total_pages")
                .and_then(|v| v.as_u64())
                .map(|n| n.clamp(1, 500) as u32)
                .unwrap_or(1);
            let items = map
                .remove("results")
                .or_else(|| map.remove("items"))
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            (items, total)
        }
        serde_json::Value::Null => (Vec::new(), 1),
        other => {
            return Err(format!(
                "catalog function must return an array or #{{ results, total_pages }}, got {}",
                other
            ));
        }
    };

    let results = raw_items
        .into_iter()
        .filter_map(|item| normalize_catalog_item(ext_id, catalog_name, item, fallback_media_type))
        .collect();

    Ok(CatalogPage {
        results,
        total_pages,
    })
}

/// Execute a catalog extension's `get_home_rows(ctx)`. Returns an empty list if
/// the script does not define `get_home_rows`.
pub fn run_catalog_home_rows(
    ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
) -> Result<Vec<CatalogRowDef>, String> {
    let catalog_name = catalog_display_name(manifest);
    let ast = compiled(source)?;
    if !ast_has_fn(&ast, "get_home_rows") {
        return Ok(Vec::new());
    }

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "get_home_rows", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] get_home_rows() failed: {}", catalog_name, e))?;

    let array = result.into_array().map_err(|t| {
        format!(
            "[{}] get_home_rows() must return an array, got {}",
            catalog_name, t
        )
    })?;

    let mut rows = Vec::new();
    for item in array {
        let raw: RawCatalogRow = match rhai::serde::from_dynamic(&item) {
            Ok(r) => r,
            Err(e) => {
                log::warn!("[catalog {}] skipping invalid row def: {}", catalog_name, e);
                continue;
            }
        };
        if raw.id.trim().is_empty() || raw.title.trim().is_empty() {
            continue;
        }
        rows.push(CatalogRowDef {
            id: raw.id,
            ext_id: ext_id.to_string(),
            catalog_name: catalog_name.clone(),
            title: raw.title,
            media_type: raw.media_type,
            accent_color: raw.accent_color,
        });
    }
    Ok(rows)
}

/// Execute a catalog extension's `get_row_items(ctx)` for a specific home row.
pub fn run_catalog_row_items(
    ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    row_id: &str,
    page: u32,
) -> Result<CatalogPage, String> {
    let catalog_name = catalog_display_name(manifest);
    let ast = compiled(source)?;
    if !ast_has_fn(&ast, "get_row_items") {
        return Ok(CatalogPage {
            results: Vec::new(),
            total_pages: 1,
        });
    }

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("row_id".into(), row_id.to_string().into());
    ctx_map.insert("page".into(), Dynamic::from_int(page.max(1) as i64));
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "get_row_items", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] get_row_items() failed: {}", catalog_name, e))?;

    parse_catalog_page(ext_id, &catalog_name, result, None)
        .map_err(|e| format!("[{}] {}", catalog_name, e))
}

/// Execute a catalog extension's `search(ctx)`. Returns an empty page if the
/// script does not define `search`.
pub fn run_catalog_search(
    ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    query: &str,
    page: u32,
) -> Result<CatalogPage, String> {
    let catalog_name = catalog_display_name(manifest);
    let ast = compiled(source)?;
    if !ast_has_fn(&ast, "search") {
        return Ok(CatalogPage {
            results: Vec::new(),
            total_pages: 1,
        });
    }

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("query".into(), query.to_string().into());
    ctx_map.insert("page".into(), Dynamic::from_int(page.max(1) as i64));
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "search", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] search() failed: {}", catalog_name, e))?;

    parse_catalog_page(ext_id, &catalog_name, result, None)
        .map_err(|e| format!("[{}] {}", catalog_name, e))
}

/// Execute a catalog extension's `get_details(ctx)` if defined.
pub fn run_catalog_details(
    ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    item_id: &str,
    media_type: &str,
) -> Result<Option<serde_json::Value>, String> {
    let catalog_name = catalog_display_name(manifest);
    let ast = compiled(source)?;
    if !ast_has_fn(&ast, "get_details") {
        return Ok(None);
    }

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("id".into(), item_id.to_string().into());
    ctx_map.insert("media_type".into(), media_type.to_string().into());
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "get_details", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] get_details() failed: {}", catalog_name, e))?;

    if result.is_unit() {
        return Ok(None);
    }

    let val: serde_json::Value = rhai::serde::from_dynamic(&result)
        .map_err(|e| format!("[{}] get_details() decode error: {}", catalog_name, e))?;
    if val.is_null() {
        return Ok(None);
    }

    Ok(normalize_catalog_item(
        ext_id,
        &catalog_name,
        val,
        Some(media_type),
    ))
}

/// Execute a catalog extension's `get_season(ctx)` if defined.
pub fn run_catalog_season(
    _ext_id: &str,
    source: &str,
    manifest: &ExtensionManifest,
    field_values: &HashMap<String, String>,
    item_id: &str,
    season: u32,
) -> Result<Option<serde_json::Value>, String> {
    let catalog_name = catalog_display_name(manifest);
    let ast = compiled(source)?;
    if !ast_has_fn(&ast, "get_season") {
        return Ok(None);
    }

    let mut ctx_map = RhaiMap::new();
    ctx_map.insert("id".into(), item_id.to_string().into());
    ctx_map.insert("season".into(), Dynamic::from_int(season as i64));
    ctx_map.insert(
        "fields".into(),
        Dynamic::from_map(build_fields_map(&manifest.fields, field_values)),
    );

    let mut scope = Scope::new();
    let result: Dynamic = shared_engine()
        .call_fn(&mut scope, &ast, "get_season", (Dynamic::from_map(ctx_map),))
        .map_err(|e| format!("[{}] get_season() failed: {}", catalog_name, e))?;

    if result.is_unit() {
        return Ok(None);
    }

    let val: serde_json::Value = rhai::serde::from_dynamic(&result)
        .map_err(|e| format!("[{}] get_season() decode error: {}", catalog_name, e))?;
    if val.is_null() {
        return Ok(None);
    }

    let (season_number, raw_episodes) = match val {
        serde_json::Value::Array(arr) => (season, arr),
        serde_json::Value::Object(mut m) => {
            let snum = m
                .get("season_number")
                .or_else(|| m.get("season"))
                .and_then(|v| v.as_u64())
                .map(|n| n as u32)
                .unwrap_or(season);
            let eps = m
                .remove("episodes")
                .and_then(|v| v.as_array().cloned())
                .unwrap_or_default();
            (snum, eps)
        }
        _ => return Ok(None),
    };

    let episodes: Vec<serde_json::Value> = raw_episodes
        .into_iter()
        .enumerate()
        .filter_map(|(i, ep)| {
            let mut m = ep.as_object()?.clone();
            let ep_num = m
                .get("episode_number")
                .or_else(|| m.get("episode"))
                .or_else(|| m.get("number"))
                .and_then(|v| v.as_u64())
                .unwrap_or((i + 1) as u64);
            m.insert("episode_number".into(), serde_json::json!(ep_num));
            m.insert("season_number".into(), serde_json::json!(season_number));
            if !m.contains_key("name") {
                let name = json_str_field(&m, &["title"])
                    .unwrap_or_else(|| format!("Episode {}", ep_num));
                m.insert("name".into(), serde_json::json!(name));
            }
            if !m.contains_key("overview") {
                if let Some(desc) = json_str_field(&m, &["description", "synopsis"]) {
                    m.insert("overview".into(), serde_json::json!(desc));
                }
            }
            if !m.contains_key("still_path") {
                if let Some(img) = json_str_field(&m, &["thumbnail", "image", "still"]) {
                    m.insert("still_path".into(), serde_json::json!(img));
                }
            }
            if !m.contains_key("vote_average") {
                if let Some(r) = m.get("rating").and_then(|v| v.as_f64()) {
                    m.insert("vote_average".into(), serde_json::json!(r));
                }
            }
            Some(serde_json::Value::Object(m))
        })
        .collect();

    Ok(Some(serde_json::json!({
        "season_number": season_number,
        "episodes": episodes,
    })))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn dates_parse_in_tracker_formats() {
        assert_eq!(parse_date_impl("Sat, 17 Oct 2026 15:42:41 -0000"), Some(1792251761));
        assert_eq!(parse_date_impl("17 Oct 2026 17:42:41 +0200"), Some(1792251761));
        assert_eq!(parse_date_impl("2026-10-17 15:42:41"), Some(1792251761));
        assert_eq!(parse_date_impl("1774118449"), Some(1774118449));
        assert_eq!(parse_date_impl("yesterday"), None);
    }

    #[test]
    fn results_from_a_bare_info_hash_get_a_magnet() {
        let raw: RawSearchResult = serde_json::from_value(serde_json::json!({
            "title": "Show S01E02 1080p",
            "info_hash": "0123456789ABCDEF0123456789ABCDEF01234567",
            "size_bytes": 1048576,
            "seeds": 3,
            "subtitles": "english",
            "file_count": 1,
            "trusted": true,
        }))
        .unwrap();
        let r = search_result_from_raw(raw, "Test").unwrap();
        assert!(r.magnet_link.starts_with("magnet:?xt=urn:btih:0123456789abcdef"));
        assert_eq!(r.info_hash.as_deref(), Some("0123456789abcdef0123456789abcdef01234567"));
        assert_eq!(r.release.episode, Some(2));
        assert_eq!(r.release.subtitles, Some(Subtitles::English));
        assert_eq!(r.size, "1.00 MB");
        assert_eq!(r.providers, vec!["Test"]);
    }

    #[test]
    fn catalog_extension_rows_search_details_and_season() {
        let script = r##"
            fn manifest() {
                #{
                    name: "Test Catalog",
                    version: "1.0.0",
                    type: "catalog",
                    catalog_name: "Test Catalog",
                    fields: []
                }
            }
            fn get_home_rows(ctx) {
                [#{ id: "featured", title: "Featured", media_type: "tv", accent_color: "#ff00aa" }]
            }
            fn get_row_items(ctx) {
                #{
                    total_pages: 2,
                    results: [
                        #{
                            id: "tt0903747",
                            title: "Breaking Bad",
                            media_type: "series",
                            poster: "https://example.com/bb.jpg",
                            year: 2008,
                            rating: 9.5,
                            imdb_id: "tt0903747",
                        }
                    ]
                }
            }
            fn search(ctx) {
                [#{ id: "m1", title: ctx.query, media_type: "movie", tmdb_id: 550 }]
            }
            fn get_details(ctx) {
                #{
                    id: ctx.id,
                    title: "Breaking Bad",
                    media_type: "tv",
                    description: "Chemistry teacher",
                    genres: ["Drama", "Crime"],
                    seasons: [#{ season: 1, episode_count: 7 }]
                }
            }
            fn get_season(ctx) {
                [#{ episode: 1, title: "Pilot", thumbnail: "https://example.com/ep1.jpg" }]
            }
        "##;

        let manifest = parse_manifest(script).unwrap();
        assert_eq!(manifest.ext_type, "catalog");

        let rows = run_catalog_home_rows("test-catalog", script, &manifest, &HashMap::new()).unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].id, "featured");

        let page = run_catalog_row_items("test-catalog", script, &manifest, &HashMap::new(), "featured", 1).unwrap();
        assert_eq!(page.total_pages, 2);
        assert_eq!(page.results.len(), 1);
        let item = &page.results[0];
        assert_eq!(item["media_type"], "tv");
        assert_eq!(item["catalog_id"], "test-catalog");
        assert_eq!(item["catalog_item_id"], "tt0903747");
        assert_eq!(item["poster_path"], "https://example.com/bb.jpg");
        assert_eq!(item["first_air_date"], "2008-01-01");
        assert!(item["id"].as_u64().unwrap() >= 0x8000_0000);

        let search_page = run_catalog_search("test-catalog", script, &manifest, &HashMap::new(), "Fight Club", 1).unwrap();
        assert_eq!(search_page.results[0]["id"], 550);
        assert_eq!(search_page.results[0]["tmdb_id"], 550);

        let details = run_catalog_details("test-catalog", script, &manifest, &HashMap::new(), "tt0903747", "tv")
            .unwrap()
            .unwrap();
        assert_eq!(details["overview"], "Chemistry teacher");
        assert_eq!(details["genres"][0]["name"], "Drama");
        assert_eq!(details["seasons"][0]["season_number"], 1);
        assert_eq!(details["number_of_seasons"], 1);

        let season = run_catalog_season("test-catalog", script, &manifest, &HashMap::new(), "tt0903747", 1)
            .unwrap()
            .unwrap();
        assert_eq!(season["season_number"], 1);
        assert_eq!(season["episodes"][0]["name"], "Pilot");
        assert_eq!(season["episodes"][0]["still_path"], "https://example.com/ep1.jpg");

        let bare_ids = parse_catalog_page(
            "test-catalog",
            "Test Catalog",
            rhai::serde::to_dynamic(&serde_json::json!([
                { "id": "tt0903747", "title": "Breaking Bad", "media_type": "tv" },
                { "id": "tmdb:550", "title": "Fight Club", "media_type": "movie" }
            ]))
            .unwrap(),
            None,
        )
        .unwrap();
        assert_eq!(bare_ids.results[0]["imdb_id"], "tt0903747");
        assert_eq!(bare_ids.results[1]["tmdb_id"], 550);
        assert_eq!(bare_ids.results[1]["id"], 550);
    }

    #[test]
    fn pick_debrid_file_matches_vysetv_behavior() {
        let script = r##"
            fn manifest() {
                #{
                    name: "Stub Debrid",
                    version: "1.0.0",
                    type: "debrid",
                    debrid_name: "Stub",
                    fields: []
                }
            }
            fn resolve(ctx) {
                let files = [
                    #{ id: 10, name: "Show/Sample/Show.S01E05.sample.mkv", short_name: "Show.S01E05.sample.mkv", size: 10485760 },
                    #{ id: 11, name: "Show/Season 01/05 - Pilot.mkv", short_name: "05 - Pilot.mkv", size: 900000000 },
                    #{ id: 12, name: "Show/Season 02/05 - Return.mkv", short_name: "05 - Return.mkv", size: 950000000 },
                    #{ id: 13, name: "Movie/Sample/sample.mkv", short_name: "sample.mkv", size: 15000000 },
                    #{ id: 14, name: "Movie/Feature.Film.2024.mkv", short_name: "Feature.Film.2024.mkv", size: 4000000000 }
                ];
                let id = pick_debrid_file(files, #{
                    file_id: ctx.file_id,
                    file_name: ctx.file_name,
                    season: ctx.season,
                    episode: ctx.episode,
                    episode_title: ctx.episode_title,
                    torrent_name: ctx.torrent_name,
                    media_type: ctx.media_type
                });
                "https://example.com/stream/" + id
            }
        "##;

        let manifest = parse_manifest(script).unwrap();

        // Stale/wrong file_id=10 (sample) or 11 (S01) self-heals to id 12 for S02E05
        let url = run_debrid_resolve(
            script,
            &manifest,
            &HashMap::new(),
            &DebridResolveContext {
                magnet: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
                file_id: Some(11),
                file_name: None,
                season: Some(2),
                episode: Some(5),
                episode_title: None,
                media_type: Some("tv".to_string()),
            },
        )
        .unwrap();
        assert_eq!(url, "https://example.com/stream/12");

        // Saved file_name overrides stale file_id
        let url = run_debrid_resolve(
            script,
            &manifest,
            &HashMap::new(),
            &DebridResolveContext {
                magnet: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
                file_id: Some(12),
                file_name: Some("Show/Season 01/05 - Pilot.mkv".to_string()),
                season: Some(1),
                episode: Some(5),
                episode_title: None,
                media_type: Some("tv".to_string()),
            },
        )
        .unwrap();
        assert_eq!(url, "https://example.com/stream/11");

        // Movie ignores sample file_id=13 and picks largest real feature file 14
        let url = run_debrid_resolve(
            script,
            &manifest,
            &HashMap::new(),
            &DebridResolveContext {
                magnet: "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567".to_string(),
                file_id: Some(13),
                file_name: None,
                season: None,
                episode: None,
                episode_title: None,
                media_type: Some("movie".to_string()),
            },
        )
        .unwrap();
        assert_eq!(url, "https://example.com/stream/14");
    }

    #[test]
    fn bundled_torbox_script_compiles_cleanly() {
        let src = include_str!("../../extensions/torbox.rhai");
        let manifest = parse_manifest(src).unwrap();
        assert_eq!(manifest.ext_type, "debrid");
        assert!(compiled(src).is_ok());
    }

    #[test]
    fn torbox_list_files_and_resolve_end_to_end() {
        use std::io::{Read, Write};
        use std::net::TcpListener;
        use std::sync::atomic::{AtomicBool, Ordering};
        use std::sync::Arc;

        let listener = TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap();
        let fail_create_with_active_limit = Arc::new(AtomicBool::new(false));
        let fail_flag = Arc::clone(&fail_create_with_active_limit);
        let done = Arc::new(AtomicBool::new(false));
        let done_flag = Arc::clone(&done);

        listener.set_nonblocking(true).unwrap();
        let handle = std::thread::spawn(move || {
            let files_json = serde_json::json!([
                {
                    "id": 0,
                    "name": "The.Office.S01/Sample/sample.mkv",
                    "short_name": "sample.mkv",
                    "size": 12_000_000_i64
                },
                {
                    "id": 1,
                    "name": "The.Office.S01/The.Office.S01E01.mkv",
                    "short_name": "The.Office.S01E01.mkv",
                    "size": 850_000_000_i64
                },
                {
                    "id": 2,
                    "name": "The.Office.S01/The.Office.S01E02.mkv",
                    "short_name": "The.Office.S01E02.mkv",
                    "size": 870_000_000_i64
                }
            ]);
            let torrent_obj = serde_json::json!({
                "id": 777,
                "hash": "0123456789abcdef0123456789abcdef01234567",
                "name": "The.Office.S01.1080p",
                "active": true,
                "download_present": true,
                "download_finished": true,
                "download_state": "cached",
                "files": files_json,
            });

            while !done_flag.load(Ordering::Relaxed) {
                match listener.accept() {
                    Ok((mut stream, _)) => {
                        let _ = stream.set_read_timeout(Some(std::time::Duration::from_secs(2)));
                        let mut buf = [0u8; 8192];
                        let n = stream.read(&mut buf).unwrap_or(0);
                        let req = String::from_utf8_lossy(&buf[..n]);
                        let first_line = req.lines().next().unwrap_or("");
                        let lower_req = req.to_ascii_lowercase();

                        let (status, body) = if first_line.starts_with("POST /torrents/createtorrent") {
                            assert!(
                                lower_req.contains("authorization: bearer test-secret-key"),
                                "missing trimmed Bearer auth header in request: {}",
                                req
                            );
                            if fail_flag.load(Ordering::Relaxed) {
                                (
                                    "400 Bad Request",
                                    serde_json::json!({
                                        "success": false,
                                        "error": "ACTIVE_LIMIT",
                                        "detail": "Active slot limit reached."
                                    })
                                    .to_string(),
                                )
                            } else {
                                (
                                    "200 OK",
                                    serde_json::json!({
                                        "success": true,
                                        "data": { "torrent_id": 777 }
                                    })
                                    .to_string(),
                                )
                            }
                        } else if first_line.starts_with("GET /torrents/mylist?id=777") {
                            (
                                "200 OK",
                                serde_json::json!({
                                    "success": true,
                                    "data": torrent_obj
                                })
                                .to_string(),
                            )
                        } else if first_line.starts_with("GET /torrents/mylist?bypass_cache=true") {
                            (
                                "200 OK",
                                serde_json::json!({
                                    "success": true,
                                    "data": [torrent_obj]
                                })
                                .to_string(),
                            )
                        } else if first_line.starts_with("GET /torrents/requestdl?") {
                            assert!(
                                first_line.contains("token=test-secret-key")
                                    && first_line.contains("torrent_id=777")
                                    && first_line.contains("file_id=2"),
                                "unexpected requestdl query: {}",
                                first_line
                            );
                            (
                                "200 OK",
                                serde_json::json!({
                                    "success": true,
                                    "data": "https://cdn.torbox.app/stream/s01e02.mkv"
                                })
                                .to_string(),
                            )
                        } else {
                            (
                                "404 Not Found",
                                serde_json::json!({ "success": false, "detail": "Not found" })
                                    .to_string(),
                            )
                        };

                        let resp = format!(
                            "HTTP/1.1 {}\r\nContent-Type: application/json\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{}",
                            status,
                            body.len(),
                            body
                        );
                        let _ = stream.write_all(resp.as_bytes());
                        let _ = stream.flush();
                    }
                    Err(ref e) if e.kind() == std::io::ErrorKind::WouldBlock => {
                        std::thread::sleep(std::time::Duration::from_millis(10));
                    }
                    Err(_) => break,
                }
            }
        });

        let script = include_str!("../../extensions/torbox.rhai")
            .replace("https://api.torbox.app/v1/api", &format!("http://{}", addr));
        let manifest = parse_manifest(&script).unwrap();
        let mut fields = HashMap::new();
        fields.insert("api_key".to_string(), "  test-secret-key  ".to_string());
        let magnet = "magnet:?xt=urn:btih:0123456789abcdef0123456789abcdef01234567&dn=The.Office.S01".to_string();

        let listed = run_debrid_list_files(
            &script,
            &manifest,
            &fields,
            &DebridListContext {
                magnet: magnet.clone(),
                season: Some(1),
                episode: Some(1),
                media_type: Some("tv".to_string()),
            },
        )
        .unwrap();
        assert_eq!(listed.len(), 3);
        assert_eq!(listed[1].index, 1);
        assert_eq!(listed[1].name, "The.Office.S01E01.mkv");
        assert_eq!(listed[1].path, "The.Office.S01/The.Office.S01E01.mkv");

        // Wrong/stale file_id=0 (pointing to sample.mkv) self-heals to file_id=2 for S01E02
        let url = run_debrid_resolve(
            &script,
            &manifest,
            &fields,
            &DebridResolveContext {
                magnet: magnet.clone(),
                file_id: Some(0),
                file_name: None,
                season: Some(1),
                episode: Some(2),
                episode_title: None,
                media_type: Some("tv".to_string()),
            },
        )
        .unwrap();
        assert_eq!(url, "https://cdn.torbox.app/stream/s01e02.mkv");

        // Active slot limit fallback via mylist works seamlessly too
        fail_create_with_active_limit.store(true, Ordering::Relaxed);
        let url_fallback = run_debrid_resolve(
            &script,
            &manifest,
            &fields,
            &DebridResolveContext {
                magnet,
                file_id: Some(0),
                file_name: None,
                season: Some(1),
                episode: Some(2),
                episode_title: None,
                media_type: Some("tv".to_string()),
            },
        )
        .unwrap();
        assert_eq!(url_fallback, "https://cdn.torbox.app/stream/s01e02.mkv");

        done.store(true, Ordering::Relaxed);
        let _ = handle.join();
    }
}
