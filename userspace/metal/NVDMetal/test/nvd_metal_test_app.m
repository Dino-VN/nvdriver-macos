/* SPDX-License-Identifier: MIT */
#import <AppKit/AppKit.h>
#import <IOKit/IOKitLib.h>
#import "nvd_metal_api_tests.h"
#import "nvd_metal_native_demo.h"
#include <dlfcn.h>
#include <stdio.h>

@protocol NVDTestDevice <MTLDevice>
+ (instancetype)newOfflineRmapiDevice;
- (instancetype)initWithAcceleratorPort:(io_service_t)port;
@end

typedef NS_ENUM(NSUInteger, NVDTestMode) {
    NVDTestLocal, NVDTestSystem, NVDTestOffline,
};

static id<MTLDevice> openDevice(NVDTestMode mode, NSString **failure,
                                NVDBackendError *backendError)
{
    if (mode == NVDTestSystem) {
        id<MTLDevice> device = MTLCreateSystemDefaultDevice();
        if (![device isKindOfClass:NSClassFromString(@"NVDMTLDevice")]) {
            *failure = device ? [NSString stringWithFormat:@"Metal.framework selected %@", device.name]
                              : @"Metal.framework found no default device";
            return nil;
        }
        return device;
    }

    NSURL *resource = NSBundle.mainBundle.resourceURL;
    NSURL *driver = [resource URLByAppendingPathComponent:@"NVDMetal.bundle/Contents/MacOS/NVDMetal"];
    void *bundle = dlopen(driver.fileSystemRepresentation, RTLD_NOW | RTLD_LOCAL);
    if (!bundle) {
        *failure = [NSString stringWithFormat:@"Open bundled NVDMetal failed (%s)", dlerror()];
        return nil;
    }

    *backendError = dlsym(bundle, "nvd_rmapi_backend_last_error");
    Class<NVDTestDevice> cls = NSClassFromString(@"NVDMTLDevice");
    if (mode == NVDTestOffline) {
        id<MTLDevice> device = [cls newOfflineRmapiDevice];
        if (!device) *failure = @"Could not create the offline NVDMetal device";
        return device;
    }
    io_service_t service = IOServiceGetMatchingService(kIOMainPortDefault, IOServiceMatching("NVDAccel2"));
    if (!service) {
        *failure = @"IOKit did not find an NVDAccel2 service";
        return nil;
    }
    id<MTLDevice> device = [(id<NVDTestDevice>)[(Class)cls alloc] initWithAcceleratorPort:service];
    IOObjectRelease(service);
    if (!device) *failure = @"Bundled NVDMetal could not open NVDAccel2";
    return device;
}

static BOOL colorNear(const uint8_t *p, int r, int g, int b)
{
    return abs(p[0] - r) <= 1 && abs(p[1] - g) <= 1 &&
           abs(p[2] - b) <= 1 && p[3] == 255;
}

// Exercise the legacy selectors still used by the desktop compositor.
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
static BOOL desktopProfile(id<MTLDevice> device)
{
    const MTLGPUFamily families[] = {MTLGPUFamilyCommon1, MTLGPUFamilyCommon2, MTLGPUFamilyCommon3,
        MTLGPUFamilyMac1, MTLGPUFamilyMac2};
    const MTLFeatureSet sets[] = {MTLFeatureSet_macOS_GPUFamily1_v1, MTLFeatureSet_macOS_GPUFamily1_v2,
        MTLFeatureSet_macOS_GPUFamily1_v3, MTLFeatureSet_macOS_GPUFamily1_v4, MTLFeatureSet_macOS_GPUFamily2_v1};
    for (unsigned i = 0; i < sizeof(families) / sizeof(families[0]); i++)
        if (![device supportsFamily:families[i]]) return NO;
    for (unsigned i = 0; i < sizeof(sets) / sizeof(sets[0]); i++)
        if (![device supportsFeatureSet:sets[i]]) return NO;
    for (unsigned n = 0; n <= 16; n++)
        if ([device supportsTextureSampleCount:n] != (n == 1 || n == 2 || n == 4 || n == 8)) return NO;
    MTLSize limits = device.maxThreadsPerThreadgroup;
    return ![device supportsFamily:MTLGPUFamilyApple1] && ![device supportsFamily:MTLGPUFamilyMetal3] &&
        ![device supportsFeatureSet:MTLFeatureSet_macOS_ReadWriteTextureTier2] &&
        ![device supportsFeatureSet:(MTLFeatureSet)NSUIntegerMax] &&
        device.readWriteTextureSupport == MTLReadWriteTextureTierNone &&
        device.argumentBuffersSupport == MTLArgumentBuffersTier1 && !device.rasterOrderGroupsSupported &&
        !device.depth24Stencil8PixelFormatSupported && !device.supportsBCTextureCompression &&
        !device.supportsRaytracing && !device.supportsRaytracingFromRender &&
        device.maxBufferLength >= 256 * 1024 * 1024 && limits.width == 1024 && limits.height == 1024 && limits.depth == 64;
}

static BOOL encodeDesktopState(id<MTLDevice> device, id<MTLRenderCommandEncoder> encoder,
                               id<MTLBuffer> positions, id<MTLTexture> texture)
{
    MTLSamplerDescriptor *d = [MTLSamplerDescriptor new];
    d.normalizedCoordinates = NO;
    d.minFilter = d.magFilter = MTLSamplerMinMagFilterLinear;
    d.maxAnisotropy = 8;
    id<MTLSamplerState> pixel = [device newSamplerStateWithDescriptor:d];
    d.normalizedCoordinates = YES;
    d.maxAnisotropy = 16;
    id<MTLSamplerState> normalized = [device newSamplerStateWithDescriptor:d];
    MTLHeapDescriptor *hd = [MTLHeapDescriptor new];
    hd.size = 4096;
    hd.storageMode = MTLStorageModeShared;
    id<MTLHeap> heap = [device newHeapWithDescriptor:hd];
    id<MTLDepthStencilState> depth = [device newDepthStencilStateWithDescriptor:[MTLDepthStencilDescriptor new]];
    if (!pixel || !normalized || !heap || !depth) return NO;

    id<MTLBuffer> __unsafe_unretained buffers[] = {positions, nil};
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                                                 width:2 height:2 mipmapped:NO];
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> second = [device newTextureWithDescriptor:desc];
    if (!second) return NO;
    id<MTLTexture> __unsafe_unretained textures[] = {texture, second};
    id<MTLSamplerState> __unsafe_unretained samplers[] = {pixel, normalized};
    const NSUInteger offsets[] = {0, 0};
    NSRange pair = NSMakeRange(0, 2);
    [encoder setVertexBuffers:buffers offsets:offsets withRange:pair];
    [encoder setFragmentBuffers:buffers offsets:offsets withRange:NSMakeRange(1, 2)];
    [encoder setVertexTextures:textures withRange:pair];
    [encoder setVertexSamplerStates:samplers withRange:pair];
    [encoder setFragmentTextures:textures withRange:pair];
    [encoder setFragmentSamplerStates:samplers withRange:pair];
    [encoder setFragmentSamplerStates:&samplers[1] withRange:NSMakeRange(15, 1)];
    [encoder setVertexTexture:nil atIndex:0];
    [encoder setVertexSamplerState:nil atIndex:0];
    [encoder setDepthStencilState:depth];
    [encoder setVisibilityResultMode:MTLVisibilityResultModeDisabled offset:0];
    [encoder setFrontFacingWinding:MTLWindingClockwise];
    [encoder setCullMode:MTLCullModeNone];
    [encoder setDepthClipMode:MTLDepthClipModeClip];
    [encoder setTriangleFillMode:MTLTriangleFillModeFill];
    [encoder setDepthBias:0 slopeScale:0 clamp:0];
    [encoder setBlendColorRed:0 green:0 blue:0 alpha:1];
    [encoder setStencilReferenceValue:0];
    [encoder setStencilFrontReferenceValue:1 backReferenceValue:2];
    const MTLViewport vp = {0, 0, Width, Height, 0, 1};
    const MTLScissorRect rect = {0, 0, Width, Height};
    [encoder setViewports:&vp count:1];
    [encoder setScissorRects:&rect count:1];

    id<MTLResource> __unsafe_unretained resources[] = {positions, texture};
    id<MTLHeap> __unsafe_unretained heaps[] = {heap};
    [encoder useResource:positions usage:MTLResourceUsageRead];
    [encoder useResource:texture usage:MTLResourceUsageRead stages:MTLRenderStageFragment];
    [encoder useResources:resources count:2 usage:MTLResourceUsageRead];
    [encoder useHeap:heap];
    [encoder useHeaps:heaps count:1];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder memoryBarrierWithScope:MTLBarrierScopeRenderTargets
                       afterStages:MTLRenderStageFragment beforeStages:MTLRenderStageFragment];
    return YES;
}
#pragma clang diagnostic pop

static BOOL testSampling(id<MTLDevice> device, NVDTestMode mode, NVDBackendError backendError,
                         NSString **message, NSData **image)
{
    NSError *error = nil;
    id<MTLLibrary> library = [device newLibraryWithSource:
        @"#include <metal_stdlib>\nusing namespace metal;\n"
         "vertex float4 positions(uint i [[vertex_id]], device const float4 *p [[buffer(0)]]) { return p[i]; }\n"
         "fragment float4 sampled(texture2d<float> t [[texture(0)]], sampler s [[sampler(0)]]) "
         "{ return t.sample(s, float2(0.375f, 0.375f)); }"
        options:nil error:&error];
    if (!library) {
        *message = [NSString stringWithFormat:@"%@ · MSL compilation failed (%@)", device.name, error.localizedDescription];
        return NO;
    }
    MTLSamplerDescriptor *sampler = [MTLSamplerDescriptor new];
    id<MTLSamplerState> nearest = [device newSamplerStateWithDescriptor:sampler];
    sampler.minFilter = MTLSamplerMinMagFilterLinear;
    sampler.magFilter = MTLSamplerMinMagFilterLinear;
    id<MTLSamplerState> linear = [device newSamplerStateWithDescriptor:sampler];
    if (!nearest || !linear) {
        *message = [NSString stringWithFormat:@"%@ · sampler creation failed", device.name];
        return NO;
    }
    MTLRenderPipelineDescriptor *pipelineDescriptor = [MTLRenderPipelineDescriptor new];
    pipelineDescriptor.vertexFunction = [library newFunctionWithName:@"positions"];
    pipelineDescriptor.fragmentFunction = [library newFunctionWithName:@"sampled"];
    pipelineDescriptor.colorAttachments[0].pixelFormat = MTLPixelFormatRGBA8Unorm;
    id<MTLRenderPipelineState> pipeline = [device newRenderPipelineStateWithDescriptor:pipelineDescriptor error:&error];
    if (!pipeline) {
        *message = [NSString stringWithFormat:@"%@ · pipeline creation failed (%@)", device.name, error.localizedDescription];
        return NO;
    }

    const float vertices[][4] = {
        {-.85f,-.8f,0,1}, {.85f,-.8f,0,1}, {0,.8f,0,1},
        {-.4f,-.48f,0,1}, {.4f,-.48f,0,1}, {0,.28f,0,1},
    };
    id<MTLBuffer> positions = [device newBufferWithBytes:vertices length:sizeof(vertices)
                                                options:MTLResourceStorageModeShared];
    id<MTLBuffer> pixels = [device newBufferWithLength:Guard * 2 + Pitch * Height options:MTLResourceStorageModeShared];
    id<MTLBuffer> source = [device newBufferWithLength:128 * 2 options:MTLResourceStorageModeShared];
    if (!positions || !pixels.contents || !source.contents) {
        *message = @"Could not allocate shared Metal buffers";
        return NO;
    }
    memset(pixels.contents, 0xa5, pixels.length);
    [pixels didModifyRange:NSMakeRange(0, pixels.length)];
    MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
                                                                                 width:2 height:2 mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageShaderRead;
    id<MTLTexture> texture = [source newTextureWithDescriptor:desc offset:0 bytesPerRow:128];
    desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatRGBA8Unorm
                                                             width:Width height:Height mipmapped:NO];
    desc.storageMode = MTLStorageModeShared;
    desc.usage = MTLTextureUsageRenderTarget;
    id<MTLTexture> target = [pixels newTextureWithDescriptor:desc offset:Guard bytesPerRow:Pitch];
    if (!texture || !target) {
        *message = @"Could not create the sampled texture or render target";
        return NO;
    }
    const uint8_t texels[] = {0,0,255,255, 0,255,0,255, 255,0,0,255, 0,0,0,255};
    [texture replaceRegion:MTLRegionMake2D(0,0,2,2) mipmapLevel:0 withBytes:texels bytesPerRow:8];

    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = target;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(20.0/255, 30.0/255, 50.0/255, 1);
    id<MTLCommandQueue> queue = [device newCommandQueue];
    id<MTLCommandBuffer> command = [queue commandBuffer];
    id<MTLRenderCommandEncoder> encoder = [command renderCommandEncoderWithDescriptor:pass];
    if (!encoder) {
        *message = @"Could not open the Metal render encoder";
        return NO;
    }
    [encoder setRenderPipelineState:pipeline];
    if (mode == NVDTestOffline && !encodeDesktopState(device, encoder, positions, texture)) {
        *message = @"Offline compositor sampler, heap or depth state creation failed";
        return NO;
    }
    [encoder setVertexBuffer:positions offset:0 atIndex:0];
    [encoder setFragmentTexture:texture atIndex:0];
    [encoder setFragmentSamplerState:nearest atIndex:0];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [encoder setFragmentSamplerState:linear atIndex:0];
    [encoder drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:3 vertexCount:3];
    [encoder endEncoding];
    id<MTLTexture> secondTarget = nil;
    if (mode == NVDTestOffline) {
        secondTarget = [device newTextureWithDescriptor:desc];
        pass.colorAttachments[0].texture = secondTarget;
        pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 1, 0, 1);
        encoder = [command renderCommandEncoderWithDescriptor:pass];
        if (!encoder) {
            *message = @"Could not open the second offline render pass";
            return NO;
        }
        [encoder endEncoding];
        pass.colorAttachments[0].texture = target;
    }
    [command commit];
    [command waitUntilCompleted];
    if (command.status != MTLCommandBufferStatusCompleted) {
        const char *detail = backendError ? backendError() : NULL;
        *message = [NSString stringWithFormat:@"%@ · render submission failed (%@)", device.name,
            detail && *detail ? @(detail) : command.error.localizedDescription];
        return NO;
    }

    if (mode == NVDTestOffline) {
        uint8_t a[4] = {0}, b[4] = {0};
        [target getBytes:a bytesPerRow:4 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:0];
        [secondTarget getBytes:b bytesPerRow:4 fromRegion:MTLRegionMake2D(0,0,1,1) mipmapLevel:0];
        if (!colorNear(a, 20, 30, 50) || !colorNear(b, 0, 255, 0)) {
            *message = @"Two offline render passes did not preserve distinct clear colors";
            return NO;
        }
        id<MTLCommandBuffer> invalid = [queue commandBuffer];
        id<MTLRenderCommandEncoder> incomplete = [invalid renderCommandEncoderWithDescriptor:pass];
        [incomplete setRenderPipelineState:pipeline];
        [incomplete setVertexBuffer:positions offset:0 atIndex:0];
        [incomplete setFragmentTexture:texture atIndex:0];
        [incomplete drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
        [incomplete endEncoding];
        [invalid commit];
        [invalid waitUntilCompleted];
        if (invalid.status != MTLCommandBufferStatusError) {
            *message = @"Offline encoder accepted a draw with a missing sampler";
            return NO;
        }
        *message = @"Two textures and samplers encoded · two render targets verified · missing sampler rejected · no GPU execution";
        return YES;
    }

    const uint8_t *bytes = pixels.contents;
    for (unsigned i = 0; i < Guard; i++) {
        if (bytes[i] != 0xa5 || bytes[Guard + Height * Pitch + i] != 0xa5) {
            *message = @"Render changed bytes outside the target";
            return NO;
        }
    }
    unsigned nearestPixels = 0, linearPixels = 0;
    NSMutableData *rgba = [NSMutableData dataWithLength:Width * Height * 4];
    uint8_t *packed = rgba.mutableBytes;
    for (unsigned y = 0; y < Height; y++) {
        const uint8_t *row = bytes + Guard + y * Pitch;
        for (unsigned x = 0; x < Width; x++) {
            const uint8_t *pixel = row + x * 4;
            if (colorNear(pixel, 255, 0, 0))
                nearestPixels++;
            else if (colorNear(pixel, 143, 48, 48))
                linearPixels++;
            else if (!colorNear(pixel, 20, 30, 50)) {
                *message = [NSString stringWithFormat:@"Unexpected pixel at %u,%u (%u %u %u %u)",
                    x, y, pixel[0], pixel[1], pixel[2], pixel[3]];
                return NO;
            }
        }
        for (unsigned i = Width * 4; i < Pitch; i++) {
            if (row[i] != 0xa5) {
                *message = @"Render changed the row padding";
                return NO;
            }
        }
        memcpy(packed + y * Width * 4, row, Width * 4);
    }

    if (nearestPixels < 9000 || nearestPixels > 11000 || linearPixels < 2900 || linearPixels > 3300) {
        *message = [NSString stringWithFormat:@"Unexpected triangle coverage (%u nearest, %u linear)",
                    nearestPixels, linearPixels];
        return NO;
    }
    *image = rgba;
    *message = [NSString stringWithFormat:@"%u nearest · %u linear · %u verified pixels. Guards intact.",
                nearestPixels, linearPixels, Width * Height];
    return YES;
}

static NSDictionary *runSuite(NVDTestMode mode, BOOL queueVerify)
{
    NSString *message = nil;
    NVDBackendError backendError = NULL;
    id<MTLDevice> device = openDevice(mode, &message, &backendError);
    if (!device)
        return @{@"device": @"", @"results": @[nvdTestResult(@"Metal device", @"Fail", message, nil)]};

    if (queueVerify)
        return @{@"device": device.name, @"results": @[nvdRunQueueLifetimeTest(device, backendError)]};

    NSMutableArray *results = [NSMutableArray array];
    if (mode == NVDTestOffline) {
        BOOL profile = desktopProfile(device);
        [results addObject:nvdTestResult(@"Desktop profile", profile ? @"Pass" : @"Fail",
            @"Mac and Common families, legacy feature sets, limits and optional features", nil)];
    }
    @autoreleasepool {
        NSData *pixels = nil;
        BOOL passed = testSampling(device, mode, backendError, &message, &pixels);
        NSString *testName = mode == NVDTestOffline ? @"Offline sampling encoder" : @"Texture sampling";
        [results addObject:nvdTestResult(testName, passed ? @"Pass" : @"Fail", message, pixels)];
    }
    if (mode != NVDTestOffline)
        [results addObjectsFromArray:nvdRunAdditionalTests(device, backendError)];
    return @{@"device": device.name, @"results": results};
}

static BOOL validateReport(NSDictionary *report)
{
    if (![report isKindOfClass:NSDictionary.class] || ![report[@"device"] isKindOfClass:NSString.class] ||
        ![report[@"results"] isKindOfClass:NSArray.class] || ![report[@"results"] count])
        return NO;
    for (NSDictionary *test in report[@"results"]) {
        if (![test isKindOfClass:NSDictionary.class] || ![test[@"name"] isKindOfClass:NSString.class] ||
            ![test[@"state"] isKindOfClass:NSString.class] || ![test[@"detail"] isKindOfClass:NSString.class] ||
            ![test[@"image"] isKindOfClass:NSData.class])
            return NO;
        NSUInteger size = [test[@"image"] length];
        if (size && size != Width * Height * 4)
            return NO;
    }
    return YES;
}

static NSDictionary *runTestProcess(NVDTestMode mode, NSString **failure)
{
    // AppKit can load the installed NVDMetal before the test. Keep the
    // bundled driver in a process that never initializes NSApplication.
    NSTask *task = [NSTask new];
    task.executableURL = NSBundle.mainBundle.executableURL;
    task.arguments = mode == NVDTestSystem ? @[@"--report", @"--system"] : @[@"--report"];
    NSPipe *output = [NSPipe pipe];
    task.standardOutput = output;
    NSError *error = nil;
    if (![task launchAndReturnError:&error]) {
        *failure = error.localizedDescription;
        return nil;
    }
    NSData *bytes = [output.fileHandleForReading readDataToEndOfFile];
    [task waitUntilExit];

    NSDictionary *result = [NSPropertyListSerialization propertyListWithData:bytes
        options:NSPropertyListImmutable format:NULL error:NULL];
    if (!validateReport(result)) {
        *failure = [NSString stringWithFormat:@"The test process exited without a valid report (%d)", task.terminationStatus];
        return nil;
    }
    return result;
}

static NSImage *imageFromPixels(NSData *rgba)
{
    NSBitmapImageRep *rep = [[NSBitmapImageRep alloc]
        initWithBitmapDataPlanes:NULL pixelsWide:Width pixelsHigh:Height bitsPerSample:8
        samplesPerPixel:4 hasAlpha:YES isPlanar:NO colorSpaceName:NSDeviceRGBColorSpace
        bytesPerRow:Width * 4 bitsPerPixel:32];
    memcpy(rep.bitmapData, rgba.bytes, rgba.length);
    NSImage *image = [[NSImage alloc] initWithSize:NSMakeSize(Width, Height)];
    [image addRepresentation:rep];
    return image;
}

@interface NVDPixelPreview : NSImageView
@end

@implementation NVDPixelPreview
- (void)drawRect:(NSRect)dirtyRect
{
    if (self.image) {
        // The checkerboard belongs to the UI. The Metal readback retains its alpha.
        const CGFloat tile = 16;
        NSRect bounds = self.bounds;
        for (NSInteger y = 0; y * tile < NSHeight(bounds); y++) {
            for (NSInteger x = 0; x * tile < NSWidth(bounds); x++) {
                CGFloat white = (x + y) % 2 ? 0.48 : 0.67;
                [[NSColor colorWithWhite:white alpha:1] setFill];
                NSRectFill(NSMakeRect(x * tile, y * tile, tile, tile));
            }
        }
    }
    [super drawRect:dirtyRect];
}
@end

static NSColor *resultColor(NSString *state)
{
    if ([state isEqualToString:@"Pass"]) return NSColor.systemGreenColor;
    if ([state isEqualToString:@"Fail"]) return NSColor.systemRedColor;
    return NSColor.secondaryLabelColor;
}

@interface NVDTestApp : NSObject <NSApplicationDelegate, NSTableViewDataSource, NSTableViewDelegate>
@property NVDTestMode mode;
@end

@implementation NVDTestApp {
    NSWindow *_window;
    NVDPixelPreview *_image;
    NSTextField *_device, *_status, *_detail, *_previewNote;
    NSTableView *_table;
    NSButton *_run, *_native;
    NSArray<NSDictionary *> *_results;
}

- (void)applicationDidFinishLaunching:(NSNotification *)notification
{
    (void)notification;
    _window = [[NSWindow alloc] initWithContentRect:NSMakeRect(0, 0, 936, 524)
        styleMask:NSWindowStyleMaskTitled | NSWindowStyleMaskClosable | NSWindowStyleMaskMiniaturizable
        backing:NSBackingStoreBuffered defer:NO];
    _window.title = @"NVDMetal GPU Test";
    [_window center];

    _status = [NSTextField labelWithString:@"Running Metal tests…"];
    _status.font = [NSFont systemFontOfSize:23 weight:NSFontWeightSemibold];
    _device = [NSTextField labelWithString:@""];
    _device.textColor = NSColor.secondaryLabelColor;
    _run = [NSButton buttonWithTitle:@"Run Again" target:self action:@selector(runTestAgain:)];
    _native = [NSButton buttonWithTitle:@"Open Metal Window" target:self action:@selector(openNativeDemo:)];

    _table = [NSTableView new];
    _table.delegate = self;
    _table.dataSource = self;
    _table.rowHeight = 29;
    _table.selectionHighlightStyle = NSTableViewSelectionHighlightStyleRegular;
    NSTableColumn *name = [[NSTableColumn alloc] initWithIdentifier:@"name"];
    name.title = @"Metal API";
    name.width = 184;
    NSTableColumn *state = [[NSTableColumn alloc] initWithIdentifier:@"state"];
    state.title = @"Result";
    state.width = 106;
    [_table addTableColumn:name];
    [_table addTableColumn:state];
    NSScrollView *scroll = [NSScrollView new];
    scroll.borderType = NSBezelBorder;
    scroll.hasVerticalScroller = YES;
    scroll.documentView = _table;

    _image = [NVDPixelPreview new];
    _image.imageScaling = NSImageScaleAxesIndependently;
    [_image setAccessibilityLabel:@"Image read back from the Metal render target"];
    _detail = [NSTextField wrappingLabelWithString:@""];
    _previewNote = [NSTextField labelWithString:@""];
    _previewNote.textColor = NSColor.secondaryLabelColor;

    NSStackView *header = [NSStackView stackViewWithViews:@[_status, [NSView new], _native, _run]];
    header.spacing = 14;
    NSStackView *preview = [NSStackView stackViewWithViews:@[_image, _detail, _previewNote]];
    preview.orientation = NSUserInterfaceLayoutOrientationVertical;
    preview.alignment = NSLayoutAttributeLeading;
    preview.spacing = 8;
    NSStackView *body = [NSStackView stackViewWithViews:@[scroll, preview]];
    body.alignment = NSLayoutAttributeTop;
    body.spacing = 20;
    NSStackView *stack = [NSStackView stackViewWithViews:@[header, _device, body]];
    stack.orientation = NSUserInterfaceLayoutOrientationVertical;
    stack.alignment = NSLayoutAttributeLeading;
    stack.spacing = 10;
    stack.translatesAutoresizingMaskIntoConstraints = NO;

    NSView *content = _window.contentView;
    [content addSubview:stack];
    [NSLayoutConstraint activateConstraints:@[
        [stack.leadingAnchor constraintEqualToAnchor:content.leadingAnchor constant:24],
        [stack.trailingAnchor constraintEqualToAnchor:content.trailingAnchor constant:-24],
        [stack.topAnchor constraintEqualToAnchor:content.topAnchor constant:22],
        [header.widthAnchor constraintEqualToAnchor:stack.widthAnchor],
        [body.widthAnchor constraintEqualToAnchor:stack.widthAnchor],
        [scroll.heightAnchor constraintEqualToConstant:345],
        [scroll.widthAnchor constraintEqualToConstant:316],
        [_image.widthAnchor constraintEqualToConstant:552],
        [_image.heightAnchor constraintEqualToConstant:345],
        [_detail.widthAnchor constraintEqualToAnchor:preview.widthAnchor],
    ]];
    [_window makeKeyAndOrderFront:nil];
    [NSApp activateIgnoringOtherApps:YES];
    [self runTestAgain:nil];
}

- (NSInteger)numberOfRowsInTableView:(NSTableView *)tableView
{
    (void)tableView;
    return (NSInteger)_results.count;
}

- (NSView *)tableView:(NSTableView *)tableView viewForTableColumn:(NSTableColumn *)column row:(NSInteger)row
{
    NSTextField *label = [tableView makeViewWithIdentifier:column.identifier owner:self];
    if (!label) {
        label = [NSTextField labelWithString:@""];
        label.identifier = column.identifier;
        label.lineBreakMode = NSLineBreakByTruncatingTail;
    }
    NSDictionary *result = _results[(NSUInteger)row];
    label.stringValue = result[column.identifier];
    label.textColor = [column.identifier isEqualToString:@"state"] ? resultColor(result[@"state"]) : NSColor.labelColor;
    return label;
}

- (void)updatePreview
{
    NSInteger row = _table.selectedRow;
    NSDictionary *result = row >= 0 && (NSUInteger)row < _results.count ? _results[(NSUInteger)row] : nil;
    NSData *pixels = result[@"image"];
    _image.image = pixels.length ? imageFromPixels(pixels) : nil;
    _detail.stringValue = result[@"detail"] ?: @"";
    BOOL isAlpha = [result[@"name"] isEqualToString:@"Alpha blending"] || [result[@"name"] isEqualToString:@"IOSurface load/store"];
    _previewNote.stringValue = pixels.length && isAlpha ? @"Checkerboard shows transparent areas in the GPU readback." : @"";
}

- (void)tableViewSelectionDidChange:(NSNotification *)notification
{
    (void)notification;
    [self updatePreview];
}

- (void)runTestAgain:(id)sender
{
    (void)sender;
    _run.enabled = NO;
    NSString *source = self.mode == NVDTestSystem ? @"Metal.framework" : @"Bundled NVDMetal · NVDAccel2";
    _device.stringValue = source;
    _status.stringValue = @"Running Metal tests…";
    _status.textColor = NSColor.labelColor;
    _results = nil;
    [_table reloadData];
    [self updatePreview];

    NVDTestMode mode = self.mode;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INITIATED, 0), ^{
        @autoreleasepool {
            NSString *failure = nil;
            NSDictionary *report = runTestProcess(mode, &failure);
            dispatch_async(dispatch_get_main_queue(), ^{
                self->_results = report[@"results"];
                [self->_table reloadData];
                if (report) {
                    NSString *device = report[@"device"];
                    self->_device.stringValue = device.length ? [NSString stringWithFormat:@"%@ · %@", device, source] : source;
                    NSUInteger passed = 0, failed = 0, other = 0, selected = 0;
                    for (NSUInteger i = 0; i < self->_results.count; i++) {
                        NSDictionary *result = self->_results[i];
                        NSString *state = result[@"state"];
                        if ([state isEqualToString:@"Pass"]) passed++;
                        else if ([state isEqualToString:@"Fail"]) failed++;
                        else other++;
                        if ([result[@"name"] isEqualToString:@"Alpha blending"] && [state isEqualToString:@"Pass"])
                            selected = i;
                    }
                    self->_status.stringValue = [NSString stringWithFormat:@"%lu passed · %lu failed · %lu limits",
                        (unsigned long)passed, (unsigned long)failed, (unsigned long)other];
                    self->_status.textColor = failed ? NSColor.systemRedColor : NSColor.labelColor;
                    [self->_table selectRowIndexes:[NSIndexSet indexSetWithIndex:selected] byExtendingSelection:NO];
                } else {
                    self->_status.stringValue = @"Could not run Metal tests";
                    self->_status.textColor = NSColor.systemRedColor;
                    self->_detail.stringValue = failure ?: @"No test report";
                }
                self->_run.enabled = YES;
            });
        }
    });
}

- (void)openNativeDemo:(id)sender
{
    (void)sender;
    NSWorkspaceOpenConfiguration *configuration = [NSWorkspaceOpenConfiguration configuration];
    configuration.createsNewApplicationInstance = YES;
    configuration.arguments = @[@"--native"];
    [NSWorkspace.sharedWorkspace openApplicationAtURL:NSBundle.mainBundle.bundleURL
        configuration:configuration completionHandler:^(NSRunningApplication *application, NSError *error) {
            (void)application;
            if (error) {
                dispatch_async(dispatch_get_main_queue(), ^{
                    self->_detail.stringValue = error.localizedDescription;
                });
            }
        }];
}

- (BOOL)applicationShouldTerminateAfterLastWindowClosed:(NSApplication *)sender
{
    (void)sender;
    return YES;
}
@end

int main(int argc, char **argv)
{
    @autoreleasepool {
        NVDTestMode mode = NVDTestLocal;
        BOOL verify = NO, report = NO, native = NO, nativeVerify = NO, queueVerify = NO;
        for (int i = 1; i < argc; i++) {
            if (!strcmp(argv[i], "--native")) native = YES;
            else if (!strcmp(argv[i], "--native-verify")) { native = YES; nativeVerify = YES; }
            else if (!strcmp(argv[i], "--system")) mode = NVDTestSystem;
            else if (!strcmp(argv[i], "--offline")) { mode = NVDTestOffline; verify = YES; }
            else if (!strcmp(argv[i], "--verify")) verify = YES;
            else if (!strcmp(argv[i], "--queue-verify")) { queueVerify = YES; verify = YES; }
            else if (!strcmp(argv[i], "--report")) { report = YES; verify = YES; }
            else if (strncmp(argv[i], "-psn_", 5) != 0) {
                fprintf(stderr, "Usage: %s [--system] [--verify | --offline | --native | --native-verify | --queue-verify]\n", argv[0]);
                return 2;
            }
        }
        if (native) return nvdRunNativeMetalDemo(nativeVerify);
        if (verify) {
            NSDictionary *result = runSuite(mode, queueVerify);
            BOOL passed = YES;
            if (!report && [result[@"device"] length])
                puts([result[@"device"] UTF8String]);
            for (NSDictionary *test in result[@"results"]) {
                NSString *state = test[@"state"];
                if ([state isEqualToString:@"Fail"]) passed = NO;
                if (!report)
                    printf("%s %s — %s\n", state.uppercaseString.UTF8String,
                           [test[@"name"] UTF8String], [test[@"detail"] UTF8String]);
            }
            if (report) {
                NSData *bytes = [NSPropertyListSerialization dataWithPropertyList:result
                    format:NSPropertyListBinaryFormat_v1_0 options:0 error:NULL];
                if (!bytes || fwrite(bytes.bytes, 1, bytes.length, stdout) != bytes.length)
                    return 2;
            }
            return passed ? 0 : 1;
        }
        NSApplication *app = NSApplication.sharedApplication;
        app.activationPolicy = NSApplicationActivationPolicyRegular;
        NSMenu *menu = [NSMenu new];
        NSMenuItem *appMenu = [menu addItemWithTitle:@"" action:NULL keyEquivalent:@""];
        appMenu.submenu = [NSMenu new];
        [appMenu.submenu addItemWithTitle:@"Quit NVDMetal GPU Test" action:@selector(terminate:) keyEquivalent:@"q"];
        app.mainMenu = menu;
        NVDTestApp *delegate = [NVDTestApp new];
        delegate.mode = mode;
        app.delegate = delegate;
        [app run];
        return 0;
    }
}
