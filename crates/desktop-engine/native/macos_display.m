#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#include <math.h>
#include <stdbool.h>
#include <unistd.h>

// CoreGraphics has no public API for creating an independent display. Resolve
// the selectors at runtime so sharing an existing display still works if the
// system removes this SPI.
@protocol RemotersDisplayDescriptor
- (void)setName:(NSString *)name;
- (void)setQueue:(dispatch_queue_t)queue;
- (void)setMaxPixelsWide:(unsigned)width;
- (void)setMaxPixelsHigh:(unsigned)height;
- (void)setSizeInMillimeters:(CGSize)size;
- (void)setVendorID:(unsigned)vendor;
- (void)setProductID:(unsigned)product;
- (void)setSerialNum:(unsigned)serial;
- (void)setSerialNumber:(unsigned)serial;
- (void)setWhitePoint:(CGPoint)point;
- (void)setRedPrimary:(CGPoint)point;
- (void)setGreenPrimary:(CGPoint)point;
- (void)setBluePrimary:(CGPoint)point;
@end

@protocol RemotersDisplayMode
- (instancetype)initWithWidth:(unsigned)width height:(unsigned)height refreshRate:(double)hz;
@end

@protocol RemotersDisplaySettings
- (void)setHiDPI:(unsigned)hidpi;
- (void)setModes:(NSArray *)modes;
@end

@protocol RemotersDisplay
- (instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
- (CGDirectDisplayID)displayID;
@end

static BOOL activate_mode(
    CGDirectDisplayID display,
    uint32_t pixel_w,
    uint32_t pixel_h,
    uint32_t logical_w,
    uint32_t logical_h,
    uint32_t fps
) {
    CFDictionaryRef options = (__bridge CFDictionaryRef)@{
        (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes: @YES
    };
    for (int attempt = 0; attempt < 30; ++attempt) {
        CFArrayRef modes = CGDisplayCopyAllDisplayModes(display, options);
        if (modes) {
            CGDisplayModeRef exact_match = NULL;
            CGDisplayModeRef fallback_match = NULL;
            CGDisplayModeRef first_match = NULL;
            const CFIndex count = CFArrayGetCount(modes);
            for (CFIndex index = 0; index < count; ++index) {
                CGDisplayModeRef mode = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, index);
                if (CGDisplayModeGetPixelWidth(mode) != pixel_w ||
                    CGDisplayModeGetPixelHeight(mode) != pixel_h ||
                    CGDisplayModeGetWidth(mode) != logical_w ||
                    CGDisplayModeGetHeight(mode) != logical_h) {
                    continue;
                }
                if (!first_match) {
                    first_match = mode;
                }
                const double rate = CGDisplayModeGetRefreshRate(mode);
                if (rate >= (double)fps - 0.1) {
                    exact_match = mode;
                    break;
                }
                if (!fallback_match && rate <= 0.0) {
                    fallback_match = mode;
                }
            }
            CGDisplayModeRef chosen =
                exact_match ? exact_match : (fallback_match ? fallback_match : first_match);
            BOOL applied = chosen && CGDisplaySetDisplayMode(display, chosen, NULL) == kCGErrorSuccess;
            CFRelease(modes);
            if (applied && CGDisplayIsActive(display)) {
                CGDisplayModeRef current = CGDisplayCopyDisplayMode(display);
                if (current) {
                    const BOOL ok =
                        CGDisplayModeGetPixelWidth(current) == pixel_w &&
                        CGDisplayModeGetPixelHeight(current) == pixel_h &&
                        CGDisplayModeGetWidth(current) == logical_w &&
                        CGDisplayModeGetHeight(current) == logical_h;
                    CFRelease(current);
                    if (ok) {
                        return YES;
                    }
                }
            }
        }
        usleep(50000);
    }
    return NO;
}

bool remoters_virtual_display_available(void) {
    @autoreleasepool {
        return NSClassFromString(@"CGVirtualDisplayDescriptor") != Nil &&
               NSClassFromString(@"CGVirtualDisplay") != Nil &&
               NSClassFromString(@"CGVirtualDisplayMode") != Nil &&
               NSClassFromString(@"CGVirtualDisplaySettings") != Nil;
    }
}

static void *create_display_instance(
    uint32_t max_pw,
    uint32_t max_ph,
    uint32_t target_pixel_w,
    uint32_t target_pixel_h,
    uint32_t target_logical_w,
    uint32_t target_logical_h,
    uint32_t fps,
    bool hidpi,
    bool include_4k_ladder,
    uint32_t *display_id
) {
    Class descriptor_class = NSClassFromString(@"CGVirtualDisplayDescriptor");
    Class display_class = NSClassFromString(@"CGVirtualDisplay");
    Class mode_class = NSClassFromString(@"CGVirtualDisplayMode");
    Class settings_class = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!descriptor_class || !display_class || !mode_class || !settings_class) return NULL;

    NSObject<RemotersDisplayDescriptor> *descriptor = [[descriptor_class alloc] init];
    [descriptor setName:@"Remote.rs Virtual Display"];
    [descriptor setQueue:dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0)];
    [descriptor setMaxPixelsWide:max_pw];
    [descriptor setMaxPixelsHigh:max_ph];
    const double px_per_mm = hidpi ? 6.0 : 5.0;
    [descriptor setSizeInMillimeters:CGSizeMake(target_pixel_w / px_per_mm, target_pixel_h / px_per_mm)];
    const uint32_t serial = arc4random_uniform(UINT32_MAX - 1) + 1;
    [descriptor setVendorID:0x5253];
    [descriptor setProductID:1];
    [descriptor setSerialNum:serial];
    if ([descriptor respondsToSelector:@selector(setSerialNumber:)]) {
        [descriptor setSerialNumber:serial];
    }
    [descriptor setWhitePoint:CGPointMake(0.3127, 0.3290)];
    [descriptor setRedPrimary:CGPointMake(0.6400, 0.3300)];
    [descriptor setGreenPrimary:CGPointMake(0.3000, 0.6000)];
    [descriptor setBluePrimary:CGPointMake(0.1500, 0.0600)];

    id<RemotersDisplay> display =
        [(id<RemotersDisplay>)[display_class alloc] initWithDescriptor:descriptor];
    NSMutableArray *modes = [NSMutableArray array];
    id<RemotersDisplayMode> primary_mode = [(id<RemotersDisplayMode>)[mode_class alloc]
        initWithWidth:target_logical_w
               height:target_logical_h
          refreshRate:fps];
    if (primary_mode) {
        [modes addObject:primary_mode];
    }
    if (hidpi) {
        if (include_4k_ladder &&
            target_pixel_w == 3840 &&
            target_pixel_h == 2160 &&
            max_pw >= 5120 &&
            max_ph >= 2880) {
            const uint32_t scaled_modes[3][2] = {
                {2560, 1440},
                {2304, 1296},
                {1600, 900},
            };
            for (size_t i = 0; i < 3; ++i) {
                id<RemotersDisplayMode> extra = [(id<RemotersDisplayMode>)[mode_class alloc]
                    initWithWidth:scaled_modes[i][0]
                           height:scaled_modes[i][1]
                      refreshRate:fps];
                if (extra) {
                    [modes addObject:extra];
                }
            }
        }
        if (target_logical_w != target_pixel_w || target_logical_h != target_pixel_h) {
            id<RemotersDisplayMode> native_1x = [(id<RemotersDisplayMode>)[mode_class alloc]
                initWithWidth:target_pixel_w
                       height:target_pixel_h
                  refreshRate:fps];
            if (native_1x) {
                [modes addObject:native_1x];
            }
        }
    }

    NSObject<RemotersDisplaySettings> *settings = [[settings_class alloc] init];
    if (!display || modes.count == 0 || !settings) return NULL;
    [settings setHiDPI:(hidpi ? 1 : 0)];
    [settings setModes:modes];
    if (![display applySettings:settings]) return NULL;
    const CGDirectDisplayID id = [display displayID];
    if (!id || !activate_mode(
                   id,
                   target_pixel_w,
                   target_pixel_h,
                   target_logical_w,
                   target_logical_h,
                   fps
               )) {
        return NULL;
    }
    *display_id = id;
    return (__bridge_retained void *)display;
}

void *remoters_virtual_display_create(
    uint32_t width, uint32_t height, uint32_t fps, bool hidpi, uint32_t *display_id) {
    @autoreleasepool {
        @try {
            if (hidpi && (width % 2 == 0) && (height % 2 == 0) && width >= 4 && height >= 4) {
                const uint32_t logical_w = width / 2;
                const uint32_t logical_h = height / 2;
                void *display = NULL;
                if (width == 3840 && height == 2160) {
                    display = create_display_instance(
                        5120, 2880, 3840, 2160, 1920, 1080, fps, true, true, display_id
                    );
                    if (!display) {
                        display = create_display_instance(
                            3840, 2160, 3840, 2160, 1920, 1080, fps, true, false, display_id
                        );
                    }
                } else {
                    display = create_display_instance(
                        width, height, width, height, logical_w, logical_h, fps, true, false, display_id
                    );
                }
                if (display) {
                    return display;
                }
            }
            return create_display_instance(
                width, height, width, height, width, height, fps, false, false, display_id
            );
        } @catch (NSException *exception) {
            (void)exception;
            return NULL;
        }
    }
}

void remoters_virtual_display_destroy(void *display) {
    @autoreleasepool {
        id retained_display = (__bridge_transfer id)display;
        (void)retained_display;
    }
}

bool remoters_macos_fullscreen_pixels(uint32_t *display_id, uint32_t *width, uint32_t *height) {
    if (!width || !height || ![NSThread isMainThread]) return false;
    @autoreleasepool {
        NSScreen *screen = [NSScreen mainScreen];
        if (!screen) screen = NSScreen.screens.firstObject;
        if (!screen) return false;
        CGFloat scale = screen.backingScaleFactor;
        if (scale < 1.0) scale = 1.0;
        NSRect frame = screen.frame;
        NSEdgeInsets insets = {0, 0, 0, 0};
        if (@available(macOS 12.0, *)) {
            insets = screen.safeAreaInsets;
        }
        const double usable_w = (frame.size.width - insets.left - insets.right) * scale;
        const double usable_h = (frame.size.height - insets.top - insets.bottom) * scale;
        if (usable_w < 2.0 || usable_h < 2.0) return false;
        if (display_id) {
            NSNumber *num = screen.deviceDescription[@"NSScreenNumber"];
            *display_id = num ? num.unsignedIntValue : 0;
        }
        *width = (uint32_t)llround(usable_w);
        *height = (uint32_t)llround(usable_h);
        return true;
    }
}

double remoters_macos_display_refresh_hz(uint32_t display_id) {
    if (!display_id) return 0.0;
    @autoreleasepool {
        CGDisplayModeRef mode = CGDisplayCopyDisplayMode((CGDirectDisplayID)display_id);
        if (mode) {
            const double rate = CGDisplayModeGetRefreshRate(mode);
            CFRelease(mode);
            if (isfinite(rate) && rate >= 1.0) {
                return rate;
            }
        }
        // ProMotion and variable-refresh displays often return 0.0 from
        // CGDisplayModeGetRefreshRate; query NSScreen.maximumFramesPerSecond on
        // the main thread or CVDisplayLink nominal refresh period on any thread.
        if ([NSThread isMainThread]) {
            if (@available(macOS 12.0, *)) {
                for (NSScreen *screen in NSScreen.screens) {
                    NSNumber *num = screen.deviceDescription[@"NSScreenNumber"];
                    if (num && num.unsignedIntValue == display_id) {
                        const NSInteger max_fps = screen.maximumFramesPerSecond;
                        if (max_fps >= 1) {
                            return (double)max_fps;
                        }
                        break;
                    }
                }
            }
        }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
        CVDisplayLinkRef link = NULL;
        if (CVDisplayLinkCreateWithCGDisplay((CGDirectDisplayID)display_id, &link) == kCVReturnSuccess &&
            link != NULL) {
            const CVTime period = CVDisplayLinkGetNominalOutputVideoRefreshPeriod(link);
            CVDisplayLinkRelease(link);
            if ((period.flags & kCVTimeIsIndefinite) == 0 && period.timeValue > 0 &&
                period.timeScale > 0) {
                const double rate = (double)period.timeScale / (double)period.timeValue;
                if (isfinite(rate) && rate >= 1.0) {
                    return rate;
                }
            }
        }
#pragma clang diagnostic pop
        return 0.0;
    }
}

bool remoters_macos_convert_rgba_to_srgb(
    uint32_t display_id,
    const uint8_t *src_rgba,
    uint32_t src_w,
    uint32_t src_h,
    uint32_t target_w,
    uint32_t target_h,
    uint8_t *out_rgba
) {
    if (src_rgba == NULL || out_rgba == NULL || src_w == 0 || src_h == 0 ||
        target_w == 0 || target_h == 0) {
        return false;
    }
    CGDirectDisplayID target_display = display_id == 0 ? CGMainDisplayID() : (CGDirectDisplayID)display_id;
    CGColorSpaceRef src_cs = CGDisplayCopyColorSpace(target_display);
    if (src_cs == NULL) {
        src_cs = CGColorSpaceCreateDeviceRGB();
    }
    CGColorSpaceRef dst_cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    if (src_cs == NULL || dst_cs == NULL) {
        if (src_cs) CGColorSpaceRelease(src_cs);
        if (dst_cs) CGColorSpaceRelease(dst_cs);
        return false;
    }
    const size_t src_bytes = (size_t)src_w * (size_t)src_h * 4;
    CGDataProviderRef provider = CGDataProviderCreateWithData(NULL, src_rgba, src_bytes, NULL);
    if (provider == NULL) {
        CGColorSpaceRelease(src_cs);
        CGColorSpaceRelease(dst_cs);
        return false;
    }
    CGImageRef img = CGImageCreate(
        (size_t)src_w,
        (size_t)src_h,
        8,
        32,
        (size_t)src_w * 4,
        src_cs,
        (CGBitmapInfo)kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big,
        provider,
        NULL,
        false,
        kCGRenderingIntentDefault
    );
    CGDataProviderRelease(provider);
    CGColorSpaceRelease(src_cs);
    if (img == NULL) {
        CGColorSpaceRelease(dst_cs);
        return false;
    }
    CGContextRef ctx = CGBitmapContextCreate(
        out_rgba,
        (size_t)target_w,
        (size_t)target_h,
        8,
        (size_t)target_w * 4,
        dst_cs,
        (CGBitmapInfo)kCGImageAlphaNoneSkipLast | kCGBitmapByteOrder32Big
    );
    CGColorSpaceRelease(dst_cs);
    if (ctx == NULL) {
        CGImageRelease(img);
        return false;
    }
    CGContextSetInterpolationQuality(ctx, kCGInterpolationMedium);
    CGContextDrawImage(ctx, CGRectMake(0, 0, (CGFloat)target_w, (CGFloat)target_h), img);
    CGContextRelease(ctx);
    CGImageRelease(img);
    return true;
}
