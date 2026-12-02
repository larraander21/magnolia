#import <AVFoundation/AVFoundation.h>
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>
#import <UIKit/UIKit.h>
#import <WebKit/WebKit.h>
#include <pthread.h>
#include <stdbool.h>
#include <stdlib.h>

// libmpv C API symbols resolved from MPVKit (Libmpv.xcframework) at app link time.
extern int mpv_set_option_string(void *ctx, const char *name, const char *data);
extern int mpv_set_property_string(void *ctx, const char *name, const char *data);
extern char *mpv_get_property_string(void *ctx, const char *name);
extern void mpv_free(void *data);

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
    [CATransaction begin];
    [CATransaction setDisableActions:YES];
    metalLayer.contentsScale = scale;
    if (boundsSize.width > 1.0 && boundsSize.height > 1.0) {
        metalLayer.drawableSize = CGSizeMake(boundsSize.width * scale, boundsSize.height * scale);
    }
    [CATransaction commit];
}

- (void)layoutSubviews {
    [super layoutSubviews];
    [self syncMetalLayer];
}

- (void)didMoveToWindow {
    [super didMoveToWindow];
    [self syncMetalLayer];
}

@end

static pthread_mutex_t g_mpv_lock = PTHREAD_MUTEX_INITIALIZER;
static void *g_mpv_ctx = NULL;
static bool g_vid_disabled_for_bg = false;
static MagnoliaMpvView *g_mpv_view = nil;
static __weak UIView *g_host_view = nil;

static void configureAudioSession(void) {
    AVAudioSession *session = [AVAudioSession sharedInstance];
    NSError *error = nil;
    [session setCategory:AVAudioSessionCategoryPlayback
                    mode:AVAudioSessionModeMoviePlayback
                 options:0
                   error:&error];
    if (error) {
        NSLog(@"[magnolia-ios-mpv] AVAudioSession setCategory error: %@", error);
        error = nil;
    }
    [session setActive:YES error:&error];
    if (error) {
        NSLog(@"[magnolia-ios-mpv] AVAudioSession setActive error: %@", error);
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
            if (g_mpv_view.superview) {
                g_mpv_view.frame = g_mpv_view.superview.bounds;
            }
            [g_mpv_view syncMetalLayer];
        }
        if (g_host_view) {
            configureWebViewsInHierarchy(g_host_view);
        }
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
            if (g_mpv_view.superview) {
                g_mpv_view.frame = g_mpv_view.superview.bounds;
            }
            [g_mpv_view syncMetalLayer];
        }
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
        configureAudioSession();
    }
}

- (void)handleOrientationChanged:(NSNotification *)notification {
    (void)notification;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (g_mpv_view) {
            if (g_mpv_view.superview) {
                g_mpv_view.frame = g_mpv_view.superview.bounds;
            }
            [g_mpv_view setNeedsLayout];
            [g_mpv_view syncMetalLayer];
        }
    });
}

@end

static MagnoliaLifecycleObserver *g_observer = nil;

static void registerObservers(void) {
    if (g_observer != nil) {
        return;
    }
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
        }

        if ([rootView isKindOfClass:[WKWebView class]]) {
            configureSingleWebView((WKWebView *)rootView);
            UIView *parent = rootView.superview;
            if (parent) {
                MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:rootView.frame];
                [parent insertSubview:mpvView belowSubview:rootView];
                g_mpv_view = mpvView;
            } else {
                MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:rootView.bounds];
                [rootView insertSubview:mpvView atIndex:0];
                g_mpv_view = mpvView;
            }
        } else {
            rootView.backgroundColor = [UIColor blackColor];
            MagnoliaMpvView *mpvView = [[MagnoliaMpvView alloc] initWithFrame:rootView.bounds];
            [rootView insertSubview:mpvView atIndex:0];
            g_mpv_view = mpvView;
            configureWebViewsInHierarchy(rootView);
        }

        [g_mpv_view syncMetalLayer];
        layer_ptr = (__bridge void *)g_mpv_view.layer;

        // Re-apply WKWebView transparency on the next run-loop tick in case wry finishes
        // attaching or configuring WKWebView after setup returns.
        dispatch_async(dispatch_get_main_queue(), ^{
            UIView *host = g_host_view;
            if (host) {
                configureWebViewsInHierarchy(host);
            }
            if (g_mpv_view && g_mpv_view.superview) {
                g_mpv_view.frame = g_mpv_view.superview.bounds;
                [g_mpv_view syncMetalLayer];
            }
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
            if (g_mpv_view.superview) {
                g_mpv_view.frame = g_mpv_view.superview.bounds;
            }
            [g_mpv_view syncMetalLayer];
        }
    });
}

void magnolia_ios_mpv_detach(void) {
    pthread_mutex_lock(&g_mpv_lock);
    g_mpv_ctx = NULL;
    g_vid_disabled_for_bg = false;
    pthread_mutex_unlock(&g_mpv_lock);

    void (^detachBlock)(void) = ^{
        unregisterObservers();
        if (g_mpv_view) {
            [g_mpv_view removeFromSuperview];
            g_mpv_view = nil;
        }
        g_host_view = nil;
        [UIApplication sharedApplication].idleTimerDisabled = NO;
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
