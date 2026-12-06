package com.chair.magnolia

import android.app.Activity
import android.net.Uri
import android.os.Handler
import android.provider.OpenableColumns
import android.os.Looper
import android.util.Log
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.WindowManager
import android.webkit.WebView
import org.json.JSONArray
import org.json.JSONObject
import org.videolan.libvlc.LibVLC
import org.videolan.libvlc.Media
import org.videolan.libvlc.MediaPlayer
import org.videolan.libvlc.interfaces.IMedia
import org.videolan.libvlc.interfaces.IVLCVout
import java.io.File
import kotlin.math.roundToInt

data class VlcSubtitleStyle(
    val font: String = "default",
    val fontSize: Int = 34,
    val bold: Boolean = false,
    val color: String = "#ffffff",
    val outlineSize: Int = 2,
    val outlineColor: String = "#000000",
    val backgroundColor: String = "#000000",
    val backgroundOpacity: Double = 0.0,
    val windowMargin: Int = 60,
    val overrideAssStyles: Boolean = false
)

class VlcPlayerController(
    private val activity: Activity,
    private val videoSurfaceView: SurfaceView,
    private val subtitlesSurfaceView: SurfaceView,
    private val webViewProvider: () -> WebView?,
    private val onVideoSizeChanged: (Int, Int) -> Unit
) : IVLCVout.OnNewVideoLayoutListener {

    companion object {
        private const val TAG = "MagnoliaVLC"
    }

    private val mainHandler = Handler(Looper.getMainLooper())
    private var libVlc: LibVLC? = null
    private var mediaPlayer: MediaPlayer? = null
    private var isActive = false
    private var currentUrl: String? = null
    private var forceAspectFill = false
    private var hasVideoLayout = false

    private var subtitleStyle = VlcSubtitleStyle()
    private var styleReloadRunnable: Runnable? = null
    private var pendingRestoreAudio: Int? = null
    private var pendingRestoreSpu: Int? = null
    private var pendingRestoreSpuDelayUs: Long? = null
    private var pendingRestoreRate: Float? = null

    private var lastProgressEmitMs = 0L
    private var fastProgress = true
    private var lastBuffering = false
    private var tracksEmitted = false
    private var lastChaptersJson = ""
    private var chapterPollAttempts = 0
    private var pendingStartSeekMs = 0L
    private var startSeekAttempts = 0
    private var lastStartSeekAttemptMs = 0L

    private var videoSurfaceReady = false
    private var pendingStartUrl: String? = null
    private var pendingStartSeconds: Double = 0.0
    private var pendingStartFallback: Runnable? = null

    private val videoSurfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
            videoSurfaceReady = true
            if (isActive) {
                ensureViewsAttached()
                applySurfaceDimensions()
                flushPendingStart()
            }
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            videoSurfaceReady = holder.surface?.isValid == true
            if (isActive && width > 0 && height > 0) {
                applySurfaceDimensions()
            }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            videoSurfaceReady = false
        }
    }

    private val layoutChangeListener = View.OnLayoutChangeListener { _, l, t, r, b, ol, ot, or_, ob ->
        val w = r - l
        val h = b - t
        if (w > 0 && h > 0 && (w != (or_ - ol) || h != (ob - ot))) {
            applySurfaceDimensions()
        }
    }

    init {
        videoSurfaceReady = videoSurfaceView.holder.surface?.isValid == true
        videoSurfaceView.holder.addCallback(videoSurfaceCallback)
        videoSurfaceView.addOnLayoutChangeListener(layoutChangeListener)
    }

    private fun parseHexRgb(hex: String, fallback: Int): Int {
        return try {
            hex.trim().removePrefix("#").take(6).toInt(16) and 0xFFFFFF
        } catch (_: Throwable) {
            fallback
        }
    }

    private fun buildVlcOptions(): ArrayList<String> {
        val s = subtitleStyle
        // In libVLC --freetype-rel-fontsize is inverse: smaller number = larger text (16 = default)
        val relFontSize = (544.0 / s.fontSize.coerceIn(12, 96)).roundToInt().coerceIn(6, 36)
        val colorRgb = parseHexRgb(s.color, 0xFFFFFF)
        val outlineRgb = parseHexRgb(s.outlineColor, 0x000000)
        val bgRgb = parseHexRgb(s.backgroundColor, 0x000000)
        val bgOpacity = (s.backgroundOpacity.coerceIn(0.0, 1.0) * 255.0).roundToInt()
        val outlineOpacity = if (s.outlineSize > 0) 255 else 0

        val options = arrayListOf(
            "--drop-late-frames",
            "--no-skip-frames",
            "--avcodec-fast",
            "--avcodec-skiploopfilter=1",
            "--avcodec-threads=0",
            "--no-audio-time-stretch",
            "--network-caching=11000",
            "--http-reconnect",
            "--freetype-rel-fontsize=$relFontSize",
            "--freetype-color=$colorRgb",
            "--freetype-outline-thickness=${s.outlineSize.coerceIn(0, 8)}",
            "--freetype-outline-color=$outlineRgb",
            "--freetype-outline-opacity=$outlineOpacity",
            "--freetype-background-color=$bgRgb",
            "--freetype-background-opacity=$bgOpacity",
            "--sub-margin=${s.windowMargin.coerceIn(0, 200)}"
        )
        if (s.bold) {
            options.add("--freetype-bold")
        }
        return options
    }

    private fun ensureInitialized(): Boolean {
        if (libVlc != null && mediaPlayer != null) return true
        return try {
            libVlc = LibVLC(activity.applicationContext, buildVlcOptions())
            mediaPlayer = MediaPlayer(libVlc).apply {
                setEventListener { event -> handleEvent(event) }
            }
            true
        } catch (t: Throwable) {
            Log.e(TAG, "Failed to initialize LibVLC", t)
            emitError("Failed to initialize VLC: ${t.message ?: t.javaClass.simpleName}")
            false
        }
    }

    private fun ensureViewsAttached(): Boolean {
        if (!ensureInitialized()) return false
        val mp = mediaPlayer ?: return false
        val vout = mp.vlcVout
        if (!vout.areViewsAttached()) {
            try {
                // Official libVLC SurfaceView attachment (video + translucent subtitle overlay),
                // matching VLC for Android for direct SurfaceFlinger presentation.
                vout.setVideoView(videoSurfaceView)
                vout.setSubtitlesView(subtitlesSurfaceView)
                vout.attachViews(this)
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to attach SurfaceView to libVLC", t)
                emitError("VLC surface attach failed: ${t.message ?: t.javaClass.simpleName}")
                return false
            }
        }
        applySurfaceDimensions()
        return true
    }

    private fun detachVout() {
        try {
            val vout = mediaPlayer?.vlcVout ?: return
            if (vout.areViewsAttached()) {
                vout.detachViews()
            }
        } catch (t: Throwable) {
            Log.w(TAG, "detachViews warning", t)
        }
    }

    fun setForceAspectFill(force: Boolean) {
        if (forceAspectFill == force) return
        forceAspectFill = force
        applySurfaceDimensions()
    }

    fun setFastProgress(fast: Boolean) {
        if (fastProgress == fast) return
        fastProgress = fast
        if (fast && isActive) {
            emitProgress(force = true)
        }
    }

    fun onActivityResumed() {
        if (!isActive) return
        videoSurfaceReady = videoSurfaceView.holder.surface?.isValid == true
        ensureViewsAttached()
        applySurfaceDimensions()
    }

    private fun applySurfaceDimensions() {
        val mp = mediaPlayer ?: return
        val w = videoSurfaceView.width
        val h = videoSurfaceView.height
        if (!mp.vlcVout.areViewsAttached() || w <= 0 || h <= 0) return
        try {
            mp.vlcVout.setWindowSize(w, h)
            // Keep aspectRatio = null in Auto/Fit/Fill/Original modes so libVLC preserves
            // the video's true native aspect ratio and never stretches it to the screen size.
            // Only force "$w:$h" when the user explicitly selects Stretch or a custom aspect ratio.
            mp.aspectRatio = if (forceAspectFill) "$w:$h" else null
            mp.scale = 0f
        } catch (t: Throwable) {
            Log.w(TAG, "applySurfaceDimensions warning", t)
        }
    }

    override fun onNewVideoLayout(
        vlcVout: IVLCVout?,
        width: Int,
        height: Int,
        visibleWidth: Int,
        visibleHeight: Int,
        sarNum: Int,
        sarDen: Int
    ) {
        // If we already captured the movie's true layout and the user is currently forcing
        // Stretch or a custom aspect ratio, ignore VLC's recalculated stretched SAR.
        if (forceAspectFill && hasVideoLayout) return
        val vw = if (visibleWidth > 0) visibleWidth else width
        val vh = if (visibleHeight > 0) visibleHeight else height
        if (vw > 0 && vh > 0) {
            val displayW = if (sarNum > 0 && sarDen > 0 && sarNum != sarDen) {
                (vw.toDouble() * sarNum / sarDen).roundToInt().coerceAtLeast(1)
            } else {
                vw
            }
            hasVideoLayout = true
            onVideoSizeChanged(displayW, vh)
        }
    }

    @Suppress("DEPRECATION")
    private fun syncVideoSizeFromTrackIfNeeded() {
        if (hasVideoLayout) return
        val mp = mediaPlayer ?: return
        val track = try { mp.currentVideoTrack } catch (_: Throwable) { null } ?: return
        if (track.width <= 0 || track.height <= 0) return
        var displayW = if (track.sarNum > 0 && track.sarDen > 0 && track.sarNum != track.sarDen) {
            (track.width.toDouble() * track.sarNum / track.sarDen).roundToInt().coerceAtLeast(1)
        } else {
            track.width
        }
        var displayH = track.height
        if (track.orientation >= 4) {
            val tmp = displayW
            displayW = displayH
            displayH = tmp
        }
        onVideoSizeChanged(displayW, displayH)
    }

    private fun cancelPendingStart() {
        pendingStartFallback?.let { mainHandler.removeCallbacks(it) }
        pendingStartFallback = null
        pendingStartUrl = null
    }

    private fun flushPendingStart() {
        val url = pendingStartUrl ?: return
        val startSec = pendingStartSeconds
        cancelPendingStart()
        if (!isActive) return
        if (!ensureViewsAttached()) return
        startMediaInternal(url, startSec)
    }

    fun setActive(active: Boolean) {
        if (isActive == active) return
        isActive = active
        if (active) {
            videoSurfaceReady = videoSurfaceView.holder.surface?.isValid == true
            ensureViewsAttached()
        } else {
            cancelPendingStart()
            cancelPendingStyleReload()
            pendingStartSeekMs = 0L
            startSeekAttempts = 0
            currentUrl = null
            stop()
            detachVout()
        }
    }

    fun load(url: String, startSeconds: Double) {
        isActive = true
        currentUrl = url
        cancelPendingStart()
        emitStatus("Starting VLC...")
        if (!ensureViewsAttached()) return
        val ready = videoSurfaceReady || (videoSurfaceView.holder.surface?.isValid == true)
        if (ready) {
            videoSurfaceReady = true
            startMediaInternal(url, startSeconds)
        } else {
            // SurfaceView creates its hardware Surface asynchronously on the next layout pass.
            // Queue playback until surfaceCreated fires, with a short fallback so it can never stall.
            pendingStartUrl = url
            pendingStartSeconds = startSeconds
            val fallback = Runnable { flushPendingStart() }
            pendingStartFallback = fallback
            mainHandler.postDelayed(fallback, 500L)
        }
    }

    private fun startMediaInternal(url: String, startSeconds: Double) {
        val vlc = libVlc ?: return
        val mp = mediaPlayer ?: return
        tracksEmitted = false
        lastBuffering = false
        hasVideoLayout = false
        lastChaptersJson = ""
        chapterPollAttempts = 0
        pendingStartSeekMs = if (startSeconds > 0.5) (startSeconds * 1000.0).toLong() else 0L
        startSeekAttempts = 0
        lastStartSeekAttemptMs = 0L

        try {
            val media = Media(vlc, Uri.parse(url)).apply {
                // Enable hardware decoding without forcing it: uses MediaCodec when supported
                // and falls back smoothly to VLC's fast software decoder (e.g. HEVC 10-bit).
                setHWDecoderEnabled(true, false)
                if (startSeconds > 0.5) {
                    addOption(":start-time=${startSeconds.toInt()}")
                }
            }
            mp.media = media
            media.release()
            mp.play()
            setKeepScreenOn(true)
        } catch (t: Throwable) {
            Log.e(TAG, "Failed to start VLC media", t)
            emitError("VLC failed to open stream: ${t.message ?: t.javaClass.simpleName}")
        }
    }

    fun updateSubtitleSettings(jsonStr: String) {
        val obj = try { JSONObject(jsonStr) } catch (_: Throwable) { return }
        val next = VlcSubtitleStyle(
            font = obj.optString("font", subtitleStyle.font),
            fontSize = obj.optInt("fontSize", subtitleStyle.fontSize),
            bold = obj.optBoolean("bold", subtitleStyle.bold),
            color = obj.optString("color", subtitleStyle.color),
            outlineSize = obj.optInt("outlineSize", subtitleStyle.outlineSize),
            outlineColor = obj.optString("outlineColor", subtitleStyle.outlineColor),
            backgroundColor = obj.optString("backgroundColor", subtitleStyle.backgroundColor),
            backgroundOpacity = obj.optDouble("backgroundOpacity", subtitleStyle.backgroundOpacity),
            windowMargin = obj.optInt("windowMargin", subtitleStyle.windowMargin),
            overrideAssStyles = obj.optBoolean("overrideAssStyles", subtitleStyle.overrideAssStyles)
        )
        if (next == subtitleStyle) return
        subtitleStyle = next

        // Only recreate LibVLC if an embedded/native VLC subtitle track is currently active.
        // External subtitles render live via the HTML overlay without interrupting playback.
        val mp = mediaPlayer ?: return
        if (!isActive || currentUrl == null || mp.spuTrack == -1) return

        cancelPendingStyleReload()
        val task = Runnable { recreateInstanceAndResume() }
        styleReloadRunnable = task
        mainHandler.postDelayed(task, 700L)
    }

    private fun cancelPendingStyleReload() {
        styleReloadRunnable?.let { mainHandler.removeCallbacks(it) }
        styleReloadRunnable = null
    }

    private fun recreateInstanceAndResume() {
        val url = currentUrl ?: return
        val mp = mediaPlayer ?: return
        val resumeSec = (mp.time.coerceAtLeast(0L) / 1000.0)
        pendingRestoreAudio = mp.audioTrack.takeIf { it >= 0 }
        pendingRestoreSpu = mp.spuTrack.takeIf { it >= 0 }
        pendingRestoreSpuDelayUs = mp.spuDelay
        pendingRestoreRate = mp.rate

        stop()
        detachVout()
        mediaPlayer?.release()
        mediaPlayer = null
        libVlc?.release()
        libVlc = null

        if (ensureViewsAttached()) {
            startMediaInternal(url, resumeSec)
        }
    }

    fun togglePlay() {
        val mp = mediaPlayer ?: return
        if (mp.isPlaying) {
            mp.pause()
            setKeepScreenOn(false)
        } else {
            mp.play()
            setKeepScreenOn(true)
        }
    }

    fun pause() {
        mediaPlayer?.let { if (it.isPlaying) it.pause() }
        setKeepScreenOn(false)
    }

    fun stop() {
        try {
            mediaPlayer?.stop()
        } catch (_: Throwable) {}
        setKeepScreenOn(false)
    }

    fun seek(seconds: Double) {
        val mp = mediaPlayer ?: return
        pendingStartSeekMs = 0L
        startSeekAttempts = 0
        mp.time = (seconds.coerceAtLeast(0.0) * 1000.0).toLong()
        emitProgress(force = true)
    }

    private fun applyPendingStartSeekIfNeeded(forceImmediate: Boolean = false) {
        val targetRawMs = pendingStartSeekMs
        if (targetRawMs <= 0L) return
        val mp = mediaPlayer ?: return

        val curMs = mp.time
        val lenMs = mp.length

        // Check if VLC already landed near the desired resume timestamp (via :start-time or previous seek)
        if (curMs >= targetRawMs - 10_000L && curMs > 0L) {
            pendingStartSeekMs = 0L
            startSeekAttempts = 0
            return
        }

        if (lenMs <= 0L && !mp.isSeekable) return

        val now = System.currentTimeMillis()
        if (!forceImmediate && lastStartSeekAttemptMs > 0L && now - lastStartSeekAttemptMs < 700L) {
            return
        }

        if (startSeekAttempts >= 6) {
            Log.w(TAG, "Giving up on initial resume seek after $startSeekAttempts attempts (target=${targetRawMs}ms, cur=${curMs}ms)")
            pendingStartSeekMs = 0L
            return
        }

        val targetMs = if (lenMs > 2_000L) {
            targetRawMs.coerceAtMost(lenMs - 2_000L)
        } else {
            targetRawMs
        }

        startSeekAttempts++
        lastStartSeekAttemptMs = now
        try {
            if ((startSeekAttempts == 3 || startSeekAttempts == 5) && lenMs > 0L) {
                val pos = (targetMs.toDouble() / lenMs.toDouble()).toFloat().coerceIn(0f, 0.99f)
                mp.position = pos
            } else {
                mp.time = targetMs
            }
            Log.i(TAG, "Applied VLC resume seek attempt #$startSeekAttempts -> ${targetMs}ms (len=${lenMs}ms, cur=${curMs}ms)")
        } catch (t: Throwable) {
            Log.w(TAG, "VLC resume seek attempt #$startSeekAttempts failed", t)
        }
    }

    fun setRate(rate: Float) {
        mediaPlayer?.rate = rate.coerceIn(0.25f, 3.0f)
    }

    fun setVolume(percent: Int) {
        mediaPlayer?.volume = percent.coerceIn(0, 100)
    }

    fun setAudioTrack(trackId: Int) {
        mediaPlayer?.audioTrack = trackId
        emitTracks()
    }

    fun setSubtitleTrack(trackId: Int) {
        mediaPlayer?.spuTrack = trackId
        emitTracks()
    }

    private fun stageContentUriToCache(uriStr: String): File? {
        return try {
            val uri = Uri.parse(uriStr)
            var name = "external_sub.srt"
            activity.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)?.use { cursor ->
                if (cursor.moveToFirst()) {
                    val idx = cursor.getColumnIndex(OpenableColumns.DISPLAY_NAME)
                    if (idx >= 0) {
                        val candidate = cursor.getString(idx)?.trim()
                        if (!candidate.isNullOrEmpty()) {
                            name = candidate.replace(Regex("[^a-zA-Z0-9._-]"), "_")
                        }
                    }
                }
            }
            val subDir = File(activity.cacheDir, "vlc_subs").apply { mkdirs() }
            val outFile = File(subDir, "${System.currentTimeMillis()}_$name")
            activity.contentResolver.openInputStream(uri)?.use { input ->
                outFile.outputStream().use { output -> input.copyTo(output) }
            } ?: return null
            outFile
        } catch (t: Throwable) {
            Log.w(TAG, "Failed to stage content:// subtitle URI", t)
            null
        }
    }

    fun addExternalSubtitle(pathOrUrl: String) {
        val mp = mediaPlayer ?: return
        val uri = when {
            pathOrUrl.startsWith("http://") || pathOrUrl.startsWith("https://") -> {
                Uri.parse(pathOrUrl)
            }
            pathOrUrl.startsWith("content://") -> {
                val staged = stageContentUriToCache(pathOrUrl)
                if (staged != null) Uri.fromFile(staged) else Uri.parse(pathOrUrl)
            }
            pathOrUrl.startsWith("file://") -> {
                Uri.parse(pathOrUrl)
            }
            else -> {
                Uri.fromFile(File(pathOrUrl))
            }
        }
        mp.addSlave(IMedia.Slave.Type.Subtitle, uri, true)
    }

    fun setSubtitleDelay(seconds: Double) {
        mediaPlayer?.spuDelay = (seconds * 1_000_000.0).toLong()
    }

    fun release() {
        cancelPendingStart()
        cancelPendingStyleReload()
        setActive(false)
        videoSurfaceView.holder.removeCallback(videoSurfaceCallback)
        videoSurfaceView.removeOnLayoutChangeListener(layoutChangeListener)
        mediaPlayer?.release()
        mediaPlayer = null
        libVlc?.release()
        libVlc = null
    }

    private fun handleEvent(event: MediaPlayer.Event) {
        when (event.type) {
            MediaPlayer.Event.Opening -> {
                emitStatus("VLC opening stream...")
            }
            MediaPlayer.Event.Buffering -> {
                val pct = event.buffering.roundToInt().coerceIn(0, 100)
                lastBuffering = pct < 100
                if (pct < 100) {
                    emitStatus("VLC buffering ($pct%)...")
                }
                emitProgress(force = true)
            }
            MediaPlayer.Event.Vout -> {
                if (event.voutCount > 0) {
                    syncVideoSizeFromTrackIfNeeded()
                    applySurfaceDimensions()
                    applyPendingStartSeekIfNeeded()
                    emitJs("vout", JSONObject().put("count", event.voutCount))
                }
            }
            MediaPlayer.Event.SeekableChanged -> {
                if (event.seekable) {
                    applyPendingStartSeekIfNeeded(forceImmediate = true)
                }
            }
            MediaPlayer.Event.Playing -> {
                lastBuffering = false
                setKeepScreenOn(true)
                restorePostReloadState()
                syncVideoSizeFromTrackIfNeeded()
                applySurfaceDimensions()
                applyPendingStartSeekIfNeeded(forceImmediate = true)
                emitJs("loaded", JSONObject())
                if (!tracksEmitted) {
                    tracksEmitted = true
                    emitTracks()
                }
                emitChapters()
                emitProgress(force = true)
            }
            MediaPlayer.Event.Paused -> {
                setKeepScreenOn(false)
                emitProgress(force = true)
            }
            MediaPlayer.Event.LengthChanged -> {
                applyPendingStartSeekIfNeeded(forceImmediate = true)
                emitChapters()
                emitProgress(force = false)
            }
            MediaPlayer.Event.TimeChanged -> {
                applyPendingStartSeekIfNeeded()
                if ((lastChaptersJson.isEmpty() || lastChaptersJson == "[]") && chapterPollAttempts < 10) {
                    chapterPollAttempts++
                    emitChapters()
                }
                emitProgress(force = false)
            }
            MediaPlayer.Event.ESAdded, MediaPlayer.Event.ESSelected -> {
                syncVideoSizeFromTrackIfNeeded()
                emitTracks()
                emitChapters()
            }
            MediaPlayer.Event.EndReached -> {
                setKeepScreenOn(false)
                emitJs("eof", JSONObject())
            }
            MediaPlayer.Event.EncounteredError -> {
                setKeepScreenOn(false)
                emitError("VLC could not play this stream.")
            }
        }
    }

    private fun restorePostReloadState() {
        val mp = mediaPlayer ?: return
        pendingRestoreRate?.let { mp.rate = it; pendingRestoreRate = null }
        pendingRestoreAudio?.let { mp.audioTrack = it; pendingRestoreAudio = null }
        pendingRestoreSpu?.let { mp.spuTrack = it; pendingRestoreSpu = null }
        pendingRestoreSpuDelayUs?.let { mp.spuDelay = it; pendingRestoreSpuDelayUs = null }
    }

    private fun emitProgress(force: Boolean) {
        val mp = mediaPlayer ?: return
        val now = System.currentTimeMillis()
        val minIntervalMs = if (fastProgress) 250L else 1000L
        if (!force && now - lastProgressEmitMs < minIntervalMs) return
        lastProgressEmitMs = now

        val rawTimeMs = mp.time.coerceAtLeast(0L)
        val seekingInitial = pendingStartSeekMs > 0L && rawTimeMs < pendingStartSeekMs - 10_000L
        val reportedTimeMs = if (seekingInitial) pendingStartSeekMs else rawTimeMs
        val payload = JSONObject().apply {
            put("time_pos", reportedTimeMs / 1000.0)
            put("duration", mp.length.coerceAtLeast(0L) / 1000.0)
            put("is_playing", mp.isPlaying)
            put("is_buffering", lastBuffering)
            put("is_seeking", seekingInitial)
        }
        emitJs("progress", payload)
    }

    private fun emitTracks() {
        val mp = mediaPlayer ?: return
        val audioArr = JSONArray()
        val currentAudio = mp.audioTrack
        mp.audioTracks?.forEach { t ->
            if (t.id == -1) return@forEach
            audioArr.put(JSONObject().apply {
                put("id", t.id)
                put("track_type", "audio")
                put("title", t.name ?: "")
                put("lang", "")
                put("codec", "VLC")
                put("selected", t.id == currentAudio)
            })
        }

        val subArr = JSONArray()
        val currentSub = mp.spuTrack
        mp.spuTracks?.forEach { t ->
            if (t.id == -1) return@forEach
            subArr.put(JSONObject().apply {
                put("id", t.id)
                put("track_type", "sub")
                put("title", t.name ?: "")
                put("lang", "")
                put("codec", "VLC")
                put("selected", t.id == currentSub)
            })
        }

        emitJs("tracks", JSONObject().apply {
            put("audio_tracks", audioArr)
            put("subtitle_tracks", subArr)
        })
    }

    private fun isSkippableChapter(title: String): Boolean {
        val t = title.trim().lowercase()
        if (t.isEmpty()) return false
        return Regex(
            "(^|\\b)(intro|opening|op(\\s*\\d+)?|recap|previously(\\s+on)?|outro|ending|ed(\\s*\\d+)?|credits|end\\s+credits|preview|next\\s+episode)(\\b|$)"
        ).containsMatchIn(t)
    }

    private fun isEndingChapter(title: String): Boolean {
        val t = title.trim().lowercase()
        if (t.isEmpty()) return false
        return Regex(
            "(^|\\b)(outro|ending|ed(\\s*\\d+)?|credits|end\\s+credits|next\\s+episode|preview)(\\b|$)"
        ).containsMatchIn(t)
    }

    private fun emitChapters() {
        val mp = mediaPlayer ?: return
        val raw = try {
            val current = mp.getChapters(-1)
            if (current != null && current.isNotEmpty()) current else mp.getChapters(0)
        } catch (_: Throwable) {
            null
        } ?: return
        if (raw.isEmpty()) return

        val chaptersArr = JSONArray()
        raw.forEachIndexed { idx, ch ->
            val startSec = ch.timeOffset.coerceAtLeast(0L) / 1000.0
            val title = ch.name?.trim().orEmpty().ifEmpty { "Chapter ${idx + 1}" }
            chaptersArr.put(JSONObject().apply {
                put("title", title)
                put("time", startSec)
                put("start_time", startSec)
                put("is_skippable", isSkippableChapter(title))
                put("is_ending", isEndingChapter(title))
            })
        }

        val serialized = chaptersArr.toString()
        if (serialized == lastChaptersJson) return
        lastChaptersJson = serialized
        emitJs("chapters", JSONObject().put("chapters", chaptersArr))
    }

    private fun setKeepScreenOn(on: Boolean) {
        activity.runOnUiThread {
            if (on) {
                activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            } else {
                activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
    }

    private fun emitStatus(message: String) {
        emitJs("status", JSONObject().put("message", message))
    }

    private fun emitError(message: String) {
        emitJs("error", JSONObject().put("message", message))
    }

    private fun emitJs(type: String, payload: JSONObject) {
        val wrapped = JSONObject().apply {
            put("type", type)
            put("payload", payload)
        }.toString()
        activity.runOnUiThread {
            webViewProvider()?.evaluateJavascript(
                "window.dispatchEvent(new CustomEvent('magnolia-vlc-event',{detail:$wrapped}));",
                null
            )
        }
    }
}
