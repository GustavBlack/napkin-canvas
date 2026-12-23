// The same symbols where there is no AppKit: opening reports that there is no window system,
// and everything else does nothing.
#ifndef __APPLE__
#include "mac_gpu.h"
#include "mac_shell.h"

#include <string.h>
#include <time.h>

uint32_t bmac_open(const uint8_t *app, size_t app_len, const uint8_t *title, size_t title_len,
                   double width, double height, double min_width, double min_height, double x,
                   double y, uint32_t flags) {
    (void)app, (void)app_len, (void)title, (void)title_len, (void)width, (void)height;
    (void)min_width, (void)min_height, (void)x, (void)y, (void)flags;
    return BMAC_ERR_UNSUPPORTED;
}
void bmac_close(void) {}
uint32_t bmac_poll(uint64_t wait_ns, BmacEvent *ev) {
    (void)wait_ns;
    memset(ev, 0, sizeof *ev);
    return BMAC_EV_NONE;
}
size_t bmac_event_text(uint32_t slot, uint8_t *out, size_t cap) {
    (void)slot, (void)out, (void)cap;
    return 0;
}
void bmac_wake(void) {}
void bmac_request_redraw(void) {}
void bmac_set_live_handler(BmacLiveFn fn, uint64_t ctx) { (void)fn, (void)ctx; }
void bmac_metrics(BmacMetrics *out) {
    out->width = 0;
    out->height = 0;
    out->scale = 1.0;
}
uint64_t bmac_window_id(void) { return 0; }
void bmac_set_title(const uint8_t *s, size_t len) { (void)s, (void)len; }
void bmac_focus(void) {}
void bmac_set_fullscreen(uint32_t on) { (void)on; }
uint32_t bmac_is_fullscreen(void) { return 0; }
uint32_t bmac_theme(void) { return BMAC_THEME_LIGHT; }
double bmac_refresh_rate(void) { return 60.0; }
void bmac_set_cursor(uint32_t icon) { (void)icon; }
void bmac_set_ime_allowed(uint32_t on) { (void)on; }
void bmac_set_ime_cursor_area(double x, double y, double width, double height) {
    (void)x, (void)y, (void)width, (void)height;
}
uint64_t bmac_device(void) { return 0; }
uint64_t bmac_queue(void) { return 0; }
uint64_t bmac_layer(void) { return 0; }
uint64_t bmac_next_drawable(uint32_t *width, uint32_t *height) {
    *width = 0;
    *height = 0;
    return 0;
}
void bmac_present(void) {}
void bmac_discard_drawable(void) {}
uint32_t bmac_clear_drawable(double r, double g, double b) {
    (void)r, (void)g, (void)b;
    return 0;
}
uint32_t bmac_clipboard_set(const uint8_t *s, size_t len) {
    (void)s, (void)len;
    return 0;
}
int64_t bmac_clipboard_get(uint8_t *out, size_t cap) {
    (void)out, (void)cap;
    return -1;
}
uint64_t bmac_pick_folder(const uint8_t *title, size_t title_len, const uint8_t *dir,
                          size_t dir_len) {
    (void)title, (void)title_len, (void)dir, (void)dir_len;
    return 0;
}
uint64_t bmac_save_file(const uint8_t *title, size_t title_len, const uint8_t *dir, size_t dir_len,
                        const uint8_t *name, size_t name_len) {
    (void)title, (void)title_len, (void)dir, (void)dir_len, (void)name, (void)name_len;
    return 0;
}
uint64_t bmac_now_ns(void) {
    struct timespec t;
    clock_gettime(CLOCK_MONOTONIC, &t);
    return (uint64_t)t.tv_sec * 1000000000ull + (uint64_t)t.tv_nsec;
}
void bmac_test_key(uint32_t keycode, uint32_t mods, uint32_t pressed, const uint8_t *chars,
                   size_t chars_len, const uint8_t *ignoring, size_t ignoring_len) {
    (void)keycode, (void)mods, (void)pressed, (void)chars, (void)chars_len, (void)ignoring;
    (void)ignoring_len;
}
void bmac_test_flags_changed(uint32_t keycode, uint64_t raw) { (void)keycode, (void)raw; }
void bmac_test_mouse(uint32_t kind, uint32_t button, double x, double y, uint32_t clicks) {
    (void)kind, (void)button, (void)x, (void)y, (void)clicks;
}
void bmac_test_scroll(double x, double y, double dx, double dy, uint32_t precise, uint32_t touch,
                      uint32_t momentum) {
    (void)x, (void)y, (void)dx, (void)dy, (void)precise, (void)touch, (void)momentum;
}
void bmac_test_system_scroll(int32_t dy, uint32_t pixels) { (void)dy, (void)pixels; }
void bmac_test_magnify(double x, double y, double amount, uint32_t touch) {
    (void)x, (void)y, (void)amount, (void)touch;
}
void bmac_test_crossing(uint32_t entered, double x, double y) { (void)entered, (void)x, (void)y; }
void bmac_test_insert_text(const uint8_t *s, size_t len) { (void)s, (void)len; }
void bmac_test_marked_text(const uint8_t *s, size_t len, uint64_t location, uint64_t length) {
    (void)s, (void)len, (void)location, (void)length;
}
void bmac_test_candidate_rect(double *x, double *y, double *w, double *h) {
    *x = *y = *w = *h = 0;
}
void bmac_test_resize(double width, double height) { (void)width, (void)height; }
void bmac_test_close_button(void) {}
void bmac_test_quit(void) {}
void bmac_test_open_files(const uint8_t *path, size_t len) { (void)path, (void)len; }
void bmac_test_reopen(void) {}
uint32_t bmac_test_cancel_panel(void) { return 0; }
void bmac_test_private_pasteboard(void) {}
uint32_t bmac_test_cursor_ok(uint32_t icon) { (void)icon; return 0; }
uint32_t bmac_test_menu_items(uint8_t *out, size_t cap) {
    (void)out, (void)cap;
    return 0;
}
uint32_t bmac_test_link_running(void) { return 0; }
void bmac_test_nested_loop(double seconds) { (void)seconds; }
void bmac_test_wake_later(double seconds) { (void)seconds; }
uint64_t bmac_test_cpu_ns(void) { return 0; }
uint64_t bmac_gpu_new_device(void) { return 0; }
uint64_t bmac_gpu_new_queue(uint64_t device) { (void)device; return 0; }
uint64_t bmac_gpu_new_library(uint64_t device, const uint8_t *source, size_t len, uint8_t *why, size_t cap,
                              uint64_t *n) {
    (void)device, (void)source, (void)len, (void)why, (void)cap;
    *n = 0;
    return 0;
}
uint64_t bmac_gpu_new_pipeline(uint64_t library, const uint8_t *vertex, size_t vertex_len, const uint8_t *fragment,
                               size_t fragment_len, uint32_t format, uint32_t blend) {
    (void)library, (void)vertex, (void)vertex_len, (void)fragment, (void)fragment_len, (void)format, (void)blend;
    return 0;
}
uint64_t bmac_gpu_new_buffer(uint64_t device, uint64_t bytes) { (void)device, (void)bytes; return 0; }
void bmac_gpu_write_buffer(uint64_t buffer, uint64_t at, const uint8_t *bytes, size_t len) {
    (void)buffer, (void)at, (void)bytes, (void)len;
}
void bmac_gpu_write_items(uint64_t buffer, uint64_t at, const void *items, size_t count, uint64_t size) {
    (void)buffer, (void)at, (void)items, (void)count, (void)size;
}
uint64_t bmac_gpu_new_texture(uint64_t device, uint32_t format, uint32_t w, uint32_t h, uint32_t mips,
                              uint32_t target) {
    (void)device, (void)format, (void)w, (void)h, (void)mips, (void)target;
    return 0;
}
uint32_t bmac_gpu_write_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h,
                                const uint8_t *bytes, size_t len) {
    (void)texture, (void)x, (void)y, (void)w, (void)h, (void)bytes, (void)len;
    return 0;
}
uint32_t bmac_gpu_read_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h, uint8_t *out,
                               size_t cap) {
    (void)texture, (void)x, (void)y, (void)w, (void)h, (void)out, (void)cap;
    return 0;
}
void bmac_gpu_free(uint64_t object) { (void)object; }
uint32_t bmac_gpu_max_size(uint64_t device) { (void)device; return 0; }
uint64_t bmac_gpu_memory(uint64_t device) { (void)device; return 0; }
uint64_t bmac_gpu_new_commands(uint64_t queue) { (void)queue; return 0; }
uint64_t bmac_gpu_new_pass(uint64_t commands, uint64_t target, uint32_t clear, double r, double g, double b,
                           double a) {
    (void)commands, (void)target, (void)clear, (void)r, (void)g, (void)b, (void)a;
    return 0;
}
void bmac_gpu_pipeline(uint64_t pass, uint64_t pipeline) { (void)pass, (void)pipeline; }
void bmac_gpu_buffer(uint64_t pass, uint64_t buffer, uint64_t at, uint32_t slot) {
    (void)pass, (void)buffer, (void)at, (void)slot;
}
void bmac_gpu_small_items(uint64_t pass, const void *items, size_t count, uint64_t size, uint32_t slot) {
    (void)pass, (void)items, (void)count, (void)size, (void)slot;
}
void bmac_gpu_texture(uint64_t pass, uint64_t texture, uint32_t slot) { (void)pass, (void)texture, (void)slot; }
void bmac_gpu_quads(uint64_t pass, uint32_t first, uint32_t count) { (void)pass, (void)first, (void)count; }
void bmac_gpu_end_pass(uint64_t pass) { (void)pass; }
void bmac_gpu_make_mips(uint64_t commands, uint64_t texture) { (void)commands, (void)texture; }
void bmac_gpu_commit(uint64_t commands) { (void)commands; }
void bmac_gpu_wait(uint64_t commands) { (void)commands; }
uint32_t bmac_gpu_state(uint64_t commands) { (void)commands; return 2; }
uint64_t bmac_gpu_time_ns(uint64_t commands) { (void)commands; return 0; }
#else
typedef int bmac_stub_unused;
#endif
