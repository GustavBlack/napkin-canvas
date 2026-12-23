// What the self-test reaches into. Not part of the API.
#import <AppKit/AppKit.h>

NSWindow *bmac_internal_window(void);
NSView<NSTextInputClient> *bmac_internal_view(void);
NSSavePanel *bmac_internal_panel(void);
void bmac_internal_set_pasteboard(NSString *name);
BOOL bmac_internal_link_running(void);
NSCursor *bmac_internal_cursor(uint32_t icon);
