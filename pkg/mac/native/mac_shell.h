// The flat C API behind the Blood `mac` package. Every function except `bmac_wake` and
// `bmac_now_ns` must be called on the main thread.
#ifndef BMAC_SHELL_H
#define BMAC_SHELL_H

#include <stddef.h>
#include <stdint.h>

enum {
    BMAC_EV_NONE = 0,
    BMAC_EV_WAKE = 1,
    BMAC_EV_REDRAW = 2,
    BMAC_EV_CLOSE = 3,
    BMAC_EV_QUIT = 4,
    BMAC_EV_RESIZED = 5,       // width, height (pixels), scale
    BMAC_EV_SCALE = 6,         // width, height (pixels), scale
    BMAC_EV_FOCUSED = 7,       // flags: 1 gained
    BMAC_EV_OCCLUDED = 8,      // flags: 1 hidden
    BMAC_EV_THEME = 9,         // flags: BMAC_THEME_*
    BMAC_EV_POINTER_MOVED = 10, // x, y
    BMAC_EV_POINTER_ENTERED = 11,
    BMAC_EV_POINTER_LEFT = 12,
    BMAC_EV_BUTTON = 13,       // code: button, flags: PRESSED|ACTIVATION, width: clicks, x, y
    BMAC_EV_SCROLL = 14,       // dx, dy, x, y, flags: PRECISE, code: phase, width: source
    BMAC_EV_PINCH = 15,        // dx: magnification, x, y, code: phase
    BMAC_EV_KEY = 16,          // code: virtual key, flags: PRESSED|REPEAT; texts 0..2
    BMAC_EV_MODIFIERS = 17,
    BMAC_EV_PREEDIT = 18,      // text 0; flags: 1 has a cursor, cursor_lo/hi in UTF-8 bytes
    BMAC_EV_COMMIT = 19,       // text 0
    BMAC_EV_OPEN_FILES = 20,   // text 0: paths, each ending in NUL
    BMAC_EV_REOPEN = 21,       // flags: 1 had visible windows
    BMAC_EV_DIALOG = 22,       // token, flags: 1 picked, text 0: path
};

enum { BMAC_MOD_SHIFT = 1, BMAC_MOD_CONTROL = 2, BMAC_MOD_ALT = 4, BMAC_MOD_META = 8 };
enum { BMAC_PRESSED = 1, BMAC_REPEAT = 2, BMAC_ACTIVATION = 2, BMAC_PRECISE = 1 };
enum { BMAC_PHASE_STARTED = 0, BMAC_PHASE_MOVED = 1, BMAC_PHASE_ENDED = 2, BMAC_PHASE_CANCELLED = 3 };
enum { BMAC_SCROLL_WHEEL = 0, BMAC_SCROLL_FINGER = 1, BMAC_SCROLL_MOMENTUM = 2 };
enum { BMAC_THEME_LIGHT = 0, BMAC_THEME_DARK = 1 };

// bmac_open flags
enum {
    BMAC_OPEN_ACTIVATE = 1,  // bring the app to the front
    BMAC_OPEN_ACCESSORY = 2, // no Dock icon
    BMAC_OPEN_AT = 4,        // place the window at (x, y) instead of centring it
    BMAC_OPEN_RESIZABLE = 8,
};

// bmac_open results
enum {
    BMAC_OK = 0,
    BMAC_ERR_UNSUPPORTED = 1,
    BMAC_ERR_NOT_MAIN_THREAD = 2,
    BMAC_ERR_NO_METAL = 3,
    BMAC_ERR_ALREADY_OPEN = 4,
};

typedef struct BmacEvent {
    uint32_t kind;
    uint32_t mods;
    uint32_t code;
    uint32_t flags;
    uint32_t width;
    uint32_t height;
    double x;
    double y;
    double dx;
    double dy;
    double scale;
    uint64_t cursor_lo;
    uint64_t cursor_hi;
    uint64_t token;
} BmacEvent;

typedef struct BmacMetrics {
    uint32_t width;  // pixels
    uint32_t height; // pixels
    double scale;
} BmacMetrics;

typedef void (*BmacLiveFn)(uint64_t ctx);

uint32_t bmac_open(const uint8_t *app, size_t app_len, const uint8_t *title, size_t title_len,
                   double width, double height, double min_width, double min_height,
                   double x, double y, uint32_t flags);
void bmac_close(void);

uint32_t bmac_poll(uint64_t wait_ns, BmacEvent *ev);
size_t bmac_event_text(uint32_t slot, uint8_t *out, size_t cap);
void bmac_wake(void);
void bmac_request_redraw(void);
void bmac_set_live_handler(BmacLiveFn fn, uint64_t ctx);

void bmac_metrics(BmacMetrics *out);
uint64_t bmac_window_id(void);
void bmac_set_title(const uint8_t *s, size_t len);
void bmac_focus(void);
void bmac_set_fullscreen(uint32_t on);
uint32_t bmac_is_fullscreen(void);
uint32_t bmac_theme(void);
double bmac_refresh_rate(void);
void bmac_set_cursor(uint32_t icon);
void bmac_set_ime_allowed(uint32_t on);
void bmac_set_ime_cursor_area(double x, double y, double width, double height);

uint64_t bmac_device(void);
uint64_t bmac_queue(void);
uint64_t bmac_layer(void);
uint64_t bmac_next_drawable(uint32_t *width, uint32_t *height);
void bmac_present(void);
void bmac_discard_drawable(void);
uint32_t bmac_clear_drawable(double r, double g, double b);

uint32_t bmac_clipboard_set(const uint8_t *s, size_t len);
int64_t bmac_clipboard_get(uint8_t *out, size_t cap);

uint64_t bmac_pick_folder(const uint8_t *title, size_t title_len, const uint8_t *dir, size_t dir_len);
uint64_t bmac_save_file(const uint8_t *title, size_t title_len, const uint8_t *dir, size_t dir_len,
                        const uint8_t *name, size_t name_len);

uint64_t bmac_now_ns(void);

#endif
