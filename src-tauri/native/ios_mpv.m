#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <UniformTypeIdentifiers/UniformTypeIdentifiers.h>
#import <WebKit/WebKit.h>
#import <objc/runtime.h>
#include <math.h>
#include <pthread.h>
#include <stdatomic.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

// libmpv C API symbols resolved from MPVKit (Libmpv.xcframework) at app link time.
extern int mpv_set_option_string(void *ctx, const char *name, const char *data);
extern int mpv_set_property_string(void *ctx, const char *name, const char *data);
extern char *mpv_get_property_string(void *ctx, const char *name);
extern void mpv_free(void *data);

// ── Custom MoltenVK ra_ctx override (mpv v0.41.0 ABI) ──────────────────────
// MPVKit 1.0.0's context_moltenvk.m returns VO_NOTIMPL from moltenvk_control
// and never notifies mpv's vo_gpu_next on CAMetalLayer resize/rotation, leaving
// vo->dwidth/dheight stuck at the initial orientation. Defining
// ra_ctx_vulkan_moltenvk here (in libapp.a, linked before Libmpv.framework)
// adds proper resize handling via libmpv's own ra_vk_ctx_resize + vo_event.

typedef struct VkInstance_T *VkInstance;
typedef uint64_t VkSurfaceKHR;
typedef int32_t VkResult;
typedef struct {
    int32_t sType;
    const void *pNext;
    uint32_t flags;
    const void *pLayer;
} VkMetalSurfaceCreateInfoEXT;

#define VK_STRUCTURE_TYPE_METAL_SURFACE_CREATE_INFO_EXT 1000217000
#define VK_PRESENT_MODE_FIFO_KHR 2

typedef const struct pl_vk_inst_t {
    VkInstance instance;
} *pl_vk_inst;

struct mpvk_ctx {
    const void *pllog;
    pl_vk_inst vkinst;
    void *vulkan;
    void *gpu;
    const void *swapchain;
    VkSurfaceKHR surface;
};

struct ra_ctx_opts {
    bool allow_sw;
    bool want_alpha;
    bool debug;
    bool probing;
    bool composition;
    void *context_list;
    void *context_type_list;
};

struct ra_ctx_fns;

struct ra_ctx {
    void *vo;
    void *ra;
    void *global;
    void *log;
    struct ra_ctx_opts opts;
    const struct ra_ctx_fns *fns;
    void *swapchain;
    void *spirv;
    void *priv;
};

struct ra_ctx_fns {
    const char *type;
    const char *name;
    const char *description;
    bool (*reconfig)(struct ra_ctx *ctx);
    bool (*pass_colorspace)(struct ra_ctx *ctx);
    int (*control)(struct ra_ctx *ctx, int *events, int request, void *arg);
    void (*wakeup)(struct ra_ctx *ctx);
    void (*wait_events)(struct ra_ctx *ctx, int64_t until_time_ns);
    void (*update_render_opts)(struct ra_ctx *ctx);
    bool (*init)(struct ra_ctx *ctx);
    void (*uninit)(struct ra_ctx *ctx);
};

struct ra_ctx_params {
    bool (*check_visible)(struct ra_ctx *ctx);
    int (*color_depth)(struct ra_ctx *ctx);
    void *preferred_csp;
    void (*get_vsync)(struct ra_ctx *ctx, void *info);
    void (*swap_buffers)(struct ra_ctx *ctx);
};

extern bool mpvk_init(struct mpvk_ctx *vk, struct ra_ctx *ctx, const char *surface_ext);
extern void mpvk_uninit(struct mpvk_ctx *vk);
extern bool ra_vk_ctx_init(struct ra_ctx *ctx, struct mpvk_ctx *vk,
                           struct ra_ctx_params params, int preferred_mode);
extern void ra_vk_ctx_uninit(struct ra_ctx *ctx);
extern bool ra_vk_ctx_resize(struct ra_ctx *ctx, int width, int height);
extern void vo_event(void *vo, int event);
extern VkResult vkCreateMetalSurfaceEXT(VkInstance instance,
                                        const VkMetalSurfaceCreateInfoEXT *pCreateInfo,
                                        const void *pAllocator,
                                        VkSurfaceKHR *pSurface);

#define VO_EVENT_EXPOSE (1 << 0)
#define VO_EVENT_RESIZE (1 << 1)
#define VOCTRL_CHECK_EVENTS 2
#define VO_TRUE 1
#define VO_NOTIMPL -3

static pthread_mutex_t g_vo_lock = PTHREAD_MUTEX_INITIALIZER;
static void *g_active_vo = NULL;
static CAMetalLayer *g_metal_layer = nil;
static _Atomic int g_pixel_w = 1;
static _Atomic int g_pixel_h = 1;

struct magnolia_moltenvk_priv {
    struct mpvk_ctx vk;
    int w;
    int h;
};

static bool magnolia_moltenvk_do_resize(struct ra_ctx *ctx) {
    struct magnolia_moltenvk_priv *p = ctx->priv;
    int w = atomic_load(&g_pixel_w);
    int h = atomic_load(&g_pixel_h);
    if ((w <= 1 || h <= 1) && g_metal_layer) {
        CGSize ds = g_metal_layer.drawableSize;
        if (ds.width > 1.0 && ds.height > 1.0) {
            w = (int)llround(ds.width);
            h = (int)llround(ds.height);
        }
    }
    if (w <= 1 || h <= 1) {
        return true;
    }
    bool ok = ra_vk_ctx_resize(ctx, w, h);
    p->w = w;
    p->h = h;
    return ok;
}

static void magnolia_moltenvk_uninit(struct ra_ctx *ctx) {
    pthread_mutex_lock(&g_vo_lock);
    if (g_active_vo == ctx->vo) {
        g_active_vo = NULL;
    }
    pthread_mutex_unlock(&g_vo_lock);

    struct magnolia_moltenvk_priv *p = ctx->priv;
    if (!p) {
        return;
    }
    ra_vk_ctx_uninit(ctx);
    mpvk_uninit(&p->vk);
    free(p);
    ctx->priv = NULL;
}

static bool magnolia_moltenvk_init(struct ra_ctx *ctx) {
    if (!g_metal_layer) {
        return false;
    }
    struct magnolia_moltenvk_priv *p = calloc(1, sizeof(struct magnolia_moltenvk_priv));
    if (!p) {
        return false;
    }
    ctx->priv = p;
    struct mpvk_ctx *vk = &p->vk;

    if (!mpvk_init(vk, ctx, "VK_EXT_metal_surface")) {
        goto fail;
    }

    VkMetalSurfaceCreateInfoEXT info = {
        .sType = VK_STRUCTURE_TYPE_METAL_SURFACE_CREATE_INFO_EXT,
        .pNext = NULL,
        .flags = 0,
        .pLayer = (__bridge const void *)g_metal_layer,
    };

    VkResult res = vkCreateMetalSurfaceEXT(vk->vkinst->instance, &info, NULL, &vk->surface);
    if (res != 0) {
        goto fail;
    }

    struct ra_ctx_params params = {0};
    if (!ra_vk_ctx_init(ctx, vk, params, VK_PRESENT_MODE_FIFO_KHR)) {
        goto fail;
    }

    pthread_mutex_lock(&g_vo_lock);
    g_active_vo = ctx->vo;
    pthread_mutex_unlock(&g_vo_lock);

    return true;
fail:
    magnolia_moltenvk_uninit(ctx);
    return false;
}

static bool magnolia_moltenvk_reconfig(struct ra_ctx *ctx) {
    return magnolia_moltenvk_do_resize(ctx);
}

static int magnolia_moltenvk_control(struct ra_ctx *ctx, int *events, int request, void *arg) {
    (void)arg;
    struct magnolia_moltenvk_priv *p = ctx->priv;
    int w = atomic_load(&g_pixel_w);
    int h = atomic_load(&g_pixel_h);
    if (w > 1 && h > 1 && (p->w != w || p->h != h)) {
        magnolia_moltenvk_do_resize(ctx);
        *events |= VO_EVENT_RESIZE | VO_EVENT_EXPOSE;
    }
    return request == VOCTRL_CHECK_EVENTS ? VO_TRUE : VO_NOTIMPL;
}

__attribute__((visibility("default"), used))
const struct ra_ctx_fns ra_ctx_vulkan_moltenvk = {
    .type = "vulkan",
    .name = "moltenvk",
    .description = "iOS/Vulkan (via MoltenVK)",
    .reconfig = magnolia_moltenvk_reconfig,
    .control = magnolia_moltenvk_control,
    .init = magnolia_moltenvk_init,
    .uninit = magnolia_moltenvk_uninit,
};

// ── CAMetalLayer & UIView host ──────────────────────────────────────────────

// MoltenVK sets drawableSize to 1x1 to force a presentation to complete, which can
// leave the layer stuck at 1x1 or flicker (same workaround as mpv / MPVKit MetalLayer).
@interface MagnoliaMetalLayer : CAMetalLayer
@end

@implementation MagnoliaMetalLayer

- (void)setDrawableSize:(CGSize)size {
    if (size.width > 1.0 && size.height > 1.0) {
        [super setDrawableSize:size];
    }
}

- (void)setWantsExtendedDynamicRangeContent:(BOOL)wantsExtendedDynamicRangeContent {
    if (@available(iOS 16.0, *)) {
        if ([NSThread isMainThread]) {
            [super setWantsExtendedDynamicRangeContent:wantsExtendedDynamicRangeContent];
        } else {
            dispatch_sync(dispatch_get_main_queue(), ^{
                [super setWantsExtendedDynamicRangeContent:wantsExtendedDynamicRangeContent];
            });
        }
    }
}

@end

static void syncSafeAreaInsetsToWebViews(BOOL force);

@interface MagnoliaMpvView : UIView
- (void)syncMetalLayer;
@end

@implementation MagnoliaMpvView

+ (Class)layerClass {
    return [MagnoliaMetalLayer class];
}

- (instancetype)initWithFrame:(CGRect)frame {
    self = [super initWithFrame:frame];
    if (self) {
        self.backgroundColor = [UIColor blackColor];
        self.opaque = YES;
        self.userInteractionEnabled = NO;
        self.autoresizingMask = UIViewAutoresizingFlexibleWidth | UIViewAutoresizingFlexibleHeight;

        CAMetalLayer *metalLayer = (CAMetalLayer *)self.layer;
        metalLayer.opaque = YES;
        metalLayer.backgroundColor = [UIColor blackColor].CGColor;
        metalLayer.framebufferOnly = YES;
        metalLayer.pixelFormat = MTLPixelFormatBGRA8Unorm;
        [self syncMetalLayer];
    }
    return self;
}

- (void)syncMetalLayer {
    CAMetalLayer *metalLayer = (CAMetalLayer *)self.layer;
    CGFloat scale = self.window.screen.nativeScale;
    if (scale <= 0.0) {
        scale = [UIScreen mainScreen].nativeScale;
    }
    if (scale <= 0.0) {
        scale = [UIScreen mainScreen].scale;
    }
    if (scale <= 0.0) {
        scale = 2.0;
    }

    CGSize boundsSize = self.bounds.size;
    if ((boundsSize.width <= 1.0 || boundsSize.height <= 1.0) && self.superview) {
        boundsSize = self.superview.bounds.size;
    }
    if ((boundsSize.width <= 1.0 || boundsSize.height <= 1.0) && self.window) {
        boundsSize = self.window.bounds.size;
    }

    int newW = (int)llround(boundsSize.width * scale);
    int newH = (int)llround(boundsSize.height * scale);

    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    metalLayer.contentsScale = scale;
    if (newW > 1 && newH > 1) {
        metalLayer.drawableSize = CGSizeMake((CGFloat)newW, (CGFloat)newH);
    }
    [CATransaction commit];

    if (newW > 1 && newH > 1) {
        int prevW = atomic_exchange(&g_pixel_w, newW);
        int prevH = atomic_exchange(&g_pixel_h, newH);
        if (prevW != newW || prevH != newH) {
            pthread_mutex_lock(&g_vo_lock);
            void *vo = g_active_vo;
            if (vo != NULL) {
                vo_event(vo, VO_EVENT_RESIZE | VO_EVENT_EXPOSE);
            }
            pthread_mutex_unlock(&g_vo_lock);
        }
    }
    syncSafeAreaInsetsToWebViews(NO);
}

- (void)setFrame:(CGRect)frame {
    [super setFrame:frame];
    [self syncMetalLayer];
}

- (void)setBounds:(CGRect)bounds {
    [super setBounds:bounds];
    [self syncMetalLayer];
}

- (void)layoutSubviews {
    [super layoutSubviews];
    [self syncMetalLayer];
}

- (void)didMoveToWindow {
    [super didMoveToWindow];
    [self syncMetalLayer];
}

- (void)safeAreaInsetsDidChange {
    [super safeAreaInsetsDidChange];
    syncSafeAreaInsetsToWebViews(YES);
}

@end

// ── Global host state & Status Bar / Home Indicator control ────────────────

static pthread_mutex_t g_mpv_lock = PTHREAD_MUTEX_INITIALIZER;
static void *g_mpv_ctx = NULL;
static bool g_vid_disabled_for_bg = false;
static MagnoliaMpvView *g_mpv_view = nil;
static __weak UIView *g_host_view = nil;
static BOOL g_status_bar_hidden = NO;
static BOOL g_keep_alive_enabled = NO;
static AVAudioPlayer *g_keep_alive_player = nil;
static UIEdgeInsets g_last_safe_insets = { -1.0, -1.0, -1.0, -1.0 };

static UIWindow *findActiveWindow(void) {
    if (g_host_view && g_host_view.window) {
        return g_host_view.window;
    }
    NSSet<UIScene *> *scenes = [UIApplication sharedApplication].connectedScenes;
    for (UIScene *scene in scenes) {
        if ([scene isKindOfClass:[UIWindowScene class]]) {
            UIWindowScene *windowScene = (UIWindowScene *)scene;
            for (UIWindow *win in windowScene.windows) {
                if (win.isKeyWindow) {
                    return win;
                }
            }
            if (windowScene.windows.firstObject) {
                return windowScene.windows.firstObject;
            }
        }
    }
    return nil;
}

static UIViewController *findRootViewController(void) {
    UIWindow *win = findActiveWindow();
    if (win && win.rootViewController) {
        return win.rootViewController;
    }
    return nil;
}

static UIEdgeInsets currentHardwareSafeAreaInsets(void) {
    UIWindow *win = findActiveWindow();
    UIEdgeInsets insets = UIEdgeInsetsZero;
    if (win) {
        insets = win.safeAreaInsets;
    } else if (g_host_view) {
        insets = g_host_view.safeAreaInsets;
    }
    // iPads (home button / windowed) report top = 0 even though the status
    // bar is drawn over the content; fall back to the status bar height.
    if (insets.top < 1.0 && !g_status_bar_hidden && win) {
        CGFloat sb = win.windowScene.statusBarManager.statusBarFrame.size.height;
        if (sb > 0) {
            insets.top = sb;
        }
    }
    return insets;
}

static void applySafeAreaToWebView(WKWebView *webView, UIEdgeInsets insets) {
    NSString *js = [NSString stringWithFormat:
        @"(function(){var r=document.documentElement;if(!r)return;"
        "r.style.setProperty('--ios-safe-top','%.1fpx');"
        "r.style.setProperty('--ios-safe-bottom','%.1fpx');"
        "r.style.setProperty('--ios-safe-left','%.1fpx');"
        "r.style.setProperty('--ios-safe-right','%.1fpx');})();",
        insets.top, insets.bottom, insets.left, insets.right];
    [webView evaluateJavaScript:js completionHandler:nil];
}

static void applySafeAreaInHierarchy(UIView *view, UIEdgeInsets insets) {
    if (!view) {
        return;
    }
    if ([view isKindOfClass:[WKWebView class]]) {
        applySafeAreaToWebView((WKWebView *)view, insets);
    }
    for (UIView *subview in view.subviews) {
        applySafeAreaInHierarchy(subview, insets);
    }
}

static void syncSafeAreaInsetsToWebViews(BOOL force) {
    UIEdgeInsets insets = currentHardwareSafeAreaInsets();
    if (!force &&
        fabs(insets.top - g_last_safe_insets.top) < 0.5 &&
        fabs(insets.bottom - g_last_safe_insets.bottom) < 0.5 &&
        fabs(insets.left - g_last_safe_insets.left) < 0.5 &&
        fabs(insets.right - g_last_safe_insets.right) < 0.5) {
        return;
    }
    g_last_safe_insets = insets;

    UIWindow *win = findActiveWindow();
    if (win) {
        applySafeAreaInHierarchy(win, insets);
    } else if (g_host_view) {
        applySafeAreaInHierarchy(g_host_view, insets);
    }
}

static UIStatusBarStyle magnoliaPreferredStatusBarStyle(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return UIStatusBarStyleLightContent;
}

static BOOL magnoliaPrefersStatusBarHidden(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return g_status_bar_hidden;
}

static UIStatusBarAnimation magnoliaPreferredStatusBarUpdateAnimation(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return UIStatusBarAnimationFade;
}

static BOOL magnoliaPrefersHomeIndicatorAutoHidden(id self, SEL _cmd) {
    (void)self;
    (void)_cmd;
    return g_status_bar_hidden;
}

static void installStatusBarHooks(UIViewController *vc) {
    if (!vc) {
        return;
    }
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        Class cls = [vc class];
        class_replaceMethod(cls,
                            @selector(preferredStatusBarStyle),
                            (IMP)magnoliaPreferredStatusBarStyle,
                            "q@:");
        class_replaceMethod(cls,
                            @selector(prefersStatusBarHidden),
                            (IMP)magnoliaPrefersStatusBarHidden,
                            "B@:");
        class_replaceMethod(cls,
                            @selector(preferredStatusBarUpdateAnimation),
                            (IMP)magnoliaPreferredStatusBarUpdateAnimation,
                            "q@:");
        class_replaceMethod(cls,
                            @selector(prefersHomeIndicatorAutoHidden),
                            (IMP)magnoliaPrefersHomeIndicatorAutoHidden,
                            "B@:");
    });
}

static void pinViewToSuperview(UIView *view, UIView *superview) {
    view.translatesAutoresizingMaskIntoConstraints = NO;
    [NSLayoutConstraint activateConstraints:@[
        [view.topAnchor constraintEqualToAnchor:superview.topAnchor],
        [view.bottomAnchor constraintEqualToAnchor:superview.bottomAnchor],
        [view.leadingAnchor constraintEqualToAnchor:superview.leadingAnchor],
        [view.trailingAnchor constraintEqualToAnchor:superview.trailingAnchor],
    ]];
}

static void configureAudioSession(void) {
    AVAudioSession *session = [AVAudioSession sharedInstance];
    NSError *error = nil;
    if (g_keep_alive_enabled) {
        // MixWithOthers keeps the local torrent HTTP server alive in background
        // without pausing, muting, or ducking external players like VLC or Outplayer.
        [session setCategory:AVAudioSessionCategoryPlayback
                        mode:AVAudioSessionModeDefault
                     options:AVAudioSessionCategoryOptionMixWithOthers
                       error:&error];
    } else {
        [session setCategory:AVAudioSessionCategoryPlayback
                        mode:AVAudioSessionModeMoviePlayback
                     options:0
                       error:&error];
    }
    if (error) {
        NSLog(@"[magnolia-ios-mpv] AVAudioSession setCategory error: %@", error);
        error = nil;
    }
    [session setActive:YES error:&error];
    if (error) {
        NSLog(@"[magnolia-ios-mpv] AVAudioSession setActive error: %@", error);
    }
}

// Build a 1-second 8 kHz 16-bit mono PCM WAV buffer filled with silence.
static NSData *createSilentWavData(void) {
    const uint32_t sampleRate = 8000;
    const uint16_t numChannels = 1;
    const uint16_t bitsPerSample = 16;
    const uint32_t byteRate = sampleRate * numChannels * (bitsPerSample / 8);
    const uint16_t blockAlign = numChannels * (bitsPerSample / 8);
    const uint32_t dataSize = byteRate; // 1 second
    const uint32_t chunkSize = 36 + dataSize;
    const uint32_t subchunk1Size = 16;
    const uint16_t audioFormat = 1;

    NSMutableData *wav = [NSMutableData dataWithLength:44 + dataSize];
    uint8_t *b = (uint8_t *)wav.mutableBytes;
    memcpy(b + 0, "RIFF", 4);
    memcpy(b + 4, &chunkSize, 4);
    memcpy(b + 8, "WAVE", 4);
    memcpy(b + 12, "fmt ", 4);
    memcpy(b + 16, &subchunk1Size, 4);
    memcpy(b + 20, &audioFormat, 2);
    memcpy(b + 22, &numChannels, 2);
    memcpy(b + 24, &sampleRate, 4);
    memcpy(b + 28, &byteRate, 4);
    memcpy(b + 32, &blockAlign, 2);
    memcpy(b + 34, &bitsPerSample, 2);
    memcpy(b + 36, "data", 4);
    memcpy(b + 40, &dataSize, 4);
    return wav;
}

static void startKeepAlivePlayer(void) {
    if (!g_keep_alive_player) {
        NSError *error = nil;
        NSData *wav = createSilentWavData();
        AVAudioPlayer *player = [[AVAudioPlayer alloc] initWithData:wav error:&error];
        if (!player || error) {
            NSLog(@"[magnolia-ios-mpv] Failed to init keep-alive player: %@", error);
            return;
        }
        player.numberOfLoops = -1;
        player.volume = 0.01f;
        [player prepareToPlay];
        g_keep_alive_player = player;
    }
    if (!g_keep_alive_player.isPlaying) {
        [g_keep_alive_player play];
    }
}

static void stopKeepAlivePlayer(void) {
    if (g_keep_alive_player) {
        [g_keep_alive_player stop];
        g_keep_alive_player = nil;
    }
}

static void configureSingleWebView(WKWebView *webView) {
    webView.opaque = NO;
    webView.backgroundColor = [UIColor clearColor];
    webView.scrollView.opaque = NO;
    webView.scrollView.backgroundColor = [UIColor clearColor];
    webView.scrollView.bounces = NO;
    webView.scrollView.contentInsetAdjustmentBehavior = UIScrollViewContentInsetAdjustmentNever;
}

static void configureWebViewsInHierarchy(UIView *view) {
    if (!view) {
        return;
    }
    if ([view isKindOfClass:[WKWebView class]]) {
        configureSingleWebView((WKWebView *)view);
    }
    for (UIView *subview in view.subviews) {
        configureWebViewsInHierarchy(subview);
    }
}

@interface MagnoliaLifecycleObserver : NSObject
@end

@implementation MagnoliaLifecycleObserver

- (void)handleDidEnterBackground:(NSNotification *)notification {
    (void)notification;
    pthread_mutex_lock(&g_mpv_lock);
    void *ctx = g_mpv_ctx;
    if (ctx != NULL) {
        // Pause and disable video output so Metal/MoltenVK never submits GPU work in background.
        mpv_set_property_string(ctx, "pause", "yes");
        mpv_set_option_string(ctx, "vid", "no");
        g_vid_disabled_for_bg = true;
    }
    pthread_mutex_unlock(&g_mpv_lock);

    dispatch_async(dispatch_get_main_queue(), ^{
        [UIApplication sharedApplication].idleTimerDisabled = NO;
        if (g_keep_alive_enabled) {
            configureAudioSession();
            startKeepAlivePlayer();
        }
    });
}

- (void)handleWillEnterForeground:(NSNotification *)notification {
    (void)notification;
    configureAudioSession();

    pthread_mutex_lock(&g_mpv_lock);
    void *ctx = g_mpv_ctx;
    if (ctx != NULL && g_vid_disabled_for_bg) {
        mpv_set_option_string(ctx, "vid", "auto");
        g_vid_disabled_for_bg = false;
    }
    pthread_mutex_unlock(&g_mpv_lock);

    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_mpv_view) {
            [g_mpv_view setNeedsLayout];
            [g_mpv_view layoutIfNeeded];
            [g_mpv_view syncMetalLayer];
        }
        if (g_host_view) {
            configureWebViewsInHierarchy(g_host_view);
        }
        syncSafeAreaInsetsToWebViews(YES);
    });
}

- (void)handleDidBecomeActive:(NSNotification *)notification {
    (void)notification;
    pthread_mutex_lock(&g_mpv_lock);
    void *ctx = g_mpv_ctx;
    if (ctx != NULL && g_vid_disabled_for_bg) {
        mpv_set_option_string(ctx, "vid", "auto");
        g_vid_disabled_for_bg = false;
    }
    pthread_mutex_unlock(&g_mpv_lock);

    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_mpv_view) {
            [g_mpv_view setNeedsLayout];
            [g_mpv_view layoutIfNeeded];
            [g_mpv_view syncMetalLayer];
        }
        syncSafeAreaInsetsToWebViews(YES);
    });
}

- (void)handleAudioInterruption:(NSNotification *)notification {
    NSDictionary *info = notification.userInfo;
    NSUInteger type = [info[AVAudioSessionInterruptionTypeKey] unsignedIntegerValue];
    if (type == AVAudioSessionInterruptionTypeBegan) {
        pthread_mutex_lock(&g_mpv_lock);
        if (g_mpv_ctx != NULL) {
            mpv_set_property_string(g_mpv_ctx, "pause", "yes");
        }
        pthread_mutex_unlock(&g_mpv_lock);
    } else if (type == AVAudioSessionInterruptionTypeEnded) {
        dispatch_async(dispatch_get_main_queue(), ^{
            configureAudioSession();
            if (g_keep_alive_enabled) {
                startKeepAlivePlayer();
            }
        });
    }
}

- (void)handleOrientationChanged:(NSNotification *)notification {
    (void)notification;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_mpv_view) {
            [g_mpv_view setNeedsLayout];
            [g_mpv_view layoutIfNeeded];
            [g_mpv_view syncMetalLayer];
        }
        syncSafeAreaInsetsToWebViews(YES);
    });
    // Also re-sync once the UIKit rotation transition finishes updating bounds and safeAreaInsets.
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(180 * NSEC_PER_MSEC)),
                   dispatch_get_main_queue(), ^{
        if (g_mpv_view) {
            [g_mpv_view setNeedsLayout];
            [g_mpv_view layoutIfNeeded];
            [g_mpv_view syncMetalLayer];
        }
        syncSafeAreaInsetsToWebViews(YES);
    });
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(420 * NSEC_PER_MSEC)),
                   dispatch_get_main_queue(), ^{
        syncSafeAreaInsetsToWebViews(YES);
    });
}

@end

static MagnoliaLifecycleObserver *g_observer = nil;

static void registerObservers(void) {
    if (g_observer != nil) {
        return;
    }
    [[UIDevice currentDevice] beginGeneratingDeviceOrientationNotifications];
    g_observer = [[MagnoliaLifecycleObserver alloc] init];
    NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
    [nc addObserver:g_observer
           selector:@selector(handleDidEnterBackground:)
               name:UIApplicationDidEnterBackgroundNotification
             object:nil];
    [nc addObserver:g_observer
           selector:@selector(handleWillEnterForeground:)
               name:UIApplicationWillEnterForegroundNotification
             object:nil];
    [nc addObserver:g_observer
           selector:@selector(handleDidBecomeActive:)
               name:UIApplicationDidBecomeActiveNotification
             object:nil];
    [nc addObserver:g_observer
           selector:@selector(handleAudioInterruption:)
               name:AVAudioSessionInterruptionNotification
             object:[AVAudioSession sharedInstance]];
    [nc addObserver:g_observer
           selector:@selector(handleOrientationChanged:)
               name:UIDeviceOrientationDidChangeNotification
             object:nil];
}

static void unregisterObservers(void) {
    if (g_observer != nil) {
        [[NSNotificationCenter defaultCenter] removeObserver:g_observer];
        g_observer = nil;
    }
}

// Attach a CAMetalLayer-backed UIView behind the transparent WKWebView and return
// the CAMetalLayer* pointer for mpv's `wid` option.
void *magnolia_ios_mpv_attach(void *ui_view_ptr) {
    if (!ui_view_ptr) {
        return NULL;
    }

    __block void *layer_ptr = NULL;
    void (^attachBlock)(void) = ^{
        configureAudioSession();
        registerObservers();

        UIView *rootView = (__bridge UIView *)ui_view_ptr;
        g_host_view = rootView;

        if (g_mpv_view) {
            [g_mpv_view removeFromSuperview];
            g_mpv_view = nil;
            g_metal_layer = nil;
        }

        if ([rootView isKindOfClass:[WKWebView class]]) {
            configureSingleWebView((WKWebView *)rootView);
            UIView *parent = rootView.superview;
            if (parent) {
                MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:parent.bounds];
                [parent insertSubview:mpvView belowSubview:rootView];
                pinViewToSuperview(mpvView, parent);
                g_mpv_view = mpvView;
            } else {
                MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:rootView.bounds];
                [rootView insertSubview:mpvView atIndex:0];
                pinViewToSuperview(mpvView, rootView);
                g_mpv_view = mpvView;
            }
        } else {
            rootView.backgroundColor = [UIColor blackColor];
            MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:rootView.bounds];
            [rootView insertSubview:mpvView atIndex:0];
            pinViewToSuperview(mpvView, rootView);
            g_mpv_view = mpvView;
            configureWebViewsInHierarchy(rootView);
        }

        [g_mpv_view layoutIfNeeded];
        [g_mpv_view syncMetalLayer];
        g_metal_layer = (CAMetalLayer *)g_mpv_view.layer;
        layer_ptr = (__bridge void *)g_metal_layer;

        UIViewController *vc = findRootViewController();
        if (vc) {
            installStatusBarHooks(vc);
            [vc setNeedsStatusBarAppearanceUpdate];
        }

        // Re-apply WKWebView transparency and status bar hooks on the next run-loop tick
        // in case wry/tao finishes attaching the window or WKWebView after setup returns.
        dispatch_async(dispatch_get_main_queue(), ^{
            UIView *host = g_host_view;
            if (host) {
                configureWebViewsInHierarchy(host);
            }
            if (g_mpv_view) {
                [g_mpv_view layoutIfNeeded];
                [g_mpv_view syncMetalLayer];
            }
            UIViewController *rootVC = findRootViewController();
            if (rootVC) {
                installStatusBarHooks(rootVC);
                [rootVC setNeedsStatusBarAppearanceUpdate];
            }
            syncSafeAreaInsetsToWebViews(YES);
        });
    };

    if ([NSThread isMainThread]) {
        attachBlock();
    } else {
        dispatch_sync(dispatch_get_main_queue(), attachBlock);
    }

    return layer_ptr;
}

void magnolia_ios_mpv_set_ctx(void *mpv_ctx) {
    pthread_mutex_lock(&g_mpv_lock);
    g_mpv_ctx = mpv_ctx;
    g_vid_disabled_for_bg = false;
    pthread_mutex_unlock(&g_mpv_lock);
}

void magnolia_ios_mpv_sync(void *ui_view_ptr) {
    dispatch_async(dispatch_get_main_queue(), ^{
        if (ui_view_ptr) {
            UIView *rootView = (__bridge UIView *)ui_view_ptr;
            configureWebViewsInHierarchy(rootView);
        } else if (g_host_view) {
            configureWebViewsInHierarchy(g_host_view);
        }
        if (g_mpv_view) {
            [g_mpv_view setNeedsLayout];
            [g_mpv_view layoutIfNeeded];
            [g_mpv_view syncMetalLayer];
        }
        syncSafeAreaInsetsToWebViews(YES);
    });
}

void magnolia_ios_mpv_detach(void) {
    pthread_mutex_lock(&g_mpv_lock);
    g_mpv_ctx = NULL;
    g_vid_disabled_for_bg = false;
    pthread_mutex_unlock(&g_mpv_lock);

    void (^detachBlock)(void) = ^{
        stopKeepAlivePlayer();
        g_keep_alive_enabled = NO;
        unregisterObservers();
        if (g_mpv_view) {
            [g_mpv_view removeFromSuperview];
            g_mpv_view = nil;
        }
        g_metal_layer = nil;
        g_host_view = nil;
        g_status_bar_hidden = NO;
        [UIApplication sharedApplication].idleTimerDisabled = NO;
        UIViewController *vc = findRootViewController();
        if (vc) {
            [vc setNeedsStatusBarAppearanceUpdate];
            [vc setNeedsUpdateOfHomeIndicatorAutoHidden];
        }
    };

    if ([NSThread isMainThread]) {
        detachBlock();
    } else {
        dispatch_sync(dispatch_get_main_queue(), detachBlock);
    }
}

void magnolia_ios_set_idle_timer_disabled(int disabled) {
    BOOL flag = disabled != 0;
    dispatch_async(dispatch_get_main_queue(), ^{
        [UIApplication sharedApplication].idleTimerDisabled = flag;
    });
}

void magnolia_ios_set_status_bar_hidden(int hidden) {
    BOOL flag = hidden != 0;
    dispatch_async(dispatch_get_main_queue(), ^{
        g_status_bar_hidden = flag;
        UIViewController *vc = findRootViewController();
        if (vc) {
            installStatusBarHooks(vc);
            [UIView animateWithDuration:0.2 animations:^{
                [vc setNeedsStatusBarAppearanceUpdate];
            }];
            [vc setNeedsUpdateOfHomeIndicatorAutoHidden];
        }
        if (g_mpv_view) {
            [g_mpv_view syncMetalLayer];
        }
        syncSafeAreaInsetsToWebViews(YES);
        dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(250 * NSEC_PER_MSEC)),
                       dispatch_get_main_queue(), ^{
            syncSafeAreaInsetsToWebViews(YES);
        });
    });
}

void magnolia_ios_set_keep_alive(int enabled) {
    BOOL flag = enabled != 0;
    dispatch_async(dispatch_get_main_queue(), ^{
        g_keep_alive_enabled = flag;
        if (flag) {
            configureAudioSession();
            startKeepAlivePlayer();
        } else {
            stopKeepAlivePlayer();
            configureAudioSession();
        }
    });
}

void magnolia_ios_sync_safe_area(void) {
    dispatch_async(dispatch_get_main_queue(), ^{
        syncSafeAreaInsetsToWebViews(YES);
    });
}

void magnolia_ios_open_url(const char *url_str) {
    if (!url_str) {
        return;
    }
    NSString *nsStr = [NSString stringWithUTF8String:url_str];
    if (!nsStr) {
        return;
    }
    NSURL *url = [NSURL URLWithString:nsStr];
    if (!url) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        [[UIApplication sharedApplication] openURL:url options:@{} completionHandler:nil];
    });
}

// ── Native iOS Folder Picker (UIDocumentPickerViewController + UTTypeFolder) ─
// tauri-plugin-dialog does not implement directory picking on iOS. Present a
// native folder picker, read the security-scoped directory via NSFileCoordinator,
// copy matching subtitle/zip files into a temporary directory, and return that
// local POSIX path to Rust.

static UIViewController *topMostViewController(void) {
    UIViewController *vc = findRootViewController();
    while (vc && vc.presentedViewController && !vc.presentedViewController.isBeingDismissed) {
        vc = vc.presentedViewController;
    }
    return vc;
}

static BOOL isSubtitleOrZipFilename(NSString *name) {
    if (!name || [name hasPrefix:@"._"]) {
        return NO;
    }
    NSString *ext = name.pathExtension.lowercaseString;
    return [ext isEqualToString:@"srt"] ||
           [ext isEqualToString:@"ass"] ||
           [ext isEqualToString:@"ssa"] ||
           [ext isEqualToString:@"vtt"] ||
           [ext isEqualToString:@"sub"] ||
           [ext isEqualToString:@"zip"];
}

@interface MagnoliaFolderPickerDelegate : NSObject <UIDocumentPickerDelegate, UIAdaptivePresentationControllerDelegate>
@property (nonatomic, strong) dispatch_semaphore_t semaphore;
@property (nonatomic, copy) NSString *stagedPath;
@property (nonatomic, assign) BOOL finished;
@end

@implementation MagnoliaFolderPickerDelegate

- (void)finishWithPath:(NSString *)path {
    if (self.finished) {
        return;
    }
    self.finished = YES;
    self.stagedPath = path;
    if (self.semaphore) {
        dispatch_semaphore_signal(self.semaphore);
    }
}

- (void)documentPicker:(UIDocumentPickerViewController *)controller didPickDocumentsAtURLs:(NSArray<NSURL *> *)urls {
    (void)controller;
    NSURL *folderURL = urls.firstObject;
    if (!folderURL) {
        [self finishWithPath:nil];
        return;
    }

    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        BOOL accessed = [folderURL startAccessingSecurityScopedResource];
        NSString *stagingDir = [NSTemporaryDirectory()
            stringByAppendingPathComponent:[NSString stringWithFormat:@"magnolia-folder-%@", [[NSUUID UUID] UUIDString]]];
        NSFileManager *fm = [NSFileManager defaultManager];
        NSError *createErr = nil;
        if (![fm createDirectoryAtPath:stagingDir withIntermediateDirectories:YES attributes:nil error:&createErr]) {
            if (accessed) {
                [folderURL stopAccessingSecurityScopedResource];
            }
            [self finishWithPath:nil];
            return;
        }

        __block BOOL copiedAny = NO;
        NSError *coordErr = nil;
        NSFileCoordinator *coordinator = [[NSFileCoordinator alloc] initWithFilePresenter:nil];
        [coordinator coordinateReadingItemAtURL:folderURL
                                        options:NSFileCoordinatorReadingWithoutChanges
                                          error:&coordErr
                                     byAccessor:^(NSURL *newURL) {
            NSString *basePath = newURL.path;
            NSDirectoryEnumerator<NSURL *> *enumerator = [fm enumeratorAtURL:newURL
                                                  includingPropertiesForKeys:@[NSURLIsDirectoryKey]
                                                                     options:NSDirectoryEnumerationSkipsHiddenFiles
                                                                errorHandler:^BOOL(NSURL *url, NSError *error) {
                (void)url;
                (void)error;
                return YES;
            }];
            for (NSURL *itemURL in enumerator) {
                NSNumber *isDir = nil;
                [itemURL getResourceValue:&isDir forKey:NSURLIsDirectoryKey error:nil];
                if (isDir.boolValue) {
                    if ([itemURL.lastPathComponent isEqualToString:@"__MACOSX"]) {
                        [enumerator skipDescendants];
                    }
                    continue;
                }
                if (!isSubtitleOrZipFilename(itemURL.lastPathComponent)) {
                    continue;
                }
                NSString *itemPath = itemURL.path;
                NSString *relPath = itemURL.lastPathComponent;
                if ([itemPath hasPrefix:basePath] && itemPath.length > basePath.length) {
                    relPath = [itemPath substringFromIndex:basePath.length];
                    while ([relPath hasPrefix:@"/"]) {
                        relPath = [relPath substringFromIndex:1];
                    }
                }
                NSString *destPath = [stagingDir stringByAppendingPathComponent:relPath];
                NSString *destParent = [destPath stringByDeletingLastPathComponent];
                [fm createDirectoryAtPath:destParent withIntermediateDirectories:YES attributes:nil error:nil];
                [fm removeItemAtPath:destPath error:nil];
                if ([fm copyItemAtPath:itemPath toPath:destPath error:nil]) {
                    copiedAny = YES;
                }
            }
        }];

        if (accessed) {
            [folderURL stopAccessingSecurityScopedResource];
        }

        // Return stagingDir even if empty (so Rust reports 0 imported cleanly instead of silent no-op).
        (void)copiedAny;
        [self finishWithPath:stagingDir];
    });
}

- (void)documentPickerWasCancelled:(UIDocumentPickerViewController *)controller {
    (void)controller;
    [self finishWithPath:nil];
}

- (void)presentationControllerDidDismiss:(UIPresentationController *)presentationController {
    (void)presentationController;
    [self finishWithPath:nil];
}

@end

static MagnoliaFolderPickerDelegate *g_active_folder_delegate = nil;

char *magnolia_ios_pick_folder(void) {
    dispatch_semaphore_t sem = dispatch_semaphore_create(0);
    MagnoliaFolderPickerDelegate *delegate = [[MagnoliaFolderPickerDelegate alloc] init];
    delegate.semaphore = sem;

    dispatch_async(dispatch_get_main_queue(), ^{
        UIViewController *presenter = topMostViewController();
        if (!presenter) {
            [delegate finishWithPath:nil];
            return;
        }
        g_active_folder_delegate = delegate;
        UIDocumentPickerViewController *picker =
            [[UIDocumentPickerViewController alloc] initForOpeningContentTypes:@[UTTypeFolder]];
        picker.delegate = delegate;
        picker.allowsMultipleSelection = NO;
        picker.modalPresentationStyle = UIModalPresentationFormSheet;
        if (picker.presentationController) {
            picker.presentationController.delegate = delegate;
        }
        [presenter presentViewController:picker animated:YES completion:nil];
    });

    dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);

    NSString *result = delegate.stagedPath;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_active_folder_delegate == delegate) {
            g_active_folder_delegate = nil;
        }
    });

    if (!result || result.length == 0) {
        return NULL;
    }
    return strdup(result.UTF8String);
}

void magnolia_ios_free_str(char *ptr) {
    free(ptr);
}

void magnolia_ios_copy_text(const char *text_str) {
    if (!text_str) {
        return;
    }
    NSString *nsStr = [NSString stringWithUTF8String:text_str];
    if (!nsStr) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        [UIPasteboard generalPasteboard].string = nsStr;
    });
}

void magnolia_ios_share_file(const char *path_str) {
    if (!path_str) {
        return;
    }
    NSString *nsPath = [NSString stringWithUTF8String:path_str];
    if (!nsPath || nsPath.length == 0) {
        return;
    }
    NSURL *fileUrl = [NSURL fileURLWithPath:nsPath];
    if (!fileUrl) {
        return;
    }
    dispatch_async(dispatch_get_main_queue(), ^{
        UIViewController *presenter = topMostViewController();
        if (!presenter) {
            return;
        }
        UIActivityViewController *vc =
            [[UIActivityViewController alloc] initWithActivityItems:@[fileUrl]
                                              applicationActivities:nil];
        UIPopoverPresentationController *pop = vc.popoverPresentationController;
        if (pop) {
            pop.sourceView = presenter.view;
            pop.sourceRect = CGRectMake(
                CGRectGetMidX(presenter.view.bounds),
                CGRectGetMidY(presenter.view.bounds),
                1.0,
                1.0
            );
            pop.permittedArrowDirections = 0;
        }
        [presenter presentViewController:vc animated:YES completion:nil];
    });
}


