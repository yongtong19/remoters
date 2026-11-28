#import <AppKit/AppKit.h>
#import <Foundation/Foundation.h>
#include <stdbool.h>
#include <stdint.h>
#include <stdlib.h>
#include <string.h>

typedef void (*remoters_tray_callback_t)(void *ctx, uint32_t command);

enum {
    REMOTERS_TRAY_CMD_SHOW_WINDOW = 1,
    REMOTERS_TRAY_CMD_TOGGLE_SHARING = 2,
    REMOTERS_TRAY_CMD_COPY_INVITE = 3,
    REMOTERS_TRAY_CMD_QUIT = 4,
};

static bool is_app_main_window(NSWindow *win) {
    if (!win) {
        return false;
    }
    Class statusBarWindowClass = NSClassFromString(@"NSStatusBarWindow");
    if (statusBarWindowClass && [win isKindOfClass:statusBarWindowClass]) {
        return false;
    }
    return [win canBecomeMainWindow];
}

static NSImage *build_tray_template_image(bool sharing) {
    NSImage *image = [NSImage imageWithSize:NSMakeSize(18.0, 18.0)
                                    flipped:YES
                             drawingHandler:^BOOL(NSRect dstRect) {
        (void)dstRect;
        // Back screen (top-left, matching packaging/icons/remoters-macos.svg)
        [[[NSColor blackColor] colorWithAlphaComponent:0.85] setStroke];
        NSBezierPath *back = [NSBezierPath bezierPathWithRoundedRect:NSMakeRect(1.0, 2.1, 11.0, 7.6)
                                                             xRadius:1.4
                                                             yRadius:1.4];
        [back setLineWidth:1.25];
        [back stroke];

        // Clear overlap behind the front screen
        NSRect frontRect = NSMakeRect(5.2, 5.7, 11.8, 7.9);
        [[NSColor clearColor] setFill];
        NSRectFillUsingOperation(NSInsetRect(frontRect, -0.5, -0.5), NSCompositingOperationCopy);

        // Front screen (bottom-right)
        [[NSColor blackColor] setStroke];
        [[NSColor blackColor] setFill];
        NSBezierPath *front = [NSBezierPath bezierPathWithRoundedRect:frontRect
                                                              xRadius:1.5
                                                              yRadius:1.5];
        [front setLineWidth:1.35];
        [front stroke];

        // Monitor stand neck + rounded base
        NSBezierPath *neck = [NSBezierPath bezierPath];
        [neck moveToPoint:NSMakePoint(11.1, 13.6)];
        [neck lineToPoint:NSMakePoint(11.1, 15.4)];
        [neck setLineWidth:1.4];
        [neck stroke];

        NSBezierPath *base = [NSBezierPath bezierPath];
        [base moveToPoint:NSMakePoint(8.5, 15.5)];
        [base lineToPoint:NSMakePoint(13.7, 15.5)];
        [base setLineWidth:1.35];
        [base setLineCapStyle:NSLineCapStyleRound];
        [base stroke];

        // Double right-pointing chevrons (>>) centered inside the front screen
        [[[NSColor blackColor] colorWithAlphaComponent:0.55] setStroke];
        NSBezierPath *chevLeft = [NSBezierPath bezierPath];
        [chevLeft moveToPoint:NSMakePoint(8.8, 8.0)];
        [chevLeft lineToPoint:NSMakePoint(10.45, 9.65)];
        [chevLeft lineToPoint:NSMakePoint(8.8, 11.3)];
        [chevLeft setLineWidth:1.25];
        [chevLeft setLineCapStyle:NSLineCapStyleRound];
        [chevLeft setLineJoinStyle:NSLineJoinStyleRound];
        [chevLeft stroke];

        [[NSColor blackColor] setStroke];
        NSBezierPath *chevRight = [NSBezierPath bezierPath];
        [chevRight moveToPoint:NSMakePoint(11.3, 8.0)];
        [chevRight lineToPoint:NSMakePoint(12.95, 9.65)];
        [chevRight lineToPoint:NSMakePoint(11.3, 11.3)];
        [chevRight setLineWidth:1.25];
        [chevRight setLineCapStyle:NSLineCapStyleRound];
        [chevRight setLineJoinStyle:NSLineJoinStyleRound];
        [chevRight stroke];

        if (sharing) {
            NSBezierPath *dot = [NSBezierPath bezierPathWithOvalInRect:NSMakeRect(14.3, 1.3, 2.8, 2.8)];
            [dot fill];
        }
        return YES;
    }];
    [image setTemplate:YES];
    return image;
}

@interface RemotersTrayController : NSObject
@property(nonatomic, assign) remoters_tray_callback_t callback;
@property(nonatomic, assign) void *ctx;
@property(nonatomic, strong) NSStatusItem *statusItem;
@property(nonatomic, strong) NSMenu *menu;
@property(nonatomic, strong) NSMenuItem *statusMenuItem;
@property(nonatomic, strong) NSMenuItem *openMenuItem;
@property(nonatomic, strong) NSMenuItem *toggleMenuItem;
@property(nonatomic, strong) NSMenuItem *inviteCopyMenuItem;
@property(nonatomic, strong) NSMenuItem *quitMenuItem;
@property(nonatomic, strong) id activeObserver;
@property(nonatomic, assign) BOOL sharing;
@end

@implementation RemotersTrayController

- (void)emitCommand:(uint32_t)cmd {
    if (self.callback) {
        self.callback(self.ctx, cmd);
    }
}

- (void)onOpenWindow:(id)sender {
    (void)sender;
    [self emitCommand:REMOTERS_TRAY_CMD_SHOW_WINDOW];
}

- (void)onToggleSharing:(id)sender {
    (void)sender;
    [self emitCommand:REMOTERS_TRAY_CMD_TOGGLE_SHARING];
}

- (void)onCopyInvite:(id)sender {
    (void)sender;
    [self emitCommand:REMOTERS_TRAY_CMD_COPY_INVITE];
}

- (void)onQuit:(id)sender {
    (void)sender;
    [self emitCommand:REMOTERS_TRAY_CMD_QUIT];
}

- (void)setupOnMain {
    NSStatusBar *bar = [NSStatusBar systemStatusBar];
    NSStatusItem *item = [bar statusItemWithLength:NSSquareStatusItemLength];
    if (!item) {
        return;
    }
    NSStatusBarButton *button = [item button];
    if (button) {
        [button setImage:build_tray_template_image(false)];
        [button setToolTip:@"Remote.rs"];
    }

    NSMenu *menu = [[NSMenu alloc] initWithTitle:@"Remote.rs"];
    [menu setAutoenablesItems:NO];

    NSMenuItem *statusItem = [[NSMenuItem alloc] initWithTitle:@"Status: Idle"
                                                        action:nil
                                                 keyEquivalent:@""];
    [statusItem setEnabled:NO];

    NSMenuItem *openItem = [[NSMenuItem alloc] initWithTitle:@"Open Remote.rs"
                                                      action:@selector(onOpenWindow:)
                                               keyEquivalent:@""];
    [openItem setTarget:self];

    NSMenuItem *toggleItem = [[NSMenuItem alloc] initWithTitle:@"Start Sharing"
                                                        action:@selector(onToggleSharing:)
                                                 keyEquivalent:@""];
    [toggleItem setTarget:self];

    NSMenuItem *copyItem = [[NSMenuItem alloc] initWithTitle:@"Copy Address & Code"
                                                      action:@selector(onCopyInvite:)
                                               keyEquivalent:@""];
    [copyItem setTarget:self];
    [copyItem setEnabled:NO];

    NSMenuItem *quitItem = [[NSMenuItem alloc] initWithTitle:@"Quit Remote.rs"
                                                      action:@selector(onQuit:)
                                               keyEquivalent:@""];
    [quitItem setTarget:self];

    [menu addItem:statusItem];
    [menu addItem:[NSMenuItem separatorItem]];
    [menu addItem:openItem];
    [menu addItem:toggleItem];
    [menu addItem:copyItem];
    [menu addItem:[NSMenuItem separatorItem]];
    [menu addItem:quitItem];

    [item setMenu:menu];

    self.statusItem = item;
    self.menu = menu;
    self.statusMenuItem = statusItem;
    self.openMenuItem = openItem;
    self.toggleMenuItem = toggleItem;
    self.inviteCopyMenuItem = copyItem;
    self.quitMenuItem = quitItem;

    __weak typeof(self) weakSelf = self;
    self.activeObserver = [[NSNotificationCenter defaultCenter]
        addObserverForName:NSApplicationDidBecomeActiveNotification
                    object:NSApp
                     queue:[NSOperationQueue mainQueue]
                usingBlock:^(NSNotification *note) {
                    (void)note;
                    if (!weakSelf) {
                        return;
                    }
                    bool anyVisible = false;
                    NSWindow *firstHidden = nil;
                    for (NSWindow *win in [NSApp windows]) {
                        if (!is_app_main_window(win)) {
                            continue;
                        }
                        if ([win isVisible]) {
                            anyVisible = true;
                            break;
                        }
                        if (!firstHidden) {
                            firstHidden = win;
                        }
                    }
                    if (!anyVisible && firstHidden) {
                        [firstHidden makeKeyAndOrderFront:nil];
                    }
                }];
}

- (void)updateWithSharing:(bool)sharing
                   status:(NSString *)status
                     open:(NSString *)openTitle
                   toggle:(NSString *)toggleTitle
                     copy:(NSString *)copyTitle
                     quit:(NSString *)quitTitle {
    if (self.sharing != (BOOL)sharing) {
        self.sharing = (BOOL)sharing;
        NSStatusBarButton *button = [self.statusItem button];
        if (button) {
            [button setImage:build_tray_template_image(sharing)];
        }
    }
    if (status) {
        [self.statusMenuItem setTitle:status];
    }
    if (openTitle) {
        [self.openMenuItem setTitle:openTitle];
    }
    if (toggleTitle) {
        [self.toggleMenuItem setTitle:toggleTitle];
    }
    if (copyTitle) {
        [self.inviteCopyMenuItem setTitle:copyTitle];
    }
    [self.inviteCopyMenuItem setEnabled:(BOOL)sharing];
    if (quitTitle) {
        [self.quitMenuItem setTitle:quitTitle];
    }
}

- (void)teardownOnMain {
    if (self.activeObserver) {
        [[NSNotificationCenter defaultCenter] removeObserver:self.activeObserver];
        self.activeObserver = nil;
    }
    if (self.statusItem) {
        [[NSStatusBar systemStatusBar] removeStatusItem:self.statusItem];
        self.statusItem = nil;
    }
    self.callback = NULL;
    self.ctx = NULL;
}

@end

static void run_on_main_sync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

void *remoters_macos_tray_create(remoters_tray_callback_t cb, void *ctx) {
    if (NSApp == nil) {
        return NULL;
    }
    __block RemotersTrayController *controller = nil;
    run_on_main_sync(^{
        controller = [[RemotersTrayController alloc] init];
        controller.callback = cb;
        controller.ctx = ctx;
        [controller setupOnMain];
    });
    if (!controller || !controller.statusItem) {
        return NULL;
    }
    return (__bridge_retained void *)controller;
}

void remoters_macos_tray_update(
    void *handle,
    bool sharing,
    const char *status_utf8,
    const char *open_utf8,
    const char *toggle_utf8,
    const char *copy_utf8,
    const char *quit_utf8
) {
    if (!handle) {
        return;
    }
    RemotersTrayController *controller = (__bridge RemotersTrayController *)handle;
    NSString *status = status_utf8 ? [NSString stringWithUTF8String:status_utf8] : nil;
    NSString *openTitle = open_utf8 ? [NSString stringWithUTF8String:open_utf8] : nil;
    NSString *toggleTitle = toggle_utf8 ? [NSString stringWithUTF8String:toggle_utf8] : nil;
    NSString *copyTitle = copy_utf8 ? [NSString stringWithUTF8String:copy_utf8] : nil;
    NSString *quitTitle = quit_utf8 ? [NSString stringWithUTF8String:quit_utf8] : nil;
    run_on_main_sync(^{
        [controller updateWithSharing:sharing
                               status:status
                                 open:openTitle
                               toggle:toggleTitle
                                 copy:copyTitle
                                 quit:quitTitle];
    });
}

void remoters_macos_tray_destroy(void *handle) {
    if (!handle) {
        return;
    }
    RemotersTrayController *controller = (__bridge_transfer RemotersTrayController *)handle;
    run_on_main_sync(^{
        [controller teardownOnMain];
    });
}

void remoters_macos_hide_main_window(void) {
    if (NSApp == nil) {
        return;
    }
    run_on_main_sync(^{
        for (NSWindow *win in [NSApp windows]) {
            if (is_app_main_window(win) && [win isVisible]) {
                [win orderOut:nil];
            }
        }
    });
}

void remoters_macos_show_main_window(void) {
    if (NSApp == nil) {
        return;
    }
    run_on_main_sync(^{
        [NSApp unhide:nil];
        [NSApp activateIgnoringOtherApps:YES];
        for (NSWindow *win in [NSApp windows]) {
            if (is_app_main_window(win)) {
                [win makeKeyAndOrderFront:nil];
            }
        }
    });
}
