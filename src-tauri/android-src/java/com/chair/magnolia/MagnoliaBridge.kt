package com.chair.magnolia

import android.app.Activity
import android.content.ClipData
import android.content.ClipboardManager
import android.content.ContentValues
import android.content.Context
import android.content.Intent
import android.net.Uri
import android.os.Build
import android.os.Environment
import android.provider.DocumentsContract
import android.provider.MediaStore
import android.provider.OpenableColumns
import android.util.Log
import android.view.Surface
import android.view.View
import android.view.WindowManager
import android.webkit.WebView
import androidx.core.view.ViewCompat
import androidx.core.view.WindowInsetsCompat
import androidx.core.view.WindowInsetsControllerCompat
import java.io.File
import java.io.FileOutputStream
import java.lang.ref.WeakReference
import java.util.UUID
import java.util.concurrent.CountDownLatch
import java.util.concurrent.TimeUnit
import java.util.concurrent.atomic.AtomicBoolean

object MagnoliaBridge {
    private const val TAG = "MagnoliaBridge"
    private val nativeLoaded = AtomicBoolean(false)

    @Volatile
    private var appContext: Context? = null

    @Volatile
    private var activityRef: WeakReference<MainActivity>? = null

    @Volatile
    private var webViewRef: WeakReference<WebView>? = null

    @Volatile
    private var isTvDevice: Boolean = false

    @Volatile
    private var isImmersive: Boolean = false

    @JvmStatic
    external fun nativeInitBridge(isTv: Boolean, preferSwDecode: Boolean)

    @JvmStatic
    external fun nativeInitTls(context: Context)

    @JvmStatic
    external fun nativeAttachSurface(surface: Surface, width: Int, height: Int)

    @JvmStatic
    external fun nativeResizeSurface(width: Int, height: Int)

    @JvmStatic
    external fun nativeDetachSurface()

    @JvmStatic
    external fun nativeOnAppBackgrounded()

    fun initNative(
        activity: MainActivity,
        context: Context,
        isTv: Boolean,
        preferSwDecode: Boolean
    ) {
        appContext = context.applicationContext
        activityRef = WeakReference(activity)
        isTvDevice = isTv

        if (nativeLoaded.compareAndSet(false, true)) {
            try {
                System.loadLibrary("mpv")
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to load libmpv.so", t)
            }
            try {
                System.loadLibrary("magnolia_tauri_app_lib")
            } catch (t: Throwable) {
                Log.e(TAG, "Failed to load libmagnolia_tauri_app_lib.so", t)
            }
            try {
                nativeInitBridge(isTv, preferSwDecode)
            } catch (t: Throwable) {
                Log.e(TAG, "nativeInitBridge failed", t)
            }
            try {
                nativeInitTls(context.applicationContext)
            } catch (t: Throwable) {
                Log.e(TAG, "nativeInitTls failed", t)
            }
        }
    }

    fun updateActivity(activity: MainActivity) {
        activityRef = WeakReference(activity)
    }

    fun onActivityDestroyed(activity: MainActivity) {
        if (activityRef?.get() === activity) {
            activityRef = null
        }
    }

    fun attachWebView(webView: WebView) {
        webViewRef = WeakReference(webView)
        syncSafeArea()
    }

    private fun applySystemBarsVisibility(activity: MainActivity, hidden: Boolean) {
        val window = activity.window ?: return
        val decor = window.decorView
        val controller = WindowInsetsControllerCompat(window, decor)
        if (hidden) {
            if (android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.R) {
                @Suppress("DEPRECATION")
                window.addFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN)
                @Suppress("DEPRECATION")
                decor.systemUiVisibility = (
                    View.SYSTEM_UI_FLAG_IMMERSIVE_STICKY
                        or View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                        or View.SYSTEM_UI_FLAG_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_FULLSCREEN
                )
            }
            controller.systemBarsBehavior =
                WindowInsetsControllerCompat.BEHAVIOR_SHOW_TRANSIENT_BARS_BY_SWIPE
            controller.hide(WindowInsetsCompat.Type.systemBars())
        } else {
            if (android.os.Build.VERSION.SDK_INT < android.os.Build.VERSION_CODES.R) {
                @Suppress("DEPRECATION")
                window.clearFlags(WindowManager.LayoutParams.FLAG_FULLSCREEN)
                @Suppress("DEPRECATION")
                decor.systemUiVisibility = (
                    View.SYSTEM_UI_FLAG_LAYOUT_STABLE
                        or View.SYSTEM_UI_FLAG_LAYOUT_HIDE_NAVIGATION
                        or View.SYSTEM_UI_FLAG_LAYOUT_FULLSCREEN
                )
            }
            controller.show(WindowInsetsCompat.Type.systemBars())
        }
    }

    // Notification shade / quick settings / swipe gestures can leave the system
    // bars showing after the player went immersive: hide them again.
    // Re-post with short delays because Android ignores hide() while the shade
    // is still animating closed on focus return.
    @JvmStatic
    fun scheduleImmersiveRecheck() {
        if (!isImmersive) return
        val activity = activityRef?.get() ?: return
        val decor = activity.window?.decorView ?: return
        for (delay in longArrayOf(200L, 700L, 1500L)) {
            decor.postDelayed({
                if (isImmersive) applySystemBarsVisibility(activity, true)
            }, delay)
        }
    }
    fun reapplyImmersive() {
        if (!isImmersive) return
        val activity = activityRef?.get() ?: return
        activity.runOnUiThread {
            if (!isImmersive) return@runOnUiThread
            applySystemBarsVisibility(activity, true)
            val decor = activity.window?.decorView ?: return@runOnUiThread
            decor.postDelayed({
                if (isImmersive) applySystemBarsVisibility(activity, true)
            }, 150)
            decor.postDelayed({
                if (isImmersive) applySystemBarsVisibility(activity, true)
            }, 500)
        }
    }

    fun applyWindowInsets(insets: WindowInsetsCompat) {
        if (isImmersive && insets.isVisible(WindowInsetsCompat.Type.systemBars())) {
            activityRef?.get()?.window?.decorView?.postDelayed({ reapplyImmersive() }, 2500)
        }
        val wv = webViewRef?.get() ?: return
        val density = wv.resources.displayMetrics.density.coerceAtLeast(1f)
        val cutout = insets.getInsets(WindowInsetsCompat.Type.displayCutout())
        val bars = insets.getInsets(WindowInsetsCompat.Type.systemBars())

        val topPx = if (isImmersive) cutout.top else maxOf(cutout.top, bars.top)
        val bottomPx = if (isImmersive) cutout.bottom else maxOf(cutout.bottom, bars.bottom)
        val leftPx = maxOf(cutout.left, bars.left)
        val rightPx = maxOf(cutout.right, bars.right)

        val topDp = topPx / density
        val bottomDp = bottomPx / density
        val leftDp = leftPx / density
        val rightDp = rightPx / density

        val js = "(function(){var r=document.documentElement;if(!r)return;" +
            "r.style.setProperty('--android-safe-top','${"%.1f".format(java.util.Locale.US, topDp)}px');" +
            "r.style.setProperty('--android-safe-bottom','${"%.1f".format(java.util.Locale.US, bottomDp)}px');" +
            "r.style.setProperty('--android-safe-left','${"%.1f".format(java.util.Locale.US, leftDp)}px');" +
            "r.style.setProperty('--android-safe-right','${"%.1f".format(java.util.Locale.US, rightDp)}px');})();"

        wv.post {
            wv.evaluateJavascript(js, null)
        }
    }

    @JvmStatic
    fun syncSafeArea() {
        val activity = activityRef?.get() ?: return
        activity.runOnUiThread {
            val root = activity.window?.decorView ?: return@runOnUiThread
            val insets = ViewCompat.getRootWindowInsets(root) ?: return@runOnUiThread
            applyWindowInsets(insets)
        }
    }

    @JvmStatic
    fun setKeepScreenOn(enabled: Boolean) {
        val activity = activityRef?.get() ?: return
        activity.runOnUiThread {
            if (enabled) {
                activity.window.addFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            } else {
                activity.window.clearFlags(WindowManager.LayoutParams.FLAG_KEEP_SCREEN_ON)
            }
        }
    }

    @JvmStatic
    fun setImmersiveMode(hidden: Boolean) {
        isImmersive = hidden
        val activity = activityRef?.get() ?: return
        activity.runOnUiThread {
            applySystemBarsVisibility(activity, hidden)
            if (hidden) {
                // Android can ignore hide() while the bars are still animating back in from the
                // previous exit, so retry a few times
                for (delay in longArrayOf(150L, 500L, 1200L)) {
                    activity.window.decorView.postDelayed({
                        if (isImmersive) applySystemBarsVisibility(activity, true)
                    }, delay)
                }
            }
            activity.window.decorView.postDelayed({ syncSafeArea() }, 180)
        }
    }

    @JvmStatic
    fun setDirectVideoMode(direct: Boolean) {
        activityRef?.get()?.updateVideoLayout(directMode = direct)
    }

    @JvmStatic
    fun setSurfaceVideoMode(surface: Boolean) {
        activityRef?.get()?.updateVideoLayout(surfaceModeArg = surface)
    }

    @JvmStatic
    fun setVideoSize(width: Int, height: Int) {
        activityRef?.get()?.updateVideoLayout(width = width, height = height)
    }

    @JvmStatic
    fun getDeviceInfo(): String {
        return "${Build.MODEL} (${Build.HARDWARE} · ${Build.BOARD} · ${Build.DEVICE}, API ${Build.VERSION.SDK_INT})"
    }

    @JvmStatic
    fun setKeepAlive(enabled: Boolean) {
        val ctx = appContext ?: return
        try {
            val intent = Intent(ctx, MagnoliaKeepAliveService::class.java)
            if (enabled) {
                if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.O) {
                    ctx.startForegroundService(intent)
                } else {
                    ctx.startService(intent)
                }
            } else {
                ctx.stopService(intent)
            }
        } catch (t: Throwable) {
            Log.e(TAG, "setKeepAlive($enabled) failed", t)
        }
    }

    @JvmStatic
    fun openExternalUrl(url: String) {
        val ctx: Context = activityRef?.get() ?: appContext ?: return
        val runBlock: () -> Unit = {
            try {
                val intent = Intent(Intent.ACTION_VIEW, Uri.parse(url)).apply {
                    if (ctx !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }
                ctx.startActivity(intent)
            } catch (t: Throwable) {
                Log.e(TAG, "openExternalUrl failed for $url", t)
            }
        }
        val act = activityRef?.get()
        if (act != null) act.runOnUiThread(runBlock) else runBlock()
    }

    @JvmStatic
    fun openExternalVideo(url: String, player: String, title: String) {
        val ctx: Context = activityRef?.get() ?: appContext ?: return
        val runBlock: () -> Unit = {
            try {
                val uri = Uri.parse(url)
                val baseIntent = Intent(Intent.ACTION_VIEW).apply {
                    setDataAndType(uri, "video/*")
                    putExtra("title", title)
                    putExtra("name", title)
                    if (ctx !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                }

                val targetPackages = when (player.lowercase()) {
                    "vlc" -> listOf("org.videolan.vlc")
                    "mx" -> listOf("com.mxtech.videoplayer.pro", "com.mxtech.videoplayer.ad")
                    "just" -> listOf("com.brouken.player")
                    "nova" -> listOf("org.courville.nova")
                    else -> emptyList()
                }

                var launched = false
                for (pkg in targetPackages) {
                    val pkgIntent = Intent(baseIntent).apply { setPackage(pkg) }
                    if (pkgIntent.resolveActivity(ctx.packageManager) != null) {
                        ctx.startActivity(pkgIntent)
                        launched = true
                        break
                    }
                }
                if (!launched) {
                    val chooser = Intent.createChooser(baseIntent, "Open video with").apply {
                        if (ctx !is Activity) addFlags(Intent.FLAG_ACTIVITY_NEW_TASK)
                    }
                    ctx.startActivity(chooser)
                }
            } catch (t: Throwable) {
                Log.e(TAG, "openExternalVideo($player) failed", t)
            }
        }
        val act = activityRef?.get()
        if (act != null) act.runOnUiThread(runBlock) else runBlock()
    }

    @JvmStatic
    fun copyToClipboard(text: String) {
        val ctx = appContext ?: return
        val runBlock: () -> Unit = {
            try {
                val cm = ctx.getSystemService(Context.CLIPBOARD_SERVICE) as? ClipboardManager
                cm?.setPrimaryClip(ClipData.newPlainText("Magnolia", text))
            } catch (t: Throwable) {
                Log.e(TAG, "copyToClipboard failed", t)
            }
        }
        val act = activityRef?.get()
        if (act != null) act.runOnUiThread(runBlock) else runBlock()
    }

    @JvmStatic
    fun finishApp() {
        val act = activityRef?.get() ?: return
        act.runOnUiThread {
            act.finish()
        }
    }

    @JvmStatic
    fun stageContentUri(uriStr: String): String? {
        val ctx = appContext ?: return null
        return try {
            val uri = Uri.parse(uriStr)
            var fileName = queryDisplayName(ctx, uri) ?: "file_${UUID.randomUUID()}"
            fileName = fileName.replace(Regex("[\\\\/:*?\"<>|]"), "_")
            val stageDir = File(ctx.cacheDir, "magnolia-staged/${UUID.randomUUID()}")
            stageDir.mkdirs()
            val outFile = File(stageDir, fileName)
            ctx.contentResolver.openInputStream(uri)?.use { input ->
                FileOutputStream(outFile).use { output ->
                    input.copyTo(output)
                }
            } ?: return null
            outFile.absolutePath
        } catch (t: Throwable) {
            Log.e(TAG, "stageContentUri failed for $uriStr", t)
            null
        }
    }

    @JvmStatic
    fun pickFolder(): String? {
        val act = activityRef?.get() ?: return null
        val ctx = appContext ?: return null

        val latch = CountDownLatch(1)
        var pickedTreeUri: Uri? = null

        act.runOnUiThread {
            act.launchFolderPicker { uri ->
                pickedTreeUri = uri
                latch.countDown()
            }
        }

        // Wait up to 10 minutes for the user to choose a folder
        latch.await(10, TimeUnit.MINUTES)
        val treeUri = pickedTreeUri ?: return null

        return try {
            val stageDir = File(ctx.cacheDir, "magnolia-folder-${UUID.randomUUID()}")
            stageDir.mkdirs()
            val rootDocId = DocumentsContract.getTreeDocumentId(treeUri)
            copySubtitleTree(ctx, treeUri, rootDocId, stageDir)
            stageDir.absolutePath
        } catch (t: Throwable) {
            Log.e(TAG, "pickFolder staging failed", t)
            null
        }
    }

    private fun isSubtitleOrZip(name: String): Boolean {
        if (name.startsWith("._")) return false
        val ext = name.substringAfterLast('.', "").lowercase()
        return ext == "srt" || ext == "ass" || ext == "ssa" || ext == "vtt" || ext == "sub" || ext == "zip"
    }

    private fun copySubtitleTree(ctx: Context, treeUri: Uri, parentDocId: String, destDir: File) {
        val childrenUri = DocumentsContract.buildChildDocumentsUriUsingTree(treeUri, parentDocId)
        val projection = arrayOf(
            DocumentsContract.Document.COLUMN_DOCUMENT_ID,
            DocumentsContract.Document.COLUMN_DISPLAY_NAME,
            DocumentsContract.Document.COLUMN_MIME_TYPE
        )
        ctx.contentResolver.query(childrenUri, projection, null, null, null)?.use { cursor ->
            while (cursor.moveToNext()) {
                val docId = cursor.getString(0) ?: continue
                val name = cursor.getString(1) ?: continue
                val mime = cursor.getString(2) ?: ""
                if (mime == DocumentsContract.Document.MIME_TYPE_DIR) {
                    if (name == "__MACOSX" || name.startsWith(".")) continue
                    val subDir = File(destDir, name)
                    subDir.mkdirs()
                    copySubtitleTree(ctx, treeUri, docId, subDir)
                } else if (isSubtitleOrZip(name)) {
                    val docUri = DocumentsContract.buildDocumentUriUsingTree(treeUri, docId)
                    val outFile = File(destDir, name)
                    try {
                        ctx.contentResolver.openInputStream(docUri)?.use { input ->
                            FileOutputStream(outFile).use { output ->
                                input.copyTo(output)
                            }
                        }
                    } catch (t: Throwable) {
                        Log.w(TAG, "Failed to copy $name", t)
                    }
                }
            }
        }
    }

    private fun queryDisplayName(ctx: Context, uri: Uri): String? {
        return try {
            ctx.contentResolver.query(uri, arrayOf(OpenableColumns.DISPLAY_NAME), null, null, null)
                ?.use { cursor ->
                    if (cursor.moveToFirst()) cursor.getString(0) else null
                }
        } catch (_: Throwable) {
            null
        }
    }

    @JvmStatic
    fun saveFileToDownloads(sourcePath: String, fileName: String): String? {
        val ctx = appContext ?: return null
        val srcFile = File(sourcePath)
        if (!srcFile.exists()) return null

        val cleanName = fileName.replace(Regex("[\\\\/:*?\"<>|]"), "_").ifBlank { "subtitle.srt" }
        val mime = when (cleanName.substringAfterLast('.', "").lowercase()) {
            "vtt" -> "text/vtt"
            "srt" -> "application/x-subrip"
            else -> "text/plain"
        }

        if (Build.VERSION.SDK_INT >= Build.VERSION_CODES.Q) {
            try {
                val values = ContentValues().apply {
                    put(MediaStore.Downloads.DISPLAY_NAME, cleanName)
                    put(MediaStore.Downloads.MIME_TYPE, mime)
                    put(MediaStore.Downloads.RELATIVE_PATH, "${Environment.DIRECTORY_DOWNLOADS}/Magnolia")
                    put(MediaStore.Downloads.IS_PENDING, 1)
                }
                val resolver = ctx.contentResolver
                val uri = resolver.insert(MediaStore.Downloads.EXTERNAL_CONTENT_URI, values)
                if (uri != null) {
                    resolver.openOutputStream(uri)?.use { out ->
                        srcFile.inputStream().use { inp -> inp.copyTo(out) }
                    }
                    values.clear()
                    values.put(MediaStore.Downloads.IS_PENDING, 0)
                    resolver.update(uri, values, null, null)
                    return "Downloads/Magnolia/$cleanName"
                }
            } catch (t: Throwable) {
                Log.w(TAG, "MediaStore.Downloads save failed, trying fallback", t)
            }
        }

        val dirs = listOfNotNull(
            @Suppress("DEPRECATION")
            Environment.getExternalStoragePublicDirectory(Environment.DIRECTORY_DOWNLOADS)?.let {
                File(it, "Magnolia")
            },
            ctx.getExternalFilesDir(Environment.DIRECTORY_DOWNLOADS),
            File(ctx.filesDir, "subtitles")
        )
        for (dir in dirs) {
            try {
                dir.mkdirs()
                val outFile = File(dir, cleanName)
                srcFile.inputStream().use { inp ->
                    FileOutputStream(outFile).use { out -> inp.copyTo(out) }
                }
                return outFile.absolutePath
            } catch (t: Throwable) {
                Log.w(TAG, "Failed saving subtitle to ${dir.absolutePath}", t)
            }
        }
        return null
    }
}
