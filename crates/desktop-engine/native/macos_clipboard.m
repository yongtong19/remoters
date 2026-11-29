#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stddef.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

void remoters_macos_clipboard_free(void *ptr) {
    free(ptr);
}

// Reads file URLs from NSPasteboard.generalPasteboard as a NUL-separated UTF-8 buffer.
// Returns true if one or more valid filesystem paths were found.
// Caller must free `*out_buf` with `remoters_macos_clipboard_free`.
bool remoters_macos_clipboard_read_files(char **out_buf, size_t *out_len) {
    if (!out_buf || !out_len) {
        return false;
    }
    *out_buf = NULL;
    *out_len = 0;

    @autoreleasepool {
        @try {
            NSPasteboard *pb = [NSPasteboard generalPasteboard];
            if (!pb) {
                return false;
            }
            NSDictionary *options = @{NSPasteboardURLReadingFileURLsOnlyKey : @YES};
            NSArray *objects = [pb readObjectsForClasses:@[[NSURL class]] options:options];
            if (!objects || objects.count == 0) {
                return false;
            }

            NSMutableData *buffer = [NSMutableData data];
            size_t count = 0;
            for (id item in objects) {
                if (![item isKindOfClass:[NSURL class]]) {
                    continue;
                }
                NSURL *url = (NSURL *)item;
                if (!url.isFileURL) {
                    continue;
                }
                // Resolve macOS file reference URLs (`file:///.file/id=...`) to real POSIX paths.
                NSURL *filePathUrl = [url filePathURL];
                NSString *path = filePathUrl ? filePathUrl.path : url.path;
                if (!path || path.length == 0) {
                    continue;
                }
                const char *utf8 = [path UTF8String];
                if (!utf8 || utf8[0] == '\0') {
                    continue;
                }
                [buffer appendBytes:utf8 length:strlen(utf8) + 1];
                count += 1;
            }

            if (count == 0 || buffer.length == 0) {
                return false;
            }

            char *copy = (char *)malloc(buffer.length);
            if (!copy) {
                return false;
            }
            memcpy(copy, buffer.bytes, buffer.length);
            *out_buf = copy;
            *out_len = buffer.length;
            return true;
        } @catch (NSException *exception) {
            (void)exception;
            return false;
        }
    }
}

// Writes an array of UTF-8 POSIX paths to NSPasteboard.generalPasteboard as NSURL file URLs.
bool remoters_macos_clipboard_write_files(const char *const *paths, size_t count) {
    if (!paths || count == 0) {
        return false;
    }

    @autoreleasepool {
        @try {
            NSMutableArray<NSURL *> *urls = [NSMutableArray arrayWithCapacity:count];
            for (size_t i = 0; i < count; ++i) {
                if (!paths[i] || paths[i][0] == '\0') {
                    continue;
                }
                NSString *nsPath = [NSString stringWithUTF8String:paths[i]];
                if (!nsPath || nsPath.length == 0) {
                    continue;
                }
                NSURL *url = [NSURL fileURLWithPath:nsPath];
                if (url) {
                    [urls addObject:url];
                }
            }
            if (urls.count == 0) {
                return false;
            }

            NSPasteboard *pb = [NSPasteboard generalPasteboard];
            if (!pb) {
                return false;
            }
            [pb clearContents];
            return [pb writeObjects:urls] ? true : false;
        } @catch (NSException *exception) {
            (void)exception;
            return false;
        }
    }
}
