// One AppKit window with a CAMetalLayer, turned into a queue of events that Blood polls.
//
// Blood owns the loop: `bmac_poll` runs the AppKit run loop until there is something to report.
// Live resize and menu tracking run their own loops inside AppKit and do not return to the
// caller, so there the registered live handler is called instead.
#import <AppKit/AppKit.h>
#import <Carbon/Carbon.h>
#import <Metal/Metal.h>
#import <QuartzCore/CADisplayLink.h>
#import <QuartzCore/CAMetalLayer.h>

#include <stdatomic.h>
#include <time.h>

#import "mac_shell.h"
#import "mac_shell_internal.h"

extern void *objc_autoreleasePoolPush(void);
extern void objc_autoreleasePoolPop(void *pool);

// A link that has had nothing to draw for this many refreshes is paused.
#define BMAC_IDLE_TICKS 30
// A requested frame is delivered anyway after this long: the link does not fire for a window
// that is off screen.
#define BMAC_REDRAW_FALLBACK_NS 50000000ull
// Input delivered ahead of a due frame before the frame goes first.
#define BMAC_MAX_AHEAD 64

@interface BmacQueued : NSObject {
  @public
    BmacEvent ev;
    NSData *text[3];
}
@end
@implementation BmacQueued
@end

static NSMutableArray<BmacQueued *> *g_queue;
static BmacQueued *g_current;

static NSWindow *g_window;
static NSView<NSTextInputClient> *g_view;
static CAMetalLayer *g_layer;
static id<MTLDevice> g_device;
static id<MTLCommandQueue> g_commands;
static id<CAMetalDrawable> g_drawable;
static id g_app_delegate;
static id g_window_delegate;

static CADisplayLink *g_link API_AVAILABLE(macos(14.0));
static NSTimer *g_timer;
static BOOL g_link_running;
static int g_idle_ticks;
static BOOL g_redraw_pending;
static BOOL g_redraw_due;
static uint64_t g_redraw_requested_ns;
static uint64_t g_last_frame_ns;
static int g_delivered_ahead;

static atomic_bool g_woken;
static CFRunLoopSourceRef g_wake_source;
static CFRunLoopRef g_main_loop;
static BOOL g_poke_posted;

static BmacLiveFn g_live_fn;
static uint64_t g_live_ctx;
static int g_in_poll;
static BOOL g_in_live;
static void *g_frame_pool;

static uint32_t g_mods;
static uint32_t g_cursor_icon;
static uint64_t g_next_token = 1;
static NSString *g_pasteboard_name;
static NSSavePanel *g_panel;

uint64_t bmac_now_ns(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

static NSString *bmac_string(const uint8_t *s, size_t len) {
    if (!s || len == 0) return @"";
    NSString *out = [[NSString alloc] initWithBytes:s length:len encoding:NSUTF8StringEncoding];
    return out ?: @"";
}

static NSData *bmac_utf8(NSString *s) {
    return s ? [s dataUsingEncoding:NSUTF8StringEncoding allowLossyConversion:YES] : nil;
}

// -- the queue --------------------------------------------------------------------------------

static void bmac_poke(void) {
    if (g_poke_posted || !NSApp) return;
    g_poke_posted = YES;
    NSEvent *e = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
                                    location:NSZeroPoint
                               modifierFlags:0
                                   timestamp:0
                                windowNumber:0
                                     context:nil
                                     subtype:0
                                       data1:0
                                       data2:0];
    [NSApp postEvent:e atStart:NO];
}

static BmacQueued *bmac_push(uint32_t kind) {
    if (!g_queue) g_queue = [NSMutableArray new];
    BmacQueued *q = [BmacQueued new];
    q->ev.kind = kind;
    q->ev.mods = g_mods;
    [g_queue addObject:q];
    bmac_poke();
    return q;
}

static BOOL bmac_nested(void) {
    if (g_window.inLiveResize) return YES;
    NSRunLoopMode mode = [NSRunLoop currentRunLoop].currentMode;
    return mode != nil && ![mode isEqualToString:NSDefaultRunLoopMode];
}

static BOOL bmac_live_kind(uint32_t kind) {
    return kind == BMAC_EV_RESIZED || kind == BMAC_EV_SCALE || kind == BMAC_EV_WAKE;
}

static BOOL bmac_has_live_work(void) {
    if (g_redraw_due) return YES;
    for (BmacQueued *q in g_queue) {
        if (bmac_live_kind(q->ev.kind) && q->ev.token == 0) return YES;
    }
    return NO;
}

// Only while `bmac_poll` is on the stack: the Blood side then holds none of its own state, so
// its handler can take it.
static void bmac_run_live(void) {
    if (!g_live_fn || g_in_live || g_in_poll == 0 || !bmac_nested() || !bmac_has_live_work()) return;
    g_in_live = YES;
    @autoreleasepool {
        g_live_fn(g_live_ctx);
    }
    g_in_live = NO;
}

static void bmac_take_wake(void) {
    if (!atomic_exchange(&g_woken, false)) return;
    for (BmacQueued *q in g_queue) {
        if (q->ev.kind == BMAC_EV_WAKE && q->ev.token == 0) return;
    }
    bmac_push(BMAC_EV_WAKE);
}

static void bmac_wake_perform(void *info) {
    (void)info;
    if (atomic_load(&g_woken)) {
        bmac_take_wake();
        bmac_run_live();
    }
}

void bmac_wake(void) {
    atomic_store(&g_woken, true);
    if (g_wake_source) {
        CFRunLoopSourceSignal(g_wake_source);
        CFRunLoopWakeUp(g_main_loop);
    }
}

void bmac_set_live_handler(BmacLiveFn fn, uint64_t ctx) {
    g_live_fn = fn;
    g_live_ctx = ctx;
}

// -- frames -----------------------------------------------------------------------------------

static uint64_t bmac_frame_interval_ns(void) {
    return (uint64_t)(1e9 / bmac_refresh_rate());
}

static void bmac_link_run(BOOL run) {
    if (run == g_link_running) return;
    g_link_running = run;
    g_idle_ticks = 0;
    if (@available(macOS 14.0, *)) {
        if (g_link) {
            g_link.paused = !run;
            return;
        }
    }
    [g_timer invalidate];
    g_timer = nil;
    if (run) {
        g_timer = [NSTimer timerWithTimeInterval:1.0 / bmac_refresh_rate()
                                          target:g_view
                                        selector:@selector(bmacTick:)
                                        userInfo:nil
                                         repeats:YES];
        [[NSRunLoop mainRunLoop] addTimer:g_timer forMode:NSRunLoopCommonModes];
    }
}

static void bmac_tick(void) {
    if (g_redraw_pending) {
        g_idle_ticks = 0;
        if (!g_redraw_due) {
            g_redraw_due = YES;
            bmac_poke();
        }
    } else if (++g_idle_ticks > BMAC_IDLE_TICKS) {
        bmac_link_run(NO);
    }
    bmac_run_live();
}

void bmac_request_redraw(void) {
    if (!g_window || g_redraw_pending) return;
    g_redraw_pending = YES;
    g_redraw_requested_ns = bmac_now_ns();
    // From rest the first frame goes at once; after that the display sets the pace.
    if (!g_link_running || g_redraw_requested_ns - g_last_frame_ns > bmac_frame_interval_ns() * 3 / 2) {
        g_redraw_due = YES;
        bmac_poke();
    }
    bmac_link_run(YES);
}

// -- geometry ---------------------------------------------------------------------------------

static void bmac_fill_metrics(BmacMetrics *m) {
    NSSize px = [g_view convertRectToBacking:g_view.bounds].size;
    m->width = (uint32_t)MAX(0.0, round(px.width));
    m->height = (uint32_t)MAX(0.0, round(px.height));
    m->scale = g_window.backingScaleFactor;
}

void bmac_metrics(BmacMetrics *out) {
    out->width = 0;
    out->height = 0;
    out->scale = 1.0;
    if (g_view) bmac_fill_metrics(out);
}

static void bmac_push_metrics(uint32_t kind) {
    BmacMetrics m;
    bmac_fill_metrics(&m);
    BmacQueued *q = bmac_push(kind);
    q->ev.width = m.width;
    q->ev.height = m.height;
    q->ev.scale = m.scale;
}

static void bmac_resized(void) {
    if (!g_window || !g_layer) return;
    BmacMetrics m;
    bmac_fill_metrics(&m);
    g_layer.contentsScale = m.scale;
    if (m.width > 0 && m.height > 0) g_layer.drawableSize = CGSizeMake(m.width, m.height);
    bmac_push_metrics(BMAC_EV_RESIZED);
    if (g_window.inLiveResize) {
        // A frame now, before AppKit stretches the old one.
        g_redraw_pending = YES;
        g_redraw_due = YES;
        g_redraw_requested_ns = bmac_now_ns();
        bmac_run_live();
    } else {
        bmac_request_redraw();
    }
}

// -- keyboard helpers -------------------------------------------------------------------------

static uint32_t bmac_mods_of(NSEventModifierFlags f) {
    uint32_t m = 0;
    if (f & NSEventModifierFlagShift) m |= BMAC_MOD_SHIFT;
    if (f & NSEventModifierFlagControl) m |= BMAC_MOD_CONTROL;
    if (f & NSEventModifierFlagOption) m |= BMAC_MOD_ALT;
    if (f & NSEventModifierFlagCommand) m |= BMAC_MOD_META;
    return m;
}

static void bmac_set_mods(uint32_t mods) {
    if (mods == g_mods) return;
    g_mods = mods;
    bmac_push(BMAC_EV_MODIFIERS);
}

// The character the current layout puts on a key with no modifier held.
static NSString *bmac_unmodified(unsigned short keycode) {
    TISInputSourceRef source = TISCopyCurrentKeyboardLayoutInputSource();
    if (!source) return @"";
    NSString *out = @"";
    CFDataRef data = TISGetInputSourceProperty(source, kTISPropertyUnicodeKeyLayoutData);
    if (data) {
        const UCKeyboardLayout *layout = (const UCKeyboardLayout *)CFDataGetBytePtr(data);
        UInt32 dead = 0;
        UniChar chars[16];
        UniCharCount count = 0;
        OSStatus status = UCKeyTranslate(layout, keycode, kUCKeyActionDisplay, 0, LMGetKbdType(),
                                         kUCKeyTranslateNoDeadKeysMask, &dead, 16, &count, chars);
        if (status == noErr && count > 0) out = [NSString stringWithCharacters:chars length:count];
    }
    CFRelease(source);
    return out;
}

static void bmac_push_key(unsigned short keycode, BOOL pressed, BOOL repeat, NSString *chars,
                          NSString *ignoring) {
    BmacQueued *q = bmac_push(BMAC_EV_KEY);
    q->ev.code = keycode;
    q->ev.flags = (pressed ? BMAC_PRESSED : 0) | (repeat ? BMAC_REPEAT : 0);
    q->text[0] = bmac_utf8(chars);
    q->text[1] = bmac_utf8(ignoring);
    q->text[2] = bmac_utf8(bmac_unmodified(keycode));
}

static void bmac_push_key_event(NSEvent *e, BOOL pressed) {
    bmac_push_key(e.keyCode, pressed, pressed && e.isARepeat, e.characters,
                  e.charactersIgnoringModifiers);
}

static void bmac_push_text(uint32_t kind, NSString *text) {
    BmacQueued *q = bmac_push(kind);
    q->text[0] = bmac_utf8(text);
}

static size_t bmac_utf8_offset(NSString *s, NSUInteger utf16) {
    NSUInteger at = MIN(utf16, s.length);
    if (at > 0 && at < s.length && CFStringIsSurrogateLowCharacter([s characterAtIndex:at])) at -= 1;
    return [[s substringToIndex:at] lengthOfBytesUsingEncoding:NSUTF8StringEncoding];
}

// -- cursors ----------------------------------------------------------------------------------

static NSCursor *bmac_private_cursor(SEL selector) {
    if ([NSCursor respondsToSelector:selector]) {
        IMP imp = [NSCursor methodForSelector:selector];
        return ((NSCursor * (*)(id, SEL)) imp)(NSCursor.class, selector);
    }
    return NSCursor.arrowCursor;
}

static NSCursor *bmac_move_cursor(void) {
    static NSCursor *cursor;
    if (cursor) return cursor;
    NSString *dir = @"/System/Library/Frameworks/ApplicationServices.framework/Versions/A/"
                    @"Frameworks/HIServices.framework/Versions/A/Resources/cursors/move";
    NSImage *image =
        [[NSImage alloc] initByReferencingFile:[dir stringByAppendingPathComponent:@"cursor.pdf"]];
    NSDictionary *info = [NSDictionary
        dictionaryWithContentsOfFile:[dir stringByAppendingPathComponent:@"info.plist"]];
    if (!image || !image.valid || !info) return NSCursor.arrowCursor;
    NSPoint hot = NSMakePoint([info[@"hotx"] doubleValue], [info[@"hoty"] doubleValue]);
    cursor = [[NSCursor alloc] initWithImage:image hotSpot:hot];
    return cursor;
}

// The order of `mac.CursorIcon`.
static NSCursor *bmac_cursor(uint32_t icon) {
    switch (icon) {
        case 1: return NSCursor.pointingHandCursor;
        case 2: return NSCursor.openHandCursor;
        case 3: return NSCursor.closedHandCursor;
        case 4: return NSCursor.crosshairCursor;
        case 5: return NSCursor.IBeamCursor;
        case 6: return bmac_move_cursor();
        default: break;
    }
    if (icon >= 7 && icon <= 10) {
        if (@available(macOS 15.0, *)) {
            NSCursorFrameResizePosition at =
                icon == 7   ? NSCursorFrameResizePositionTopLeft
                : icon == 8 ? NSCursorFrameResizePositionTopRight
                : icon == 9 ? NSCursorFrameResizePositionTop
                            : NSCursorFrameResizePositionRight;
            return [NSCursor frameResizeCursorFromPosition:at
                                              inDirections:NSCursorFrameResizeDirectionsAll];
        }
        switch (icon) {
            case 7: return bmac_private_cursor(NSSelectorFromString(@"_windowResizeNorthWestSouthEastCursor"));
            case 8: return bmac_private_cursor(NSSelectorFromString(@"_windowResizeNorthEastSouthWestCursor"));
            case 9: return NSCursor.resizeUpDownCursor;
            default: return NSCursor.resizeLeftRightCursor;
        }
    }
    return NSCursor.arrowCursor;
}

void bmac_set_cursor(uint32_t icon) {
    if (icon == g_cursor_icon || !g_window) return;
    g_cursor_icon = icon;
    [g_window invalidateCursorRectsForView:g_view];
}

// -- the view ---------------------------------------------------------------------------------

typedef NS_ENUM(int, BmacIme) {
    BmacImeDisabled,
    BmacImeGround,
    BmacImePreedit,
    BmacImeCommitted,
};

@interface BmacView : NSView <NSTextInputClient> {
  @public
    BmacIme imeState;
    BOOL imeAllowed;
    BOOL pendingCommit;
    BOOL interpreting;
    BOOL forwardKey;
    BOOL activationClick;
    NSMutableAttributedString *marked;
    NSString *inputSource;
    NSRect imeRect;
}
@end

@implementation BmacView

- (instancetype)initWithFrame:(NSRect)frame {
    if ((self = [super initWithFrame:frame])) {
        marked = [NSMutableAttributedString new];
        inputSource = @"";
        self.wantsLayer = YES;
        self.layerContentsRedrawPolicy = NSViewLayerContentsRedrawDuringViewResize;
        [self addTrackingArea:[[NSTrackingArea alloc]
                                  initWithRect:NSZeroRect
                                       options:NSTrackingMouseEnteredAndExited |
                                               NSTrackingMouseMoved | NSTrackingActiveAlways |
                                               NSTrackingInVisibleRect
                                         owner:self
                                      userInfo:nil]];
    }
    return self;
}

- (CALayer *)makeBackingLayer {
    return g_layer ?: [super makeBackingLayer];
}

- (BOOL)isFlipped { return YES; }
- (BOOL)acceptsFirstResponder { return YES; }
- (NSTouchBar *)touchBar { return nil; }

- (void)setFrameSize:(NSSize)size {
    BOOL changed = !NSEqualSizes(size, self.frame.size);
    [super setFrameSize:size];
    if (changed && self.window) bmac_resized();
}

- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    if (!self.window || !g_layer) return;
    if (g_layer.contentsScale != self.window.backingScaleFactor) {
        bmac_push_metrics(BMAC_EV_SCALE);
        bmac_resized();
    }
}

- (void)viewDidChangeEffectiveAppearance {
    [super viewDidChangeEffectiveAppearance];
    if (self.window) {
        BmacQueued *q = bmac_push(BMAC_EV_THEME);
        q->ev.flags = bmac_theme();
    }
}

- (void)resetCursorRects {
    [self addCursorRect:self.bounds cursor:bmac_cursor(g_cursor_icon)];
}

- (void)bmacTick:(id)sender {
    (void)sender;
    bmac_tick();
}

// -- text input --

- (NSString *)currentInputSource {
    return self.inputContext.selectedKeyboardInputSource ?: @"";
}

- (BOOL)hasMarkedText { return marked.length > 0; }

- (NSRange)markedRange {
    return marked.length > 0 ? NSMakeRange(0, marked.length) : NSMakeRange(NSNotFound, 0);
}

- (NSRange)selectedRange { return NSMakeRange(NSNotFound, 0); }

- (void)setMarkedText:(id)string
        selectedRange:(NSRange)selected
     replacementRange:(NSRange)replacement {
    (void)replacement;
    BOOL attributed = [string isKindOfClass:NSAttributedString.class];
    marked = attributed ? [[NSMutableAttributedString alloc] initWithAttributedString:string]
                        : [[NSMutableAttributedString alloc] initWithString:string];
    NSString *text = attributed ? [(NSAttributedString *)string string] : [string copy];
    if (imeState == BmacImeDisabled) inputSource = [self currentInputSource];
    imeState = marked.length > 0 ? BmacImePreedit : BmacImeGround;
    pendingCommit = YES;
    BmacQueued *q = bmac_push(BMAC_EV_PREEDIT);
    q->text[0] = bmac_utf8(text);
    if (text.length > 0) {
        NSUInteger lo = MIN(selected.location, text.length);
        NSUInteger hi = lo + MIN(selected.length, text.length - lo);
        q->ev.flags = 1;
        q->ev.cursor_lo = bmac_utf8_offset(text, lo);
        q->ev.cursor_hi = bmac_utf8_offset(text, hi);
    }
}

- (void)unmarkText {
    marked = [NSMutableAttributedString new];
    [self.inputContext discardMarkedText];
    bmac_push_text(BMAC_EV_PREEDIT, @"");
    if (imeState != BmacImeDisabled) imeState = BmacImeGround;
}

- (NSArray<NSAttributedStringKey> *)validAttributesForMarkedText {
    return @[ @"NSUnderlineStyle", @"NSMarkedClauseSegment" ];
}

- (NSAttributedString *)attributedSubstringForProposedRange:(NSRange)range
                                                actualRange:(NSRangePointer)actual {
    (void)range;
    (void)actual;
    return nil;
}

- (NSUInteger)characterIndexForPoint:(NSPoint)point {
    (void)point;
    return 0;
}

- (NSRect)firstRectForCharacterRange:(NSRange)range actualRange:(NSRangePointer)actual {
    (void)range;
    (void)actual;
    if (!self.window) return NSZeroRect;
    return [self.window convertRectToScreen:[self convertRect:imeRect toView:nil]];
}

- (void)insertText:(id)string replacementRange:(NSRange)replacement {
    (void)replacement;
    NSString *text = [string isKindOfClass:NSAttributedString.class]
                         ? [(NSAttributedString *)string string]
                         : (NSString *)string;
    BOOL control = text.length > 0 && [NSCharacterSet.controlCharacterSet
                                          characterIsMember:[text characterAtIndex:0]];
    BOOL enabled = imeState != BmacImeDisabled;
    // Some input methods send plain typing here too. Only the end of a composition is a
    // commit; the rest arrives as key events.
    if (pendingCommit && enabled && !control) {
        pendingCommit = NO;
        bmac_push_text(BMAC_EV_COMMIT, text);
        // Committed by a click and not by a key, there is no key press to swallow.
        if (interpreting) {
            imeState = BmacImeCommitted;
        } else {
            marked = [NSMutableAttributedString new];
            imeState = BmacImeGround;
        }
    } else if (!interpreting && imeAllowed && !control) {
        // The Character Viewer and other text services, with no key event behind them.
        if (!enabled) inputSource = [self currentInputSource];
        bmac_push_text(BMAC_EV_COMMIT, text);
        imeState = BmacImeGround;
    } else if (marked.length > 0) {
        bmac_push_text(BMAC_EV_PREEDIT, @"");
    }
}

- (void)doCommandBySelector:(SEL)selector {
    (void)selector;
    // The key that just committed a composition must not also act as itself.
    if (imeState == BmacImeCommitted) return;
    forwardKey = YES;
    if (marked.length > 0 && imeState == BmacImePreedit) imeState = BmacImeGround;
}

// -- keys --

- (void)updateModifiers:(NSEvent *)e {
    bmac_set_mods(bmac_mods_of(e.modifierFlags));
}

- (void)keyDown:(NSEvent *)e {
    NSString *source = [self currentInputSource];
    if (![source isEqualToString:inputSource] && imeState != BmacImeDisabled) {
        inputSource = source;
        imeState = BmacImeDisabled;
    }

    NSEventModifierFlags chord = NSEventModifierFlagCommand | NSEventModifierFlagControl |
                                 NSEventModifierFlagOption | NSEventModifierFlagShift;
    if (imeAllowed && e.keyCode == kVK_Space &&
        (e.modifierFlags & chord) == (NSEventModifierFlagCommand | NSEventModifierFlagControl)) {
        // With no Edit menu AppKit does not offer the Character Viewer's shortcut itself.
        [NSApp orderFrontCharacterPalette:self];
        return;
    }

    BmacIme before = imeState;
    forwardKey = NO;
    if (imeAllowed) {
        BOOL was = interpreting;
        interpreting = YES;
        [self interpretKeyEvents:@[ e ]];
        interpreting = was;
        if (imeState == BmacImeCommitted) marked = [NSMutableAttributedString new];
    }
    [self updateModifiers:e];

    BOOL consumed;
    switch (imeState) {
        case BmacImeCommitted:
            imeState = BmacImeGround;
            consumed = YES;
            break;
        case BmacImePreedit:
            consumed = YES;
            break;
        default:
            consumed = before != imeState;
            break;
    }
    if (!consumed || forwardKey) bmac_push_key_event(e, YES);
}

- (void)keyUp:(NSEvent *)e {
    [self updateModifiers:e];
    if (imeState == BmacImeGround || imeState == BmacImeDisabled) bmac_push_key_event(e, NO);
}

- (void)flagsChanged:(NSEvent *)e {
    // The device-dependent bits say which of the two keys of a modifier is down.
    static const struct {
        unsigned short key;
        NSUInteger bit;
        NSEventModifierFlags flag;
    } keys[] = {
        {kVK_Shift, 0x2, NSEventModifierFlagShift},
        {kVK_RightShift, 0x4, NSEventModifierFlagShift},
        {kVK_Control, 0x1, NSEventModifierFlagControl},
        {kVK_RightControl, 0x2000, NSEventModifierFlagControl},
        {kVK_Option, 0x20, NSEventModifierFlagOption},
        {kVK_RightOption, 0x40, NSEventModifierFlagOption},
        {kVK_Command, 0x8, NSEventModifierFlagCommand},
        {kVK_RightCommand, 0x10, NSEventModifierFlagCommand},
    };
    for (size_t i = 0; i < sizeof keys / sizeof keys[0]; i++) {
        if (keys[i].key != e.keyCode) continue;
        NSUInteger raw = e.modifierFlags;
        BOOL down = (raw & keys[i].flag) != 0 && ((raw & 0x207f) == 0 || (raw & keys[i].bit) != 0);
        bmac_push_key(e.keyCode, down, NO, @"", @"");
        break;
    }
    [self updateModifiers:e];
}

// Cmd-. reaches the view this way instead of as a key press.
- (void)cancelOperation:(id)sender {
    (void)sender;
    NSEvent *e = NSApp.currentEvent;
    if (e.type != NSEventTypeKeyDown) return;
    [self updateModifiers:e];
    bmac_push_key_event(e, YES);
}

- (BOOL)_wantsKeyDownForEvent:(NSEvent *)e {
    (void)e;
    return YES;
}

// -- pointer --

- (NSPoint)viewPoint:(NSEvent *)e {
    return [self convertPoint:e.locationInWindow fromView:nil];
}

- (void)motion:(NSEvent *)e {
    NSPoint p = [self viewPoint:e];
    NSSize size = self.frame.size;
    BOOL outside = p.x < 0 || p.y < 0 || p.x > size.width || p.y > size.height;
    if (outside && NSEvent.pressedMouseButtons == 0) return;
    [self updateModifiers:e];
    BmacQueued *q = bmac_push(BMAC_EV_POINTER_MOVED);
    q->ev.x = p.x;
    q->ev.y = p.y;
}

- (void)button:(NSEvent *)e number:(NSInteger)button pressed:(BOOL)pressed {
    if ([self.inputContext handleEvent:e]) return;
    [self motion:e];
    [self updateModifiers:e];
    BOOL activation = NO;
    if (button == 0) {
        activation = activationClick;
        if (!pressed) activationClick = NO;
    }
    NSPoint p = [self viewPoint:e];
    BmacQueued *q = bmac_push(BMAC_EV_BUTTON);
    q->ev.code = (uint32_t)button;
    q->ev.flags = (pressed ? BMAC_PRESSED : 0) | (activation ? BMAC_ACTIVATION : 0);
    q->ev.width = (uint32_t)e.clickCount;
    q->ev.x = p.x;
    q->ev.y = p.y;
}

- (void)mouseDown:(NSEvent *)e { [self button:e number:e.buttonNumber pressed:YES]; }
- (void)mouseUp:(NSEvent *)e { [self button:e number:e.buttonNumber pressed:NO]; }
- (void)rightMouseDown:(NSEvent *)e { [self button:e number:MAX(e.buttonNumber, 1) pressed:YES]; }
- (void)rightMouseUp:(NSEvent *)e { [self button:e number:MAX(e.buttonNumber, 1) pressed:NO]; }
- (void)otherMouseDown:(NSEvent *)e { [self button:e number:e.buttonNumber pressed:YES]; }
- (void)otherMouseUp:(NSEvent *)e { [self button:e number:e.buttonNumber pressed:NO]; }

- (void)pointer:(NSEvent *)e {
    if ([self.inputContext handleEvent:e]) return;
    [self motion:e];
}

- (void)mouseMoved:(NSEvent *)e { [self pointer:e]; }
- (void)mouseDragged:(NSEvent *)e { [self pointer:e]; }
- (void)rightMouseDragged:(NSEvent *)e { [self pointer:e]; }
- (void)otherMouseDragged:(NSEvent *)e { [self pointer:e]; }

- (void)crossing:(NSEvent *)e kind:(uint32_t)kind {
    NSPoint p = [self viewPoint:e];
    BmacQueued *q = bmac_push(kind);
    q->ev.x = p.x;
    q->ev.y = p.y;
}

- (void)mouseEntered:(NSEvent *)e { [self crossing:e kind:BMAC_EV_POINTER_ENTERED]; }
- (void)mouseExited:(NSEvent *)e { [self crossing:e kind:BMAC_EV_POINTER_LEFT]; }

- (BOOL)acceptsFirstMouse:(NSEvent *)e {
    if (e) activationClick = YES;
    return YES;
}

- (void)scrollWheel:(NSEvent *)e {
    [self motion:e];
    NSEventPhase momentum = e.momentumPhase;
    NSEventPhase touch = e.phase;
    NSEventPhase started = NSEventPhaseMayBegin | NSEventPhaseBegan;
    NSEventPhase ended = NSEventPhaseEnded | NSEventPhaseCancelled;
    uint32_t phase = BMAC_PHASE_MOVED;
    if (momentum & started) phase = BMAC_PHASE_STARTED;
    else if (momentum & ended) phase = BMAC_PHASE_ENDED;
    else if (touch & started) phase = BMAC_PHASE_STARTED;
    else if (touch & ended) phase = BMAC_PHASE_ENDED;
    [self updateModifiers:e];
    NSPoint p = [self viewPoint:e];
    BmacQueued *q = bmac_push(BMAC_EV_SCROLL);
    q->ev.x = p.x;
    q->ev.y = p.y;
    q->ev.dx = e.scrollingDeltaX;
    q->ev.dy = e.scrollingDeltaY;
    q->ev.flags = e.hasPreciseScrollingDeltas ? BMAC_PRECISE : 0;
    q->ev.code = phase;
    q->ev.width = momentum != NSEventPhaseNone  ? BMAC_SCROLL_MOMENTUM
                  : touch != NSEventPhaseNone ? BMAC_SCROLL_FINGER
                                              : BMAC_SCROLL_WHEEL;
}

- (void)magnifyWithEvent:(NSEvent *)e {
    [self motion:e];
    uint32_t phase;
    switch (e.phase) {
        case NSEventPhaseBegan: phase = BMAC_PHASE_STARTED; break;
        case NSEventPhaseChanged: phase = BMAC_PHASE_MOVED; break;
        case NSEventPhaseCancelled: phase = BMAC_PHASE_CANCELLED; break;
        case NSEventPhaseEnded: phase = BMAC_PHASE_ENDED; break;
        default: return;
    }
    NSPoint p = [self viewPoint:e];
    BmacQueued *q = bmac_push(BMAC_EV_PINCH);
    q->ev.x = p.x;
    q->ev.y = p.y;
    q->ev.dx = e.magnification;
    q->ev.code = phase;
}

@end

// -- delegates --------------------------------------------------------------------------------

@interface BmacWindowDelegate : NSObject <NSWindowDelegate>
@end

@implementation BmacWindowDelegate
- (BOOL)windowShouldClose:(NSWindow *)sender {
    (void)sender;
    bmac_push(BMAC_EV_CLOSE);
    return NO;
}
- (void)windowDidBecomeKey:(NSNotification *)n {
    (void)n;
    bmac_push(BMAC_EV_FOCUSED)->ev.flags = 1;
}
- (void)windowDidResignKey:(NSNotification *)n {
    (void)n;
    // Releases made while another app is in front are never delivered.
    bmac_set_mods(0);
    bmac_push(BMAC_EV_FOCUSED)->ev.flags = 0;
}
- (void)windowDidChangeOcclusionState:(NSNotification *)n {
    (void)n;
    BOOL visible = (g_window.occlusionState & NSWindowOcclusionStateVisible) != 0;
    bmac_push(BMAC_EV_OCCLUDED)->ev.flags = visible ? 0 : 1;
    if (visible) bmac_request_redraw();
}
- (void)windowDidChangeScreen:(NSNotification *)n {
    (void)n;
    if (g_link_running) {
        bmac_link_run(NO);
        bmac_link_run(YES);
    }
}
@end

@interface BmacAppDelegate : NSObject <NSApplicationDelegate>
@end

// Once, however often it is asked for: the app finishes its last save and then leaves on its own.
static void bmac_push_quit(void) {
    for (BmacQueued *q in g_queue) {
        if (q->ev.kind == BMAC_EV_QUIT) return;
    }
    bmac_push(BMAC_EV_QUIT);
}

@implementation BmacAppDelegate
- (NSApplicationTerminateReply)applicationShouldTerminate:(NSApplication *)sender {
    (void)sender;
    if (!g_window) return NSTerminateNow;
    // NSTerminateLater would hold the run loop inside this call until answered.
    bmac_push_quit();
    return NSTerminateCancel;
}
// Logging out and Quit in the Dock ask with this event. AppKit's own handler would answer that the
// person cancelled, which stops the logout.
- (void)quitAsked:(NSAppleEventDescriptor *)event reply:(NSAppleEventDescriptor *)reply {
    (void)event;
    (void)reply;
    if (g_window) {
        bmac_push_quit();
    } else {
        [NSApp terminate:nil];
    }
}
- (void)application:(NSApplication *)app openURLs:(NSArray<NSURL *> *)urls {
    (void)app;
    NSMutableData *paths = [NSMutableData new];
    for (NSURL *url in urls) {
        if (!url.isFileURL || !url.path) continue;
        [paths appendData:bmac_utf8(url.path)];
        [paths appendBytes:"" length:1];
    }
    if (paths.length == 0) return;
    bmac_push(BMAC_EV_OPEN_FILES)->text[0] = paths;
}
- (BOOL)applicationShouldHandleReopen:(NSApplication *)sender hasVisibleWindows:(BOOL)visible {
    (void)sender;
    bmac_push(BMAC_EV_REOPEN)->ev.flags = visible ? 1 : 0;
    return YES;
}
- (BOOL)applicationSupportsSecureRestorableState:(NSApplication *)app {
    (void)app;
    return YES;
}
@end

// -- application and window -------------------------------------------------------------------

static void bmac_menu(NSString *name) {
    NSMenu *bar = [NSMenu new];
    NSMenuItem *appItem = [NSMenuItem new];
    [bar addItem:appItem];
    // Only the application menu: an Edit or Window menu would take Cmd shortcuts the app
    // handles itself.
    NSMenu *menu = [NSMenu new];
    [menu addItemWithTitle:[@"About " stringByAppendingString:name]
                    action:@selector(orderFrontStandardAboutPanel:)
             keyEquivalent:@""];
    [menu addItem:[NSMenuItem separatorItem]];
    NSMenu *services = [NSMenu new];
    NSMenuItem *servicesItem = [menu addItemWithTitle:@"Services" action:nil keyEquivalent:@""];
    servicesItem.submenu = services;
    [menu addItemWithTitle:[@"Hide " stringByAppendingString:name]
                    action:@selector(hide:)
             keyEquivalent:@"h"];
    NSMenuItem *others = [menu addItemWithTitle:@"Hide Others"
                                         action:@selector(hideOtherApplications:)
                                  keyEquivalent:@"h"];
    others.keyEquivalentModifierMask = NSEventModifierFlagOption | NSEventModifierFlagCommand;
    [menu addItemWithTitle:@"Show All" action:@selector(unhideAllApplications:) keyEquivalent:@""];
    [menu addItem:[NSMenuItem separatorItem]];
    [menu addItemWithTitle:[@"Quit " stringByAppendingString:name]
                    action:@selector(terminate:)
             keyEquivalent:@"q"];
    appItem.submenu = menu;
    NSApp.servicesMenu = services;
    NSApp.mainMenu = bar;
}

static void bmac_start_app(NSString *name, uint32_t flags) {
    static BOOL started;
    [NSApplication sharedApplication];
    [NSApp setActivationPolicy:(flags & BMAC_OPEN_ACCESSORY)
                                   ? NSApplicationActivationPolicyAccessory
                                   : NSApplicationActivationPolicyRegular];
    if (started) return;
    started = YES;
    g_app_delegate = [BmacAppDelegate new];
    NSApp.delegate = g_app_delegate;
    NSString *bundled = [NSBundle.mainBundle objectForInfoDictionaryKey:@"CFBundleName"];
    bmac_menu(bundled.length > 0 ? bundled : name);
    g_main_loop = CFRunLoopGetMain();
    CFRunLoopSourceContext context = {.perform = bmac_wake_perform};
    g_wake_source = CFRunLoopSourceCreate(NULL, 0, &context);
    CFRunLoopAddSource(g_main_loop, g_wake_source, kCFRunLoopCommonModes);
    // Agents work through the server in this process while the window is behind others. Without this,
    // App Nap gives a process nobody sees almost no time on a busy Mac. The Mac may still go to sleep.
    static id<NSObject> awake;
    awake = [NSProcessInfo.processInfo beginActivityWithOptions:NSActivityUserInitiatedAllowingIdleSystemSleep
                                                         reason:@"Serving the board to agents"];
    [NSApp finishLaunching];
    [NSAppleEventManager.sharedAppleEventManager setEventHandler:g_app_delegate
                                                     andSelector:@selector(quitAsked:reply:)
                                                   forEventClass:kCoreEventClass
                                                      andEventID:kAEQuitApplication];
}

static const int bmac_ends[] = {SIGTERM, SIGINT, SIGHUP};
static dispatch_source_t g_end_sources[3];

static void bmac_no_op(int sig) { (void)sig; }

// Asked to end by a signal, the app quits as it does for Cmd+Q. A second signal ends it at once.
static void bmac_watch_ends(void) {
    for (int i = 0; i < 3; i++) {
        int sig = bmac_ends[i];
        struct sigaction was;
        // Started with `nohup`, say.
        if (sigaction(sig, NULL, &was) != 0 || was.sa_handler == SIG_IGN) continue;
        // Not ignored: a program started from here would go on ignoring it.
        signal(sig, bmac_no_op);
        dispatch_source_t source =
            dispatch_source_create(DISPATCH_SOURCE_TYPE_SIGNAL, (uintptr_t)sig, 0, dispatch_get_main_queue());
        dispatch_source_set_event_handler(source, ^{
            signal(sig, SIG_DFL);
            bmac_push_quit();
        });
        dispatch_resume(source);
        g_end_sources[i] = source;
    }
}

static void bmac_unwatch_ends(void) {
    for (int i = 0; i < 3; i++) {
        if (!g_end_sources[i]) continue;
        dispatch_source_cancel(g_end_sources[i]);
        g_end_sources[i] = nil;
        signal(bmac_ends[i], SIG_DFL);
    }
}

uint32_t bmac_open(const uint8_t *app, size_t app_len, const uint8_t *title, size_t title_len,
                   double width, double height, double min_width, double min_height, double x,
                   double y, uint32_t flags) {
    if (![NSThread isMainThread]) return BMAC_ERR_NOT_MAIN_THREAD;
    if (g_window) return BMAC_ERR_ALREADY_OPEN;
    @autoreleasepool {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (!device) return BMAC_ERR_NO_METAL;
        id<MTLCommandQueue> commands = [device newCommandQueue];
        if (!commands) return BMAC_ERR_NO_METAL;
        g_device = device;
        g_commands = commands;

        bmac_start_app(bmac_string(app, app_len), flags);

        NSWindowStyleMask style = NSWindowStyleMaskTitled | NSWindowStyleMaskClosable |
                                  NSWindowStyleMaskMiniaturizable;
        if (flags & BMAC_OPEN_RESIZABLE) style |= NSWindowStyleMaskResizable;
        NSRect content = NSMakeRect(0, 0, width, height);
        NSWindow *window = [[NSWindow alloc] initWithContentRect:content
                                                       styleMask:style
                                                         backing:NSBackingStoreBuffered
                                                           defer:NO];
        window.releasedWhenClosed = NO;
        window.restorable = NO;
        window.title = bmac_string(title, title_len);
        window.acceptsMouseMovedEvents = YES;
        if (min_width > 0 && min_height > 0) window.contentMinSize = NSMakeSize(min_width, min_height);
        if (flags & BMAC_OPEN_AT) {
            CGFloat top = NSMaxY(NSScreen.screens.firstObject.frame);
            [window setFrameTopLeftPoint:NSMakePoint(x, top - y)];
        } else {
            [window center];
        }

        CAMetalLayer *layer = [CAMetalLayer layer];
        layer.device = device;
        layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
        layer.opaque = YES;
        layer.presentsWithTransaction = NO;
        // Skia samples the target for blend modes.
        layer.framebufferOnly = NO;
        // Untagged, sRGB values would be shown in the display's own space, oversaturated.
        CGColorSpaceRef srgb = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        layer.colorspace = srgb;
        CGColorSpaceRelease(srgb);
        layer.contentsScale = window.backingScaleFactor;
        g_layer = layer;

        BmacView *view = [[BmacView alloc] initWithFrame:content];
        view.autoresizingMask = NSViewWidthSizable | NSViewHeightSizable;
        NSSize px = [window convertRectToBacking:content].size;
        layer.drawableSize = CGSizeMake(MAX(1.0, px.width), MAX(1.0, px.height));
        window.contentView = view;
        window.initialFirstResponder = view;
        [window makeFirstResponder:view];
        view->inputSource = [view currentInputSource];

        g_window_delegate = [BmacWindowDelegate new];
        window.delegate = g_window_delegate;
        g_view = view;
        g_window = window;

        if (@available(macOS 14.0, *)) {
            g_link = [view displayLinkWithTarget:view selector:@selector(bmacTick:)];
            float fps = (float)bmac_refresh_rate();
            g_link.preferredFrameRateRange = CAFrameRateRangeMake(MIN(60.0f, fps), fps, fps);
            g_link.paused = YES;
            [g_link addToRunLoop:[NSRunLoop mainRunLoop] forMode:NSRunLoopCommonModes];
        }

        if (flags & BMAC_OPEN_ACTIVATE) {
            bmac_focus();
        } else {
            [window orderFrontRegardless];
        }
        bmac_request_redraw();
        bmac_watch_ends();
    }
    return BMAC_OK;
}

static void bmac_pump_pending(void);

void bmac_close(void) {
    if (!g_window || ![NSThread isMainThread]) return;
    bmac_unwatch_ends();
    @autoreleasepool {
        bmac_link_run(NO);
        if (@available(macOS 14.0, *)) {
            [g_link invalidate];
            g_link = nil;
        }
        g_drawable = nil;
        g_window.delegate = nil;
        [g_window close];
        g_window = nil;
        g_view = nil;
        g_layer = nil;
        g_live_fn = NULL;
        g_redraw_pending = NO;
        g_redraw_due = NO;
        g_cursor_icon = 0;
        g_mods = 0;
        [g_queue removeAllObjects];
        // The window leaves the screen only once the run loop has seen it close.
        bmac_pump_pending();
        [g_queue removeAllObjects];
    }
}

void bmac_focus(void) {
    if (!g_window) return;
    if (@available(macOS 14.0, *)) {
        [NSApp activate];
    }
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
    [NSApp activateIgnoringOtherApps:YES];
#pragma clang diagnostic pop
    [g_window orderFrontRegardless];
    [g_window makeKeyAndOrderFront:nil];
}

// -- polling ----------------------------------------------------------------------------------

static void bmac_dispatch(NSEvent *e) {
    if (e.type == NSEventTypeApplicationDefined && e.windowNumber == 0 && e.subtype == 0) {
        g_poke_posted = NO;
        return;
    }
    // AppKit drops the release of a key while Command is held.
    if (e.type == NSEventTypeKeyUp && (e.modifierFlags & NSEventModifierFlagCommand) &&
        NSApp.keyWindow) {
        [NSApp.keyWindow sendEvent:e];
        return;
    }
    // An app that is not active has no key window for NSApp to hand keys to.
    if ((e.type == NSEventTypeKeyDown || e.type == NSEventTypeKeyUp ||
         e.type == NSEventTypeFlagsChanged) &&
        !NSApp.keyWindow && e.window == g_window) {
        if (e.type == NSEventTypeKeyDown && [NSApp.mainMenu performKeyEquivalent:e]) return;
        [g_window sendEvent:e];
        return;
    }
    [NSApp sendEvent:e];
}

static NSEvent *bmac_next_event(NSDate *until) {
    return [NSApp nextEventMatchingMask:NSEventMaskAny
                              untilDate:until
                                 inMode:NSDefaultRunLoopMode
                                dequeue:YES];
}

static void bmac_pump_pending(void) {
    for (int i = 0; i < 256; i++) {
        NSEvent *e = bmac_next_event(NSDate.distantPast);
        if (!e) break;
        bmac_dispatch(e);
    }
}

static uint32_t bmac_deliver(BmacQueued *q, BmacEvent *out) {
    g_current = q;
    *out = q->ev;
    out->token = q->ev.kind == BMAC_EV_DIALOG ? q->ev.token : 0;
    return q->ev.kind;
}

static uint32_t bmac_deliver_redraw(BmacEvent *out) {
    g_redraw_pending = NO;
    g_redraw_due = NO;
    g_delivered_ahead = 0;
    g_last_frame_ns = bmac_now_ns();
    memset(out, 0, sizeof *out);
    out->kind = BMAC_EV_REDRAW;
    out->mods = g_mods;
    g_current = nil;
    return BMAC_EV_REDRAW;
}

static void bmac_check_redraw_fallback(void) {
    if (g_redraw_pending && !g_redraw_due &&
        bmac_now_ns() - g_redraw_requested_ns >= BMAC_REDRAW_FALLBACK_NS) {
        g_redraw_due = YES;
    }
}

// Inside the live handler only what drawing needs is handed out. Everything else waits for the
// app's own loop, and a wake-up is seen by both.
static uint32_t bmac_poll_live(BmacEvent *out) {
    bmac_take_wake();
    for (NSUInteger i = 0; i < g_queue.count; i++) {
        BmacQueued *q = g_queue[i];
        if (!bmac_live_kind(q->ev.kind) || q->ev.token != 0) continue;
        if (q->ev.kind == BMAC_EV_WAKE) {
            // Marked so the handler does not get it twice.
            q->ev.token = 1;
        } else {
            [g_queue removeObjectAtIndex:i];
        }
        return bmac_deliver(q, out);
    }
    if (g_redraw_due) return bmac_deliver_redraw(out);
    memset(out, 0, sizeof *out);
    g_current = nil;
    return BMAC_EV_NONE;
}

uint32_t bmac_poll(uint64_t wait_ns, BmacEvent *out) {
    memset(out, 0, sizeof *out);
    if (![NSThread isMainThread] || !g_window) return BMAC_EV_NONE;
    if (g_in_live) return bmac_poll_live(out);

    // One pool per turn of the app's loop, so that what Metal and Skia autorelease between
    // calls is freed.
    g_current = nil;
    if (g_frame_pool) objc_autoreleasePoolPop(g_frame_pool);
    g_frame_pool = NULL;

    uint32_t kind = BMAC_EV_NONE;
    g_in_poll += 1;
    @autoreleasepool {
        uint64_t start = bmac_now_ns();
        uint64_t deadline = wait_ns > UINT64_MAX - start ? UINT64_MAX : start + wait_ns;
        if (g_queue.count == 0) bmac_pump_pending();
        for (;;) {
            bmac_take_wake();
            bmac_check_redraw_fallback();
            if (g_queue.count > 0 && !(g_redraw_due && g_delivered_ahead >= BMAC_MAX_AHEAD)) {
                BmacQueued *q = g_queue[0];
                [g_queue removeObjectAtIndex:0];
                if (g_redraw_due) g_delivered_ahead += 1;
                kind = bmac_deliver(q, out);
                break;
            }
            if (g_redraw_due) {
                kind = bmac_deliver_redraw(out);
                break;
            }
            uint64_t now = bmac_now_ns();
            if (now >= deadline) break;
            uint64_t until = deadline;
            if (g_redraw_pending) {
                uint64_t fallback = g_redraw_requested_ns + BMAC_REDRAW_FALLBACK_NS;
                if (fallback < until) until = MAX(fallback, now);
            }
            NSDate *date = until == UINT64_MAX
                               ? NSDate.distantFuture
                               : [NSDate dateWithTimeIntervalSinceNow:(double)(until - now) / 1e9];
            // Whatever is queued from here on has to end the wait, even if an earlier poke was
            // swallowed by one of AppKit's own loops.
            g_poke_posted = NO;
            NSEvent *e = bmac_next_event(date);
            if (e) {
                bmac_dispatch(e);
                bmac_pump_pending();
            }
        }
    }
    g_in_poll -= 1;
    g_frame_pool = objc_autoreleasePoolPush();
    return kind;
}

size_t bmac_event_text(uint32_t slot, uint8_t *out, size_t cap) {
    if (slot > 2 || !g_current) return 0;
    NSData *d = g_current->text[slot];
    size_t len = d.length;
    if (len > 0 && cap > 0) memcpy(out, d.bytes, MIN(len, cap));
    return len;
}

// -- window requests --------------------------------------------------------------------------

uint64_t bmac_window_id(void) {
    return g_window ? (uint64_t)g_window.windowNumber : 0;
}

void bmac_set_title(const uint8_t *s, size_t len) {
    @autoreleasepool {
        g_window.title = bmac_string(s, len);
    }
}

void bmac_set_fullscreen(uint32_t on) {
    if (g_window && (on != 0) != (bmac_is_fullscreen() != 0)) [g_window toggleFullScreen:nil];
}

uint32_t bmac_is_fullscreen(void) {
    return (g_window.styleMask & NSWindowStyleMaskFullScreen) != 0;
}

uint32_t bmac_theme(void) {
    NSAppearance *appearance = g_window ? g_window.effectiveAppearance : NSApp.effectiveAppearance;
    NSAppearanceName name = [appearance
        bestMatchFromAppearancesWithNames:@[ NSAppearanceNameAqua, NSAppearanceNameDarkAqua ]];
    return [name isEqualToString:NSAppearanceNameDarkAqua] ? BMAC_THEME_DARK : BMAC_THEME_LIGHT;
}

double bmac_refresh_rate(void) {
    NSScreen *screen = g_window.screen ?: NSScreen.mainScreen;
    NSInteger fps = screen.maximumFramesPerSecond;
    return fps > 0 ? (double)fps : 60.0;
}

void bmac_set_ime_allowed(uint32_t on) {
    BmacView *view = (BmacView *)g_view;
    if (!view || (on != 0) == view->imeAllowed) return;
    @autoreleasepool {
        if (!on && view->marked.length > 0) [view.inputContext discardMarkedText];
        view->imeAllowed = on != 0;
        view->imeState = BmacImeDisabled;
        view->marked = [NSMutableAttributedString new];
        view->pendingCommit = NO;
    }
}

void bmac_set_ime_cursor_area(double x, double y, double width, double height) {
    BmacView *view = (BmacView *)g_view;
    if (!view) return;
    view->imeRect = NSMakeRect(x, y, width, height);
    @autoreleasepool {
        [view.inputContext invalidateCharacterCoordinates];
    }
}

// -- Metal ------------------------------------------------------------------------------------

uint64_t bmac_device(void) { return (uint64_t)(uintptr_t)(__bridge void *)g_device; }
uint64_t bmac_queue(void) { return (uint64_t)(uintptr_t)(__bridge void *)g_commands; }
uint64_t bmac_layer(void) { return (uint64_t)(uintptr_t)(__bridge void *)g_layer; }

uint64_t bmac_next_drawable(uint32_t *width, uint32_t *height) {
    *width = 0;
    *height = 0;
    if (!g_layer || ![NSThread isMainThread]) return 0;
    @autoreleasepool {
        g_drawable = [g_layer nextDrawable];
        if (!g_drawable) return 0;
        id<MTLTexture> texture = g_drawable.texture;
        *width = (uint32_t)texture.width;
        *height = (uint32_t)texture.height;
        return (uint64_t)(uintptr_t)(__bridge void *)texture;
    }
}

void bmac_present(void) {
    if (!g_drawable) return;
    @autoreleasepool {
        id<MTLCommandBuffer> buffer = [g_commands commandBuffer];
        [buffer presentDrawable:g_drawable];
        [buffer commit];
        g_drawable = nil;
    }
}

void bmac_discard_drawable(void) {
    g_drawable = nil;
}

uint32_t bmac_clear_drawable(double r, double g, double b) {
    if (!g_drawable) return 0;
    @autoreleasepool {
        MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
        pass.colorAttachments[0].texture = g_drawable.texture;
        pass.colorAttachments[0].loadAction = MTLLoadActionClear;
        pass.colorAttachments[0].storeAction = MTLStoreActionStore;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(r, g, b, 1.0);
        id<MTLCommandBuffer> buffer = [g_commands commandBuffer];
        id<MTLRenderCommandEncoder> encoder = [buffer renderCommandEncoderWithDescriptor:pass];
        [encoder endEncoding];
        [buffer commit];
    }
    return 1;
}

// -- clipboard --------------------------------------------------------------------------------

static NSPasteboard *bmac_pasteboard(void) {
    return g_pasteboard_name ? [NSPasteboard pasteboardWithName:g_pasteboard_name]
                             : NSPasteboard.generalPasteboard;
}

uint32_t bmac_clipboard_set(const uint8_t *s, size_t len) {
    @autoreleasepool {
        NSPasteboard *board = bmac_pasteboard();
        [board clearContents];
        return [board writeObjects:@[ bmac_string(s, len) ]] ? 1 : 0;
    }
}

int64_t bmac_clipboard_get(uint8_t *out, size_t cap) {
    @autoreleasepool {
        NSData *d = bmac_utf8([bmac_pasteboard() stringForType:NSPasteboardTypeString]);
        if (!d) return -1;
        if (d.length > 0 && cap > 0) memcpy(out, d.bytes, MIN(d.length, cap));
        return (int64_t)d.length;
    }
}

// -- panels -----------------------------------------------------------------------------------

static uint64_t bmac_run_panel(NSSavePanel *panel, NSString *title, NSString *dir) {
    if (title.length > 0) panel.message = title;
    if (dir.length > 0) panel.directoryURL = [NSURL fileURLWithPath:dir isDirectory:YES];
    panel.canCreateDirectories = YES;
    uint64_t token = g_next_token++;
    g_panel = panel;
    [panel beginSheetModalForWindow:g_window
                  completionHandler:^(NSModalResponse response) {
                    BmacQueued *q = bmac_push(BMAC_EV_DIALOG);
                    q->ev.token = token;
                    if (response == NSModalResponseOK && panel.URL.path) {
                        q->ev.flags = 1;
                        q->text[0] = bmac_utf8(panel.URL.path);
                    }
                    g_panel = nil;
                  }];
    return token;
}

// A second panel while one is up would queue behind it; the request is refused instead.
uint64_t bmac_pick_folder(const uint8_t *title, size_t title_len, const uint8_t *dir,
                          size_t dir_len) {
    if (!g_window || g_panel || ![NSThread isMainThread]) return 0;
    @autoreleasepool {
        NSOpenPanel *panel = [NSOpenPanel openPanel];
        panel.canChooseDirectories = YES;
        panel.canChooseFiles = NO;
        panel.allowsMultipleSelection = NO;
        return bmac_run_panel(panel, bmac_string(title, title_len), bmac_string(dir, dir_len));
    }
}

uint64_t bmac_save_file(const uint8_t *title, size_t title_len, const uint8_t *dir, size_t dir_len,
                        const uint8_t *name, size_t name_len) {
    if (!g_window || g_panel || ![NSThread isMainThread]) return 0;
    @autoreleasepool {
        NSSavePanel *panel = [NSSavePanel savePanel];
        if (name_len > 0) panel.nameFieldStringValue = bmac_string(name, name_len);
        return bmac_run_panel(panel, bmac_string(title, title_len), bmac_string(dir, dir_len));
    }
}

// -- for the self-test ------------------------------------------------------------------------

NSWindow *bmac_internal_window(void) { return g_window; }
NSView<NSTextInputClient> *bmac_internal_view(void) { return g_view; }
NSSavePanel *bmac_internal_panel(void) { return g_panel; }
void bmac_internal_set_pasteboard(NSString *name) { g_pasteboard_name = name; }
BOOL bmac_internal_link_running(void) { return g_link_running; }
NSCursor *bmac_internal_cursor(uint32_t icon) { return bmac_cursor(icon); }
