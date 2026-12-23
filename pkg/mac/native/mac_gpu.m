// The calls of mac_gpu.h: each is one or two of Metal's.
#import <Foundation/Foundation.h>
#import <Metal/Metal.h>

#include "mac_gpu.h"

#define OBJ(type, n) ((__bridge type)(void *)(uintptr_t)(n))

static uint64_t keep(id object) { return (uint64_t)(uintptr_t)(__bridge_retained void *)object; }
static NSString *text(const uint8_t *s, size_t len) {
    return [[NSString alloc] initWithBytes:s length:len encoding:NSUTF8StringEncoding];
}
static MTLPixelFormat pixels(uint32_t format) {
    return format == BMAC_GPU_COVERAGE ? MTLPixelFormatR8Unorm
           : format == BMAC_GPU_SUMS   ? MTLPixelFormatR16Float
                                       : MTLPixelFormatBGRA8Unorm;
}
static size_t pixel_bytes(MTLPixelFormat f) {
    return f == MTLPixelFormatR8Unorm ? 1 : f == MTLPixelFormatR16Float ? 2 : 4;
}

uint64_t bmac_gpu_new_device(void) {
    id<MTLDevice> d = MTLCreateSystemDefaultDevice();
    return d ? keep(d) : 0;
}
uint64_t bmac_gpu_new_queue(uint64_t device) {
    id<MTLCommandQueue> q = [OBJ(id<MTLDevice>, device) newCommandQueue];
    return q ? keep(q) : 0;
}
uint64_t bmac_gpu_new_library(uint64_t device, const uint8_t *source, size_t len, uint8_t *why, size_t cap,
                              uint64_t *n) {
    *n = 0;
    @autoreleasepool {
        NSError *error = nil;
        id<MTLLibrary> l = [OBJ(id<MTLDevice>, device) newLibraryWithSource:text(source, len) options:nil error:&error];
        if (l) return keep(l);
        NSData *said = [error.localizedDescription dataUsingEncoding:NSUTF8StringEncoding];
        *n = MIN(said.length, cap);
        [said getBytes:why length:*n];
        return 0;
    }
}
uint64_t bmac_gpu_new_pipeline(uint64_t library, const uint8_t *vertex, size_t vertex_len, const uint8_t *fragment,
                               size_t fragment_len, uint32_t format, uint32_t blend) {
    @autoreleasepool {
        id<MTLLibrary> l = OBJ(id<MTLLibrary>, library);
        MTLRenderPipelineDescriptor *d = [MTLRenderPipelineDescriptor new];
        d.vertexFunction = [l newFunctionWithName:text(vertex, vertex_len)];
        d.fragmentFunction = [l newFunctionWithName:text(fragment, fragment_len)];
        if (!d.vertexFunction || !d.fragmentFunction) return 0;
        MTLRenderPipelineColorAttachmentDescriptor *c = d.colorAttachments[0];
        c.pixelFormat = pixels(format);
        c.blendingEnabled = blend != BMAC_GPU_REPLACE;
        c.rgbBlendOperation = c.alphaBlendOperation = blend == BMAC_GPU_MAX ? MTLBlendOperationMax : MTLBlendOperationAdd;
        c.sourceRGBBlendFactor = c.sourceAlphaBlendFactor = MTLBlendFactorOne;
        c.destinationRGBBlendFactor = c.destinationAlphaBlendFactor =
            blend == BMAC_GPU_OVER ? MTLBlendFactorOneMinusSourceAlpha : MTLBlendFactorOne;
        id<MTLRenderPipelineState> p = [l.device newRenderPipelineStateWithDescriptor:d error:nil];
        return p ? keep(p) : 0;
    }
}
uint64_t bmac_gpu_new_buffer(uint64_t device, uint64_t bytes) {
    id<MTLBuffer> b = [OBJ(id<MTLDevice>, device)
        newBufferWithLength:bytes
                    options:MTLResourceStorageModeShared | MTLResourceCPUCacheModeWriteCombined];
    return b ? keep(b) : 0;
}
void bmac_gpu_write_buffer(uint64_t buffer, uint64_t at, const uint8_t *bytes, size_t len) {
    id<MTLBuffer> b = OBJ(id<MTLBuffer>, buffer);
    if (at > b.length || len > b.length - at) return;
    memcpy((uint8_t *)b.contents + at, bytes, len);
}
void bmac_gpu_write_items(uint64_t buffer, uint64_t at, const void *items, size_t count, uint64_t size) {
    bmac_gpu_write_buffer(buffer, at, items, count * size);
}
uint64_t bmac_gpu_new_texture(uint64_t device, uint32_t format, uint32_t w, uint32_t h, uint32_t mips,
                              uint32_t target) {
    @autoreleasepool {
        id<MTLDevice> d = OBJ(id<MTLDevice>, device);
        uint32_t most = bmac_gpu_max_size(device);
        // Metal ends the process when asked for more.
        if (w == 0 || h == 0 || w > most || h > most) return 0;
        MTLTextureDescriptor *t = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:pixels(format)
                                                                                     width:w
                                                                                    height:h
                                                                                 mipmapped:mips != 0];
        t.usage = MTLTextureUsageShaderRead | (target ? MTLTextureUsageRenderTarget : 0);
        t.storageMode = target                 ? MTLStorageModePrivate
                        : d.hasUnifiedMemory ? MTLStorageModeShared
                                               : MTLStorageModeManaged;
        id<MTLTexture> made = [d newTextureWithDescriptor:t];
        return made ? keep(made) : 0;
    }
}
static BOOL inside(id<MTLTexture> t, uint32_t x, uint32_t y, uint32_t w, uint32_t h, size_t len) {
    return w > 0 && h > 0 && x <= t.width && w <= t.width - x && y <= t.height && h <= t.height - y &&
           len >= (size_t)w * h * pixel_bytes(t.pixelFormat);
}
uint32_t bmac_gpu_write_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h,
                                const uint8_t *bytes, size_t len) {
    id<MTLTexture> t = OBJ(id<MTLTexture>, texture);
    if (!inside(t, x, y, w, h, len) || t.storageMode == MTLStorageModePrivate) return 0;
    [t replaceRegion:MTLRegionMake2D(x, y, w, h)
         mipmapLevel:0
           withBytes:bytes
         bytesPerRow:w * pixel_bytes(t.pixelFormat)];
    return 1;
}
uint32_t bmac_gpu_read_texture(uint64_t texture, uint32_t x, uint32_t y, uint32_t w, uint32_t h, uint8_t *out,
                               size_t cap) {
    id<MTLTexture> t = OBJ(id<MTLTexture>, texture);
    if (!inside(t, x, y, w, h, cap)) return 0;
    @autoreleasepool {
        size_t row = (w * pixel_bytes(t.pixelFormat) + 255) & ~(size_t)255;
        id<MTLBuffer> b = [t.device newBufferWithLength:row * h options:MTLResourceStorageModeShared];
        id<MTLCommandQueue> q = [t.device newCommandQueue];
        id<MTLCommandBuffer> c = [q commandBuffer];
        if (!b || !c) return 0;
        id<MTLBlitCommandEncoder> e = [c blitCommandEncoder];
        [e copyFromTexture:t
                         sourceSlice:0
                         sourceLevel:0
                        sourceOrigin:MTLOriginMake(x, y, 0)
                          sourceSize:MTLSizeMake(w, h, 1)
                            toBuffer:b
                   destinationOffset:0
              destinationBytesPerRow:row
            destinationBytesPerImage:row * h];
        [e endEncoding];
        [c commit];
        [c waitUntilCompleted];
        if (c.status != MTLCommandBufferStatusCompleted) return 0;
        size_t line = w * pixel_bytes(t.pixelFormat);
        for (uint32_t i = 0; i < h; i++) memcpy(out + i * line, (uint8_t *)b.contents + i * row, line);
        return 1;
    }
}
void bmac_gpu_free(uint64_t object) {
    if (!object) return;
    id gone = (__bridge_transfer id)(void *)(uintptr_t)object;
    (void)gone;
}
uint32_t bmac_gpu_max_size(uint64_t device) {
    id<MTLDevice> d = OBJ(id<MTLDevice>, device);
    return [d supportsFamily:MTLGPUFamilyApple3] || [d supportsFamily:MTLGPUFamilyMac2] ? 16384 : 8192;
}
uint64_t bmac_gpu_memory(uint64_t device) { return OBJ(id<MTLDevice>, device).currentAllocatedSize; }

uint64_t bmac_gpu_new_commands(uint64_t queue) {
    @autoreleasepool {
        id<MTLCommandBuffer> c = [OBJ(id<MTLCommandQueue>, queue) commandBuffer];
        return c ? keep(c) : 0;
    }
}
uint64_t bmac_gpu_new_pass(uint64_t commands, uint64_t target, uint32_t clear, double r, double g, double b,
                           double a) {
    @autoreleasepool {
        MTLRenderPassDescriptor *d = [MTLRenderPassDescriptor renderPassDescriptor];
        d.colorAttachments[0].texture = OBJ(id<MTLTexture>, target);
        d.colorAttachments[0].loadAction = clear ? MTLLoadActionClear : MTLLoadActionLoad;
        d.colorAttachments[0].storeAction = MTLStoreActionStore;
        d.colorAttachments[0].clearColor = MTLClearColorMake(r, g, b, a);
        id<MTLRenderCommandEncoder> e = [OBJ(id<MTLCommandBuffer>, commands) renderCommandEncoderWithDescriptor:d];
        return e ? keep(e) : 0;
    }
}
void bmac_gpu_pipeline(uint64_t pass, uint64_t pipeline) {
    [OBJ(id<MTLRenderCommandEncoder>, pass) setRenderPipelineState:OBJ(id<MTLRenderPipelineState>, pipeline)];
}
void bmac_gpu_buffer(uint64_t pass, uint64_t buffer, uint64_t at, uint32_t slot) {
    id<MTLRenderCommandEncoder> e = OBJ(id<MTLRenderCommandEncoder>, pass);
    [e setVertexBuffer:OBJ(id<MTLBuffer>, buffer) offset:at atIndex:slot];
    [e setFragmentBuffer:OBJ(id<MTLBuffer>, buffer) offset:at atIndex:slot];
}
void bmac_gpu_small_items(uint64_t pass, const void *items, size_t count, uint64_t size, uint32_t slot) {
    id<MTLRenderCommandEncoder> e = OBJ(id<MTLRenderCommandEncoder>, pass);
    [e setVertexBytes:items length:count * size atIndex:slot];
    [e setFragmentBytes:items length:count * size atIndex:slot];
}
void bmac_gpu_texture(uint64_t pass, uint64_t texture, uint32_t slot) {
    [OBJ(id<MTLRenderCommandEncoder>, pass) setFragmentTexture:OBJ(id<MTLTexture>, texture) atIndex:slot];
}
void bmac_gpu_quads(uint64_t pass, uint32_t first, uint32_t count) {
    if (count == 0) return;
    [OBJ(id<MTLRenderCommandEncoder>, pass) drawPrimitives:MTLPrimitiveTypeTriangleStrip
                                               vertexStart:0
                                               vertexCount:4
                                             instanceCount:count
                                              baseInstance:first];
}
void bmac_gpu_end_pass(uint64_t pass) {
    @autoreleasepool {
        [OBJ(id<MTLRenderCommandEncoder>, pass) endEncoding];
        bmac_gpu_free(pass);
    }
}
void bmac_gpu_make_mips(uint64_t commands, uint64_t texture) {
    @autoreleasepool {
        id<MTLTexture> t = OBJ(id<MTLTexture>, texture);
        if (t.mipmapLevelCount < 2) return;
        id<MTLBlitCommandEncoder> e = [OBJ(id<MTLCommandBuffer>, commands) blitCommandEncoder];
        [e generateMipmapsForTexture:t];
        [e endEncoding];
    }
}
void bmac_gpu_commit(uint64_t commands) {
    @autoreleasepool {
        [OBJ(id<MTLCommandBuffer>, commands) commit];
    }
}
void bmac_gpu_wait(uint64_t commands) {
    @autoreleasepool {
        [OBJ(id<MTLCommandBuffer>, commands) waitUntilCompleted];
    }
}
uint32_t bmac_gpu_state(uint64_t commands) {
    MTLCommandBufferStatus s = OBJ(id<MTLCommandBuffer>, commands).status;
    return s == MTLCommandBufferStatusCompleted ? 1 : s == MTLCommandBufferStatusError ? 2 : 0;
}
uint64_t bmac_gpu_time_ns(uint64_t commands) {
    id<MTLCommandBuffer> c = OBJ(id<MTLCommandBuffer>, commands);
    return (uint64_t)(MAX(0.0, c.GPUEndTime - c.GPUStartTime) * 1e9);
}
