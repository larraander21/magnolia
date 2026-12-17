fn manifest() {
    #{
        name: "TorBox",
        version: "1.1.1",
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

fn list_files(ctx) {
    let hash = get_hash(ctx.magnet);
    let info = ensure_torrent_info(ctx, hash);
    let files = if info.ready && info.files.len() > 0 {
        info.files
    } else {
        wait_for_files(ctx, info.id, hash)
    };

    let out = [];
    for f in files {
        if f == () || f.id == () { continue; }
        let full_path = file_full_path(f);
        let short = file_short_name(f);
        if short == "" { continue; }
        // Magnolia expects `name` to be the filename only (like built-in librqbit)
        // and `path` to hold the full folder path; sending the folder path in `name`
        // makes Magnolia's batch episode parser read the pack folder name instead of the file.
        out.push(#{ id: f.id, name: short, path: full_path, size: f.size });
    }
    out
}

fn resolve(ctx) {
    let key = require_key(ctx);
    let auth = #{ "Authorization": "Bearer " + key };
    let hash = get_hash(ctx.magnet);

    let info = ensure_torrent_info(ctx, hash);
    let id = info.id;
    let files = info.files;

    if !info.ready || type_of(files) != "array" || files.len() == 0 {
        files = wait_for_files(ctx, id, hash);
    }

    let file_id = ctx.file_id;
    let valid = false;
    if file_id != () {
        for f in files {
            if f != () && f.id != () && ("" + f.id) == ("" + file_id) {
                if is_video_file(file_short_name(f)) {
                    valid = true;
                }
                break;
            }
        }
    }

    if !valid {
        let matched = find_episode_file_id(files, ctx.season, ctx.episode);
        if matched != () {
            file_id = matched;
        } else if file_id == () {
            let largest = find_largest_video_id(files);
            if largest != () {
                file_id = largest;
            }
        }
    }

    if file_id == () {
        throw "TorBox: no file was selected to stream.";
    }

    let dl = json_parse(http_get(
        api() + "/torrents/requestdl?token=" + key + "&torrent_id=" + id + "&file_id=" + file_id,
        auth
    ));

    if dl.success != true && ctx.season != () && ctx.episode != () {
        let fallback_id = find_episode_file_id(files, ctx.season, ctx.episode);
        if fallback_id != () && ("" + fallback_id) != ("" + file_id) {
            dl = json_parse(http_get(
                api() + "/torrents/requestdl?token=" + key + "&torrent_id=" + id + "&file_id=" + fallback_id,
                auth
            ));
        }
    }

    if dl.success != true {
        throw "TorBox: failed to get stream link: " + dl.detail;
    }

    #{ url: dl.data }
}

fn api() { "https://api.torbox.app/v1/api" }

fn require_key(ctx) {
    let key = ctx.fields.api_key;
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

fn is_video_file(name) {
    if name == () { return false; }
    let n = name.to_lower();
    n.ends_with(".mkv") || n.ends_with(".mp4") || n.ends_with(".avi")
        || n.ends_with(".mov") || n.ends_with(".m4v") || n.ends_with(".webm")
        || n.ends_with(".ts") || n.ends_with(".m2ts") || n.ends_with(".mpg")
        || n.ends_with(".mpeg") || n.ends_with(".wmv") || n.ends_with(".flv")
}

fn pad2(n) {
    let s = "" + n;
    if s.len() == 1 { "0" + s } else { s }
}

fn starts_with_digit(s) {
    s.starts_with("0") || s.starts_with("1") || s.starts_with("2")
        || s.starts_with("3") || s.starts_with("4") || s.starts_with("5")
        || s.starts_with("6") || s.starts_with("7") || s.starts_with("8")
        || s.starts_with("9")
}

fn has_tag(name_lower, tag) {
    let parts = name_lower.split(tag);
    if parts.len() < 2 { return false; }
    let after = parts[1];
    if after.len() == 0 { return true; }
    !starts_with_digit(after)
}

fn find_episode_file_id(files, season, episode) {
    if season == () || episode == () { return (); }
    let s2 = pad2(season);
    let e2 = pad2(episode);
    let p1 = "s" + s2 + "e" + e2;
    let p2 = "s" + season + "e" + e2;
    let p3 = "" + season + "x" + e2;

    let best_id = ();
    let best_size = -1;
    for f in files {
        if f == () || f.id == () { continue; }
        let name = file_short_name(f);
        if !is_video_file(name) { continue; }
        let n = name.to_lower();
        if has_tag(n, p1) || has_tag(n, p2) || has_tag(n, p3) {
            let sz = if f.size != () { f.size } else { 0 };
            if sz > best_size {
                best_size = sz;
                best_id = f.id;
            }
        }
    }
    best_id
}

fn find_largest_video_id(files) {
    let best_id = ();
    let best_size = -1;
    for f in files {
        if f == () || f.id == () { continue; }
        if !is_video_file(file_short_name(f)) { continue; }
        let sz = if f.size != () { f.size } else { 0 };
        if sz > best_size {
            best_size = sz;
            best_id = f.id;
        }
    }
    best_id
}

fn find_existing_torrent(key, hash) {
    if hash == "" { return (); }
    let auth = #{ "Authorization": "Bearer " + key };
    let list = json_parse(http_get(api() + "/torrents/mylist?bypass_cache=true", auth));
    if list.success != true || type_of(list.data) != "array" {
        return ();
    }
    let active_match = ();
    for t in list.data {
        if t == () || t.hash == () { continue; }
        if t.hash.to_lower() == hash {
            if t.download_present == true || t.download_finished == true {
                return t;
            }
            if t.active == true && active_match == () {
                active_match = t;
            }
        }
    }
    active_match
}

fn extract_matching_torrent(data, torrent_id, hash) {
    if data == () { return (); }
    if type_of(data) == "array" {
        for item in data {
            if item == () { continue; }
            if torrent_id != () && item.id != () && ("" + item.id) == ("" + torrent_id) {
                return item;
            }
            if hash != "" && item.hash != () && item.hash.to_lower() == hash {
                return item;
            }
        }
        return ();
    }
    if torrent_id != () && data.id != () && ("" + data.id) != ("" + torrent_id) {
        return ();
    }
    data
}

fn ensure_torrent_info(ctx, hash) {
    let key = require_key(ctx);

    let existing = find_existing_torrent(key, hash);
    if existing != () && existing.id != () {
        let ready = existing.download_present == true || existing.download_finished == true;
        return #{
            id: existing.id,
            files: if type_of(existing.files) == "array" { existing.files } else { [] },
            ready: ready,
        };
    }

    let headers = #{
        "Authorization": "Bearer " + key,
        "Content-Type": "application/x-www-form-urlencoded",
    };
    let body = "magnet=" + url_encode(ctx.magnet);
    let created = json_parse(http_post(api() + "/torrents/createtorrent", body, headers));
    if created.success != true {
        throw "TorBox: failed to add torrent: " + created.detail;
    }

    let tid = if created.data != () { created.data.torrent_id } else { () };
    if tid == () {
        if created.data != () && created.data.queued_id != () {
            throw "TorBox: torrent was queued (active slots full or uncached). Clear old downloads in torbox.app and try again.";
        }
        throw "TorBox: createtorrent did not return a torrent_id (" + created.detail + ").";
    }

    #{ id: tid, files: [], ready: false }
}

fn wait_for_files(ctx, torrent_id, hash) {
    let key = require_key(ctx);
    let auth = #{ "Authorization": "Bearer " + key };

    let files = [];
    let attempts = 0;
    while attempts < 20 {
        let list = json_parse(http_get(api() + "/torrents/mylist?bypass_cache=true&id=" + torrent_id, auth));
        if list.success == true {
            let data = extract_matching_torrent(list.data, torrent_id, hash);
            if data != () {
                let fs = data.files;
                if type_of(fs) == "array" && fs.len() > 0 {
                    files = fs;
                    if data.download_present == true || data.download_finished == true {
                        break;
                    }
                }
            }
        }
        attempts += 1;
        sleep_ms(1500);
    }

    if files.len() == 0 {
        throw "TorBox: torrent isn't ready yet. If it isn't cached, let it finish in your TorBox dashboard and try again.";
    }
    files
}
