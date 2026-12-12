/* SPDX-License-Identifier: MIT
 *
 * NVDMTLLibrary, NVDMTLFunction, and NVDMTLComputePipelineState.
 */

#import "NVDMTLPrivate.h"
#include "nvd_air.h"

#pragma mark - NVDMTLFunction

@implementation NVDMTLFunction {
    NVDMTLDevice *_nvdDevice;
    NSString *_name;
    MTLFunctionType _functionType;
    NSData *_bitcodeData;
    nvd_shader_ir_kind_t _irKind;
}

@synthesize irKind = _irKind;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                      name:(NSString *)name
                              functionType:(MTLFunctionType)functionType
                               bitcodeData:(nullable NSData *)bitcodeData
                                    irKind:(nvd_shader_ir_kind_t)irKind
{
    if (!device || !name)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _name = [name copy];
    _functionType = functionType;
    _bitcodeData = [bitcodeData copy];
    _irKind = irKind;
    return self;
}

- (id<MTLDevice>)device { return _nvdDevice; }
- (NSString *)name { return _name; }
- (MTLFunctionType)functionType { return _functionType; }
- (nullable NSData *)bitcodeData { return _bitcodeData; }
- (NSArray<MTLVertexAttribute *> *)vertexAttributes { return @[]; }
- (NSArray<MTLAttribute *> *)stageInputAttributes { return @[]; }
- (NSDictionary<NSString *, MTLFunctionConstant *> *)functionConstantsDictionary { return @{}; }

@end

#pragma mark - NVDMTLLibrary

@implementation NVDMTLLibrary {
    NVDMTLDevice *_nvdDevice;
    NSDictionary<NSString *, NSData *> *_functions;
    nvd_shader_ir_kind_t _irKind;
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                 functions:(NSDictionary<NSString *, NSData *> *)functions
                                    irKind:(nvd_shader_ir_kind_t)irKind
{
    if (!device)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _functions = [functions copy] ?: @{};
    _irKind = irKind;
    return self;
}

- (id<MTLDevice>)device { return _nvdDevice; }

- (NSArray<NSString *> *)functionNames
{
    return [_functions allKeys];
}

- (nullable id<MTLFunction>)newFunctionWithName:(NSString *)functionName
{
    if (!functionName)
        return nil;
    NSData *bc = _functions[functionName];
    if (!bc)
        return nil;
    MTLFunctionType type = MTLFunctionTypeKernel;
    if (_irKind == NVD_SHADER_IR_AIR) {
        nvd_air_module_t *module = nvd_air_parse(bc.bytes, bc.length, NULL, 0);
        if (module) {
            int entry = nvd_air_find_kernel(module, functionName.UTF8String);
            uint32_t stage = entry >= 0 ? nvd_air_shader_stage(module, (uint32_t)entry) : UINT32_MAX;
            nvd_air_free(module);
            if (stage == UINT32_MAX) return nil;
            type = stage == 1 ? MTLFunctionTypeVertex : stage == 2 ? MTLFunctionTypeFragment : MTLFunctionTypeKernel;
        }
        /* Preserve invalid offline AIR for the pipeline compiler to return
         * its precise parse diagnostic (the existing corruption regression). */
    }
    return [[NVDMTLFunction alloc] initWithNVDDevice:_nvdDevice
                                                name:functionName
                                        functionType:type
                                         bitcodeData:bc
                                              irKind:_irKind];
}

- (nullable id<MTLFunction>)newFunctionWithName:(NSString *)name
                                 constantValues:(MTLFunctionConstantValues *)constantValues
                                          error:(NSError *__autoreleasing _Nullable *)error
{
    (void)constantValues;
    id<MTLFunction> fn = [self newFunctionWithName:name];
    if (!fn && error) {
        *error = [NSError errorWithDomain:@"org.nvdriver.NVDMetal"
                                     code:3
                                 userInfo:@{ NSLocalizedDescriptionKey : @"Function not found in NVDMTLLibrary" }];
    }
    return fn;
}

@end

#pragma mark - NVDMTLComputePipelineState

@implementation NVDMTLComputePipelineState {
    NVDMTLDevice *_nvdDevice;
    nvd_shader_t *_backendShader;
    nvd_shader_info_t _info;
    NSData *_sassData;
    NSString *_label;
}

@synthesize backendShader = _backendShader;
@synthesize sassData = _sassData;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                             backendShader:(nvd_shader_t *)shader
                                shaderInfo:(const nvd_shader_info_t *)info
                                     label:(nullable NSString *)label
{
    if (!device || !shader || !info)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _backendShader = shader;
    _info = *info;
    _label = [label copy];

    nvd_backend_t *backend = device.backend;
    if (backend && backend->ops && backend->ops->shader_sass_bytes) {
        size_t sz = 0;
        const void *code = backend->ops->shader_sass_bytes(backend, shader, &sz);
        if (code && sz > 0) {
            _sassData = [NSData dataWithBytes:code length:sz];
        }
    }
    return self;
}

- (void)dealloc
{
    if (_backendShader && _nvdDevice && _nvdDevice.backend) {
        _nvdDevice.backend->ops->shader_destroy(_nvdDevice.backend, _backendShader);
    }
    _backendShader = NULL;
}

- (id<MTLDevice>)device { return _nvdDevice; }
- (nullable NSString *)label { return _label; }

- (NSUInteger)maxTotalThreadsPerThreadgroup
{
    return _info.max_total_threads_per_threadgroup ? _info.max_total_threads_per_threadgroup : 1024;
}

- (NSUInteger)threadExecutionWidth
{
    return _info.thread_execution_width ? _info.thread_execution_width : 32;
}

- (NSUInteger)staticThreadgroupMemoryLength
{
    return _info.static_threadgroup_memory_length;
}

- (BOOL)supportIndirectCommandBuffers
{
    return NO;
}

- (NSUInteger)sassSize
{
    return _sassData ? _sassData.length : _info.sass_size;
}

- (uint32_t)gprCount
{
    return _info.num_gprs;
}

- (uint32_t)instructionCount
{
    return _info.num_instrs;
}

- (uint32_t)barrierCount
{
    return _info.num_barriers;
}

- (uint32_t)bufferBindingMask
{
    return _info.buffer_binding_mask;
}

- (uint32_t)smVersion
{
    return _info.sm_version;
}

@end

static BOOL stencilLeavesColorOnlyPass(MTLStencilDescriptor *stencil)
{
    return !stencil || (stencil.stencilCompareFunction == MTLCompareFunctionAlways &&
        stencil.stencilFailureOperation == MTLStencilOperationKeep &&
        stencil.depthFailureOperation == MTLStencilOperationKeep &&
        stencil.depthStencilPassOperation == MTLStencilOperationKeep);
}

@implementation NVDMTLDepthStencilState {
    NVDMTLDevice *_device;
    NSString *_label;
}
- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                            descriptor:(MTLDepthStencilDescriptor *)descriptor
{
    self = [super init];
    if (!self || !device || !descriptor || descriptor.depthWriteEnabled ||
        descriptor.depthCompareFunction != MTLCompareFunctionAlways ||
        !stencilLeavesColorOnlyPass(descriptor.frontFaceStencil) ||
        !stencilLeavesColorOnlyPass(descriptor.backFaceStencil))
        return nil;
    _device = device;
    _label = [descriptor.label copy];
    return self;
}
- (id<MTLDevice>)device { return _device; }
- (NSString *)label { return _label; }
@end

@implementation NVDMTLRenderPipelineState {
    NVDMTLDevice *_device;
    NSString *_label;
    nvd_shader_t *_vertexShader, *_fragmentShader;
    MTLPixelFormat _pixelFormat;
    BOOL _premultipliedAlpha;
}
@synthesize vertexShader = _vertexShader;
@synthesize fragmentShader = _fragmentShader;
@synthesize pixelFormat = _pixelFormat;
@synthesize premultipliedAlpha = _premultipliedAlpha;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLRenderPipelineDescriptor *)d
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    self = [super init];
    if (!self) return nil;
    _device = device;
    NSString *failure = nil;
    MTLRenderPipelineColorAttachmentDescriptor *color = d.colorAttachments[0];
    if (!device || !d || ![d.vertexFunction respondsToSelector:@selector(bitcodeData)] ||
        ![d.fragmentFunction respondsToSelector:@selector(bitcodeData)] ||
        d.vertexFunction.device != device || d.fragmentFunction.device != device ||
        d.vertexFunction.functionType != MTLFunctionTypeVertex || d.fragmentFunction.functionType != MTLFunctionTypeFragment)
        failure = [NSString stringWithFormat:@"A vertex and fragment function from this NVDMetal device are required (VS=%@ type=%lu FS=%@ type=%lu owner=%d/%d)",
            NSStringFromClass(d.vertexFunction.class), (unsigned long)d.vertexFunction.functionType,
            NSStringFromClass(d.fragmentFunction.class), (unsigned long)d.fragmentFunction.functionType,
            d.vertexFunction.device == device, d.fragmentFunction.device == device];
    else if (d.rasterSampleCount != 1 || d.depthAttachmentPixelFormat != MTLPixelFormatInvalid ||
        d.stencilAttachmentPixelFormat != MTLPixelFormatInvalid || color.writeMask != MTLColorWriteMaskAll ||
        (color.pixelFormat != MTLPixelFormatRGBA8Unorm && color.pixelFormat != MTLPixelFormatBGRA8Unorm))
        failure = @"Graphics requires one single-sample RGBA8/BGRA8 target with all color channels enabled and no depth or stencil";
    else if (color.blendingEnabled &&
        (color.rgbBlendOperation != MTLBlendOperationAdd || color.alphaBlendOperation != MTLBlendOperationAdd ||
         color.sourceRGBBlendFactor != MTLBlendFactorOne || color.sourceAlphaBlendFactor != MTLBlendFactorOne ||
         color.destinationRGBBlendFactor != MTLBlendFactorOneMinusSourceAlpha ||
         color.destinationAlphaBlendFactor != MTLBlendFactorOneMinusSourceAlpha))
        failure = @"The supported blend equation is premultiplied source-over";
    for (unsigned i = 1; !failure && i < 8; i++)
        if (d.colorAttachments[i].pixelFormat != MTLPixelFormatInvalid) failure = @"Multiple render targets are unsupported";
    for (unsigned i = 0; !failure && i < 31; i++)
        if (d.vertexDescriptor.attributes[i].format != MTLVertexFormatInvalid) failure = @"Use vertex_id with buffer inputs; stage_in vertex formats are unsupported";
    if (!failure) {
        _label = [d.label copy]; _pixelFormat = d.colorAttachments[0].pixelFormat;
        _premultipliedAlpha = color.blendingEnabled;
        for (unsigned stage = 1; stage <= 2; stage++) {
            id<MTLFunction> fn = stage == 1 ? d.vertexFunction : d.fragmentFunction;
            NSData *air = [(id)fn bitcodeData];
            nvd_shader_ir_kind_t kind = [fn isKindOfClass:[NVDMTLFunction class]] ? [(NVDMTLFunction *)fn irKind] : NVD_SHADER_IR_AIR;
            nvd_shader_compile_req_t req = { .ir_kind = kind, .entry_name = fn.name.UTF8String,
                .ir_bytes = air.bytes, .ir_size = air.length, .stage = stage };
            nvd_shader_info_t info = {0}; char message[512] = {0};
            nvd_shader_t *shader = device.backend->ops->shader_compile(device.backend, &req, &info, message, sizeof(message));
            if (!shader) { failure = @(message[0] ? message : "Graphics compilation failed"); break; }
            if (stage == 1) _vertexShader = shader; else _fragmentShader = shader;
        }
    }
    if (failure) {
        if (error) *error = [NSError errorWithDomain:@"org.nvdriver.NVDMetal" code:4
            userInfo:@{NSLocalizedDescriptionKey: failure}];
        return nil;
    }
    return self;
}
- (void)dealloc {
    if (_vertexShader) _device.backend->ops->shader_destroy(_device.backend, _vertexShader);
    if (_fragmentShader) _device.backend->ops->shader_destroy(_device.backend, _fragmentShader);
}
- (id<MTLDevice>)device { return _device; }
- (NSString *)label { return _label; }
- (NSUInteger)maxTotalThreadsPerThreadgroup { return 0; }
- (BOOL)supportIndirectCommandBuffers { return NO; }
@end
