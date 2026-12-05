package com.chair.magnolia

import android.app.Activity
import android.graphics.SurfaceTexture
import android.net.Uri
import android.os.Handler
import android.os.Looper
import android.view.TextureView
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
    private val videoTextureView: TextureView,
    private val subTextureView: TextureView,
    private val webViewProvider: () -> WebView?,
    private val onVideoSizeChanged: (Int, Int) -> Unit
) : IVLCVout.OnNewVideoLayoutListener {

    private val mainHandler = Handler(Looper.getMainLooper())
    private var libVlc: LibVLC? = null
    private var mediaPlayer: MediaPlayer? = null
    private var attached = false
    private var isActive = false
    private var videoSurfaceW = 0
    private var videoSurfaceH = 0

    private var currentUrl: String? = null
    private var pendingUrl: String? = null
    private var pendingStartSec: Double = 0.0

    private var subtitleStyle = VlcSubtitleStyle()
    private var styleReloadRunnable: Runnable? = null
    private var pendingRestoreAudio: Int? = null
    private var pendingRestoreSpu: Int? = null
    private var pendingRestoreSpuDelayUs: Long? = null
    private var pendingRestoreRate: Float? = null

    private var lastProgressEmitMs = 0L
    private var lastBuffering = false
    private var tracksEmitted = false

    private val videoTextureListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                st.setDefaultBufferSize(width, height)
            }
            videoSurfaceW = width
            videoSurfaceH = height
            tryAttachAndStartPending()
        }

        override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                st.setDefaultBufferSize(width, height)
            }
            videoSurfaceW = width
            videoSurfaceH = height
            applySurfaceDimensions()
        }

        override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
            detachVout()
            return true
        }

        override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
    }

    private val subTextureListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(st: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                st.setDefaultBufferSize(width, height)
            }
            tryAttachAndStartPending()
        }

        override fun onSurfaceTextureSizeChanged(st: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                st.setDefaultBufferSize(width, height)
            }
        }

        override fun onSurfaceTextureDestroyed(st: SurfaceTexture): Boolean {
            detachVout()
            return true
        }

        override fun onSurfaceTextureUpdated(st: SurfaceTexture) {}
    }

    init {
        videoTextureView.surfaceTextureListener = videoTextureListener
        subTextureView.surfaceTextureListener = subTextureListener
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
            "--avcodec-fast",
            "--drop-late-frames",
            "--skip-frames",
            "--network-caching=1500",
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

    private fun ensureInitialized() {
        if (libVlc != null && mediaPlayer != null) return
        libVlc = LibVLC(activity.applicationContext, buildVlcOptions())
        mediaPlayer = MediaPlayer(libVlc).apply {
            setEventListener { event -> handleEvent(event) }
        }
    }

    private fun tryAttachAndStartPending() {
        if (!isActive) return
        val vidSt = videoTextureView.surfaceTexture ?: return
        val subSt = subTextureView.surfaceTexture ?: return
        if (!videoTextureView.isAvailable || !subTextureView.isAvailable) return

        if (videoSurfaceW <= 0 || videoSurfaceH <= 0) {
            videoSurfaceW = videoTextureView.width
            videoSurfaceH = videoTextureView.height
        }

        ensureInitialized()
        val mp = mediaPlayer ?: return
        if (!attached) {
            try {
                val vout = mp.vlcVout
                vout.setVideoSurface(vidSt)
                vout.setSubtitlesSurface(subSt)
                vout.attachViews(this)
                attached = true
                applySurfaceDimensions()
            } catch (_: Throwable) {
                return
            }
        }
        val url = pendingUrl
        if (url != null) {
            pendingUrl = null
            startMediaInternal(url, pendingStartSec)
        }
    }

    private fun detachVout() {
        if (!attached) return
        try {
            mediaPlayer?.vlcVout?.detachViews()
        } catch (_: Throwable) {}
        attached = false
    }

    private fun applySurfaceDimensions() {
        val mp = mediaPlayer ?: return
        if (!attached || videoSurfaceW <= 0 || videoSurfaceH <= 0) return
        mp.vlcVout.setWindowSize(videoSurfaceW, videoSurfaceH)
        // Fill the exact target rectangle computed by MainActivity.updateVideoLayout()
        mp.aspectRatio = "$videoSurfaceW:$videoSurfaceH"
        mp.scale = 0f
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
        val vw = if (visibleWidth > 0) visibleWidth else width
        val vh = if (visibleHeight > 0) visibleHeight else height
        if (vw > 0 && vh > 0) {
            val displayW = if (sarNum > 0 && sarDen > 0 && sarNum != sarDen) {
                (vw.toDouble() * sarNum / sarDen).roundToInt().coerceAtLeast(1)
            } else {
                vw
            }
            onVideoSizeChanged(displayW, vh)
        }
    }

    fun setActive(active: Boolean) {
        if (isActive == active) return
        isActive = active
        if (active) {
            tryAttachAndStartPending()
        } else {
            cancelPendingStyleReload()
            pendingUrl = null
            currentUrl = null
            stop()
            detachVout()
        }
    }

    fun load(url: String, startSeconds: Double) {
        isActive = true
        currentUrl = url
        if (!attached) {
            pendingUrl = url
            pendingStartSec = startSeconds
            tryAttachAndStartPending()
            return
        }
        startMediaInternal(url, startSeconds)
    }

    private fun startMediaInternal(url: String, startSeconds: Double) {
        val vlc = libVlc ?: return
        val mp = mediaPlayer ?: return
        tracksEmitted = false
        lastBuffering = false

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

        pendingUrl = url
        pendingStartSec = resumeSec
        tryAttachAndStartPending()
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
        mediaPlayer?.stop()
        setKeepScreenOn(false)
    }

    fun seek(seconds: Double) {
        val mp = mediaPlayer ?: return
        mp.time = (seconds.coerceAtLeast(0.0) * 1000.0).toLong()
        emitProgress(force = true)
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

    fun addExternalSubtitle(pathOrUrl: String) {
        val mp = mediaPlayer ?: return
        val uri = if (pathOrUrl.startsWith("http://") || pathOrUrl.startsWith("https://")) {
            Uri.parse(pathOrUrl)
        } else {
            Uri.fromFile(File(pathOrUrl))
        }
        mp.addSlave(IMedia.Slave.Type.Subtitle, uri, true)
    }

    fun setSubtitleDelay(seconds: Double) {
        mediaPlayer?.spuDelay = (seconds * 1_000_000.0).toLong()
    }

    fun release() {
        cancelPendingStyleReload()
        setActive(false)
        videoTextureView.surfaceTextureListener = null
        subTextureView.surfaceTextureListener = null
        mediaPlayer?.release()
        mediaPlayer = null
        libVlc?.release()
        libVlc = null
    }

    private fun handleEvent(event: MediaPlayer.Event) {
        when (event.type) {
            MediaPlayer.Event.Playing -> {
                lastBuffering = false
                setKeepScreenOn(true)
                restorePostReloadState()
                emitJs("loaded", JSONObject())
                if (!tracksEmitted) {
                    tracksEmitted = true
                    emitTracks()
                }
                emitProgress(force = true)
            }
            MediaPlayer.Event.Paused -> {
                setKeepScreenOn(false)
                emitProgress(force = true)
            }
            MediaPlayer.Event.Buffering -> {
                lastBuffering = event.buffering < 100f
                emitProgress(force = true)
            }
            MediaPlayer.Event.TimeChanged, MediaPlayer.Event.LengthChanged -> {
                emitProgress(force = false)
            }
            MediaPlayer.Event.ESAdded, MediaPlayer.Event.ESSelected -> {
                emitTracks()
            }
            MediaPlayer.Event.EndReached -> {
                setKeepScreenOn(false)
                emitJs("eof", JSONObject())
            }
            MediaPlayer.Event.EncounteredError -> {
                setKeepScreenOn(false)
                emitJs("error", JSONObject().put("message", "VLC playback error"))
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
        if (!force && now - lastProgressEmitMs < 250L) return
        lastProgressEmitMs = now

        val payload = JSONObject().apply {
            put("time_pos", mp.time.coerceAtLeast(0L) / 1000.0)
            put("duration", mp.length.coerceAtLeast(0L) / 1000.0)
            put("is_playing", mp.isPlaying)
            put("is_buffering", lastBuffering)
            put("is_seeking", false)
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

    private fun setKeepScreenOn(on: Boolean) {
        activity.runOnUiThread {
            if (on) {
                activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            } else {
                activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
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
