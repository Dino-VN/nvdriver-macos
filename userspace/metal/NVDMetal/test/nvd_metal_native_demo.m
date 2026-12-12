/* SPDX-License-Identifier: MIT */
#import "nvd_metal_native_demo.h"
#import <AppKit/AppKit.h>
#import <Metal/Metal.h>
#import <QuartzCore/CAMetalLayer.h>
#import <QuartzCore/CATransaction.h>
#include <math.h>
#include <stdatomic.h>

@interface NVDNativeMetalDemo : NSObject <NSApplicationDelegate, NSWindowDelegate>
@property BOOL verify;
@property int result;
@end

@implementation NVDNativeMetalDemo {
    NSWindow *_window;
    NSTextField *_status;
    CAMetalLayer *_layer;
    id<MTLCommandQueue> _queue;
    id<MTLRenderPipelineState> _pipeline;
    id<MTLBuffer> _positions, _colors;
    NSTimer *_timer;
    NSUInteger _frames;
    CFTimeInterval _start;
    atomic_uint _callbacks, _timedCallbacks;
}

- (void)stop
{
    [NSApp stop:self];
    // Wake nextEventMatchingMask when completion comes from the render timer.
    NSEvent *event = [NSEvent otherEventWithType:NSEventTypeApplicationDefined
        location:NSZeroPoint modifierFlags:0 timestamp:CACurrentMediaTime()
        windowNumber:0 context:nil subtype:0 data1:0 data2:0];
    [NSApp postEvent:event atStart:NO];
}

- (void)fail:(NSString *)message
{
    [_timer invalidate];
    _timer = nil;
    self.result = 1;
    _status.stringValue = message;
    _status.textColor = NSColor.systemRedColor;
    fprintf(stderr, "FAIL Native Metal — %s\n", message.UTF8String);
    if (self.verify) [self stop];
}

- (void)applicationDidFinishLaunching:(NSNotification *)notification
{
    (void)notification;
    atomic_init(&_callbacks, 0);
    atomic_init(&_timedCallbacks, 0);
    _window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0,0,600,436)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable
        backing:NSBackingStoreBuffered defer:NO];
    _window.title = @"NVDMetal · CAMetalLayer";
    _window.delegate = self;
    _window.releasedWhenClosed = NO;
    [_window center];
    NSView *content = _window.contentView;
    _status = [NSTextField wrappingLabelWithString:@"Starting Metal…"];
    _status.frame = NSMakeRect(24,12,552,48);
    [content addSubview:_status];
    NSView *canvas = [[NSView alloc] initWithFrame:NSMakeRect(24,70,552,345)];
    [content addSubview:canvas];
    [_window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];

    id<MTLDevice> device = MTLCreateSystemDefaultDevice();
    if (!device || ![device isKindOfClass:NSClassFromString(@"NVDMTLDevice")]) {
        [self fail:@"Metal.framework did not select NVDMetal"];
        return;
    }
    _queue = [device newCommandQueue];
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex float4 position(uint i [[vertex_id]], device const float4 *p [[buffer(0)]]) { return p[i]; }\n"
         "fragment float4 color(constant float4 *c [[buffer(0)]]) { return c[0]; }"
        options:nil error:&error];
    MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
    desc.vertexFunction = [library newFunctionWithName:@"position"];
    desc.fragmentFunction = [library newFunctionWithName:@"color"];
    MTLRenderPipelineColorAttachmentDescriptor *blend = desc.colorAttachments[0];
    blend.pixelFormat = MTLPixelFormatBGRA8Unorm;
    blend.blendingEnabled = YES;
    blend.sourceRGBBlendFactor = MTLBlendFactorOne;
    blend.sourceAlphaBlendFactor = MTLBlendFactorOne;
    blend.destinationRGBBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    blend.destinationAlphaBlendFactor = MTLBlendFactorOneMinusSourceAlpha;
    _pipeline = [device newRenderPipelineStateWithDescriptor:desc error:&error];
    const float colors[][4] = {{0.5f,0.05f,0.025f,0.55f}, {0.025f,0.15f,0.6f,0.65f}};
    _colors = [device newBufferWithBytes:colors length:sizeof(colors) options:MTLResourceStorageModeShared];
    _positions = [device newBufferWithLength:6 * 4 * sizeof(float) options:MTLResourceStorageModeShared];
    if (!_queue || !_pipeline || !_colors || !_positions.contents) {
        [self fail:error.localizedDescription ?: @"Could not create the native render resources"];
        return;
    }

    _layer = [CAMetalLayer layer];
    _layer.device = device;
    _layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
    _layer.framebufferOnly = !self.verify;
    _layer.allowsNextDrawableTimeout = YES;
    CGFloat scale = _window.backingScaleFactor;
    _layer.contentsScale = scale;
    _layer.drawableSize = CGSizeMake(canvas.bounds.size.width * scale, canvas.bounds.size.height * scale);
    canvas.layer = _layer;
    canvas.wantsLayer = YES;
    [CATransaction flush];
    _start = CACurrentMediaTime();
    __weak NVDNativeMetalDemo *weakSelf = self;
    _timer = [NSTimer scheduledTimerWithTimeInterval:1.0/30.0 repeats:YES block:^(NSTimer *timer) {
        (void)timer;
        @autoreleasepool { [weakSelf renderFrame]; }
    }];
}

- (void)renderFrame
{
    const float base[][2] = {{-.8f,-.65f},{.8f,-.65f},{0,.75f},
                             {-.4f,-.32f},{.4f,-.32f},{0,.4f}};
    double angle = (double)_frames * 0.015;
    float cosine = (float)cos(angle), sine = (float)sin(angle);
    float aspect = (float)(_layer.drawableSize.height / _layer.drawableSize.width);
    float (*positions)[4] = _positions.contents;
    for (unsigned i = 0; i < 6; i++) {
        positions[i][0] = (base[i][0] * cosine - base[i][1] * sine) * aspect;
        positions[i][1] = base[i][0] * sine + base[i][1] * cosine;
        positions[i][2] = 0;
        positions[i][3] = 1;
    }
    [_positions didModifyRange:NSMakeRange(0, _positions.length)];

    id<CAMetalDrawable> drawable = [_layer nextDrawable];
    if (!drawable) {
        [self fail:@"CAMetalLayer returned no drawable"];
        return;
    }
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = drawable.texture;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0.03,0.05,0.10,1);
    id<MTLCommandBuffer> command = [_queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        [self fail:@"Render encoder rejected the CAMetalLayer drawable"];
        return;
    }
    [encoder setRenderPipelineState:_pipeline];
    [encoder setVertexBuffer:_positions offset:0 atIndex:0];
    for (unsigned i = 0; i < 2; i++) {
        [encoder setFragmentBuffer:_colors offset:i * 4 * sizeof(float) atIndex:0];
        [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:i * 3 vertexCount:3];
    }
    [encoder endEncoding];
    __weak NVDNativeMetalDemo *weakSelf = self;
    [drawable addPresentedHandler:^(id<MTLDrawable> presented) {
        NVDNativeMetalDemo *demo = weakSelf;
        if (!demo) return;
        atomic_fetch_add_explicit(&demo->_callbacks, 1, memory_order_relaxed);
        if (presented.presentedTime > 0)
            atomic_fetch_add_explicit(&demo->_timedCallbacks, 1, memory_order_relaxed);
    }];
    [command presentDrawable:drawable];
    [command commit];
    [command waitUntilCompleted];
    if (command.status != MTLCommandBufferStatusCompleted) {
        [self fail:command.error.localizedDescription ?: @"GPU submission did not complete"];
        return;
    }

    if (self.verify) {
        uint8_t pixel[4] = {0};
        [drawable.texture getBytes:pixel bytesPerRow:4
            fromRegion:MTLRegionMake2D(drawable.texture.width/2, drawable.texture.height/2, 1, 1) mipmapLevel:0];
        if (abs(pixel[0] - 159) > 2 || abs(pixel[1] - 45) > 2 || abs(pixel[2] - 52) > 2 || pixel[3] != 255) {
            [self fail:[NSString stringWithFormat:@"Frame %lu center BGRA was %u,%u,%u,%u",
                (unsigned long)_frames, pixel[0],pixel[1],pixel[2],pixel[3]]];
            return;
        }
        [drawable.texture getBytes:pixel bytesPerRow:4 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:0];
        if (abs(pixel[0] - 26) > 1 || abs(pixel[1] - 13) > 1 || abs(pixel[2] - 8) > 1 || pixel[3] != 255) {
            [self fail:@"Drawable background readback did not match"];
            return;
        }
    }
    _frames++;
    if (_frames % 15 == 0) {
        _status.stringValue = [NSString stringWithFormat:@"%@ · %lu GPU frames completed\nCAMetalLayer · %u callbacks with display timing",
            _layer.device.name, (unsigned long)_frames,
            atomic_load_explicit(&_timedCallbacks, memory_order_relaxed)];
    }
    if (self.verify && _frames == 360) {
        [_timer invalidate];
        _timer = nil;
        printf("PASS Native Metal — %lu frames, alpha center and background readbacks verified; callbacks=%u timed=%u duration=%.2fs\n",
            (unsigned long)_frames, atomic_load_explicit(&_callbacks, memory_order_relaxed),
            atomic_load_explicit(&_timedCallbacks, memory_order_relaxed), CACurrentMediaTime() - _start);
        self.result = 0;
        [self stop];
    }
}

- (void)windowWillClose:(NSNotification *)notification
{
    (void)notification;
    [_timer invalidate];
    _timer = nil;
    if (self.verify) self.result = 1;
    [self stop];
}
@end

int nvdRunNativeMetalDemo(BOOL verify)
{
    NSApplication *app = NSApplication.sharedApplication;
    app.activationPolicy = NSApplicationActivationPolicyRegular;
    NVDNativeMetalDemo *demo = [NVDNativeMetalDemo new];
    demo.verify = verify;
    demo.result = 1;
    app.delegate = demo;
    [app run];
    return demo.result;
}
