#import <AppKit/AppKit.h>
#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>
#include <math.h>
#include <pthread.h>
#include <stdint.h>

enum {
    REMOTERS_CURSOR_ARROW = 0,
    REMOTERS_CURSOR_IBEAM = 1,
    REMOTERS_CURSOR_CROSSHAIR = 2,
    REMOTERS_CURSOR_CLOSED_HAND = 3,
    REMOTERS_CURSOR_OPEN_HAND = 4,
    REMOTERS_CURSOR_POINTING_HAND = 5,
    REMOTERS_CURSOR_RESIZE_LEFT = 6,
    REMOTERS_CURSOR_RESIZE_RIGHT = 7,
    REMOTERS_CURSOR_RESIZE_LEFT_RIGHT = 8,
    REMOTERS_CURSOR_RESIZE_UP = 9,
    REMOTERS_CURSOR_RESIZE_DOWN = 10,
    REMOTERS_CURSOR_RESIZE_UP_DOWN = 11,
    REMOTERS_CURSOR_RESIZE_NWSE = 12,
    REMOTERS_CURSOR_RESIZE_NESW = 13,
    REMOTERS_CURSOR_IBEAM_VERTICAL = 14,
    REMOTERS_CURSOR_OPERATION_NOT_ALLOWED = 15,
    REMOTERS_CURSOR_DRAG_LINK = 16,
    REMOTERS_CURSOR_DRAG_COPY = 17,
    REMOTERS_CURSOR_CONTEXTUAL_MENU = 18,
    REMOTERS_CURSOR_HIDDEN = 19,
};

typedef struct {
    uint64_t hash;
    size_t len;
    uint8_t shape;
} CursorSignature;

static uint64_t fnv1a_hash(const uint8_t *bytes, size_t len) {
    uint64_t h = 14695981039346656037ULL;
    for (size_t i = 0; i < len; ++i) {
        h ^= bytes[i];
        h *= 1099511628211ULL;
    }
    return h;
}

static bool cursor_signature(NSCursor *cursor, uint64_t *out_hash, size_t *out_len) {
    if (!cursor) return false;
    NSImage *image = cursor.image;
    if (!image) return false;

    NSRect proposed = NSMakeRect(0, 0, image.size.width, image.size.height);
    CGImageRef cg = [image CGImageForProposedRect:&proposed context:nil hints:nil];
    if (cg) {
        CFDataRef data = CGDataProviderCopyData(CGImageGetDataProvider(cg));
        if (data) {
            const uint8_t *bytes = CFDataGetBytePtr(data);
            CFIndex length = CFDataGetLength(data);
            uint64_t h = fnv1a_hash(bytes, (size_t)length);
            h ^= ((uint64_t)llround(cursor.hotSpot.x * 10.0)) << 32;
            h ^= (uint64_t)llround(cursor.hotSpot.y * 10.0);
            *out_hash = h;
            *out_len = (size_t)length;
            CFRelease(data);
            return true;
        }
    }

    NSData *tiff = image.TIFFRepresentation;
    if (!tiff) return false;
    uint64_t h = fnv1a_hash((const uint8_t *)tiff.bytes, (size_t)tiff.length);
    h ^= ((uint64_t)llround(cursor.hotSpot.x * 10.0)) << 32;
    h ^= (uint64_t)llround(cursor.hotSpot.y * 10.0);
    *out_hash = h;
    *out_len = (size_t)tiff.length;
    return true;
}

static pthread_mutex_t g_cursor_lock = PTHREAD_MUTEX_INITIALIZER;
static CursorSignature g_table[24];
static size_t g_table_len = 0;

static void append_cursor(SEL selector, uint8_t shape) {
    if (g_table_len >= sizeof(g_table) / sizeof(g_table[0])) return;
    if (![NSCursor respondsToSelector:selector]) return;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Warc-performSelector-leaks"
    NSCursor *cursor = [NSCursor performSelector:selector];
#pragma clang diagnostic pop
    uint64_t hash = 0;
    size_t len = 0;
    if (cursor_signature(cursor, &hash, &len)) {
        g_table[g_table_len++] = (CursorSignature){
            .hash = hash,
            .len = len,
            .shape = shape,
        };
    }
}

static void ensure_cursor_table_locked(void) {
    if (g_table_len > 0) return;

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    append_cursor(@selector(arrowCursor), REMOTERS_CURSOR_ARROW);
    append_cursor(@selector(IBeamCursor), REMOTERS_CURSOR_IBEAM);
    append_cursor(@selector(pointingHandCursor), REMOTERS_CURSOR_POINTING_HAND);
    append_cursor(@selector(crosshairCursor), REMOTERS_CURSOR_CROSSHAIR);
    append_cursor(@selector(openHandCursor), REMOTERS_CURSOR_OPEN_HAND);
    append_cursor(@selector(closedHandCursor), REMOTERS_CURSOR_CLOSED_HAND);
    append_cursor(@selector(resizeLeftRightCursor), REMOTERS_CURSOR_RESIZE_LEFT_RIGHT);
    append_cursor(@selector(resizeUpDownCursor), REMOTERS_CURSOR_RESIZE_UP_DOWN);
    append_cursor(@selector(resizeLeftCursor), REMOTERS_CURSOR_RESIZE_LEFT);
    append_cursor(@selector(resizeRightCursor), REMOTERS_CURSOR_RESIZE_RIGHT);
    append_cursor(@selector(resizeUpCursor), REMOTERS_CURSOR_RESIZE_UP);
    append_cursor(@selector(resizeDownCursor), REMOTERS_CURSOR_RESIZE_DOWN);
    append_cursor(@selector(operationNotAllowedCursor), REMOTERS_CURSOR_OPERATION_NOT_ALLOWED);
    append_cursor(@selector(dragCopyCursor), REMOTERS_CURSOR_DRAG_COPY);
    append_cursor(@selector(dragLinkCursor), REMOTERS_CURSOR_DRAG_LINK);
    append_cursor(@selector(contextualMenuCursor), REMOTERS_CURSOR_CONTEXTUAL_MENU);
    append_cursor(@selector(IBeamCursorForVerticalLayout), REMOTERS_CURSOR_IBEAM_VERTICAL);
    append_cursor(
        NSSelectorFromString(@"_windowResizeNorthWestSouthEastCursor"),
        REMOTERS_CURSOR_RESIZE_NWSE
    );
    append_cursor(
        NSSelectorFromString(@"_windowResizeNorthEastSouthWestCursor"),
        REMOTERS_CURSOR_RESIZE_NESW
    );
#pragma clang diagnostic pop
}

uint8_t remoters_macos_cursor_shape(void) {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (!CGCursorIsVisible()) {
        return REMOTERS_CURSOR_HIDDEN;
    }
#pragma clang diagnostic pop

    @autoreleasepool {
        @try {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            NSCursor *current = [NSCursor currentSystemCursor];
#pragma clang diagnostic pop
            if (!current) {
                return REMOTERS_CURSOR_ARROW;
            }
            uint64_t hash = 0;
            size_t len = 0;
            if (!cursor_signature(current, &hash, &len)) {
                return REMOTERS_CURSOR_ARROW;
            }

            pthread_mutex_lock(&g_cursor_lock);
            ensure_cursor_table_locked();
            uint8_t matched = REMOTERS_CURSOR_ARROW;
            for (size_t i = 0; i < g_table_len; ++i) {
                if (g_table[i].len == len && g_table[i].hash == hash) {
                    matched = g_table[i].shape;
                    break;
                }
            }
            pthread_mutex_unlock(&g_cursor_lock);
            return matched;
        } @catch (NSException *exception) {
            (void)exception;
            return REMOTERS_CURSOR_ARROW;
        }
    }
}

bool remoters_macos_cursor_poll(
    uint8_t *out_shape,
    bool *out_has_custom,
    uint16_t *out_w,
    uint16_t *out_h,
    uint16_t *out_hx,
    uint16_t *out_hy,
    uint8_t *out_rgba,
    size_t out_rgba_cap
) {
    if (!out_shape || !out_has_custom || !out_w || !out_h || !out_hx || !out_hy) {
        return false;
    }
    *out_shape = REMOTERS_CURSOR_ARROW;
    *out_has_custom = false;
    *out_w = 0;
    *out_h = 0;
    *out_hx = 0;
    *out_hy = 0;

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    if (!CGCursorIsVisible()) {
        *out_shape = REMOTERS_CURSOR_HIDDEN;
        return true;
    }
#pragma clang diagnostic pop

    @autoreleasepool {
        @try {
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
            NSCursor *current = [NSCursor currentSystemCursor];
#pragma clang diagnostic pop
            if (!current) {
                return true;
            }
            uint64_t hash = 0;
            size_t len = 0;
            if (!cursor_signature(current, &hash, &len)) {
                return true;
            }

            pthread_mutex_lock(&g_cursor_lock);
            ensure_cursor_table_locked();
            bool matched_std = false;
            uint8_t std_shape = REMOTERS_CURSOR_ARROW;
            for (size_t i = 0; i < g_table_len; ++i) {
                if (g_table[i].len == len && g_table[i].hash == hash) {
                    matched_std = true;
                    std_shape = g_table[i].shape;
                    break;
                }
            }
            pthread_mutex_unlock(&g_cursor_lock);

            if (matched_std) {
                *out_shape = std_shape;
                return true;
            }

            NSImage *image = current.image;
            if (!image || !out_rgba || out_rgba_cap == 0) {
                return true;
            }
            NSSize pt_size = image.size;
            if (pt_size.width < 1.0 || pt_size.height < 1.0) {
                return true;
            }
            NSRect proposed = NSMakeRect(0, 0, pt_size.width, pt_size.height);
            CGImageRef cg = [image CGImageForProposedRect:&proposed context:nil hints:nil];
            if (!cg) {
                return true;
            }

            size_t raw_w = CGImageGetWidth(cg);
            size_t raw_h = CGImageGetHeight(cg);
            if (raw_w == 0 || raw_h == 0) {
                raw_w = (size_t)llround(pt_size.width);
                raw_h = (size_t)llround(pt_size.height);
            }
            if (raw_w == 0 || raw_h == 0) {
                return true;
            }
            double scale = 1.0;
            if (raw_w > 128 || raw_h > 128) {
                double sx = 128.0 / (double)raw_w;
                double sy = 128.0 / (double)raw_h;
                scale = sx < sy ? sx : sy;
            }
            uint32_t dst_w = (uint32_t)llround((double)raw_w * scale);
            uint32_t dst_h = (uint32_t)llround((double)raw_h * scale);
            if (dst_w < 1) dst_w = 1;
            if (dst_w > 128) dst_w = 128;
            if (dst_h < 1) dst_h = 1;
            if (dst_h > 128) dst_h = 128;

            size_t needed = (size_t)dst_w * (size_t)dst_h * 4;
            if (needed > out_rgba_cap) {
                return true;
            }

            memset(out_rgba, 0, needed);
            CGColorSpaceRef cs = CGColorSpaceCreateDeviceRGB();
            if (!cs) {
                return true;
            }
            CGContextRef ctx = CGBitmapContextCreate(
                out_rgba,
                dst_w,
                dst_h,
                8,
                (size_t)dst_w * 4,
                cs,
                (CGBitmapInfo)kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big
            );
            CGColorSpaceRelease(cs);
            if (!ctx) {
                return true;
            }
            CGContextDrawImage(ctx, CGRectMake(0, 0, dst_w, dst_h), cg);
            CGContextRelease(ctx);

            bool any_opaque = false;
            for (size_t i = 0; i < needed; i += 4) {
                uint8_t a = out_rgba[i + 3];
                if (a != 0) {
                    any_opaque = true;
                    if (a < 255) {
                        uint32_t inv_a = 255U;
                        uint32_t r = ((uint32_t)out_rgba[i] * inv_a + a / 2U) / a;
                        uint32_t g = ((uint32_t)out_rgba[i + 1] * inv_a + a / 2U) / a;
                        uint32_t b = ((uint32_t)out_rgba[i + 2] * inv_a + a / 2U) / a;
                        out_rgba[i] = (uint8_t)(r > 255U ? 255U : r);
                        out_rgba[i + 1] = (uint8_t)(g > 255U ? 255U : g);
                        out_rgba[i + 2] = (uint8_t)(b > 255U ? 255U : b);
                    }
                } else {
                    out_rgba[i] = 0;
                    out_rgba[i + 1] = 0;
                    out_rgba[i + 2] = 0;
                }
            }
            if (!any_opaque) {
                *out_shape = REMOTERS_CURSOR_HIDDEN;
                return true;
            }

            NSPoint hot = current.hotSpot;
            double hx_f = (hot.x / pt_size.width) * (double)dst_w;
            double hy_f = (hot.y / pt_size.height) * (double)dst_h;
            long hx = llround(hx_f);
            long hy = llround(hy_f);
            if (hx < 0) hx = 0;
            if (hx >= (long)dst_w) hx = (long)dst_w - 1;
            if (hy < 0) hy = 0;
            if (hy >= (long)dst_h) hy = (long)dst_h - 1;

            *out_has_custom = true;
            *out_w = (uint16_t)dst_w;
            *out_h = (uint16_t)dst_h;
            *out_hx = (uint16_t)hx;
            *out_hy = (uint16_t)hy;
            return true;
        } @catch (NSException *exception) {
            (void)exception;
            return true;
        }
    }
}
