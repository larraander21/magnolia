package com.chair.magnolia

import android.app.AlertDialog
import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.PixelFormat
import android.graphics.SurfaceTexture
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.text.InputType
import android.view.Gravity
import android.view.KeyEvent
import android.view.MotionEvent
import android.view.Surface
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.TextureView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.view.inputmethod.EditorInfo
import android.view.inputmethod.InputMethodManager
import android.webkit.JavascriptInterface
import android.webkit.WebView
import android.widget.EditText
import android.widget.FrameLayout
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import org.json.JSONObject

class MainActivity : TauriActivity() {
    override val handleBackNavigation: Boolean = false

    private var mpvContainer: FrameLayout? = null
    private var mpvTextureView: TextureView? = null
    private var mpvSurface: Surface? = null
    // Direct HW on Android TV draws into a SurfaceView (the system compositor scales it,
    // much sharper than a TextureView when zooming). Everything else keeps the TextureView.
    private var mpvSurfaceView: SurfaceView? = null
    private var surfaceViewActive: Boolean = false
    // Use SurfaceView (video + media-overlay subtitle SurfaceView) for libVLC only,
    // matching official VLC Android for direct SurfaceFlinger presentation underneath WebView.
    private var vlcVideoSurfaceView: SurfaceView? = null
    private var vlcSubSurfaceView: SurfaceView? = null
    private var vlcController: VlcPlayerController? = null
    private var vlcActive: Boolean = false
    private var activeWebView: WebView? = null
    private var isTvDevice: Boolean = false
    private var directVideoMode: Boolean = false
    // Unisoc/old Motorola class devices: their MediaCodec often can't decode HEVC (x265)
    private var lowEndHevcDevice: Boolean = false
    // "Direct HW+": draw the Direct HW video into a SurfaceView on any device
    private var surfaceMode: Boolean = false
    private var videoWidth: Int = 0
    private var videoHeight: Int = 0
    private var vlcVideoWidth: Int = 0
    private var vlcVideoHeight: Int = 0
        // Direct HW (vo=mediacodec_embed) ignores mpv's zoom/aspect options, so the Zoom & Aspect
    // menu is applied here by resizing the TextureView instead.
    private var directZoomMode: String = "fit"
    private var directPanscan: Double = 0.0
    private var directAspectOverride: Double = 0.0
    private var directZoomPercent: Int = 100
    private var folderPickerLauncher: ActivityResultLauncher<Uri?>? = null
    private var pendingFolderCallback: ((Uri?) -> Unit)? = null

    inner class MagnoliaWebInterface {
        @JavascriptInterface
        fun isLowEndHevcDevice(): Boolean = lowEndHevcDevice

        @JavascriptInterface
        fun vlcSetActive(active: Boolean) {
            runOnUiThread { setVlcActiveOnUiThread(active) }
        }

        @JavascriptInterface
        fun vlcLoad(url: String, startSeconds: Double) {
            runOnUiThread {
                vlcVideoWidth = 0
                vlcVideoHeight = 0
                setVlcActiveOnUiThread(true)
                vlcController?.load(url, startSeconds)
            }
        }

        @JavascriptInterface
        fun vlcTogglePlay() {
            runOnUiThread { vlcController?.togglePlay() }
        }

        @JavascriptInterface
        fun vlcPause() {
            runOnUiThread { vlcController?.pause() }
        }

        @JavascriptInterface
        fun vlcStop() {
            runOnUiThread { vlcController?.stop() }
        }

        @JavascriptInterface
        fun vlcSeek(seconds: Double) {
            runOnUiThread { vlcController?.seek(seconds) }
        }

        @JavascriptInterface
        fun vlcSetRate(rate: Float) {
            runOnUiThread { vlcController?.setRate(rate) }
        }

        @JavascriptInterface
        fun vlcSetVolume(percent: Int) {
            runOnUiThread { vlcController?.setVolume(percent) }
        }

        @JavascriptInterface
        fun vlcSetAudioTrack(id: Int) {
            runOnUiThread { vlcController?.setAudioTrack(id) }
        }

        @JavascriptInterface
        fun vlcSetSubtitleTrack(id: Int) {
            runOnUiThread { vlcController?.setSubtitleTrack(id) }
        }

        @JavascriptInterface
        fun vlcAddSubtitle(path: String) {
            runOnUiThread { vlcController?.addExternalSubtitle(path) }
        }

        @JavascriptInterface
        fun vlcSetSubtitleDelay(seconds: Double) {
            runOnUiThread { vlcController?.setSubtitleDelay(seconds) }
        }

        @JavascriptInterface
        fun vlcSetSubtitleSettings(settingsJson: String) {
            runOnUiThread { vlcController?.updateSubtitleSettings(settingsJson) }
        }

        @JavascriptInterface
        fun vlcSetProgressFast(fast: Boolean) {
            runOnUiThread { vlcController?.setFastProgress(fast) }
        }

                @JavascriptInterface
        fun setDirectScaling(mode: String, panscan: Double, aspect: Double, zoomPercent: Int) {
            runOnUiThread {
                directZoomMode = mode
                directPanscan = panscan.coerceIn(0.0, 1.0)
                directAspectOverride = if (aspect > 0.0) aspect else 0.0
                directZoomPercent = zoomPercent.coerceIn(50, 200)
                updateVideoLayout()
            }
        }
        @JavascriptInterface
        fun showKeyboard() {
            runOnUiThread {
                val wv = activeWebView ?: return@runOnUiThread
                wv.requestFocus()
                val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                @Suppress("DEPRECATION")
                imm?.showSoftInput(wv, InputMethodManager.SHOW_FORCED)
            }
        }

        @JavascriptInterface
        fun hideKeyboard() {
            runOnUiThread {
                val wv = activeWebView ?: return@runOnUiThread
                val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                imm?.hideSoftInputFromWindow(wv.windowToken, 0)
            }
        }

        @JavascriptInterface
        fun promptTextInput(title: String, initialValue: String) {
            runOnUiThread {
                val editText = EditText(this@MainActivity).apply {
                    setText(initialValue)
                    setSelection(initialValue.length)
                    isSingleLine = true
                    inputType = InputType.TYPE_CLASS_TEXT or InputType.TYPE_TEXT_FLAG_NO_SUGGESTIONS
                    imeOptions = EditorInfo.IME_ACTION_SEARCH
                    hint = title.ifBlank { "Search..." }
                    setPadding(36, 28, 36, 28)
                }

                val dismissIme = {
                    val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                    imm?.hideSoftInputFromWindow(editText.windowToken, 0)
                    activeWebView?.let { wv ->
                        imm?.hideSoftInputFromWindow(wv.windowToken, 0)
                        wv.requestFocus()
                    }
                }

                val submit: (AlertDialog) -> Unit = { dialog ->
                    val text = editText.text?.toString() ?: ""
                    dismissIme()
                    dialog.dismiss()
                    val quoted = JSONObject.quote(text)
                    activeWebView?.evaluateJavascript(
                        "window.__magnoliaNativeTextSubmit && window.__magnoliaNativeTextSubmit($quoted);",
                        null
                    )
                }

                val dialog = AlertDialog.Builder(this@MainActivity)
                    .setTitle(title.ifBlank { "Search" })
                    .setView(editText)
                    .setPositiveButton("OK", null)
                    .setNegativeButton("Cancel") { d, _ ->
                        dismissIme()
                        d.dismiss()
                    }
                    .setOnDismissListener { dismissIme() }
                    .create()

                dialog.window?.setSoftInputMode(WindowManager.LayoutParams.SOFT_INPUT_STATE_ALWAYS_VISIBLE)
                dialog.setOnShowListener {
                    dialog.getButton(AlertDialog.BUTTON_POSITIVE)?.setOnClickListener {
                        submit(dialog)
                    }
                    editText.requestFocus()
                    editText.postDelayed({
                        val imm = getSystemService(Context.INPUT_METHOD_SERVICE) as? InputMethodManager
                        @Suppress("DEPRECATION")
                        imm?.showSoftInput(editText, InputMethodManager.SHOW_FORCED)
                    }, 120)
                }
                editText.setOnEditorActionListener { _, actionId, event ->
                    if (
                        actionId == EditorInfo.IME_ACTION_SEARCH ||
                        actionId == EditorInfo.IME_ACTION_DONE ||
                        actionId == EditorInfo.IME_ACTION_GO ||
                        (event != null && event.keyCode == KeyEvent.KEYCODE_ENTER && event.action == KeyEvent.ACTION_DOWN)
                    ) {
                        submit(dialog)
                        true
                    } else {
                        false
                    }
                }
                dialog.show()
            }
        }
    }

    private val surfaceViewCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
            if (!surfaceViewActive) return
            val f = holder.surfaceFrame
            MagnoliaBridge.nativeAttachSurface(holder.surface, f.width(), f.height())
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            if (surfaceViewActive && width > 0 && height > 0) {
                MagnoliaBridge.nativeResizeSurface(width, height)
            }
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            // only when the app goes away while Direct HW is showing; leaving the mode
            // clears surfaceViewActive first and re-attaches the TextureView surface
            if (surfaceViewActive) {
                MagnoliaBridge.nativeDetachSurface()
            }
        }
    }

    private val textureListener = object : TextureView.SurfaceTextureListener {
        override fun onSurfaceTextureAvailable(surfaceTexture: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                surfaceTexture.setDefaultBufferSize(width, height)
            }
            val oldSurface = mpvSurface
            val newSurface = Surface(surfaceTexture)
            mpvSurface = newSurface
            if (!surfaceViewActive) {
                MagnoliaBridge.nativeAttachSurface(newSurface, width, height)
            }
            oldSurface?.release()
        }

        override fun onSurfaceTextureSizeChanged(surfaceTexture: SurfaceTexture, width: Int, height: Int) {
            if (width > 0 && height > 0) {
                surfaceTexture.setDefaultBufferSize(width, height)
            }
            if (!surfaceViewActive) {
                MagnoliaBridge.nativeResizeSurface(width, height)
            }
        }

        override fun onSurfaceTextureDestroyed(surfaceTexture: SurfaceTexture): Boolean {
            if (!surfaceViewActive) {
                MagnoliaBridge.nativeDetachSurface()
            }
            mpvSurface?.release()
            mpvSurface = null
            return true
        }

        override fun onSurfaceTextureUpdated(surfaceTexture: SurfaceTexture) {
            // No-op: mpv pushes frames directly into the SurfaceTexture.
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Load libmpv and the Rust library and initialize JNI + TLS verifier BEFORE
        // TauriActivity/WryActivity launches Rust setup() and any HTTPS calls.
        isTvDevice = detectAndroidTv()
        directVideoMode = detectPreferDirectMediaCodec()
        lowEndHevcDevice = directVideoMode
        MagnoliaBridge.initNative(this, applicationContext, isTvDevice, directVideoMode)

        folderPickerLauncher = registerForActivityResult(
            ActivityResultContracts.OpenDocumentTree()
        ) { uri ->
            val cb = pendingFolderCallback
            pendingFolderCallback = null
            cb?.invoke(uri)
        }

        super.onCreate(savedInstanceState)

        try {
            WindowCompat.setDecorFitsSystemWindows(window, false)
            window.setBackgroundDrawable(ColorDrawable(Color.BLACK))
            if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.P) {
                window.attributes = window.attributes.apply {
                    layoutInDisplayCutoutMode =
                        WindowManager.LayoutParams.LAYOUT_IN_DISPLAY_CUTOUT_MODE_SHORT_EDGES
                }
            }
            @Suppress("DEPRECATION")
            window.statusBarColor = Color.TRANSPARENT
            @Suppress("DEPRECATION")
            window.navigationBarColor = Color.TRANSPARENT
            WindowInsetsControllerCompat(window, window.decorView).apply {
                isAppearanceLightStatusBars = false
                isAppearanceLightNavigationBars = false
            }
        } catch (_: Throwable) {
            // Older Fire OS / TV ROMs may restrict system bar styling; safe to ignore.
        }

        onBackPressedDispatcher.addCallback(this, object : OnBackPressedCallback(true) {
            override fun handleOnBackPressed() {
                val wv = activeWebView
                if (wv != null) {
                    wv.evaluateJavascript(
                        "window.dispatchEvent(new CustomEvent('magnolia-android-back', { cancelable: true }));",
                        null
                    )
                } else {
                    finish()
                }
            }
        })
    }

    override fun setContentView(view: View?) {
        if (view is WebView) {
            activeWebView = view
            MagnoliaBridge.attachWebView(view)

            val container = FrameLayout(this).apply {
                layoutParams = ViewGroup.LayoutParams(
                    ViewGroup.LayoutParams.MATCH_PARENT,
                    ViewGroup.LayoutParams.MATCH_PARENT
                )
                setBackgroundColor(Color.BLACK)
            }
            mpvContainer = container

            // Use TextureView (not SurfaceView) so mpv renders inside the normal View hierarchy
            // cleanly underneath the transparent WebView with zero SurfaceFlinger hole-punch
            // glitches or Chromium white-box backdrop artifacts.
            val textureView = TextureView(this).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    Gravity.CENTER
                )
                isOpaque = true
                isFocusable = false
                isFocusableInTouchMode = false
                isClickable = false
                surfaceTextureListener = textureListener
            }
            mpvTextureView = textureView

            val surfaceView = SurfaceView(this).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    Gravity.CENTER
                )
                visibility = View.GONE
                isFocusable = false
                isFocusableInTouchMode = false
                isClickable = false
                holder.addCallback(surfaceViewCallback)
            }
            mpvSurfaceView = surfaceView

            view.setBackgroundColor(Color.TRANSPARENT)
            view.overScrollMode = View.OVER_SCROLL_NEVER
            view.isFocusable = true
            view.isFocusableInTouchMode = true

            val vlcVidView = SurfaceView(this).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    Gravity.CENTER
                )
                visibility = View.GONE
                isFocusable = false
                isFocusableInTouchMode = false
                isClickable = false
            }
            val vlcSubView = SurfaceView(this).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    Gravity.CENTER
                )
                // MediaOverlay places the subtitle surface directly above the video SurfaceView
                // while staying underneath the transparent WebView window.
                setZOrderMediaOverlay(true)
                holder.setFormat(PixelFormat.TRANSLUCENT)
                visibility = View.GONE
                isFocusable = false
                isFocusableInTouchMode = false
                isClickable = false
            }
            vlcVideoSurfaceView = vlcVidView
            vlcSubSurfaceView = vlcSubView
            vlcController = VlcPlayerController(
                activity = this,
                videoSurfaceView = vlcVidView,
                subtitlesSurfaceView = vlcSubView,
                webViewProvider = { activeWebView },
                onVideoSizeChanged = { w, h -> updateVlcVideoSize(w, h) }
            )

            container.addView(textureView)
            container.addView(surfaceView)
            container.addView(vlcVidView)
            container.addView(vlcSubView)
            container.addView(
                view,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
            )
            container.addOnLayoutChangeListener { _, l, t, r, b, ol, ot, or_, ob ->
                if ((r - l) != (or_ - ol) || (b - t) != (ob - ot)) {
                    updateVideoLayout()
                }
            }
            super.setContentView(container)

            ViewCompat.setOnApplyWindowInsetsListener(container) { _, insets ->
                MagnoliaBridge.applyWindowInsets(insets)
                insets
            }
            ViewCompat.requestApplyInsets(container)
            view.requestFocus()
            return
        }
        super.setContentView(view)
    }

    override fun onWebViewCreate(webView: WebView) {
        super.onWebViewCreate(webView)
        activeWebView = webView
        MagnoliaBridge.attachWebView(webView)
        webView.setBackgroundColor(Color.TRANSPARENT)
        webView.overScrollMode = View.OVER_SCROLL_NEVER
        webView.settings.mediaPlaybackRequiresUserGesture = false
        try {
            webView.addJavascriptInterface(MagnoliaWebInterface(), "MagnoliaAndroid")
        } catch (_: Throwable) {}
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        val code = event.keyCode

        // Hardware media keys (Play/Pause/FF/RW/Next/Prev) on TV remotes & Bluetooth controllers
        val mediaAction = when (code) {
            KeyEvent.KEYCODE_MEDIA_PLAY_PAUSE -> "play_pause"
            KeyEvent.KEYCODE_MEDIA_PLAY -> "play"
            KeyEvent.KEYCODE_MEDIA_PAUSE -> "pause"
            KeyEvent.KEYCODE_MEDIA_FAST_FORWARD -> "fast_forward"
            KeyEvent.KEYCODE_MEDIA_REWIND -> "rewind"
            KeyEvent.KEYCODE_MEDIA_NEXT -> "next"
            KeyEvent.KEYCODE_MEDIA_PREVIOUS -> "previous"
            else -> null
        }
        if (mediaAction != null) {
            if (event.action == KeyEvent.ACTION_DOWN) {
                activeWebView?.evaluateJavascript(
                    "window.dispatchEvent(new CustomEvent('magnolia-media-key',{detail:'$mediaAction'}));",
                    null
                )
            }
            return true
        }

        // On Fire TV / Android TV, route D-Pad & Select directly to our spatial navigator
        // so Amazon/Android WebView's built-in scroll behavior cannot swallow focus changes.
        if (isTvDevice) {
            val tvKey = when (code) {
                KeyEvent.KEYCODE_DPAD_UP -> "ArrowUp"
                KeyEvent.KEYCODE_DPAD_DOWN -> "ArrowDown"
                KeyEvent.KEYCODE_DPAD_LEFT -> "ArrowLeft"
                KeyEvent.KEYCODE_DPAD_RIGHT -> "ArrowRight"
                KeyEvent.KEYCODE_DPAD_CENTER,
                KeyEvent.KEYCODE_ENTER,
                KeyEvent.KEYCODE_NUMPAD_ENTER,
                KeyEvent.KEYCODE_BUTTON_A -> "Enter"
                KeyEvent.KEYCODE_MENU -> "ContextMenu"
                else -> null
            }
            if (tvKey != null) {
                if (event.action == KeyEvent.ACTION_DOWN) {
                    activeWebView?.evaluateJavascript(
                        "window.__magnoliaTvKey && window.__magnoliaTvKey('$tvKey');",
                        null
                    )
                }
                return true
            }
        }

        return super.dispatchKeyEvent(event)
    }
    override fun dispatchTouchEvent(ev: MotionEvent): Boolean {
        val handled = super.dispatchTouchEvent(ev)
        if (ev.actionMasked == MotionEvent.ACTION_UP) {
            MagnoliaBridge.scheduleImmersiveRecheck()
        }
        return handled
    }
    override fun onWindowFocusChanged(hasFocus: Boolean) {
        super.onWindowFocusChanged(hasFocus)
        if (hasFocus) {
            MagnoliaBridge.reapplyImmersive()
        }
    }

    override fun onResume() {
        super.onResume()
        MagnoliaBridge.reapplyImmersive()
        MagnoliaBridge.updateActivity(this)
        MagnoliaBridge.syncSafeArea()
        if (vlcActive) {
            vlcController?.onActivityResumed()
            updateVideoLayout()
        }
    }

    override fun onStop() {
        super.onStop()
        vlcController?.pause()
        MagnoliaBridge.nativeOnAppBackgrounded()
    }

    override fun onDestroy() {
        vlcController?.release()
        MagnoliaBridge.onActivityDestroyed(this)
        super.onDestroy()
    }

    fun launchFolderPicker(callback: (Uri?) -> Unit) {
        val launcher = folderPickerLauncher
        if (launcher == null) {
            callback(null)
            return
        }
        pendingFolderCallback = callback
        try {
            launcher.launch(null)
        } catch (_: Throwable) {
            pendingFolderCallback = null
            callback(null)
        }
    }

    private fun detectAndroidTv(): Boolean {
        val uiModeManager = getSystemService(Context.UI_MODE_SERVICE) as? UiModeManager
        if (uiModeManager?.currentModeType == Configuration.UI_MODE_TYPE_TELEVISION) {
            return true
        }
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_LEANBACK)) {
            return true
        }
        if (packageManager.hasSystemFeature("amazon.hardware.fire_tv")) {
            return true
        }
        @Suppress("DEPRECATION")
        if (packageManager.hasSystemFeature(PackageManager.FEATURE_TELEVISION)) {
            return true
        }
        return false
    }

    private fun setVlcActiveOnUiThread(active: Boolean) {
        vlcActive = active
        if (active) {
            mpvTextureView?.visibility = View.INVISIBLE
            mpvSurfaceView?.visibility = View.GONE
            vlcVideoSurfaceView?.visibility = View.VISIBLE
            vlcSubSurfaceView?.visibility = View.VISIBLE
            vlcController?.setActive(true)
            updateVideoLayout()
        } else {
            vlcController?.setActive(false)
            vlcVideoSurfaceView?.visibility = View.GONE
            vlcSubSurfaceView?.visibility = View.GONE
            val tv = mpvTextureView
            val sv = mpvSurfaceView
            val wantSurface = directVideoMode && (isTvDevice || surfaceMode)
            surfaceViewActive = wantSurface
            if (wantSurface) {
                sv?.visibility = View.VISIBLE
                tv?.visibility = View.INVISIBLE
            } else {
                tv?.visibility = View.VISIBLE
                sv?.visibility = View.GONE
                val s = mpvSurface
                if (s != null && s.isValid && tv != null) {
                    MagnoliaBridge.nativeAttachSurface(s, tv.width, tv.height)
                }
            }
            updateVideoLayout()
        }
    }

    // Direct HW on a TV uses the SurfaceView; every other case uses the TextureView.
    private fun syncVideoSurface() {
        if (vlcActive) return
        val tv = mpvTextureView ?: return
        val sv = mpvSurfaceView ?: return
        val want = directVideoMode && (isTvDevice || surfaceMode)
        if (want == surfaceViewActive) return
        if (want) {
            surfaceViewActive = true
            sv.visibility = View.VISIBLE // surfaceCreated hands the new surface to mpv
            tv.visibility = View.INVISIBLE
        } else {
            surfaceViewActive = false
            val s = mpvSurface
            if (s != null && s.isValid) {
                MagnoliaBridge.nativeAttachSurface(s, tv.width, tv.height)
            }
            tv.visibility = View.VISIBLE
            sv.visibility = View.GONE
        }
    }

    private fun updateVlcVideoSize(width: Int, height: Int) {
        runOnUiThread {
            if (width > 0 && height > 0 && (vlcVideoWidth != width || vlcVideoHeight != height)) {
                vlcVideoWidth = width
                vlcVideoHeight = height
                if (vlcActive) {
                    updateVideoLayout()
                }
            }
        }
    }

    fun updateVideoLayout(directMode: Boolean? = null, width: Int? = null, height: Int? = null, surfaceModeArg: Boolean? = null) {
        runOnUiThread {
            if (directMode != null) directVideoMode = directMode
            if (surfaceModeArg != null) surfaceMode = surfaceModeArg
            if (width != null) videoWidth = width
            if (height != null) videoHeight = height
            syncVideoSurface()

            if (vlcActive) {
                vlcController?.setForceAspectFill(directZoomMode == "stretch" || directAspectOverride > 0.0)
            }

            val tv = mpvTextureView ?: return@runOnUiThread
            val container = mpvContainer ?: return@runOnUiThread
            val cw = container.width
            val ch = container.height

            val activeVideoW = if (vlcActive) vlcVideoWidth else videoWidth
            val activeVideoH = if (vlcActive) vlcVideoHeight else videoHeight

            val targetW: Int
            val targetH: Int
            val useDirectLayout = directVideoMode || vlcActive
            if (!useDirectLayout || activeVideoW <= 0 || activeVideoH <= 0 || cw <= 0 || ch <= 0) {
                targetW = FrameLayout.LayoutParams.MATCH_PARENT
                targetH = FrameLayout.LayoutParams.MATCH_PARENT
            } else {
                val srcAspect =
                    if (directAspectOverride > 0.0) directAspectOverride
                    else activeVideoW.toDouble() / activeVideoH.toDouble()
                val containerAspect = cw.toDouble() / ch.toDouble()

                // "fit" (contain) and "fill" (cover) sizes for the chosen aspect
                val fitW: Double
                val fitH: Double
                val fillW: Double
                val fillH: Double
                if (srcAspect > containerAspect) {
                    fitW = cw.toDouble(); fitH = cw / srcAspect
                    fillH = ch.toDouble(); fillW = ch * srcAspect
                } else {
                    fitH = ch.toDouble(); fitW = ch * srcAspect
                    fillW = cw.toDouble(); fillH = cw / srcAspect
                }

                var w: Double
                var h: Double
                when (directZoomMode) {
                    "stretch" -> { w = cw.toDouble(); h = ch.toDouble() }
                    "original" -> { h = activeVideoH.toDouble(); w = h * srcAspect }
                    "fill" -> { w = fillW; h = fillH }
                    else -> {
                        w = fitW + (fillW - fitW) * directPanscan
                        h = fitH + (fillH - fitH) * directPanscan
                    }
                }
                if (directZoomPercent != 100) {
                    w *= directZoomPercent / 100.0
                    h *= directZoomPercent / 100.0
                }
                targetW = w.toInt().coerceAtLeast(1)
                targetH = h.toInt().coerceAtLeast(1)
            }

            val targets = if (vlcActive) {
                listOfNotNull<View>(vlcVideoSurfaceView, vlcSubSurfaceView)
            } else {
                listOfNotNull<View>(tv, mpvSurfaceView)
            }
            for (v in targets) {
                val cur = v.layoutParams as? FrameLayout.LayoutParams
                if (cur == null || cur.width != targetW || cur.height != targetH || cur.gravity != Gravity.CENTER) {
                    v.layoutParams = FrameLayout.LayoutParams(targetW, targetH, Gravity.CENTER)
                }
            }
        }
    }

    private fun readSystemProperty(key: String): String {
        return try {
            val cls = Class.forName("android.os.SystemProperties")
            val get = cls.getMethod("get", String::class.java, String::class.java)
            (get.invoke(null, key, "") as? String) ?: ""
        } catch (_: Throwable) {
            ""
        }
    }

    private fun detectPreferDirectMediaCodec(): Boolean {
        if (isTvDevice) return false
        val platform = readSystemProperty("ro.board.platform")
        val soc = if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.S) Build.SOC_MODEL else ""
        val hw = listOf(
            Build.HARDWARE,
            Build.BOARD,
            Build.DEVICE,
            Build.MODEL,
            Build.PRODUCT,
            platform,
            soc
        ).joinToString(" ").lowercase()
        val manufacturer = Build.MANUFACTURER.lowercase()
        val device = Build.DEVICE.lowercase()

        // Unisoc / Spreadtrum SoCs (e.g. Moto G20 XT2128 / codename "java" / ums512 / Mali-G52)
        // struggle with in-process OpenGL vo=gpu alongside Chromium WebView (black video + white
        // boxes). Direct MediaCodec rendering (vo=mediacodec_embed + hwdec=mediacodec) bypasses
        // OpenGL completely for smooth 60fps hardware playback with zero WebView GPU contention.
        return hw.contains("ums") ||
            hw.contains("sprd") ||
            hw.contains("unisoc") ||
            hw.contains("sp98") ||
            hw.contains("sc98") ||
            hw.contains("s9863") ||
            hw.contains("t610") ||
            hw.contains("t612") ||
            hw.contains("t606") ||
            hw.contains("t700") ||
            hw.contains("xt2128") ||
            hw.contains("moto g(20)") ||
            hw.contains("moto g20") ||
            hw.contains("moto g²⁰") ||
            (manufacturer.contains("motorola") && device == "java")
    }
}
