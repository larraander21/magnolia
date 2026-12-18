fn manifest() {
    #{
        name: "TorBox",
        version: "1.2.1",
        author: "Magnolia",
        type: "debrid",
        debrid_name: "TorBox",
        fields: [
            #{
                key: "api_key",
                label: "API key",
                type: "text",
                hidden: true,
                placeholder: "Your TorBox API key",
            },
        ]
    }
}

fn api() { "https://api.torbox.app/v1/api" }

fn require_key(ctx) {
    let key = ctx.fields.api_key;
    if key == () || type_of(key) != "string" {
        throw "TorBox API key is not set — add it in Extensions → TorBox.";
    }
    key.trim();
    if key == "" {
        throw "TorBox API key is not set — add it in Extensions → TorBox.";
    }
    key
}

fn get_hash(magnet) {
    if magnet == () { return ""; }
    let h = info_hash(magnet);
    if h == () { "" } else { h.to_lower() }
}

fn base_name(path) {
    if path == () || path == "" { return ""; }
    let parts = path.split("/");
    let last = parts[parts.len() - 1];
    let parts2 = last.split("\\");
    parts2[parts2.len() - 1]
}

fn file_full_path(f) {
    if f.name != () && f.name != "" {
        f.name
    } else if f.short_name != () {
        f.short_name
    } else {
        ""
    }
}

fn file_short_name(f) {
    if f.short_name != () && f.short_name != "" {
        base_name(f.short_name)
    } else {
        base_name(file_full_path(f))
    }
}

fn try_parse_json(body) {
    if body == () || type_of(body) != "string" { return (); }
    let trimmed = body;
    trimmed.trim();
    if !trimmed.starts_with("{") && !trimmed.starts_with("[") {
        return ();
    }
    try {
        json_parse(trimmed)
    } catch {
        ()
    }
}

fn is_torrent_ready(t) {
    if type_of(t) != "map" { return false; }
    t.download_finished == true || t.download_present == true || t.download_state == "cached"
}

fn find_existing_torrent(key, hash) {
    if hash == "" { return (); }
    let auth = #{ "Authorization": "Bearer " + key };
    let resp = http_get_raw(api() + "/torrents/mylist?bypass_cache=true", auth);
    if !resp.ok {
        return ();
    }
    let list = try_parse_json(resp.body);
    if type_of(list) != "map" || list.success != true || type_of(list.data) != "array" {
        return ();
    }

    let active_match = ();
    let fallback_match = ();
    for t in list.data {
        if type_of(t) != "map" || t.hash == () { continue; }
        if t.hash.to_lower() == hash {
            if t.download_state == "error" { continue; }
            if is_torrent_ready(t) {
                return t;
            }
            if t.active == true && active_match == () {
                active_match = t;
            }
            if fallback_match == () {
                fallback_match = t;
            }
        }
    }

    if active_match != () { active_match } else { fallback_match }
}

fn extract_matching_torrent(data, torrent_id, hash) {
    if data == () { return (); }
    if type_of(data) == "array" {
        for item in data {
            if type_of(item) != "map" { continue; }
            if torrent_id != () && item.id != () && ("" + item.id) == ("" + torrent_id) {
                return item;
            }
            if hash != "" && item.hash != () && item.hash.to_lower() == hash {
                return item;
            }
        }
        return ();
    }
    if type_of(data) != "map" {
        return ();
    }
    if torrent_id != () && data.id != () && ("" + data.id) != ("" + torrent_id) {
        return ();
    }
    data
}

// Mirrors VyseTV's TorBoxService flow: POST createtorrent first so cached or
// already-owned torrents resolve straight to a single torrent_id, falling back
// to mylist lookup if active slots are full or TorBox queued the request.
fn ensure_torrent_info(ctx, key, hash) {
    let headers = #{
        "Authorization": "Bearer " + key,
        "Content-Type": "application/x-www-form-urlencoded",
    };
    let body = "magnet=" + url_encode(ctx.magnet) + "&allow_zip=false";
    let resp = http_post_raw(api() + "/torrents/createtorrent", body, headers);
    let created = try_parse_json(resp.body);

    if resp.ok && type_of(created) == "map" && created.success == true && type_of(created.data) == "map" {
        let tid = created.data.torrent_id;
        if tid != () {
            return #{ id: tid, name: (), files: [], ready: false };
        }
    }

    // createtorrent may fail with ACTIVE_LIMIT or queued_id when the torrent is
    // already in the user's TorBox list or active download slots are full.
    let existing = find_existing_torrent(key, hash);
    if type_of(existing) == "map" && existing.id != () {
        let fs = if type_of(existing.files) == "array" { existing.files } else { [] };
        return #{
            id: existing.id,
            name: existing.name,
            files: fs,
            ready: is_torrent_ready(existing),
        };
    }

    if type_of(created) == "map" {
        if type_of(created.data) == "map" && created.data.queued_id != () {
            throw "TorBox: torrent was queued (active slots full or uncached). Clear old downloads in torbox.app or pick a cached source.";
        }
        if created.detail != () && created.detail != "" {
            throw "TorBox: " + created.detail;
        }
        if created.error != () && created.error != "" {
            throw "TorBox: " + created.error;
        }
    }
    throw "TorBox: createtorrent returned HTTP " + resp.status;
}

fn poll_torrent_info(key, torrent_id, hash, require_ready) {
    let auth = #{ "Authorization": "Bearer " + key };
    let latest_files = [];
    let latest_name = ();
    let latest_ready = false;

    let attempts = 0;
    while attempts < 25 {
        let resp = http_get_raw(
            api() + "/torrents/mylist?id=" + torrent_id + "&bypass_cache=true",
            auth
        );
        if resp.ok {
            let list = try_parse_json(resp.body);
            if type_of(list) == "map" && list.success == true {
                let data = extract_matching_torrent(list.data, torrent_id, hash);
                if type_of(data) == "map" {
                    if data.download_state == "error" {
                        throw "TorBox: download failed with error status on TorBox.";
                    }
                    latest_ready = is_torrent_ready(data);
                    if data.name != () && data.name != "" {
                        latest_name = data.name;
                    }
                    let fs = data.files;
                    if type_of(fs) == "array" && fs.len() > 0 {
                        latest_files = fs;
                        if latest_ready {
                            break;
                        }
                        if !require_ready && attempts >= 1 {
                            break;
                        }
                    }
                }
            }
        }
        attempts += 1;
        sleep_ms(2500);
    }

    if latest_files.len() == 0 {
        throw "TorBox: torrent isn't ready yet. If it isn't cached, let it finish in your TorBox dashboard or pick a cached source.";
    }
    if require_ready && !latest_ready {
        throw "TorBox: torrent is still downloading on TorBox servers. Wait for it to finish in your TorBox dashboard or pick a cached source.";
    }

    #{ files: latest_files, name: latest_name, ready: latest_ready }
}

fn obtain_torrent(ctx, key, hash, require_ready) {
    let info = ensure_torrent_info(ctx, key, hash);
    if info.files.len() > 0 && (info.ready || !require_ready) {
        return info;
    }
    let polled = poll_torrent_info(key, info.id, hash, require_ready);
    #{
        id: info.id,
        name: if polled.name != () { polled.name } else { info.name },
        files: polled.files,
        ready: polled.ready,
    }
}

fn list_files(ctx) {
    let key = require_key(ctx);
    let hash = get_hash(ctx.magnet);
    let info = obtain_torrent(ctx, key, hash, false);

    let out = [];
    for f in info.files {
        if type_of(f) != "map" || f.id == () { continue; }
        let full_path = file_full_path(f);
        let short = file_short_name(f);
        if short == "" { continue; }
        out.push(#{ id: f.id, name: short, path: full_path, size: f.size });
    }
    out
}

fn resolve(ctx) {
    let key = require_key(ctx);
    let auth = #{ "Authorization": "Bearer " + key };
    let hash = get_hash(ctx.magnet);

    let info = obtain_torrent(ctx, key, hash, true);
    let torrent_name = if info.name != () && info.name != "" {
        info.name
    } else {
        ctx.torrent_name
    };

    // VyseTV DebridMediaMatcher: validate saved file_id against (season, episode) and
    // reject samples/trailers/wrong episodes by automatically scoring all candidates.
    let file_id = pick_debrid_file(info.files, #{
        file_id: ctx.file_id,
        file_name: ctx.file_name,
        season: ctx.season,
        episode: ctx.episode,
        episode_title: ctx.episode_title,
        torrent_name: torrent_name,
        media_type: ctx.media_type,
        allow_largest_fallback: true,
    });

    if file_id == () {
        throw "TorBox: no suitable video file found in this torrent.";
    }

    let dl_resp = http_get_raw(
        api() + "/torrents/requestdl?token=" + url_encode(key) + "&torrent_id=" + info.id + "&file_id=" + file_id,
        auth
    );
    let dl = try_parse_json(dl_resp.body);
    if dl_resp.ok && type_of(dl) == "map" && dl.success == true && dl.data != () && dl.data != "" {
        return #{ url: dl.data };
    }

    if type_of(dl) == "map" && dl.detail != () && dl.detail != "" {
        throw "TorBox: " + dl.detail;
    }
    throw "TorBox: failed to get stream link (HTTP " + dl_resp.status + ").";
}
