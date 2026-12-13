/* SPDX-License-Identifier: MIT
 *
 * NVDMTLLibrary, NVDMTLFunction, and NVDMTLComputePipelineState.
 */

#import "NVDMTLPrivate.h"
#include "nvd_air.h"
#include "nvd_pushbuf.h"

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

@implementation NVDMTLDepthStencilState {
    NVDMTLDevice *_device;
    NSString *_label;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                            descriptor:(MTLDepthStencilDescriptor *)descriptor
{
    if (!device || !descriptor)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _device = device;
    _label = [descriptor.label copy];
    _depthWriteEnabled = descriptor.depthWriteEnabled;
    _depthCompareFunction = descriptor.depthCompareFunction;
    // MTLDepthStencil.h exposes mutable, independently configurable faces.
    _frontFaceStencil = [descriptor.frontFaceStencil copy];
    _backFaceStencil = [descriptor.backFaceStencil copy];
    return self;
}
- (id<MTLDevice>)device { return _device; }
- (NSString *)label { return _label; }
// Direct binding only, as for NVDMTLSamplerState.
- (MTLResourceID)gpuResourceID { return (MTLResourceID){0}; }
@end

// Metal.framework/Headers/MTLVertexDescriptor.h. Normalized components
// reach the shader as floats. Integer formats preserve their integer bits.
static nvd_vertex_format_t vertexFormat(MTLVertexFormat format)
{
#define VECTOR(name, suffix, width, kind) \
    case MTLVertexFormat##name##suffix: return (nvd_vertex_format_t){width, 1, kind, false}; \
    case MTLVertexFormat##name##2##suffix: return (nvd_vertex_format_t){width, 2, kind, false}; \
    case MTLVertexFormat##name##3##suffix: return (nvd_vertex_format_t){width, 3, kind, false}; \
    case MTLVertexFormat##name##4##suffix: return (nvd_vertex_format_t){width, 4, kind, false}
    switch (format) {
        VECTOR(Float, , 32, NVD_VERTEX_FLOAT);
        VECTOR(Half, , 16, NVD_VERTEX_FLOAT);
        VECTOR(Int, , 32, NVD_VERTEX_SINT);
        VECTOR(UInt, , 32, NVD_VERTEX_UINT);
        VECTOR(Short, , 16, NVD_VERTEX_SINT);
        VECTOR(UShort, , 16, NVD_VERTEX_UINT);
        VECTOR(Char, , 8, NVD_VERTEX_SINT);
        VECTOR(UChar, , 8, NVD_VERTEX_UINT);
        VECTOR(Short, Normalized, 16, NVD_VERTEX_SNORM);
        VECTOR(UShort, Normalized, 16, NVD_VERTEX_UNORM);
        VECTOR(Char, Normalized, 8, NVD_VERTEX_SNORM);
        VECTOR(UChar, Normalized, 8, NVD_VERTEX_UNORM);
        case MTLVertexFormatUChar4Normalized_BGRA: return (nvd_vertex_format_t){8, 4, NVD_VERTEX_UNORM, true};
        case MTLVertexFormatInt1010102Normalized: return (nvd_vertex_format_t){10, 4, NVD_VERTEX_SNORM, false};
        case MTLVertexFormatUInt1010102Normalized: return (nvd_vertex_format_t){10, 4, NVD_VERTEX_UNORM, false};
        default: return (nvd_vertex_format_t){0};
    }
#undef VECTOR
}

static NSString *vertexLayout(MTLVertexDescriptor *descriptor, const nvd_shader_info_t *info,
                              nvd_vertex_layout_t *layout)
{
    for (unsigned i = 0; i < NVD_MAX_BUFFER_BINDINGS; i++) {
        MTLVertexAttributeDescriptor *a = descriptor.attributes[i];
        if (a.format == MTLVertexFormatInvalid) continue;
        nvd_vertex_format_t fmt = vertexFormat(a.format);
        if (!fmt.bits || a.bufferIndex >= NVD_MAX_BUFFER_BINDINGS)
            return [NSString stringWithFormat:@"Invalid vertex format or buffer index for attribute %u", i];
        if (!(info->vertex_attributes & (1u << i))) continue;
        bool floating = fmt.type != NVD_VERTEX_UINT && fmt.type != NVD_VERTEX_SINT;
        if (floating != !!(info->float_attributes & (1u << i)))
            return [NSString stringWithFormat:@"Vertex format does not match attribute %u", i];
        MTLVertexBufferLayoutDescriptor *s = descriptor.layouts[a.bufferIndex];
        BOOL instanced = s.stepFunction == MTLVertexStepFunctionPerInstance;
        BOOL constant = s.stepFunction == MTLVertexStepFunctionConstant;
        if ((!constant && (!s.stride || (instanced ? (!s.stepRate || s.stepRate > UINT32_MAX) :
                (s.stepFunction != MTLVertexStepFunctionPerVertex || s.stepRate != 1)))) ||
            !nvd_vertex_attribute(layout, i, (unsigned)a.bufferIndex, a.offset, constant ? 0 : s.stride,
                                  instanced, instanced ? (uint32_t)s.stepRate : 1, fmt))
            return [NSString stringWithFormat:@"Invalid vertex layout for attribute %u", i];
    }
    if (info->vertex_attributes != layout->attribute_mask)
        return @"Vertex descriptor is missing required stage_in attributes";
    return nil;
}

// MTLPixelFormat.h groups the depth and stencil aspects. NVDMTLDevice
// advertises no Depth24Stencil8 support. Actual textures are checked at pass creation.
static BOOL validDepthStencilFormats(MTLPixelFormat depth, MTLPixelFormat stencil)
{
    return (depth == MTLPixelFormatInvalid || depth == MTLPixelFormatDepth16Unorm ||
            depth == MTLPixelFormatDepth32Float || depth == MTLPixelFormatDepth32Float_Stencil8) &&
           (stencil == MTLPixelFormatInvalid || stencil == MTLPixelFormatStencil8 ||
            stencil == MTLPixelFormatX32_Stencil8 || stencil == MTLPixelFormatDepth32Float_Stencil8);
}

@implementation NVDMTLRenderPipelineState {
    NVDMTLDevice *_device;
    NSString *_label;
    nvd_shader_t *_vertexShader, *_fragmentShader;
    MTLPixelFormat _pixelFormat;
    BOOL _premultipliedAlpha;
    nvd_vertex_layout_t _vertexLayout;
}
@synthesize vertexShader = _vertexShader;
@synthesize fragmentShader = _fragmentShader;
@synthesize pixelFormat = _pixelFormat;
@synthesize premultipliedAlpha = _premultipliedAlpha;
@synthesize vertexLayout = _vertexLayout;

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
    else if (d.rasterSampleCount != 1 || color.writeMask != MTLColorWriteMaskAll ||
        !nvd_nil_color_target(color.pixelFormat))
        failure = @"Graphics requires one supported single-sample color target with all color channels enabled";
    else if (!validDepthStencilFormats(d.depthAttachmentPixelFormat, d.stencilAttachmentPixelFormat))
        failure = @"Invalid or unsupported depth or stencil pixel format";
    else if (color.blendingEnabled &&
        (color.rgbBlendOperation != MTLBlendOperationAdd || color.alphaBlendOperation != MTLBlendOperationAdd ||
         color.sourceRGBBlendFactor != MTLBlendFactorOne || color.sourceAlphaBlendFactor != MTLBlendFactorOne ||
         color.destinationRGBBlendFactor != MTLBlendFactorOneMinusSourceAlpha ||
         color.destinationAlphaBlendFactor != MTLBlendFactorOneMinusSourceAlpha))
        failure = @"The supported blend equation is premultiplied source-over";
    for (unsigned i = 1; !failure && i < 8; i++)
        if (d.colorAttachments[i].pixelFormat != MTLPixelFormatInvalid) failure = @"Multiple render targets are unsupported";
    if (!failure) {
        _label = [d.label copy]; _pixelFormat = d.colorAttachments[0].pixelFormat;
        _depthAttachmentPixelFormat = d.depthAttachmentPixelFormat;
        _stencilAttachmentPixelFormat = d.stencilAttachmentPixelFormat;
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
            if (stage == 1) {
                _vertexShader = shader;
                failure = vertexLayout(d.vertexDescriptor, &info, &_vertexLayout);
                if (failure) break;
            } else _fragmentShader = shader;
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
