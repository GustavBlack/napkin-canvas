// The symbols of `mac_gpu.m` where there is no Metal: nothing can be made, and everything else does
// nothing.
#ifndef __APPLE__
#include "mac_gpu.h"

#include <string.h>
#include <time.h>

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
