#include <android/log.h>
#include <jni.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdio.h>
#include <stdlib.h>
#include <string.h>

#define LOG_TAG "magnolia-android-mpv"
#define LOGI(...) __android_log_print(ANDROID_LOG_INFO, LOG_TAG, __VA_ARGS__)
#define LOGW(...) __android_log_print(ANDROID_LOG_WARN, LOG_TAG, __VA_ARGS__)
#define LOGE(...) __android_log_print(ANDROID_LOG_ERROR, LOG_TAG, __VA_ARGS__)

// libmpv C API symbols resolved from libmpv.so at link/load time.
#define MPV_FORMAT_INT64 4
extern int mpv_set_option(void *ctx, const char *name, int format, void *data);
extern int mpv_set_option_string(void *ctx, const char *name, const char *data);
extern int mpv_set_property(void *ctx, const char *name, int format, void *data);
extern int mpv_set_property_string(void *ctx, const char *name, const char *data);
extern int av_jni_set_java_vm(void *vm, void *log_ctx);

#define VIDEO_MODE_GPU 0
#define VIDEO_MODE_DIRECT 1
#define VIDEO_MODE_SOFTWARE 2
#define VIDEO_MODE_DIRECT_SURFACE 3 /* Direct HW+: mediacodec_embed drawn into a SurfaceView */

static pthread_mutex_t g_lock = PTHREAD_MUTEX_INITIALIZER;
static JavaVM *g_jvm = NULL;
static jclass g_bridge_cls = NULL;
static void *g_mpv_ctx = NULL;
static jobject g_surface_ref = NULL;
static int g_surface_w = 0;
static int g_surface_h = 0;
static int g_is_tv = 0;
static int g_video_mode = VIDEO_MODE_GPU;

static bool attach_jni_env(JNIEnv **out_env, bool *did_attach) {
    *out_env = NULL;
    *did_attach = false;
    JavaVM *vm = g_jvm;
    if (!vm) {
        return false;
    }
    JNIEnv *env = NULL;
    jint rc = (*vm)->GetEnv(vm, (void **)&env, JNI_VERSION_1_6);
    if (rc == JNI_OK && env != NULL) {
        *out_env = env;
        return true;
    }
    if (rc == JNI_EDETACHED) {
        if ((*vm)->AttachCurrentThread(vm, &env, NULL) == JNI_OK && env != NULL) {
            *out_env = env;
            *did_attach = true;
            return true;
        }
    }
    return false;
}

static void detach_jni_env(bool did_attach) {
    if (did_attach && g_jvm) {
        (*g_jvm)->DetachCurrentThread(g_jvm);
    }
}

static void clear_jni_exception(JNIEnv *env) {
    if ((*env)->ExceptionCheck(env)) {
        (*env)->ExceptionDescribe(env);
        (*env)->ExceptionClear(env);
    }
}

static void bind_surface_to_mpv_locked(void) {
    if (!g_mpv_ctx || !g_surface_ref) {
        return;
    }
    int64_t wid = (int64_t)(intptr_t)g_surface_ref;
    int wid_rc = mpv_set_property(g_mpv_ctx, "wid", MPV_FORMAT_INT64, &wid);
    if (wid_rc < 0) {
        wid_rc = mpv_set_option(g_mpv_ctx, "wid", MPV_FORMAT_INT64, &wid);
    }
    int size_rc = 0;
    if (g_surface_w > 0 && g_surface_h > 0) {
        char size_buf[64];
        snprintf(size_buf, sizeof(size_buf), "%dx%d", g_surface_w, g_surface_h);
        size_rc = mpv_set_property_string(g_mpv_ctx, "android-surface-size", size_buf);
    }

    int vo_rc = 0;
    if (g_video_mode == VIDEO_MODE_DIRECT || g_video_mode == VIDEO_MODE_DIRECT_SURFACE) {
        mpv_set_property_string(g_mpv_ctx, "hwdec", "mediacodec");
        vo_rc = mpv_set_property_string(g_mpv_ctx, "vo", "mediacodec_embed");
        if (vo_rc < 0) {
            LOGW("mpv_set_property_string(vo=mediacodec_embed) returned %d, falling back to option", vo_rc);
            vo_rc = mpv_set_option_string(g_mpv_ctx, "vo", "mediacodec_embed");
        }
    } else {
        mpv_set_property_string(g_mpv_ctx, "gpu-api", "opengl");
        mpv_set_property_string(g_mpv_ctx, "gpu-context", "android");
        mpv_set_property_string(g_mpv_ctx, "opengl-es", "yes");
        mpv_set_property_string(
            g_mpv_ctx,
            "gpu-dumb-mode",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "yes" : "no"
        );
        mpv_set_property_string(g_mpv_ctx, "fbo-format", "rgba8");
        mpv_set_property_string(g_mpv_ctx, "opengl-pbo", "no");
        mpv_set_property_string(g_mpv_ctx, "dither-depth", "no");
        /* Safe SW decodes HEVC/x265 on the CPU: skip the loop filter on non-reference frames
         * and use the fast decode path (big speed-up on weak SoCs, small quality cost). */
        mpv_set_property_string(
            g_mpv_ctx,
            "vd-lavc-skiploopfilter",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "nonref" : "default"
        );
        mpv_set_property_string(
            g_mpv_ctx,
            "vd-lavc-fast",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "yes" : "no"
        );
        /* Safe SW: let the decoder write frames straight into the renderer's buffers (no extra
         * copy) and drop late frames instead of stalling the whole pipeline. The non-software
         * values are mpv's defaults, so GPU mode behaves as before. */
        mpv_set_property_string(
            g_mpv_ctx,
            "vd-lavc-dr",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "yes" : "auto"
        );
        mpv_set_property_string(
            g_mpv_ctx,
            "framedrop",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "decoder+vo" : "vo"
        );
        mpv_set_property_string(
            g_mpv_ctx,
            "hwdec",
            g_video_mode == VIDEO_MODE_SOFTWARE ? "no" : "mediacodec-copy"
        );
        vo_rc = mpv_set_property_string(g_mpv_ctx, "vo", "gpu");
        if (vo_rc < 0) {
            LOGW("mpv_set_property_string(vo=gpu) returned %d, falling back to option", vo_rc);
            vo_rc = mpv_set_option_string(g_mpv_ctx, "vo", "gpu");
        }
    }
    LOGI(
        "Bound Android Surface (%dx%d) to mpv (wid_rc=%d, size_rc=%d, vo_rc=%d, mode=%d)",
        g_surface_w,
        g_surface_h,
        wid_rc,
        size_rc,
        vo_rc,
        g_video_mode
    );
}

// ── JNI callbacks invoked by Rust #[no_mangle] wrappers for MagnoliaBridge ───

void magnolia_android_jni_init_bridge(
    JNIEnv *env,
    jclass cls,
    jboolean is_tv,
    jboolean prefer_direct_video
) {
    JavaVM *vm = NULL;
    if ((*env)->GetJavaVM(env, &vm) != JNI_OK || !vm) {
        LOGE("Failed to acquire JavaVM");
        return;
    }

    jclass global_cls = (jclass)(*env)->NewGlobalRef(env, cls);

    pthread_mutex_lock(&g_lock);
    g_jvm = vm;
    if (g_bridge_cls) {
        (*env)->DeleteGlobalRef(env, g_bridge_cls);
    }
    g_bridge_cls = global_cls;
    g_is_tv = is_tv ? 1 : 0;
    g_video_mode = prefer_direct_video ? VIDEO_MODE_DIRECT : VIDEO_MODE_GPU;
    pthread_mutex_unlock(&g_lock);

    // Provide JavaVM to FFmpeg/libmpv so MediaCodec hardware decoding and vo_gpu work.
    int av_rc = av_jni_set_java_vm(vm, NULL);
    LOGI(
        "nativeInitBridge complete (is_tv=%d, video_mode=%d, av_jni_set_java_vm=%d)",
        g_is_tv,
        g_video_mode,
        av_rc
    );
}

void magnolia_android_jni_attach_surface(
    JNIEnv *env,
    jclass cls,
    jobject surface,
    jint width,
    jint height
) {
    (void)cls;
    if (!surface) {
        return;
    }
    jobject new_ref = (*env)->NewGlobalRef(env, surface);
    if (!new_ref) {
        LOGE("Failed to create GlobalRef for Android Surface");
        return;
    }

    jobject old_ref = NULL;
    pthread_mutex_lock(&g_lock);
    old_ref = g_surface_ref;
    g_surface_ref = new_ref;
    g_surface_w = (int)width;
    g_surface_h = (int)height;
    bind_surface_to_mpv_locked();
    pthread_mutex_unlock(&g_lock);

    if (old_ref) {
        (*env)->DeleteGlobalRef(env, old_ref);
    }
}

void magnolia_android_jni_resize_surface(
    JNIEnv *env,
    jclass cls,
    jint width,
    jint height
) {
    (void)env;
    (void)cls;
    pthread_mutex_lock(&g_lock);
    g_surface_w = (int)width;
    g_surface_h = (int)height;
    if (g_mpv_ctx && width > 0 && height > 0) {
        char size_buf[64];
        snprintf(size_buf, sizeof(size_buf), "%dx%d", (int)width, (int)height);
        mpv_set_property_string(g_mpv_ctx, "android-surface-size", size_buf);
    }
    pthread_mutex_unlock(&g_lock);
}

void magnolia_android_jni_detach_surface(JNIEnv *env, jclass cls) {
    (void)cls;
    jobject old_ref = NULL;
    pthread_mutex_lock(&g_lock);
    if (g_mpv_ctx) {
        // Tear down VO synchronously before Android destroys the Surface.
        mpv_set_property_string(g_mpv_ctx, "pause", "yes");
        mpv_set_property_string(g_mpv_ctx, "vo", "null");
        mpv_set_property_string(g_mpv_ctx, "force-window", "no");
        int64_t zero_wid = 0;
        mpv_set_option(g_mpv_ctx, "wid", MPV_FORMAT_INT64, &zero_wid);
    }
    old_ref = g_surface_ref;
    g_surface_ref = NULL;
    pthread_mutex_unlock(&g_lock);

    if (old_ref) {
        (*env)->DeleteGlobalRef(env, old_ref);
    }
    LOGI("Detached Android Surface from mpv");
}

void magnolia_android_jni_on_app_backgrounded(JNIEnv *env, jclass cls) {
    (void)env;
    (void)cls;
    pthread_mutex_lock(&g_lock);
    if (g_mpv_ctx) {
        mpv_set_property_string(g_mpv_ctx, "pause", "yes");
    }
    pthread_mutex_unlock(&g_lock);
}

// ── C FFI called from Rust ───────────────────────────────────────────────────

void magnolia_android_mpv_set_ctx(void *mpv_ctx) {
    pthread_mutex_lock(&g_lock);
    g_mpv_ctx = mpv_ctx;
    if (g_mpv_ctx && g_surface_ref) {
        bind_surface_to_mpv_locked();
    }
    pthread_mutex_unlock(&g_lock);
}

void magnolia_android_mpv_detach(void) {
    pthread_mutex_lock(&g_lock);
    g_mpv_ctx = NULL;
    pthread_mutex_unlock(&g_lock);
}

int magnolia_android_is_tv(void) {
    return g_is_tv;
}

int magnolia_android_get_video_mode(void) {
    return g_video_mode;
}

static void call_static_void_bool(const char *method_name, int val) {
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return;
    }
    jmethodID mid = (*env)->GetStaticMethodID(env, g_bridge_cls, method_name, "(Z)V");
    if (mid) {
        (*env)->CallStaticVoidMethod(env, g_bridge_cls, mid, val ? JNI_TRUE : JNI_FALSE);
    }
    clear_jni_exception(env);
    detach_jni_env(did_attach);
}

static void call_static_void_int2(const char *method_name, int a, int b) {
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return;
    }
    jmethodID mid = (*env)->GetStaticMethodID(env, g_bridge_cls, method_name, "(II)V");
    if (mid) {
        (*env)->CallStaticVoidMethod(env, g_bridge_cls, mid, (jint)a, (jint)b);
    }
    clear_jni_exception(env);
    detach_jni_env(did_attach);
}

static void call_static_void_noargs(const char *method_name) {
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return;
    }
    jmethodID mid = (*env)->GetStaticMethodID(env, g_bridge_cls, method_name, "()V");
    if (mid) {
        (*env)->CallStaticVoidMethod(env, g_bridge_cls, mid);
    }
    clear_jni_exception(env);
    detach_jni_env(did_attach);
}

static void call_static_void_string(const char *method_name, const char *arg) {
    if (!arg) {
        return;
    }
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return;
    }
    jmethodID mid =
        (*env)->GetStaticMethodID(env, g_bridge_cls, method_name, "(Ljava/lang/String;)V");
    if (mid) {
        jstring jstr = (*env)->NewStringUTF(env, arg);
        if (jstr) {
            (*env)->CallStaticVoidMethod(env, g_bridge_cls, mid, jstr);
            (*env)->DeleteLocalRef(env, jstr);
        }
    }
    clear_jni_exception(env);
    detach_jni_env(did_attach);
}

void magnolia_android_set_video_mode(int mode) {
    if (mode < VIDEO_MODE_GPU || mode > VIDEO_MODE_DIRECT_SURFACE) {
        mode = VIDEO_MODE_GPU;
    }
    pthread_mutex_lock(&g_lock);
    g_video_mode = mode;
    if (g_mpv_ctx && g_surface_ref) {
        bind_surface_to_mpv_locked();
    }
    pthread_mutex_unlock(&g_lock);
    call_static_void_bool("setDirectVideoMode",
        (mode == VIDEO_MODE_DIRECT || mode == VIDEO_MODE_DIRECT_SURFACE) ? 1 : 0);
    call_static_void_bool("setSurfaceVideoMode", mode == VIDEO_MODE_DIRECT_SURFACE ? 1 : 0);
}

void magnolia_android_set_video_size(int width, int height) {
    call_static_void_int2("setVideoSize", width, height);
}

char *magnolia_android_get_device_info(void) {
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return NULL;
    }
    char *result = NULL;
    jmethodID mid =
        (*env)->GetStaticMethodID(env, g_bridge_cls, "getDeviceInfo", "()Ljava/lang/String;");
    if (mid) {
        jstring jres = (jstring)(*env)->CallStaticObjectMethod(env, g_bridge_cls, mid);
        clear_jni_exception(env);
        if (jres) {
            const char *utf = (*env)->GetStringUTFChars(env, jres, NULL);
            if (utf && utf[0] != '\0') {
                result = strdup(utf);
            }
            if (utf) {
                (*env)->ReleaseStringUTFChars(env, jres, utf);
            }
            (*env)->DeleteLocalRef(env, jres);
        }
    } else {
        clear_jni_exception(env);
    }
    detach_jni_env(did_attach);
    return result;
}

void magnolia_android_set_keep_screen_on(int enabled) {
    call_static_void_bool("setKeepScreenOn", enabled);
}

void magnolia_android_set_status_bar_hidden(int hidden) {
    call_static_void_bool("setImmersiveMode", hidden);
}

void magnolia_android_set_keep_alive(int enabled) {
    call_static_void_bool("setKeepAlive", enabled);
}

void magnolia_android_open_url(const char *url_str) {
    call_static_void_string("openExternalUrl", url_str);
}

void magnolia_android_open_external_video(
    const char *url_str,
    const char *player_str,
    const char *title_str
) {
    if (!url_str) {
        return;
    }
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return;
    }
    jmethodID mid = (*env)->GetStaticMethodID(
        env,
        g_bridge_cls,
        "openExternalVideo",
        "(Ljava/lang/String;Ljava/lang/String;Ljava/lang/String;)V"
    );
    if (mid) {
        jstring jurl = (*env)->NewStringUTF(env, url_str);
        jstring jplayer = (*env)->NewStringUTF(env, player_str ? player_str : "chooser");
        jstring jtitle = (*env)->NewStringUTF(env, title_str ? title_str : "Magnolia");
        if (jurl && jplayer && jtitle) {
            (*env)->CallStaticVoidMethod(env, g_bridge_cls, mid, jurl, jplayer, jtitle);
        }
        if (jurl) (*env)->DeleteLocalRef(env, jurl);
        if (jplayer) (*env)->DeleteLocalRef(env, jplayer);
        if (jtitle) (*env)->DeleteLocalRef(env, jtitle);
    }
    clear_jni_exception(env);
    detach_jni_env(did_attach);
}

void magnolia_android_copy_text(const char *text_str) {
    call_static_void_string("copyToClipboard", text_str);
}

void magnolia_android_sync_safe_area(void) {
    call_static_void_noargs("syncSafeArea");
}

void magnolia_android_exit_app(void) {
    call_static_void_noargs("finishApp");
}

char *magnolia_android_pick_folder(void) {
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return NULL;
    }
    char *result = NULL;
    jmethodID mid =
        (*env)->GetStaticMethodID(env, g_bridge_cls, "pickFolder", "()Ljava/lang/String;");
    if (mid) {
        jstring jres = (jstring)(*env)->CallStaticObjectMethod(env, g_bridge_cls, mid);
        clear_jni_exception(env);
        if (jres) {
            const char *utf = (*env)->GetStringUTFChars(env, jres, NULL);
            if (utf && utf[0] != '\0') {
                result = strdup(utf);
            }
            if (utf) {
                (*env)->ReleaseStringUTFChars(env, jres, utf);
            }
            (*env)->DeleteLocalRef(env, jres);
        }
    } else {
        clear_jni_exception(env);
    }
    detach_jni_env(did_attach);
    return result;
}

char *magnolia_android_stage_content_uri(const char *uri_str) {
    if (!uri_str) {
        return NULL;
    }
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return NULL;
    }
    char *result = NULL;
    jmethodID mid = (*env)->GetStaticMethodID(
        env,
        g_bridge_cls,
        "stageContentUri",
        "(Ljava/lang/String;)Ljava/lang/String;"
    );
    if (mid) {
        jstring juri = (*env)->NewStringUTF(env, uri_str);
        if (juri) {
            jstring jres =
                (jstring)(*env)->CallStaticObjectMethod(env, g_bridge_cls, mid, juri);
            clear_jni_exception(env);
            if (jres) {
                const char *utf = (*env)->GetStringUTFChars(env, jres, NULL);
                if (utf && utf[0] != '\0') {
                    result = strdup(utf);
                }
                if (utf) {
                    (*env)->ReleaseStringUTFChars(env, jres, utf);
                }
                (*env)->DeleteLocalRef(env, jres);
            }
            (*env)->DeleteLocalRef(env, juri);
        }
    } else {
        clear_jni_exception(env);
    }
    detach_jni_env(did_attach);
    return result;
}

char *magnolia_android_save_to_downloads(const char *source_path, const char *file_name) {
    if (!source_path || !file_name) {
        return NULL;
    }
    JNIEnv *env = NULL;
    bool did_attach = false;
    if (!attach_jni_env(&env, &did_attach) || !g_bridge_cls) {
        return NULL;
    }
    char *result = NULL;
    jmethodID mid = (*env)->GetStaticMethodID(
        env,
        g_bridge_cls,
        "saveFileToDownloads",
        "(Ljava/lang/String;Ljava/lang/String;)Ljava/lang/String;"
    );
    if (mid) {
        jstring jsrc = (*env)->NewStringUTF(env, source_path);
        jstring jname = (*env)->NewStringUTF(env, file_name);
        if (jsrc && jname) {
            jstring jres = (jstring)(*env)->CallStaticObjectMethod(env, g_bridge_cls, mid, jsrc, jname);
            clear_jni_exception(env);
            if (jres) {
                const char *utf = (*env)->GetStringUTFChars(env, jres, NULL);
                if (utf && utf[0] != '\0') {
                    result = strdup(utf);
                }
                if (utf) {
                    (*env)->ReleaseStringUTFChars(env, jres, utf);
                }
                (*env)->DeleteLocalRef(env, jres);
            }
        }
        if (jsrc) (*env)->DeleteLocalRef(env, jsrc);
        if (jname) (*env)->DeleteLocalRef(env, jname);
    } else {
        clear_jni_exception(env);
    }
    detach_jni_env(did_attach);
    return result;
}

void magnolia_android_free_str(char *ptr) {
    free(ptr);
}

void magnolia_android_log(int is_error, const char *msg) {
    if (!msg) {
        return;
    }
    __android_log_write(
        is_error ? ANDROID_LOG_ERROR : ANDROID_LOG_INFO,
        "MagnoliaRust",
        msg
    );
}

