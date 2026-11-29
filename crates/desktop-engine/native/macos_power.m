#import <CoreFoundation/CoreFoundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <IOKit/pwr_mgt/IOPMLib.h>
#import <SystemConfiguration/SystemConfiguration.h>
#include <stdbool.h>
#include <stdint.h>

bool remoters_macos_is_screen_locked(void) {
    CFDictionaryRef dict = CGSessionCopyCurrentDictionary();
    if (!dict) {
        return false;
    }
    CFTypeRef locked = CFDictionaryGetValue(dict, CFSTR("CGSSessionScreenIsLocked"));
    bool is_locked = (locked == kCFBooleanTrue);
    CFRelease(dict);
    return is_locked;
}

void remoters_macos_wake_display(void) {
    IOPMAssertionID assertion_id = kIOPMNullAssertionID;
    (void)IOPMAssertionDeclareUserActivity(
        CFSTR("Remote.rs incoming connection"),
        kIOPMUserActiveLocal,
        &assertion_id
    );
}

uint32_t remoters_macos_prevent_display_sleep_begin(void) {
    IOPMAssertionID assertion_id = kIOPMNullAssertionID;
    IOReturn ret = IOPMAssertionCreateWithName(
        kIOPMAssertionTypePreventUserIdleDisplaySleep,
        kIOPMAssertionLevelOn,
        CFSTR("Remote.rs active session"),
        &assertion_id
    );
    if (ret != kIOReturnSuccess) {
        return 0;
    }
    return (uint32_t)assertion_id;
}

void remoters_macos_prevent_display_sleep_end(uint32_t assertion_id) {
    if (assertion_id != 0) {
        (void)IOPMAssertionRelease((IOPMAssertionID)assertion_id);
    }
}

int32_t remoters_macos_console_uid(bool *out_is_loginwindow, bool *out_locked) {
    uid_t uid = 0;
    CFStringRef user = SCDynamicStoreCopyConsoleUser(NULL, &uid, NULL);
    bool is_loginwindow = (user == NULL) || CFEqual(user, CFSTR("loginwindow"));
    if (user != NULL) {
        CFRelease(user);
    }
    if (out_is_loginwindow) {
        *out_is_loginwindow = is_loginwindow;
    }
    if (out_locked) {
        *out_locked = remoters_macos_is_screen_locked();
    }
    return is_loginwindow ? -1 : (int32_t)uid;
}
