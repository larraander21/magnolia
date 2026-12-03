package com.chair.magnolia

import android.app.UiModeManager
import android.content.Context
import android.content.Intent
import android.content.pm.PackageManager
import android.content.res.Configuration
import android.graphics.Color
import android.graphics.drawable.ColorDrawable
import android.net.Uri
import android.os.Build
import android.os.Bundle
import android.view.KeyEvent
import android.view.SurfaceHolder
import android.view.SurfaceView
import android.view.View
import android.view.ViewGroup
import android.view.WindowManager
import android.webkit.WebView
import android.widget.FrameLayout
import androidx.activity.OnBackPressedCallback
import androidx.activity.result.ActivityResultLauncher
import androidx.activity.result.contract.ActivityResultContracts
import androidx.core.view.ViewCompat
import androidx.core.view.WindowCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat

class MainActivity : TauriActivity() {
    override val handleBackNavigation: Boolean = false

    private var mpvSurfaceView: SurfaceView? = null
    private var activeWebView: WebView? = null
    private var folderPickerLauncher: ActivityResultLauncher<Uri?>? = null
    private var pendingFolderCallback: ((Uri?) -> Unit)? = null

    private val surfaceCallback = object : SurfaceHolder.Callback {
        override fun surfaceCreated(holder: SurfaceHolder) {
            val frame = holder.surfaceFrame
            MagnoliaBridge.nativeAttachSurface(
                holder.surface,
                frame.width(),
                frame.height()
            )
        }

        override fun surfaceChanged(holder: SurfaceHolder, format: Int, width: Int, height: Int) {
            MagnoliaBridge.nativeResizeSurface(width, height)
        }

        override fun surfaceDestroyed(holder: SurfaceHolder) {
            MagnoliaBridge.nativeDetachSurface()
        }
    }

    override fun onCreate(savedInstanceState: Bundle?) {
        // Load libmpv and the Rust library and initialize JNI + TLS verifier BEFORE
        // TauriActivity/WryActivity launches Rust setup() and any HTTPS calls.
        val tv = detectAndroidTv()
        MagnoliaBridge.initNative(this, applicationContext, tv)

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
                        "window.dispatchEvent(new CustomEvent('magnolia-android-back'));",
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

            val surfaceView = SurfaceView(this).apply {
                layoutParams = FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
                isFocusable = false
                isFocusableInTouchMode = false
                isClickable = false
                setZOrderMediaOverlay(false)
                setZOrderOnTop(false)
                holder.addCallback(surfaceCallback)
            }
            mpvSurfaceView = surfaceView

            view.setBackgroundColor(Color.TRANSPARENT)
            view.overScrollMode = View.OVER_SCROLL_NEVER
            view.isFocusable = true
            view.isFocusableInTouchMode = true

            container.addView(surfaceView)
            container.addView(
                view,
                FrameLayout.LayoutParams(
                    FrameLayout.LayoutParams.MATCH_PARENT,
                    FrameLayout.LayoutParams.MATCH_PARENT
                )
            )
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
    }

    override fun dispatchKeyEvent(event: KeyEvent): Boolean {
        if (event.action == KeyEvent.ACTION_DOWN) {
            val mediaAction = when (event.keyCode) {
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
                activeWebView?.evaluateJavascript(
                    "window.dispatchEvent(new CustomEvent('magnolia-media-key',{detail:'$mediaAction'}));",
                    null
                )
                return true
            }
        }
        return super.dispatchKeyEvent(event)
    }

    override fun onResume() {
        super.onResume()
        MagnoliaBridge.updateActivity(this)
        MagnoliaBridge.syncSafeArea()
    }

    override fun onStop() {
        super.onStop()
        MagnoliaBridge.nativeOnAppBackgrounded()
    }

    override fun onDestroy() {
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
        return false
    }
}
