// Synthetic input for `mac.demo --selftest`. Events are posted to this process's own queue or
// handed to its own view, so nothing moves the pointer or types into another app.
#import <AppKit/AppKit.h>

#include <sys/resource.h>

#import "mac_shell.h"
#import "mac_shell_internal.h"

// AppKit has no constructor for scroll, pinch or crossing events.
@interface BmacFakeEvent : NSEvent {
  @public
    NSPoint where;
    CGFloat dx, dy, amount;
    NSEventPhase touch, momentum;
    BOOL precise;
}
@end

@implementation BmacFakeEvent
- (NSPoint)locationInWindow { return where; }
- (NSEventModifierFlags)modifierFlags { return 0; }
- (CGFloat)scrollingDeltaX { return dx; }
- (CGFloat)scrollingDeltaY { return dy; }
- (CGFloat)magnification { return amount; }
- (NSEventPhase)phase { return touch; }
- (NSEventPhase)momentumPhase { return momentum; }
- (BOOL)hasPreciseScrollingDeltas { return precise; }
@end

// Top-left points to window coordinates.
static NSPoint bmac_at(double x, double y) {
    return NSMakePoint(x, bmac_internal_view().frame.size.height - y);
}

static NSString *bmac_text(const uint8_t *s, size_t len) {
    NSString *out = [[NSString alloc] initWithBytes:s length:len encoding:NSUTF8StringEncoding];
    return out ?: @"";
}

static NSTimeInterval bmac_timestamp(void) {
    return NSProcessInfo.processInfo.systemUptime;
}

static NSEventModifierFlags bmac_flags(uint32_t mods) {
    NSEventModifierFlags f = 0;
    if (mods & BMAC_MOD_SHIFT) f |= NSEventModifierFlagShift;
    if (mods & BMAC_MOD_CONTROL) f |= NSEventModifierFlagControl;
    if (mods & BMAC_MOD_ALT) f |= NSEventModifierFlagOption;
    if (mods & BMAC_MOD_META) f |= NSEventModifierFlagCommand;
    return f;
}

void bmac_test_key(uint32_t keycode, uint32_t mods, uint32_t pressed, const uint8_t *chars,
                   size_t chars_len, const uint8_t *ignoring, size_t ignoring_len) {
    @autoreleasepool {
        NSEvent *e = [NSEvent keyEventWithType:pressed ? NSEventTypeKeyDown : NSEventTypeKeyUp
                                      location:NSZeroPoint
                                 modifierFlags:bmac_flags(mods)
                                     timestamp:bmac_timestamp()
                                  windowNumber:bmac_internal_window().windowNumber
                                       context:nil
                                    characters:bmac_text(chars, chars_len)
                   charactersIgnoringModifiers:bmac_text(ignoring, ignoring_len)
                                     isARepeat:NO
                                       keyCode:(unsigned short)keycode];
        [NSApp postEvent:e atStart:NO];
    }
}

// `raw` is the device-independent flags plus the left/right bits, as the keyboard sends them.
void bmac_test_flags_changed(uint32_t keycode, uint64_t raw) {
    @autoreleasepool {
        NSEvent *e = [NSEvent keyEventWithType:NSEventTypeFlagsChanged
                                      location:NSZeroPoint
                                 modifierFlags:(NSEventModifierFlags)raw
                                     timestamp:bmac_timestamp()
                                  windowNumber:bmac_internal_window().windowNumber
                                       context:nil
                                    characters:@""
                   charactersIgnoringModifiers:@""
                                     isARepeat:NO
                                       keyCode:(unsigned short)keycode];
        [NSApp postEvent:e atStart:NO];
    }
}

// kind: 0 moved, 1 down, 2 up, 3 dragged. button: 0 left, 1 right.
void bmac_test_mouse(uint32_t kind, uint32_t button, double x, double y, uint32_t clicks) {
    static const NSEventType types[4][2] = {
        {NSEventTypeMouseMoved, NSEventTypeMouseMoved},
        {NSEventTypeLeftMouseDown, NSEventTypeRightMouseDown},
        {NSEventTypeLeftMouseUp, NSEventTypeRightMouseUp},
        {NSEventTypeLeftMouseDragged, NSEventTypeRightMouseDragged},
    };
    @autoreleasepool {
        NSEvent *e = [NSEvent mouseEventWithType:types[kind & 3][button & 1]
                                        location:bmac_at(x, y)
                                   modifierFlags:0
                                       timestamp:bmac_timestamp()
                                    windowNumber:bmac_internal_window().windowNumber
                                         context:nil
                                     eventNumber:0
                                      clickCount:clicks
                                        pressure:kind == 1 ? 1.0 : 0.0];
        [NSApp postEvent:e atStart:NO];
    }
}

// touch and momentum: 0 none, 1 began, 2 changed, 3 ended.
static NSEventPhase bmac_phase(uint32_t n) {
    switch (n) {
        case 1: return NSEventPhaseBegan;
        case 2: return NSEventPhaseChanged;
        case 3: return NSEventPhaseEnded;
        default: return NSEventPhaseNone;
    }
}

void bmac_test_scroll(double x, double y, double dx, double dy, uint32_t precise, uint32_t touch,
                      uint32_t momentum) {
    @autoreleasepool {
        BmacFakeEvent *e = [BmacFakeEvent new];
        e->where = bmac_at(x, y);
        e->dx = dx;
        e->dy = dy;
        e->precise = precise != 0;
        e->touch = bmac_phase(touch);
        e->momentum = bmac_phase(momentum);
        [bmac_internal_view() scrollWheel:e];
    }
}

// A real NSEvent, to check that the deltas and precision are read off one correctly.
void bmac_test_system_scroll(int32_t dy, uint32_t pixels) {
    @autoreleasepool {
        CGEventRef cg = CGEventCreateScrollWheelEvent2(
            NULL, pixels ? kCGScrollEventUnitPixel : kCGScrollEventUnitLine, 1, dy, 0, 0);
        if (!cg) return;
        NSEvent *e = [NSEvent eventWithCGEvent:cg];
        if (e) [bmac_internal_view() scrollWheel:e];
        CFRelease(cg);
    }
}

void bmac_test_magnify(double x, double y, double amount, uint32_t touch) {
    @autoreleasepool {
        BmacFakeEvent *e = [BmacFakeEvent new];
        e->where = bmac_at(x, y);
        e->amount = amount;
        e->touch = bmac_phase(touch);
        [bmac_internal_view() magnifyWithEvent:e];
    }
}

void bmac_test_crossing(uint32_t entered, double x, double y) {
    @autoreleasepool {
        BmacFakeEvent *e = [BmacFakeEvent new];
        e->where = bmac_at(x, y);
        if (entered) {
            [bmac_internal_view() mouseEntered:e];
        } else {
            [bmac_internal_view() mouseExited:e];
        }
    }
}

// What the Character Viewer and the end of a composition call.
void bmac_test_insert_text(const uint8_t *s, size_t len) {
    @autoreleasepool {
        [bmac_internal_view() insertText:bmac_text(s, len)
                        replacementRange:NSMakeRange(NSNotFound, 0)];
    }
}

// What an input method calls while composing. The range is in UTF-16 units.
void bmac_test_marked_text(const uint8_t *s, size_t len, uint64_t location, uint64_t length) {
    @autoreleasepool {
        [bmac_internal_view() setMarkedText:bmac_text(s, len)
                              selectedRange:NSMakeRange(location, length)
                           replacementRange:NSMakeRange(NSNotFound, 0)];
    }
}

void bmac_test_candidate_rect(double *out_x, double *out_y, double *out_w, double *out_h) {
    @autoreleasepool {
        NSRect screen = [bmac_internal_view() firstRectForCharacterRange:NSMakeRange(0, 0)
                                                            actualRange:NULL];
        NSRect content = [bmac_internal_window() contentRectForFrameRect:bmac_internal_window().frame];
        *out_x = screen.origin.x - content.origin.x;
        *out_y = NSMaxY(content) - NSMaxY(screen);
        *out_w = screen.size.width;
        *out_h = screen.size.height;
    }
}

void bmac_test_resize(double width, double height) {
    @autoreleasepool {
        [bmac_internal_window() setContentSize:NSMakeSize(width, height)];
    }
}

void bmac_test_close_button(void) {
    @autoreleasepool {
        [bmac_internal_window() performClose:nil];
    }
}

void bmac_test_quit(void) {
    @autoreleasepool {
        [NSApp terminate:nil];
    }
}

void bmac_test_open_files(const uint8_t *path, size_t len) {
    @autoreleasepool {
        NSURL *url = [NSURL fileURLWithPath:bmac_text(path, len)];
        [NSApp.delegate application:NSApp openURLs:@[ url ]];
    }
}

void bmac_test_reopen(void) {
    @autoreleasepool {
        [NSApp.delegate applicationShouldHandleReopen:NSApp hasVisibleWindows:YES];
    }
}

uint32_t bmac_test_cancel_panel(void) {
    @autoreleasepool {
        NSSavePanel *panel = bmac_internal_panel();
        if (!panel) return 0;
        [bmac_internal_window() endSheet:panel returnCode:NSModalResponseCancel];
        return 1;
    }
}

// The person's clipboard is left alone.
void bmac_test_private_pasteboard(void) {
    bmac_internal_set_pasteboard(@"napkin.mac.selftest");
}

uint32_t bmac_test_cursor_ok(uint32_t icon) {
    @autoreleasepool {
        NSCursor *cursor = bmac_internal_cursor(icon);
        return cursor != nil && (icon == 0 || cursor != NSCursor.arrowCursor);
    }
}

uint32_t bmac_test_menu_items(uint8_t *out, size_t cap) {
    @autoreleasepool {
        NSMutableArray<NSString *> *names = [NSMutableArray new];
        for (NSMenuItem *top in NSApp.mainMenu.itemArray) {
            for (NSMenuItem *item in top.submenu.itemArray) {
                if (!item.isSeparatorItem) [names addObject:item.title];
            }
        }
        NSData *d = [[names componentsJoinedByString:@"|"] dataUsingEncoding:NSUTF8StringEncoding];
        if (d.length <= cap && d.length > 0) memcpy(out, d.bytes, d.length);
        return (uint32_t)d.length;
    }
}

uint32_t bmac_test_link_running(void) {
    return bmac_internal_link_running() ? 1 : 0;
}

// Runs the loop the way menu tracking and live resize do, without returning to the caller of
// `bmac_poll` until it is over.
void bmac_test_nested_loop(double seconds) {
    NSTimer *timer = [NSTimer
        timerWithTimeInterval:0.0
                      repeats:NO
                        block:^(NSTimer *t) {
                          (void)t;
                          NSDate *until = [NSDate dateWithTimeIntervalSinceNow:seconds];
                          while (until.timeIntervalSinceNow > 0) {
                              [[NSRunLoop currentRunLoop] runMode:NSEventTrackingRunLoopMode
                                                       beforeDate:until];
                          }
                        }];
    [[NSRunLoop mainRunLoop] addTimer:timer forMode:NSDefaultRunLoopMode];
}

void bmac_test_wake_later(double seconds) {
    dispatch_after(dispatch_time(DISPATCH_TIME_NOW, (int64_t)(seconds * 1e9)),
                   dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0), ^{
                     bmac_wake();
                   });
}

uint64_t bmac_test_cpu_ns(void) {
    struct rusage u;
    getrusage(RUSAGE_SELF, &u);
    uint64_t user = (uint64_t)u.ru_utime.tv_sec * 1000000000ull + (uint64_t)u.ru_utime.tv_usec * 1000ull;
    uint64_t sys = (uint64_t)u.ru_stime.tv_sec * 1000000000ull + (uint64_t)u.ru_stime.tv_usec * 1000ull;
    return user + sys;
}
