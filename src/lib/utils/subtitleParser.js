// Lightweight SRT / WebVTT / ASS-SSA cue parser used as a guaranteed fallback
// for Android Direct HW mode (vo=mediacodec_embed), where libmpv bypasses OpenGL/libass.

function parseTimestamp(raw) {
  if (!raw) return NaN;
  const s = raw.trim().replace(",", ".");
  const parts = s.split(":");
  if (parts.length === 3) {
    return (
      parseInt(parts[0], 10) * 3600 +
      parseInt(parts[1], 10) * 60 +
      parseFloat(parts[2])
    );
  }
  if (parts.length === 2) {
    return parseInt(parts[0], 10) * 60 + parseFloat(parts[1]);
  }
  return NaN;
}

function cleanCueText(raw) {
  return raw
    .replace(/\\N|\\n/g, "\n")
    .replace(/\\h/g, "\u00a0")
    .replace(/\{[^}]*\}/g, "")
    .replace(/<br\s*\/?>/gi, "\n")
    .replace(/<\/?[a-z][^>]*>/gi, "")
    .replace(/&amp;/g, "&")
    .replace(/&lt;/g, "<")
    .replace(/&gt;/g, ">")
    .replace(/&quot;/g, '"')
    .replace(/&#39;|&apos;/g, "'")
    .replace(/&nbsp;/g, " ")
    .split("\n")
    .map((line) => line.trim())
    .filter(Boolean)
    .join("\n")
    .trim();
}

function parseAss(text) {
  const cues = [];
  const lines = text.split(/\r?\n/);
  let inEvents = false;
  let startIdx = 1;
  let endIdx = 2;
  let textIdx = 9;

  for (const line of lines) {
    const trimmed = line.trim();
    if (/^\[events\]/i.test(trimmed)) {
      inEvents = true;
      continue;
    }
    if (inEvents && /^\[.+\]$/.test(trimmed)) {
      inEvents = false;
      continue;
    }
    if (!inEvents) continue;

    if (/^format\s*:/i.test(trimmed)) {
      const cols = trimmed
        .slice(trimmed.indexOf(":") + 1)
        .split(",")
        .map((c) => c.trim().toLowerCase());
      const s = cols.indexOf("start");
      const e = cols.indexOf("end");
      const t = cols.indexOf("text");
      if (s >= 0) startIdx = s;
      if (e >= 0) endIdx = e;
      if (t >= 0) textIdx = t;
      continue;
    }

    if (/^dialogue\s*:/i.test(trimmed)) {
      const rest = trimmed.slice(trimmed.indexOf(":") + 1);
      const parts = [];
      let cur = 0;
      for (let i = 0; i < textIdx; i += 1) {
        const comma = rest.indexOf(",", cur);
        if (comma === -1) break;
        parts.push(rest.slice(cur, comma));
        cur = comma + 1;
      }
      if (parts.length < textIdx) continue;
      parts.push(rest.slice(cur));
      const start = parseTimestamp(parts[startIdx]);
      const end = parseTimestamp(parts[endIdx]);
      const cleaned = cleanCueText(parts[textIdx] || "");
      if (isFinite(start) && isFinite(end) && end > start && cleaned) {
        cues.push({ start, end, text: cleaned });
      }
    }
  }
  cues.sort((a, b) => a.start - b.start);
  return cues;
}

export function parseSubtitleCues(rawText) {
  if (!rawText || typeof rawText !== "string") return [];
  const normalized = rawText.replace(/^\uFEFF/, "");

  if (/\[events\]/i.test(normalized) && /\ndialogue\s*:/i.test(normalized)) {
    return parseAss(normalized);
  }

  const cues = [];
  const blocks = normalized.split(/\r?\n\s*\r?\n/);
  const arrowRe =
    /((?:\d{1,2}:)?\d{1,2}:\d{2}[.,]\d{1,3})\s*-->\s*((?:\d{1,2}:)?\d{1,2}:\d{2}[.,]\d{1,3})/;

  for (const block of blocks) {
    const lines = block.split(/\r?\n/);
    let timeLineIdx = -1;
    let match = null;
    for (let i = 0; i < Math.min(lines.length, 3); i += 1) {
      const m = arrowRe.exec(lines[i]);
      if (m) {
        timeLineIdx = i;
        match = m;
        break;
      }
    }
    if (timeLineIdx === -1 || !match) continue;

    const start = parseTimestamp(match[1]);
    const end = parseTimestamp(match[2]);
    const body = cleanCueText(lines.slice(timeLineIdx + 1).join("\n"));
    if (isFinite(start) && isFinite(end) && end > start && body) {
      cues.push({ start, end, text: body });
    }
  }

  cues.sort((a, b) => a.start - b.start);
  return cues;
}

export function findActiveCueText(cues, playbackTimeSec, subtitleOffsetSec = 0) {
  if (!cues || cues.length === 0 || !isFinite(playbackTimeSec)) return "";
  // mpv `sub-delay` positive values delay subtitles (so cue appears at start + delay),
  // meaning at video time T we look up cue time (T - delay).
  const t = playbackTimeSec - (Number(subtitleOffsetSec) || 0);

  // Binary search for the last cue with start <= t
  let lo = 0;
  let hi = cues.length - 1;
  let idx = -1;
  while (lo <= hi) {
    const mid = (lo + hi) >> 1;
    if (cues[mid].start <= t) {
      idx = mid;
      lo = mid + 1;
    } else {
      hi = mid - 1;
    }
  }
  if (idx === -1) return "";

  const active = [];
  // Check a small window backwards in case of overlapping cues
  const floor = Math.max(0, idx - 6);
  for (let i = floor; i <= idx; i += 1) {
    if (t >= cues[i].start && t <= cues[i].end) {
      active.push(cues[i].text);
    }
  }
  return active.join("\n");
}
