// Metal in small calls, with or without a window. Not tied to the main thread, but one thread at a
// time per command buffer and per object being written.
//
// Every number that a `new` call returns is an object to be given back with `bmac_gpu_free`, 0 when
// Metal could not make it. Objects a command buffer uses live until the GPU is done with them.
#ifndef BMAC_GPU_H
#define BMAC_GPU_H

#include <stddef.h>
#include <stdint.h>

enum { BMAC_GPU_COVERAGE = 0, BMAC_GPU_COLOR = 1, BMAC_GPU_SUMS = 2 }; // R8, BGRA8, R16F
enum { BMAC_GPU_OVER = 0, BMAC_GPU_ADD = 1, BMAC_GPU_MAX = 2, BMAC_GPU_REPLACE = 3 };

uint64_t bmac_gpu_new_device(void);
uint64_t bmac_gpu_new_queue(uint64_t device);
// Compiles Metal source. On failure the compiler's words are in `why`, `*n` bytes of them.
uint64_t bmac_gpu_new_library(uint64_t device, const uint8_t *source, size_t len, uint8_t *why, size_t cap,
                              uint64_t *n);
uint64_t bmac_gpu_new_pipeline(uint64_t library, const uint8_t *vertex, size_t vertex_len, const uint8_t *fragment,
                               size_t fragment_len, uint32_t format, uint32_t blend);
uint64_t bmac_gpu_new_buffer(uint64_t device, uint64_t bytes);
void bmac_gpu_write_buffer(uint64_t buffer, uint64_t at, const uint8_t *bytes, size_t len);
// `count` items of `size` bytes each.
void bmac_gpu_write_items(uint64_t buffer, uint64_t at, const void *items, size_t count, uint64_t size);
// `target`: drawn into by the GPU rather than written by the CPU.
uint64_t bmac_gpu_new_texture(uint64_t device, uint32_t format, uint32_t w, uint32_t h, uint32_t mips, uint32_t target);
uint32_t bmac_gpu_write_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h,
                                const uint8_t *bytes, size_t len);
uint32_t bmac_gpu_read_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h, uint8_t *out,
                               size_t cap);
void bmac_gpu_free(uint64_t object);
uint32_t bmac_gpu_max_size(uint64_t device);
uint64_t bmac_gpu_memory(uint64_t device);

uint64_t bmac_gpu_new_commands(uint64_t queue);
// Starts drawing into `target`, over what is there or over one colour.
uint64_t bmac_gpu_new_pass(uint64_t commands, uint64_t target, uint32_t clear, double r, double g, double b, double a);
void bmac_gpu_pipeline(uint64_t pass, uint64_t pipeline);
void bmac_gpu_buffer(uint64_t pass, uint64_t buffer, uint64_t at, uint32_t slot);
// `count` items of `size` bytes, up to 4 KB, copied into the pass itself.
void bmac_gpu_small_items(uint64_t pass, const void *items, size_t count, uint64_t size, uint32_t slot);
void bmac_gpu_texture(uint64_t pass, uint64_t texture, uint32_t slot);
// Quads: four corners each, as a strip.
void bmac_gpu_quads(uint64_t pass, uint32_t first, uint32_t count);
void bmac_gpu_end_pass(uint64_t pass);
void bmac_gpu_make_mips(uint64_t commands, uint64_t texture);
void bmac_gpu_commit(uint64_t commands);
void bmac_gpu_wait(uint64_t commands);
// 0 not finished, 1 finished, 2 failed.
uint32_t bmac_gpu_state(uint64_t commands);
// Of a finished command buffer.
uint64_t bmac_gpu_time_ns(uint64_t commands);

#endif
