#import <AppKit/AppKit.h>
#import <ApplicationServices/ApplicationServices.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <math.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <string.h>

enum {
    REMOTERS_MACOS_DROP_UNKNOWN = 0,
    REMOTERS_MACOS_DROP_DESKTOP = 1,
    REMOTERS_MACOS_DROP_FINDER_WINDOW = 2,
    REMOTERS_MACOS_DROP_OTHER_APP = 3,
};

typedef struct {
    uint8_t kind;
    int32_t bounds_x;
    int32_t bounds_y;
    int32_t bounds_w;
    int32_t bounds_h;
    int32_t pid;
    char window_name[512];
    char bundle_id[256];
    char owner_name[256];
    char desktop_dir[1024];
    char finder_folder[1024];
} RemotersMacosDropTarget;

static void copy_nsstring(NSString *str, char *dst, size_t cap) {
    if (!dst || cap == 0) {
        return;
    }
    dst[0] = '\0';
    if (!str || str.length == 0) {
        return;
    }
    const char *utf8 = [str UTF8String];
    if (!utf8) {
        return;
    }
    strlcpy(dst, utf8, cap);
}

static bool point_in_rect(double x, double y, CGRect rect) {
    return x >= rect.origin.x &&
           y >= rect.origin.y &&
           x < (rect.origin.x + rect.size.width) &&
           y < (rect.origin.y + rect.size.height);
}

// Resolves a Finder window's folder path via Accessibility (AXDocument), which works
// instantaneously without triggering a separate AppleEvents/Automation TCC prompt.
static void resolve_finder_folder_ax(
    pid_t pid,
    CGRect target_bounds,
    NSString *target_name,
    char *out_folder,
    size_t out_cap
) {
    if (!out_folder || out_cap == 0 || pid <= 0 || !AXIsProcessTrusted()) {
        return;
    }
    AXUIElementRef app = AXUIElementCreateApplication(pid);
    if (!app) {
        return;
    }
    CFTypeRef windows_ref = NULL;
    AXError err = AXUIElementCopyAttributeValue(app, kAXWindowsAttribute, &windows_ref);
    CFRelease(app);
    if (err != kAXErrorSuccess || !windows_ref) {
        return;
    }
    if (CFGetTypeID(windows_ref) != CFArrayGetTypeID()) {
        CFRelease(windows_ref);
        return;
    }

    CFArrayRef windows = (CFArrayRef)windows_ref;
    CFIndex count = CFArrayGetCount(windows);
    double best_dist = 1e18;
    NSString *best_path = nil;

    for (CFIndex i = 0; i < count; ++i) {
        AXUIElementRef win = (AXUIElementRef)CFArrayGetValueAtIndex(windows, i);
        if (!win) {
            continue;
        }
        CFTypeRef doc_ref = NULL;
        if (AXUIElementCopyAttributeValue(win, kAXDocumentAttribute, &doc_ref) != kAXErrorSuccess || !doc_ref) {
            continue;
        }
        NSString *doc_str = nil;
        if (CFGetTypeID(doc_ref) == CFStringGetTypeID()) {
            doc_str = (__bridge NSString *)doc_ref;
        }
        NSString *posix_path = nil;
        if (doc_str && doc_str.length > 0) {
            if ([doc_str hasPrefix:@"file://"]) {
                NSURL *url = [NSURL URLWithString:doc_str];
                if (url && url.isFileURL) {
                    posix_path = url.path;
                }
            } else if ([doc_str hasPrefix:@"/"]) {
                posix_path = doc_str;
            }
        }
        CFRelease(doc_ref);
        if (!posix_path || posix_path.length == 0) {
            continue;
        }

        double dist = 1e9;
        CFTypeRef pos_ref = NULL;
        CFTypeRef size_ref = NULL;
        CGPoint pos = CGPointZero;
        CGSize sz = CGSizeZero;
        bool has_pos =
            AXUIElementCopyAttributeValue(win, kAXPositionAttribute, &pos_ref) == kAXErrorSuccess &&
            pos_ref &&
            AXValueGetValue((AXValueRef)pos_ref, kAXValueCGPointType, &pos);
        bool has_size =
            AXUIElementCopyAttributeValue(win, kAXSizeAttribute, &size_ref) == kAXErrorSuccess &&
            size_ref &&
            AXValueGetValue((AXValueRef)size_ref, kAXValueCGSizeType, &sz);
        if (pos_ref) CFRelease(pos_ref);
        if (size_ref) CFRelease(size_ref);

        if (has_pos && has_size) {
            dist = fabs(pos.x - target_bounds.origin.x) +
                   fabs(pos.y - target_bounds.origin.y) +
                   fabs(sz.width - target_bounds.size.width) +
                   fabs(sz.height - target_bounds.size.height);
        }

        bool name_match = false;
        if (target_name && target_name.length > 0) {
            CFTypeRef title_ref = NULL;
            if (AXUIElementCopyAttributeValue(win, kAXTitleAttribute, &title_ref) == kAXErrorSuccess && title_ref) {
                if (CFGetTypeID(title_ref) == CFStringGetTypeID()) {
                    NSString *title = (__bridge NSString *)title_ref;
                    if ([title isEqualToString:target_name]) {
                        name_match = true;
                        if (dist > 100.0) {
                            dist = 50.0;
                        }
                    }
                }
                CFRelease(title_ref);
            }
        }

        if ((dist <= 160.0 || name_match) && dist < best_dist) {
            best_dist = dist;
            best_path = posix_path;
        }
    }

    CFRelease(windows_ref);
    if (best_path) {
        copy_nsstring(best_path, out_folder, out_cap);
    }
}

// Inspects the macOS window stack at CoreGraphics global coordinates (x, y)
// to identify whether the drop point targets Desktop, a Finder window, or another app.
bool remoters_macos_inspect_drop_target(double x, double y, RemotersMacosDropTarget *out_target) {
    if (!out_target) {
        return false;
    }
    memset(out_target, 0, sizeof(*out_target));
    out_target->kind = REMOTERS_MACOS_DROP_UNKNOWN;

    @autoreleasepool {
        @try {
            NSArray<NSString *> *desktopDirs =
                NSSearchPathForDirectoriesInDomains(NSDesktopDirectory, NSUserDomainMask, YES);
            if (desktopDirs.count > 0) {
                copy_nsstring(desktopDirs.firstObject, out_target->desktop_dir, sizeof(out_target->desktop_dir));
            }

            CFArrayRef list = CGWindowListCopyWindowInfo(
                kCGWindowListOptionOnScreenOnly | kCGWindowListExcludeDesktopElements,
                kCGNullWindowID
            );
            if (!list) {
                out_target->kind = REMOTERS_MACOS_DROP_DESKTOP;
                return true;
            }

            NSArray *windows = (__bridge_transfer NSArray *)list;
            for (NSDictionary *info in windows) {
                NSNumber *layerNum = info[(id)kCGWindowLayer];
                int layer = layerNum ? layerNum.intValue : 0;
                // Ignore elevated overlays (menu bar, dock, floating HUDs, cursor overlays).
                if (layer > 0) {
                    continue;
                }

                NSNumber *alphaNum = info[(id)kCGWindowAlpha];
                if (alphaNum && alphaNum.doubleValue <= 0.01) {
                    continue;
                }

                NSDictionary *boundsDict = info[(id)kCGWindowBounds];
                CGRect bounds = CGRectZero;
                if (!boundsDict || !CGRectMakeWithDictionaryRepresentation((__bridge CFDictionaryRef)boundsDict, &bounds)) {
                    continue;
                }
                if (bounds.size.width < 1.0 || bounds.size.height < 1.0) {
                    continue;
                }
                if (!point_in_rect(x, y, bounds)) {
                    continue;
                }

                NSNumber *pidNum = info[(id)kCGWindowOwnerPID];
                pid_t pid = pidNum ? (pid_t)pidNum.intValue : 0;
                NSString *ownerName = info[(id)kCGWindowOwnerName];
                NSString *windowName = info[(id)kCGWindowName];
                NSRunningApplication *app =
                    pid > 0 ? [NSRunningApplication runningApplicationWithProcessIdentifier:pid] : nil;
                NSString *bundleId = app ? app.bundleIdentifier : nil;

                out_target->bounds_x = (int32_t)bounds.origin.x;
                out_target->bounds_y = (int32_t)bounds.origin.y;
                out_target->bounds_w = (int32_t)bounds.size.width;
                out_target->bounds_h = (int32_t)bounds.size.height;
                out_target->pid = (int32_t)pid;
                copy_nsstring(windowName, out_target->window_name, sizeof(out_target->window_name));
                copy_nsstring(bundleId, out_target->bundle_id, sizeof(out_target->bundle_id));
                copy_nsstring(ownerName, out_target->owner_name, sizeof(out_target->owner_name));

                if (layer < 0) {
                    // Desktop icons / wallpaper layer.
                    out_target->kind = REMOTERS_MACOS_DROP_DESKTOP;
                    return true;
                }

                bool isFinder =
                    (bundleId && [bundleId isEqualToString:@"com.apple.finder"]) ||
                    (ownerName && [ownerName isEqualToString:@"Finder"]);
                if (isFinder) {
                    out_target->kind = REMOTERS_MACOS_DROP_FINDER_WINDOW;
                    resolve_finder_folder_ax(
                        pid,
                        bounds,
                        windowName,
                        out_target->finder_folder,
                        sizeof(out_target->finder_folder)
                    );
                } else {
                    out_target->kind = REMOTERS_MACOS_DROP_OTHER_APP;
                }
                return true;
            }

            // No normal-layer window covers (x, y): drop landed on Desktop.
            out_target->kind = REMOTERS_MACOS_DROP_DESKTOP;
            return true;
        } @catch (NSException *exception) {
            (void)exception;
            return false;
        }
    }
}
