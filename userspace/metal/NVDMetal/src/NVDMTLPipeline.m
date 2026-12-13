/* SPDX-License-Identifier: MIT
 *
 * NVDMTLLibrary, NVDMTLFunction, NVDMTLComputePipelineState,
 * NVDMTLRenderPipelineState, NVDMTLDepthStencilState, pipeline reflection,
 * function constants & linked functions specialization, stitched libraries,
 * NVDMTLVisibleFunctionTable, and NVDMTLDynamicLibrary.
 */

#import "NVDMTLPrivate.h"
#import <CommonCrypto/CommonDigest.h>
#import <objc/message.h>
#import <objc/runtime.h>
#include "nvd_air.h"
#include "nvd_pushbuf.h"

#include <stdlib.h>
#include <string.h>

static NSError *
nvdPipelineError(NSErrorDomain domain, NSInteger code, NSString *message)
{
    return [NSError errorWithDomain:domain ?: @"org.nvdriver.NVDMetal"
                               code:code
                           userInfo:@{ NSLocalizedDescriptionKey : message ?: @"NVDMetal pipeline error" }];
}

/* --------------------------------------------------------------------------
 * Apple Metal.framework SPI protocols for bitcode & function constants.
 * Reference: BSD-3-Clause ref-lzhoang-nvdriver NVMTLPipeline.mm:93-235 and
 * Metal.framework _MTLFunctionInternal / MTLFunctionConstantValuesInternal.
 * -------------------------------------------------------------------------- */

@protocol NVDMTLFunctionSPI <NSObject>
@optional
- (nullable id)bitcodeData;
- (nullable id)functionConstantValues;
- (nullable id)functionConstants;
- (nullable NSString *)unspecializedName;
- (nullable id)reflectionData;
@end

@protocol NVDMTLFunctionConstantValuesSPI <NSObject>
@optional
- (nullable NSArray *)newIndexedConstantArray;
- (nullable NSArray *)newNamedConstantArray;
@end

@protocol NVDMTLConstantValueEntrySPI <NSObject>
@optional
- (NSUInteger)index;
- (nullable NSString *)name;
- (MTLDataType)dataType;
- (nullable const void *)data;
@end

@protocol NVDMTLLibraryDataSPI <NSObject>
@optional
- (nullable id)libraryDataContents;
@end

static NSData *_Nullable
nvdCopyDataOrDispatchData(id _Nullable obj)
{
    if (!obj)
        return nil;
    if ([obj isKindOfClass:[NSData class]])
        return (NSData *)obj;
    dispatch_data_t dd = (dispatch_data_t)obj;
    size_t total = dispatch_data_get_size(dd);
    if (total == 0)
        return nil;
    NSMutableData *buf = [NSMutableData dataWithCapacity:total];
    dispatch_data_apply(dd, ^bool(dispatch_data_t region, size_t offset, const void *ptr, size_t sz) {
        (void)region;
        (void)offset;
        [buf appendBytes:ptr length:sz];
        return true;
    });
    return buf;
}

NSData *_Nullable
nvdExtractFunctionBitcode(id<MTLFunction> fn)
{
    if (!fn)
        return nil;
    if ([fn isKindOfClass:[NVDMTLFunction class]])
        return [(NVDMTLFunction *)fn bitcodeData];
    if ([fn respondsToSelector:@selector(bitcodeData)]) {
        id raw = [(id<NVDMTLFunctionSPI>)fn bitcodeData];
        return nvdCopyDataOrDispatchData(raw);
    }
    return nil;
}

NSString *_Nullable
nvdFunctionSymbolName(id<MTLFunction> fn)
{
    if (!fn)
        return nil;
    if ([fn isKindOfClass:[NVDMTLFunction class]]) {
        NSString *sym = [(NVDMTLFunction *)fn symbolName];
        return sym.length ? sym : fn.name;
    }
    if ([fn respondsToSelector:@selector(unspecializedName)]) {
        NSString *uns = [(id<NVDMTLFunctionSPI>)fn unspecializedName];
        if (uns.length)
            return uns;
    }
    return fn.name;
}

static uint32_t
nvdFunctionConstantByteSize(MTLDataType dt)
{
    switch (dt) {
    case MTLDataTypeBool:
    case MTLDataTypeChar:
    case MTLDataTypeUChar:
        return 1U;
    case MTLDataTypeBool2:
    case MTLDataTypeChar2:
    case MTLDataTypeUChar2:
    case MTLDataTypeShort:
    case MTLDataTypeUShort:
    case MTLDataTypeHalf:
        return 2U;
    case MTLDataTypeBool3:
    case MTLDataTypeChar3:
    case MTLDataTypeUChar3:
        return 3U;
    case MTLDataTypeBool4:
    case MTLDataTypeChar4:
    case MTLDataTypeUChar4:
    case MTLDataTypeShort2:
    case MTLDataTypeUShort2:
    case MTLDataTypeHalf2:
    case MTLDataTypeInt:
    case MTLDataTypeUInt:
    case MTLDataTypeFloat:
        return 4U;
    case MTLDataTypeShort3:
    case MTLDataTypeUShort3:
    case MTLDataTypeHalf3:
        return 6U;
    case MTLDataTypeShort4:
    case MTLDataTypeUShort4:
    case MTLDataTypeHalf4:
    case MTLDataTypeInt2:
    case MTLDataTypeUInt2:
    case MTLDataTypeFloat2:
    case MTLDataTypeLong:
    case MTLDataTypeULong:
        return 8U;
    case MTLDataTypeInt3:
    case MTLDataTypeUInt3:
    case MTLDataTypeFloat3:
        return 12U;
    case MTLDataTypeInt4:
    case MTLDataTypeUInt4:
    case MTLDataTypeFloat4:
    case MTLDataTypeLong2:
    case MTLDataTypeULong2:
        return 16U;
    default:
        return 4U;
    }
}

static MTLFunctionConstantValues *_Nullable
nvdFunctionConstantValuesForFunction(id<MTLFunction> fn)
{
    if (!fn)
        return nil;
    if ([fn isKindOfClass:[NVDMTLFunction class]])
        return [(NVDMTLFunction *)fn constantValues];
    if ([fn respondsToSelector:@selector(functionConstantValues)]) {
        id v = [(id<NVDMTLFunctionSPI>)fn functionConstantValues];
        if ([v isKindOfClass:[MTLFunctionConstantValues class]])
            return (MTLFunctionConstantValues *)v;
    }
    if ([fn respondsToSelector:@selector(functionConstants)]) {
        id v = [(id<NVDMTLFunctionSPI>)fn functionConstants];
        if ([v isKindOfClass:[MTLFunctionConstantValues class]])
            return (MTLFunctionConstantValues *)v;
    }
    return nil;
}

/* Extracts both indexed and named constants from MTLFunctionConstantValues via
 * Apple's newIndexedConstantArray / newNamedConstantArray SPI. Returns an array
 * of NSData byte payloads whose i-th element corresponds to outIndices[i]. */
NSArray<NSData *> *
nvdExtractFunctionConstantEntries(id<MTLFunction> fn,
                                  uint32_t *_Nullable outIndices,
                                  size_t maxEntries,
                                  size_t *_Nullable outCount)
{
    if (outCount)
        *outCount = 0;
    MTLFunctionConstantValues *cv = nvdFunctionConstantValuesForFunction(fn);
    if (!cv)
        return @[];

    NSMutableArray<NSData *> *payloads = [NSMutableArray array];
    NSMutableIndexSet *seenIndices = [NSMutableIndexSet indexSet];
    size_t count = 0;
    id<NVDMTLFunctionConstantValuesSPI> spi = (id<NVDMTLFunctionConstantValuesSPI>)cv;

    if ([cv respondsToSelector:@selector(newIndexedConstantArray)]) {
        NSArray *indexed = [spi newIndexedConstantArray];
        for (id item in indexed) {
            if (![item respondsToSelector:@selector(index)] ||
                ![item respondsToSelector:@selector(dataType)] ||
                ![item respondsToSelector:@selector(data)])
                continue;
            id<NVDMTLConstantValueEntrySPI> entry = (id<NVDMTLConstantValueEntrySPI>)item;
            const void *ptr = [entry data];
            if (!ptr)
                continue;
            NSUInteger idx = [entry index];
            if (idx > UINT32_MAX || [seenIndices containsIndex:idx])
                continue;
            uint32_t sz = nvdFunctionConstantByteSize([entry dataType]);
            if (outIndices && count < maxEntries)
                outIndices[count] = (uint32_t)idx;
            [payloads addObject:[NSData dataWithBytes:ptr length:sz]];
            [seenIndices addIndex:idx];
            count++;
        }
    }

    if ([cv respondsToSelector:@selector(newNamedConstantArray)] &&
        [fn respondsToSelector:@selector(functionConstantsDictionary)]) {
        NSDictionary<NSString *, MTLFunctionConstant *> *dict = [fn functionConstantsDictionary];
        NSArray *named = [spi newNamedConstantArray];
        for (id item in named) {
            if (![item respondsToSelector:@selector(name)] ||
                ![item respondsToSelector:@selector(dataType)] ||
                ![item respondsToSelector:@selector(data)])
                continue;
            id<NVDMTLConstantValueEntrySPI> entry = (id<NVDMTLConstantValueEntrySPI>)item;
            NSString *cname = [entry name];
            const void *ptr = [entry data];
            MTLFunctionConstant *meta = cname ? dict[cname] : nil;
            if (!meta || !ptr)
                continue;
            NSUInteger idx = meta.index;
            if (idx > UINT32_MAX || [seenIndices containsIndex:idx])
                continue;
            uint32_t sz = nvdFunctionConstantByteSize([entry dataType]);
            if (outIndices && count < maxEntries)
                outIndices[count] = (uint32_t)idx;
            [payloads addObject:[NSData dataWithBytes:ptr length:sz]];
            [seenIndices addIndex:idx];
            count++;
        }
    }

    if (outCount)
        *outCount = count;
    return payloads;
}

static uint64_t
nvdStableFunctionId(id<MTLFunction> fn)
{
    NSData *bc = nvdExtractFunctionBitcode(fn);
    NSString *name = fn.name ?: @"";
    unsigned char digest[CC_SHA256_DIGEST_LENGTH];
    CC_SHA256_CTX ctx;
    CC_SHA256_Init(&ctx);
    uint64_t ftype = (uint64_t)fn.functionType;
    CC_SHA256_Update(&ctx, &ftype, sizeof(ftype));
    const char *utf8 = name.UTF8String ?: "";
    CC_SHA256_Update(&ctx, utf8, (CC_LONG)strlen(utf8));
    if (bc.length > 0 && bc.length <= UINT32_MAX)
        CC_SHA256_Update(&ctx, bc.bytes, (CC_LONG)bc.length);
    CC_SHA256_Final(digest, &ctx);
    uint64_t fid = 0;
    memcpy(&fid, digest, sizeof(fid));
    return fid ? fid : 1ULL;
}

#pragma mark - NVDMTLFunction

@implementation NVDMTLFunction {
    NVDMTLDevice *_nvdDevice;
    NSString *_name;
    NSString *_symbolName;
    MTLFunctionType _functionType;
    NSData *_bitcodeData;
    nvd_shader_ir_kind_t _irKind;
    MTLFunctionConstantValues *_constantValues;
    NSArray<id<MTLFunction>> *_stitchedDependencies;
}

@synthesize irKind = _irKind;
@synthesize symbolName = _symbolName;
@synthesize constantValues = _constantValues;
@synthesize stitchedDependencies = _stitchedDependencies;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                      name:(NSString *)name
                              functionType:(MTLFunctionType)functionType
                               bitcodeData:(nullable NSData *)bitcodeData
                                    irKind:(nvd_shader_ir_kind_t)irKind
{
    return [self initWithNVDDevice:device
                              name:name
                        symbolName:name
                      functionType:functionType
                       bitcodeData:bitcodeData
                            irKind:irKind
                    constantValues:nil
              stitchedDependencies:nil];
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                                      name:(NSString *)name
                                symbolName:(nullable NSString *)symbolName
                              functionType:(MTLFunctionType)functionType
                               bitcodeData:(nullable NSData *)bitcodeData
                                    irKind:(nvd_shader_ir_kind_t)irKind
                            constantValues:(nullable MTLFunctionConstantValues *)constantValues
                      stitchedDependencies:(nullable NSArray<id<MTLFunction>> *)dependencies
{
    if (!device || !name)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _name = [name copy];
    _symbolName = symbolName.length ? [symbolName copy] : [name copy];
    _functionType = functionType;
    _bitcodeData = [bitcodeData copy];
    _irKind = irKind;
    _constantValues = [constantValues copy];
    _stitchedDependencies = [dependencies copy];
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
    NSDictionary<NSString *, NVDMTLFunction *> *_stitchedFunctions;
    nvd_shader_ir_kind_t _irKind;
}

@synthesize functionBitcodeMap = _functions;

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
    _stitchedFunctions = @{};
    _irKind = irKind;
    return self;
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                        stitchedFunctions:(NSDictionary<NSString *, NVDMTLFunction *> *)stitchedFunctions
{
    if (!device)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _stitchedFunctions = [stitchedFunctions copy] ?: @{};
    NSMutableDictionary<NSString *, NSData *> *bcMap = [NSMutableDictionary dictionaryWithCapacity:_stitchedFunctions.count];
    for (NSString *k in _stitchedFunctions) {
        NSData *bc = _stitchedFunctions[k].bitcodeData;
        if (bc)
            bcMap[k] = bc;
    }
    _functions = [bcMap copy];
    _irKind = NVD_SHADER_IR_AIR;
    return self;
}

- (id<MTLDevice>)device { return _nvdDevice; }
- (MTLLibraryType)type { return MTLLibraryTypeExecutable; }
- (nullable NSString *)installName { return nil; }

- (NSArray<NSString *> *)functionNames
{
    if (_stitchedFunctions.count > 0)
        return [_stitchedFunctions allKeys];
    return [_functions allKeys];
}

- (nullable id<MTLFunction>)newFunctionWithName:(NSString *)functionName
{
    if (!functionName)
        return nil;
    NVDMTLFunction *stitched = _stitchedFunctions[functionName];
    if (stitched)
        return stitched;
    NSData *bc = _functions[functionName];
    if (!bc)
        return nil;
    MTLFunctionType type = MTLFunctionTypeKernel;
    if (_irKind == NVD_SHADER_IR_AIR) {
        nvd_air_module_t *module = nvd_air_parse(bc.bytes, bc.length, NULL, 0);
        if (module) {
            int entry = nvd_air_find_kernel(module, functionName.UTF8String);
            if (entry < 0 && nvd_air_kernel_count(module) == 0) {
                /* Visible helper function (no !air.kernel entry, e.g. read_f / write_f / stitched node). */
                nvd_air_free(module);
                return [[NVDMTLFunction alloc] initWithNVDDevice:_nvdDevice
                                                            name:functionName
                                                      symbolName:functionName
                                                    functionType:MTLFunctionTypeVisible
                                                     bitcodeData:bc
                                                          irKind:_irKind
                                                  constantValues:nil
                                            stitchedDependencies:nil];
            }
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
    NVDMTLFunction *base = (NVDMTLFunction *)[self newFunctionWithName:name];
    if (!base) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 3, @"Function not found in NVDMTLLibrary");
        return nil;
    }
    if (!constantValues)
        return base;
    return [[NVDMTLFunction alloc] initWithNVDDevice:_nvdDevice
                                                name:base.name
                                          symbolName:base.symbolName
                                        functionType:base.functionType
                                         bitcodeData:base.bitcodeData
                                              irKind:base.irKind
                                      constantValues:constantValues
                                stitchedDependencies:base.stitchedDependencies];
}

- (void)newFunctionWithName:(NSString *)name
             constantValues:(MTLFunctionConstantValues *)constantValues
          completionHandler:(void (^)(id<MTLFunction> _Nullable, NSError * _Nullable))completionHandler
{
    NSError *err = nil;
    id<MTLFunction> fn = [self newFunctionWithName:name constantValues:constantValues error:&err];
    if (completionHandler)
        completionHandler(fn, err);
}

- (nullable id<MTLFunction>)newFunctionWithDescriptor:(MTLFunctionDescriptor *)descriptor
                                                error:(NSError *__autoreleasing _Nullable *)error
{
    if (!descriptor || !descriptor.name.length) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 3, @"Missing function name in MTLFunctionDescriptor");
        return nil;
    }
    NVDMTLFunction *base = (NVDMTLFunction *)[self newFunctionWithName:descriptor.name];
    if (!base) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 3,
                                      [NSString stringWithFormat:@"Function '%@' not found in NVDMTLLibrary", descriptor.name]);
        return nil;
    }
    NSString *outName = descriptor.specializedName.length ? descriptor.specializedName : base.name;
    MTLFunctionConstantValues *cv = descriptor.constantValues ?: base.constantValues;
    return [[NVDMTLFunction alloc] initWithNVDDevice:_nvdDevice
                                                name:outName
                                          symbolName:base.symbolName
                                        functionType:base.functionType
                                         bitcodeData:base.bitcodeData
                                              irKind:base.irKind
                                      constantValues:cv
                                stitchedDependencies:base.stitchedDependencies];
}

- (void)newFunctionWithDescriptor:(MTLFunctionDescriptor *)descriptor
                completionHandler:(void (^)(id<MTLFunction> _Nullable, NSError * _Nullable))completionHandler
{
    NSError *err = nil;
    id<MTLFunction> fn = [self newFunctionWithDescriptor:descriptor error:&err];
    if (completionHandler)
        completionHandler(fn, err);
}

@end

#pragma mark - Pipeline Reflection

#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Wdeprecated-declarations"
#pragma clang diagnostic ignored "-Wdeprecated-implementations"

@interface NVDMTLReflectionStructType : MTLStructType
@end

@implementation NVDMTLReflectionStructType
- (MTLDataType)dataType { return MTLDataTypeStruct; }
- (NSArray<MTLStructMember *> *)members { return @[]; }
- (nullable MTLStructMember *)memberByName:(NSString *)name { (void)name; return nil; }
@end

@interface NVDMTLReflectionPointerType : MTLPointerType
- (instancetype)initWithElementType:(MTLDataType)elementType
                             access:(MTLBindingAccess)access
                          alignment:(NSUInteger)alignment
                           dataSize:(NSUInteger)dataSize
                   isConstantBuffer:(BOOL)isConstantBuffer;
@end

@implementation NVDMTLReflectionPointerType {
    MTLDataType _elementType;
    MTLBindingAccess _access;
    NSUInteger _alignment;
    NSUInteger _dataSize;
    BOOL _isConstantBuffer;
    NVDMTLReflectionStructType *_elemStruct;
}

- (instancetype)initWithElementType:(MTLDataType)elementType
                             access:(MTLBindingAccess)access
                          alignment:(NSUInteger)alignment
                           dataSize:(NSUInteger)dataSize
                   isConstantBuffer:(BOOL)isConstantBuffer
{
    self = [super init];
    if (!self) return nil;
    _elementType = elementType;
    _access = access;
    _alignment = alignment ? alignment : 1;
    _dataSize = dataSize;
    _isConstantBuffer = isConstantBuffer;
    if (elementType == MTLDataTypeStruct)
        _elemStruct = [[NVDMTLReflectionStructType alloc] init];
    return self;
}

- (MTLDataType)dataType { return MTLDataTypePointer; }
- (MTLDataType)elementType { return _elementType; }
- (MTLBindingAccess)access { return _access; }
- (NSUInteger)alignment { return _alignment; }
- (NSUInteger)dataSize { return _dataSize; }
- (BOOL)elementIsArgumentBuffer { return NO; }
- (BOOL)isConstantBuffer { return _isConstantBuffer; }
- (nullable MTLStructType *)elementStructType { return _elemStruct; }
- (nullable MTLArrayType *)elementArrayType { return nil; }
- (nullable MTLType *)elementTypeDescription { return _elemStruct; }
@end

@interface NVDMTLReflectionTextureReferenceType : MTLTextureReferenceType
- (instancetype)initWithAccess:(MTLBindingAccess)access
                   textureType:(MTLTextureType)textureType
               textureDataType:(MTLDataType)textureDataType
                isDepthTexture:(BOOL)isDepthTexture;
@end

@implementation NVDMTLReflectionTextureReferenceType {
    MTLBindingAccess _access;
    MTLTextureType _textureType;
    MTLDataType _textureDataType;
    BOOL _isDepthTexture;
}

- (instancetype)initWithAccess:(MTLBindingAccess)access
                   textureType:(MTLTextureType)textureType
               textureDataType:(MTLDataType)textureDataType
                isDepthTexture:(BOOL)isDepthTexture
{
    self = [super init];
    if (!self) return nil;
    _access = access;
    _textureType = textureType;
    _textureDataType = textureDataType;
    _isDepthTexture = isDepthTexture;
    return self;
}

- (MTLDataType)dataType { return MTLDataTypeTexture; }
- (MTLDataType)textureDataType { return _textureDataType; }
- (MTLTextureType)textureType { return _textureType; }
- (MTLBindingAccess)access { return _access; }
- (BOOL)isDepthTexture { return _isDepthTexture; }
@end

@interface NVDMTLReflectionArgument : MTLArgument
- (instancetype)initWithAirArg:(const nvd_air_arg_info_t *)arg;
@end

static MTLDataType
nvdMetalDataTypeFromAir(const nvd_air_type_t *ty, const char *typeName)
{
    if (!ty)
        return MTLDataTypeStruct;
    uint32_t kind = (ty->kind == NVD_AIR_TYPE_POINTER) ? ty->elem_kind : ty->kind;
    uint32_t bits = (ty->kind == NVD_AIR_TYPE_POINTER) ? ty->elem_bits : ty->bit_width;
    uint32_t vec = (ty->kind == NVD_AIR_TYPE_VECTOR) ? ty->vec_len : 0;
    BOOL isUnsigned = typeName && (strstr(typeName, "uint") != NULL || strstr(typeName, "uchar") != NULL ||
                                   strstr(typeName, "ushort") != NULL || strstr(typeName, "ulong") != NULL);

    if (kind == NVD_AIR_TYPE_FLOAT) {
        switch (vec) {
        case 2: return MTLDataTypeFloat2;
        case 3: return MTLDataTypeFloat3;
        case 4: return MTLDataTypeFloat4;
        default: return MTLDataTypeFloat;
        }
    }
    if (kind == NVD_AIR_TYPE_HALF) {
        switch (vec) {
        case 2: return MTLDataTypeHalf2;
        case 3: return MTLDataTypeHalf3;
        case 4: return MTLDataTypeHalf4;
        default: return MTLDataTypeHalf;
        }
    }
    if (kind == NVD_AIR_TYPE_INT) {
        if (bits == 1) return MTLDataTypeBool;
        if (bits == 8) return isUnsigned ? MTLDataTypeUChar : MTLDataTypeChar;
        if (bits == 16) return isUnsigned ? MTLDataTypeUShort : MTLDataTypeShort;
        if (bits == 64) return isUnsigned ? MTLDataTypeULong : MTLDataTypeLong;
        switch (vec) {
        case 2: return isUnsigned ? MTLDataTypeUInt2 : MTLDataTypeInt2;
        case 3: return isUnsigned ? MTLDataTypeUInt3 : MTLDataTypeInt3;
        case 4: return isUnsigned ? MTLDataTypeUInt4 : MTLDataTypeInt4;
        default: return isUnsigned ? MTLDataTypeUInt : MTLDataTypeInt;
        }
    }
    return MTLDataTypeStruct;
}

@implementation NVDMTLReflectionArgument {
    NSString *_name;
    MTLArgumentType _type;
    MTLBindingAccess _access;
    NSUInteger _index;
    NSUInteger _bufferAlignment;
    NSUInteger _bufferDataSize;
    MTLDataType _bufferDataType;
    NSUInteger _tgAlignment;
    NSUInteger _tgDataSize;
    MTLTextureType _textureType;
    MTLDataType _textureDataType;
    BOOL _isDepthTexture;
    BOOL _isConstantBuffer;
    NVDMTLReflectionPointerType *_pointerType;
    NVDMTLReflectionTextureReferenceType *_textureRefType;
}

- (instancetype)initWithAirArg:(const nvd_air_arg_info_t *)arg
{
    self = [super init];
    if (!self) return nil;

    _name = (arg && arg->name && arg->name[0]) ? [NSString stringWithUTF8String:arg->name] : @"";
    _index = arg ? (NSUInteger)arg->buffer_index : 0;

    switch (arg ? arg->access : NVD_AIR_ACCESS_READ) {
    case NVD_AIR_ACCESS_WRITE:
        _access = MTLBindingAccessWriteOnly;
        break;
    case NVD_AIR_ACCESS_READ_WRITE:
        _access = MTLBindingAccessReadWrite;
        break;
    default:
        _access = MTLBindingAccessReadOnly;
        break;
    }

    if (arg && arg->kind == NVD_AIR_ARG_TEXTURE) {
        _type = MTLArgumentTypeTexture;
        _textureType = MTLTextureType2D;
        _textureDataType = MTLDataTypeFloat;
        if (arg->type_name) {
            if (strstr(arg->type_name, "depth")) _isDepthTexture = YES;
            if (strstr(arg->type_name, "3d")) _textureType = MTLTextureType3D;
            else if (strstr(arg->type_name, "cube")) _textureType = MTLTextureTypeCube;
            else if (strstr(arg->type_name, "1d")) _textureType = MTLTextureType1D;
            else if (strstr(arg->type_name, "array")) _textureType = MTLTextureType2DArray;
            if (strstr(arg->type_name, "uint")) _textureDataType = MTLDataTypeUInt;
            else if (strstr(arg->type_name, "int")) _textureDataType = MTLDataTypeInt;
            else if (strstr(arg->type_name, "half")) _textureDataType = MTLDataTypeHalf;
        }
        _textureRefType = [[NVDMTLReflectionTextureReferenceType alloc] initWithAccess:_access
                                                                           textureType:_textureType
                                                                       textureDataType:_textureDataType
                                                                        isDepthTexture:_isDepthTexture];
    } else if (arg && arg->kind == NVD_AIR_ARG_SAMPLER) {
        _type = MTLArgumentTypeSampler;
        _access = MTLBindingAccessReadOnly;
    } else if (arg && arg->kind == NVD_AIR_ARG_BUFFER &&
               (arg->address_space == 3 || arg->type.addr_space == 3)) {
        _type = MTLArgumentTypeThreadgroupMemory;
        _tgAlignment = arg->type_align ? arg->type_align : 16;
        _tgDataSize = arg->type_size ? arg->type_size : arg->type.byte_size;
    } else {
        _type = MTLArgumentTypeBuffer;
        _isConstantBuffer = arg && (arg->address_space == 2 || arg->type.addr_space == 2);
        _bufferAlignment = (arg && arg->type_align) ? arg->type_align : 4;
        _bufferDataSize = arg ? (arg->type_size ? arg->type_size : arg->type.byte_size) : 0;
        _bufferDataType = nvdMetalDataTypeFromAir(arg ? &arg->type : NULL, arg ? arg->type_name : NULL);
        _pointerType = [[NVDMTLReflectionPointerType alloc] initWithElementType:_bufferDataType
                                                                         access:_access
                                                                      alignment:_bufferAlignment
                                                                       dataSize:_bufferDataSize
                                                               isConstantBuffer:_isConstantBuffer];
    }
    return self;
}

- (NSString *)name { return _name; }
- (MTLArgumentType)type { return _type; }
- (MTLBindingAccess)access { return _access; }
- (NSUInteger)index { return _index; }
- (BOOL)isActive { return YES; }
- (BOOL)isUsed { return YES; }
- (BOOL)isArgument { return YES; }
- (NSUInteger)arrayLength { return 1; }
- (NSUInteger)bufferAlignment { return _bufferAlignment; }
- (NSUInteger)bufferDataSize { return _bufferDataSize; }
- (MTLDataType)bufferDataType { return _bufferDataType; }
- (nullable MTLStructType *)bufferStructType { return _pointerType ? _pointerType.elementStructType : nil; }
- (nullable MTLPointerType *)bufferPointerType { return _pointerType; }
- (nullable MTLType *)dataTypeDescription { return _pointerType ? (MTLType *)_pointerType : (MTLType *)_textureRefType; }
- (NSUInteger)threadgroupMemoryAlignment { return _tgAlignment; }
- (NSUInteger)threadgroupMemoryDataSize { return _tgDataSize; }
- (MTLTextureType)textureType { return _textureType; }
- (MTLDataType)textureDataType { return _textureDataType; }
- (BOOL)isDepthTexture { return _isDepthTexture; }
- (BOOL)depthTexture { return _isDepthTexture; }
- (BOOL)isConstantBuffer { return _isConstantBuffer; }
@end

@interface NVDMTLComputePipelineReflection : MTLComputePipelineReflection
- (instancetype)initWithArguments:(NSArray<MTLArgument *> *)arguments;
@end

@implementation NVDMTLComputePipelineReflection {
    NSArray<MTLArgument *> *_arguments;
}
- (instancetype)initWithArguments:(NSArray<MTLArgument *> *)arguments
{
    self = [super init];
    if (!self) return nil;
    _arguments = arguments ? [arguments copy] : @[];
    return self;
}
- (NSArray<MTLArgument *> *)arguments { return _arguments; }
- (NSArray<id<MTLBinding>> *)bindings { return (NSArray<id<MTLBinding>> *)_arguments; }
@end

@interface NVDMTLRenderPipelineReflection : MTLRenderPipelineReflection
- (instancetype)initWithVertexArguments:(NSArray<MTLArgument *> *)vertexArgs
                      fragmentArguments:(NSArray<MTLArgument *> *)fragmentArgs;
@end

@implementation NVDMTLRenderPipelineReflection {
    NSArray<MTLArgument *> *_vertexArguments;
    NSArray<MTLArgument *> *_fragmentArguments;
}
- (instancetype)initWithVertexArguments:(NSArray<MTLArgument *> *)vertexArgs
                      fragmentArguments:(NSArray<MTLArgument *> *)fragmentArgs
{
    self = [super init];
    if (!self) return nil;
    _vertexArguments = vertexArgs ? [vertexArgs copy] : @[];
    _fragmentArguments = fragmentArgs ? [fragmentArgs copy] : @[];
    return self;
}
- (NSArray<MTLArgument *> *)vertexArguments { return _vertexArguments; }
- (NSArray<MTLArgument *> *)fragmentArguments { return _fragmentArguments; }
- (NSArray<id<MTLBinding>> *)vertexBindings { return (NSArray<id<MTLBinding>> *)_vertexArguments; }
- (NSArray<id<MTLBinding>> *)fragmentBindings { return (NSArray<id<MTLBinding>> *)_fragmentArguments; }
- (NSArray<MTLArgument *> *)tileArguments { return @[]; }
- (NSArray<id<MTLBinding>> *)tileBindings { return @[]; }
- (NSArray<id<MTLBinding>> *)objectBindings { return @[]; }
- (NSArray<id<MTLBinding>> *)meshBindings { return @[]; }
@end

#pragma clang diagnostic pop

static NSArray<MTLArgument *> *
nvdBuildReflectionArgumentsForFunction(id<MTLFunction> _Nullable fn)
{
    NSData *air = nvdExtractFunctionBitcode(fn);
    if (!air || air.length < 4)
        return @[];
    nvd_air_module_t *mod = nvd_air_parse(air.bytes, air.length, NULL, 0);
    if (!mod)
        return @[];

    NSString *sym = nvdFunctionSymbolName(fn);
    int kidx = sym.length ? nvd_air_find_kernel(mod, sym.UTF8String) : -1;
    if (kidx < 0 && fn.name.length)
        kidx = nvd_air_find_kernel(mod, fn.name.UTF8String);
    if (kidx < 0 && nvd_air_kernel_count(mod) == 1)
        kidx = 0;

    NSMutableArray<MTLArgument *> *args = [NSMutableArray array];
    if (kidx >= 0) {
        uint32_t count = nvd_air_kernel_arg_count(mod, (uint32_t)kidx);
        for (uint32_t i = 0; i < count; i++) {
            nvd_air_arg_info_t info;
            if (!nvd_air_kernel_arg_info(mod, (uint32_t)kidx, i, &info))
                continue;
            if (info.kind != NVD_AIR_ARG_BUFFER &&
                info.kind != NVD_AIR_ARG_TEXTURE &&
                info.kind != NVD_AIR_ARG_SAMPLER)
                continue;
            NVDMTLReflectionArgument *argObj = [[NVDMTLReflectionArgument alloc] initWithAirArg:&info];
            if (argObj)
                [args addObject:argObj];
        }
    }
    nvd_air_free(mod);
    return args;
}

static BOOL
nvdWantsReflection(MTLPipelineOption options)
{
    return (options & (MTLPipelineOptionBindingInfo | MTLPipelineOptionBufferTypeInfo)) != 0;
}

#pragma mark - NVDMTLFunctionHandle & NVDMTLVisibleFunctionTable

@implementation NVDMTLFunctionHandle {
    NVDMTLDevice *_device;
    id<MTLFunction> _function;
    uint64_t _functionId;
}

@synthesize functionId = _functionId;
@synthesize function = _function;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                               function:(id<MTLFunction>)function
                             functionId:(uint64_t)functionId
{
    if (!device || !function)
        return nil;
    self = [super init];
    if (!self) return nil;
    _device = device;
    _function = function;
    _functionId = functionId ? functionId : nvdStableFunctionId(function);
    return self;
}

- (id<MTLDevice>)device { return _device; }
- (NSString *)name { return _function.name ?: @""; }
- (MTLFunctionType)functionType { return _function.functionType; }
- (MTLResourceID)gpuResourceID { return (MTLResourceID){ _functionId }; }

@end

@implementation NVDMTLVisibleFunctionTable {
    NVDMTLDevice *_nvdDevice;
    NVDMTLBuffer *_backingBuffer;
    NSUInteger _functionCount;
    NSMutableArray *_handles;
}

@synthesize functionCount = _functionCount;
@synthesize backingBuffer = _backingBuffer;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLVisibleFunctionTableDescriptor *)descriptor
{
    if (!device || !descriptor)
        return nil;
    NSUInteger count = descriptor.functionCount;
    NSUInteger bytes = (count > 0 ? count : 1) * sizeof(uint64_t);
    NVDMTLBuffer *backing = [[NVDMTLBuffer alloc] initWithNVDDevice:device
                                                             length:bytes
                                                            options:MTLResourceStorageModeShared
                                                       initialBytes:NULL];
    if (!backing)
        return nil;
    if (backing.contents)
        memset(backing.contents, 0, bytes);

    self = [super init];
    if (!self)
        return nil;
    _nvdDevice = device;
    _backingBuffer = backing;
    _functionCount = count;
    _handles = [NSMutableArray arrayWithCapacity:count];
    for (NSUInteger i = 0; i < count; i++)
        [_handles addObject:[NSNull null]];
    return self;
}

- (id<MTLDevice>)device { return _nvdDevice; }
- (MTLResourceID)gpuResourceID { return (MTLResourceID){ _backingBuffer.gpuAddress }; }
- (uint64_t)gpuAddress { return _backingBuffer.gpuAddress; }
- (MTLStorageMode)storageMode { return _backingBuffer.storageMode; }
- (MTLCPUCacheMode)cpuCacheMode { return _backingBuffer.cpuCacheMode; }
- (MTLHazardTrackingMode)hazardTrackingMode { return _backingBuffer.hazardTrackingMode; }
- (MTLResourceOptions)resourceOptions { return _backingBuffer.resourceOptions; }
- (NSUInteger)allocatedSize { return _backingBuffer.allocatedSize; }
- (nullable id<MTLHeap>)heap { return _backingBuffer.heap; }
- (NSUInteger)heapOffset { return _backingBuffer.heapOffset; }
- (MTLPurgeableState)setPurgeableState:(MTLPurgeableState)state { return [_backingBuffer setPurgeableState:state]; }
- (void)makeAliasable { [_backingBuffer makeAliasable]; }
- (BOOL)isAliasable { return [_backingBuffer isAliasable]; }

- (void)setFunction:(nullable id<MTLFunctionHandle>)function atIndex:(NSUInteger)index
{
    if (index >= _functionCount)
        return;
    uint64_t fid = 0;
    if (function) {
        if ([function isKindOfClass:[NVDMTLFunctionHandle class]]) {
            fid = [(NVDMTLFunctionHandle *)function functionId];
        } else if ([function respondsToSelector:@selector(gpuResourceID)]) {
            fid = function.gpuResourceID._impl;
        }
        if (!fid)
            fid = (uint64_t)(uintptr_t)function;
    }
    @synchronized (self) {
        _handles[index] = function ?: (id)[NSNull null];
        uint64_t *slots = (uint64_t *)_backingBuffer.contents;
        if (slots)
            slots[index] = fid;
    }
}

- (void)setFunctions:(const id<MTLFunctionHandle> __nullable [__nonnull])functions withRange:(NSRange)range
{
    if (!functions)
        return;
    for (NSUInteger i = 0; i < range.length; i++)
        [self setFunction:functions[i] atIndex:range.location + i];
}

- (uint64_t)functionIdAtIndex:(NSUInteger)index
{
    if (index >= _functionCount)
        return 0;
    @synchronized (self) {
        uint64_t *slots = (uint64_t *)_backingBuffer.contents;
        return slots ? slots[index] : 0;
    }
}

@end

#pragma mark - NVDMTLDynamicLibrary

static const char kNVDDylibPrefix[] = "NVDDylib-v1\n";

@implementation NVDMTLDynamicLibrary {
    NVDMTLDevice *_device;
    id<MTLLibrary> _sourceLibrary;
    NSString *_installName;
    NSData *_serializedData;
}

@synthesize label = _label;
@synthesize sourceLibrary = _sourceLibrary;
@synthesize serializedData = _serializedData;

- (id<MTLDevice>)device { return _device; }
- (NSString *)installName { return _installName; }

static NSData *_Nullable
nvdSerializeDynamicLibrary(id<MTLLibrary> library, NSString *installName)
{
    if ([library respondsToSelector:@selector(libraryDataContents)]) {
        NSData *raw = nvdCopyDataOrDispatchData([(id<NVDMTLLibraryDataSPI>)library libraryDataContents]);
        if (raw.length >= 4 && memcmp(raw.bytes, "MTLB", 4) == 0)
            return raw;
    }
    NSMutableDictionary<NSString *, NSData *> *funcs = [NSMutableDictionary dictionary];
    for (NSString *fname in library.functionNames) {
        id<MTLFunction> fn = [library newFunctionWithName:fname];
        NSData *bc = nvdExtractFunctionBitcode(fn);
        if (bc.length > 0)
            funcs[fname] = bc;
    }
    NSDictionary *plist = @{
        @"installName": installName ?: @"@rpath/NVDMTLDynamicLibrary.metallib",
        @"functions": funcs,
    };
    NSData *payload = [NSPropertyListSerialization dataWithPropertyList:plist
                                                                 format:NSPropertyListBinaryFormat_v1_0
                                                                options:0
                                                                  error:nil];
    if (!payload)
        return nil;
    NSMutableData *out = [NSMutableData dataWithBytes:kNVDDylibPrefix length:sizeof(kNVDDylibPrefix) - 1];
    [out appendData:payload];
    return out;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                                library:(id<MTLLibrary>)library
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (!device || !library) {
        if (error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                      @"A valid MTLLibrary is required to create a dynamic library");
        return nil;
    }
    if (library.device && library.device != device) {
        if (error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                      @"MTLLibrary belongs to a different MTLDevice");
        return nil;
    }
    self = [super init];
    if (!self) return nil;
    _device = device;
    _sourceLibrary = library;
    NSString *iname = [library respondsToSelector:@selector(installName)] ? library.installName : nil;
    _installName = iname.length ? [iname copy] : @"@rpath/NVDMTLDynamicLibrary.metallib";
    _label = [library.label copy];
    _serializedData = nvdSerializeDynamicLibrary(library, _installName);
    if (!_serializedData.length) {
        if (error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorCompilationFailure,
                                      @"Could not serialize library contents for dynamic library");
        return nil;
    }
    return self;
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                                    url:(NSURL *)url
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (!device || !url || !url.isFileURL) {
        if (error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                      @"A valid file URL is required for MTLDynamicLibrary");
        return nil;
    }
    NSData *data = [NSData dataWithContentsOfURL:url options:0 error:error];
    if (!data || data.length < 4) {
        if (error && !*error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                      @"Empty or unreadable dynamic library file");
        return nil;
    }

    if (memcmp(data.bytes, "MTLB", 4) == 0) {
        dispatch_data_t dd = dispatch_data_create(data.bytes, data.length,
                                                  dispatch_get_global_queue(QOS_CLASS_DEFAULT, 0),
                                                  DISPATCH_DATA_DESTRUCTOR_DEFAULT);
        NSError *libErr = nil;
        id<MTLLibrary> lib = [device newLibraryWithData:dd error:&libErr];
        if (!lib) {
            if (error)
                *error = libErr ?: nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                                    @"Failed to load MTLB dynamic library");
            return nil;
        }
        self = [super init];
        if (!self) return nil;
        _device = device;
        _sourceLibrary = lib;
        NSString *iname = ([lib respondsToSelector:@selector(installName)] && lib.installName.length)
            ? lib.installName : url.path;
        _installName = [iname copy];
        _serializedData = [data copy];
        return self;
    }

    const size_t prefixLen = sizeof(kNVDDylibPrefix) - 1;
    if (data.length > prefixLen && memcmp(data.bytes, kNVDDylibPrefix, prefixLen) == 0) {
        NSData *body = [data subdataWithRange:NSMakeRange(prefixLen, data.length - prefixLen)];
        NSDictionary *plist = [NSPropertyListSerialization propertyListWithData:body
                                                                        options:NSPropertyListImmutable
                                                                         format:NULL
                                                                          error:nil];
        if ([plist isKindOfClass:[NSDictionary class]] &&
            [plist[@"functions"] isKindOfClass:[NSDictionary class]]) {
            NSDictionary<NSString *, NSData *> *funcs = plist[@"functions"];
            NSString *iname = [plist[@"installName"] isKindOfClass:[NSString class]] ? plist[@"installName"] : url.path;
            NVDMTLLibrary *lib = [[NVDMTLLibrary alloc] initWithNVDDevice:device
                                                                functions:funcs
                                                                   irKind:NVD_SHADER_IR_AIR];
            if (!lib)
                return nil;
            self = [super init];
            if (!self) return nil;
            _device = device;
            _sourceLibrary = lib;
            _installName = [iname copy];
            _serializedData = [data copy];
            return self;
        }
    }

    if (error)
        *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                  @"Unrecognized dynamic library file format");
    return nil;
}

- (BOOL)serializeToURL:(NSURL *)url error:(NSError *__autoreleasing _Nullable *)error
{
    if (!url || !url.isFileURL || !_serializedData.length) {
        if (error)
            *error = nvdPipelineError(MTLDynamicLibraryDomain, MTLDynamicLibraryErrorInvalidFile,
                                      @"Valid file URL and dynamic library data are required");
        return NO;
    }
    return [_serializedData writeToURL:url options:NSDataWritingAtomic error:error];
}

@end

#pragma mark - Stitched Library Construction

id<MTLLibrary> _Nullable
nvdBuildStitchedLibrary(NVDMTLDevice *device,
                        MTLStitchedLibraryDescriptor *descriptor,
                        NSError *__autoreleasing _Nullable *error)
{
    if (!device || !descriptor) {
        if (error)
            *error = nvdPipelineError(MTLLibraryErrorDomain, MTLLibraryErrorCompileFailure,
                                      @"Missing MTLStitchedLibraryDescriptor");
        return nil;
    }
    if (descriptor.functionGraphs.count == 0) {
        if (error)
            *error = nvdPipelineError(MTLLibraryErrorDomain, MTLLibraryErrorCompileFailure,
                                      @"MTLStitchedLibraryDescriptor has no functionGraphs");
        return nil;
    }

    NSMutableDictionary<NSString *, id<MTLFunction>> *fnMap = [NSMutableDictionary dictionary];
    for (id<MTLFunction> fn in descriptor.functions) {
        if (fn.name.length)
            fnMap[fn.name] = fn;
    }

    NSMutableDictionary<NSString *, NVDMTLFunction *> *stitched = [NSMutableDictionary dictionary];
    for (MTLFunctionStitchingGraph *graph in descriptor.functionGraphs) {
        if (!graph.functionName.length) {
            if (error)
                *error = nvdPipelineError(MTLLibraryErrorDomain, MTLLibraryErrorCompileFailure,
                                          @"MTLFunctionStitchingGraph has empty functionName");
            return nil;
        }
        NSMutableArray<id<MTLFunction>> *deps = [NSMutableArray array];
        NSMutableSet<NSString *> *depNames = [NSMutableSet set];
        MTLFunctionStitchingFunctionNode *primaryNode = graph.outputNode ?: graph.nodes.lastObject;

        NSMutableArray<MTLFunctionStitchingFunctionNode *> *allNodes = [NSMutableArray array];
        if (graph.nodes.count)
            [allNodes addObjectsFromArray:graph.nodes];
        if (graph.outputNode && ![allNodes containsObject:graph.outputNode])
            [allNodes addObject:graph.outputNode];

        for (MTLFunctionStitchingFunctionNode *node in allNodes) {
            if (![node isKindOfClass:[MTLFunctionStitchingFunctionNode class]])
                continue;
            id<MTLFunction> target = node.name.length ? fnMap[node.name] : nil;
            if (!target) {
                if (error)
                    *error = nvdPipelineError(MTLLibraryErrorDomain, MTLLibraryErrorCompileFailure,
                                              [NSString stringWithFormat:@"Stitched graph '%@' references unknown function '%@'",
                                               graph.functionName, node.name ?: @""]);
                return nil;
            }
            if (![depNames containsObject:target.name]) {
                [depNames addObject:target.name];
                [deps addObject:target];
            }
        }

        id<MTLFunction> primaryFn = primaryNode.name.length ? fnMap[primaryNode.name] : nil;
        if (!primaryFn && deps.count > 0)
            primaryFn = deps.firstObject;
        NSData *bc = nvdExtractFunctionBitcode(primaryFn);
        NSString *sym = primaryFn ? nvdFunctionSymbolName(primaryFn) : graph.functionName;
        MTLFunctionConstantValues *cv = primaryFn ? nvdFunctionConstantValuesForFunction(primaryFn) : nil;
        nvd_shader_ir_kind_t irKind = [primaryFn isKindOfClass:[NVDMTLFunction class]]
            ? [(NVDMTLFunction *)primaryFn irKind]
            : (bc.length ? NVD_SHADER_IR_AIR : NVD_SHADER_IR_STUB);

        NVDMTLFunction *sfn = [[NVDMTLFunction alloc] initWithNVDDevice:device
                                                                   name:graph.functionName
                                                             symbolName:sym
                                                           functionType:MTLFunctionTypeVisible
                                                            bitcodeData:bc
                                                                 irKind:irKind
                                                         constantValues:cv
                                                   stitchedDependencies:deps];
        if (!sfn) {
            if (error)
                *error = nvdPipelineError(MTLLibraryErrorDomain, MTLLibraryErrorCompileFailure,
                                          @"Failed to instantiate stitched function");
            return nil;
        }
        stitched[graph.functionName] = sfn;
    }

    return [[NVDMTLLibrary alloc] initWithNVDDevice:device stitchedFunctions:stitched];
}

#pragma mark - Compute Pipeline Compilation (Constants, Linked Functions, Archive, Reflection)

static void
nvdCollectLinkedFunctions(id<MTLFunction> fn,
                          NSMutableArray<id<MTLFunction>> *outList,
                          NSMutableSet<NSString *> *seenKeys)
{
    if (!fn)
        return;
    NSString *key = [NSString stringWithFormat:@"%@@%p", fn.name ?: @"", (void *)fn];
    if ([seenKeys containsObject:key])
        return;
    [seenKeys addObject:key];
    [outList addObject:fn];

    if ([fn isKindOfClass:[NVDMTLFunction class]]) {
        for (id<MTLFunction> dep in [(NVDMTLFunction *)fn stitchedDependencies])
            nvdCollectLinkedFunctions(dep, outList, seenKeys);
    }
}

id<MTLComputePipelineState> _Nullable
nvdCompileComputePipeline(NVDMTLDevice *device,
                          MTLComputePipelineDescriptor *descriptor,
                          MTLPipelineOption options,
                          MTLAutoreleasedComputePipelineReflection *_Nullable reflection,
                          NSError *__autoreleasing _Nullable *error)
{
    if (reflection)
        *reflection = nil;

    id<MTLFunction> fn = descriptor.computeFunction;
    if (!fn) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 1,
                                      @"MTLComputePipelineDescriptor.computeFunction is nil");
        return nil;
    }

    nvd_shader_compile_req_t req;
    memset(&req, 0, sizeof(req));
    NSString *entrySym = nvdFunctionSymbolName(fn);
    req.entry_name = entrySym.UTF8String ?: (fn.name.UTF8String ?: "main");

    NSData *irData = nvdExtractFunctionBitcode(fn);
    if ([fn isKindOfClass:[NVDMTLFunction class]]) {
        req.ir_kind = [(NVDMTLFunction *)fn irKind];
    } else {
        req.ir_kind = irData.length ? NVD_SHADER_IR_AIR : NVD_SHADER_IR_STUB;
    }
    if (irData && irData.length > 0) {
        req.ir_bytes = irData.bytes;
        req.ir_size = irData.length;
    }

    /* Check binary archives before compiling AIR->SM75. */
    NSData *cachedSass = nil;
    nvd_shader_precompiled_t precompiled;
    memset(&precompiled, 0, sizeof(precompiled));
    BOOL archiveHit = NO;
    BOOL failOnMiss = (options & MTLPipelineOptionFailOnBinaryArchiveMiss) != 0;

    if (descriptor.binaryArchives.count > 0) {
        for (id<MTLBinaryArchive> archive in descriptor.binaryArchives) {
            if (![archive isKindOfClass:[NVDMTLBinaryArchive class]])
                continue;
            if ([(NVDMTLBinaryArchive *)archive lookupPrecompiledForFunction:fn
                                                             linkedFunctions:descriptor.linkedFunctions
                                                                       stage:0
                                                                     outSass:&cachedSass
                                                              outPrecompiled:&precompiled]) {
                archiveHit = YES;
                break;
            }
        }
        if (!archiveHit && failOnMiss) {
            if (error)
                *error = nvdPipelineError(MTLBinaryArchiveDomain, MTLBinaryArchiveErrorCompilationFailure,
                                          @"Compute pipeline not found in provided binary archives");
            return nil;
        }
    } else if (failOnMiss) {
        if (error)
            *error = nvdPipelineError(MTLBinaryArchiveDomain, MTLBinaryArchiveErrorCompilationFailure,
                                      @"MTLPipelineOptionFailOnBinaryArchiveMiss set with no binaryArchives");
        return nil;
    }

    if (archiveHit && precompiled.sass_bytes && precompiled.sass_size > 0 &&
        precompiled.info.sm_version == 75) {
        req.precompiled = &precompiled;
    }

    /* Extract root function constants. */
    enum { kMaxConsts = 256 };
    uint32_t rootConstIndices[kMaxConsts];
    size_t rootConstCount = 0;
    NSArray<NSData *> *rootConstPayloads = nil;
    nvd_shader_function_constant_t *rootConstsC = NULL;

    /* Collect linked functions from descriptor.linkedFunctions & preloadedLibraries. */
    NSMutableArray<id<MTLFunction>> *linkedObjs = [NSMutableArray array];
    NSMutableSet<NSString *> *seenLinked = [NSMutableSet set];
    MTLLinkedFunctions *lfDesc = descriptor.linkedFunctions;
    if (lfDesc) {
        for (id<MTLFunction> lf in lfDesc.functions)
            nvdCollectLinkedFunctions(lf, linkedObjs, seenLinked);
        for (id<MTLFunction> lf in lfDesc.privateFunctions)
            nvdCollectLinkedFunctions(lf, linkedObjs, seenLinked);
        for (id<MTLFunction> lf in lfDesc.binaryFunctions)
            nvdCollectLinkedFunctions(lf, linkedObjs, seenLinked);
        for (NSString *gkey in lfDesc.groups) {
            for (id<MTLFunction> lf in lfDesc.groups[gkey])
                nvdCollectLinkedFunctions(lf, linkedObjs, seenLinked);
        }
    }
    if ([descriptor respondsToSelector:@selector(preloadedLibraries)]) {
        for (id<MTLDynamicLibrary> dylib in descriptor.preloadedLibraries) {
            if (![dylib isKindOfClass:[NVDMTLDynamicLibrary class]])
                continue;
            id<MTLLibrary> srcLib = [(NVDMTLDynamicLibrary *)dylib sourceLibrary];
            for (NSString *fname in srcLib.functionNames) {
                id<MTLFunction> dfn = [srcLib newFunctionWithName:fname];
                if (dfn)
                    nvdCollectLinkedFunctions(dfn, linkedObjs, seenLinked);
            }
        }
    }

    NSMutableArray<NSData *> *linkedBitcodes = [NSMutableArray array];
    NSMutableArray<NSString *> *linkedNames = [NSMutableArray array];
    NSMutableArray<NSString *> *linkedSymbols = [NSMutableArray array];
    NSMutableArray<NSArray<NSData *> *> *linkedConstArrays = [NSMutableArray array];
    nvd_shader_linked_function_t *linkedC = NULL;
    nvd_shader_function_constant_t **linkedConstsC = NULL;
    size_t linkedCount = 0;

    if (!req.precompiled) {
        rootConstPayloads = nvdExtractFunctionConstantEntries(fn, rootConstIndices, kMaxConsts, &rootConstCount);
        if (rootConstCount > kMaxConsts)
            rootConstCount = kMaxConsts;
        if (rootConstCount > 0) {
            rootConstsC = calloc(rootConstCount, sizeof(*rootConstsC));
            for (size_t i = 0; i < rootConstCount; i++) {
                NSData *d = rootConstPayloads[i];
                rootConstsC[i].index = rootConstIndices[i];
                rootConstsC[i].data = (const uint8_t *)d.bytes;
                rootConstsC[i].byte_size = (uint32_t)d.length;
            }
            req.function_constants = rootConstsC;
            req.function_constant_count = rootConstCount;
        }

        if (linkedObjs.count > 0) {
            linkedC = calloc(linkedObjs.count, sizeof(*linkedC));
            linkedConstsC = calloc(linkedObjs.count, sizeof(*linkedConstsC));
            for (id<MTLFunction> lf in linkedObjs) {
                NSData *lbc = nvdExtractFunctionBitcode(lf);
                if (!lbc || lbc.length < 4)
                    continue;
                NSString *lname = lf.name ?: @"";
                NSString *lsym = nvdFunctionSymbolName(lf);
                uint32_t lIndices[kMaxConsts];
                size_t lCount = 0;
                NSArray<NSData *> *lPayloads = nvdExtractFunctionConstantEntries(lf, lIndices, kMaxConsts, &lCount);
                if (lCount > kMaxConsts)
                    lCount = kMaxConsts;

                [linkedBitcodes addObject:lbc];
                [linkedNames addObject:lname];
                [linkedSymbols addObject:(lsym ?: @"")];
                [linkedConstArrays addObject:lPayloads];

                nvd_shader_linked_function_t *dst = &linkedC[linkedCount];
                dst->name = linkedNames.lastObject.UTF8String;
                dst->symbol = (lsym.length && ![lsym isEqualToString:lname])
                    ? linkedSymbols.lastObject.UTF8String : NULL;
                dst->bitcode = (const uint8_t *)lbc.bytes;
                dst->bitcode_len = lbc.length;
                if (lCount > 0) {
                    nvd_shader_function_constant_t *fc = calloc(lCount, sizeof(*fc));
                    for (size_t j = 0; j < lCount; j++) {
                        NSData *d = lPayloads[j];
                        fc[j].index = lIndices[j];
                        fc[j].data = (const uint8_t *)d.bytes;
                        fc[j].byte_size = (uint32_t)d.length;
                    }
                    linkedConstsC[linkedCount] = fc;
                    dst->function_constants = fc;
                    dst->function_constant_count = lCount;
                }
                linkedCount++;
            }
            if (linkedCount > 0) {
                req.linked_functions = linkedC;
                req.linked_function_count = linkedCount;
            }
        }
    }

    nvd_shader_info_t shaderInfo;
    memset(&shaderInfo, 0, sizeof(shaderInfo));
    char errBuf[512];
    errBuf[0] = '\0';

    nvd_backend_t *backend = device.backend;
    nvd_shader_t *shader = backend->ops->shader_compile(backend, &req, &shaderInfo, errBuf, sizeof(errBuf));

    if (linkedConstsC) {
        for (size_t i = 0; i < linkedCount; i++)
            free(linkedConstsC[i]);
        free(linkedConstsC);
    }
    free(linkedC);
    free(rootConstsC);

    if (!shader) {
        if (error) {
            NSString *msg = errBuf[0] ? [NSString stringWithUTF8String:errBuf] : @"shader compilation failed";
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 2, msg);
        }
        return nil;
    }

    MTLComputePipelineReflection *reflObj = nil;
    if (nvdWantsReflection(options)) {
        NSArray<MTLArgument *> *args = nvdBuildReflectionArgumentsForFunction(fn);
        reflObj = [[NVDMTLComputePipelineReflection alloc] initWithArguments:args];
        if (reflection)
            *reflection = reflObj;
    }

    return [[NVDMTLComputePipelineState alloc] initWithNVDDevice:device
                                                   backendShader:shader
                                                      shaderInfo:&shaderInfo
                                                           label:descriptor.label
                                                      descriptor:descriptor
                                                      reflection:reflObj];
}

#pragma mark - NVDMTLComputePipelineState

@implementation NVDMTLComputePipelineState {
    NVDMTLDevice *_nvdDevice;
    nvd_shader_t *_backendShader;
    nvd_shader_info_t _info;
    NSData *_sassData;
    NSString *_label;
    MTLComputePipelineDescriptor *_descriptor;
    MTLComputePipelineReflection *_reflection;
    NSMutableDictionary<NSString *, NVDMTLFunctionHandle *> *_functionHandles;
}

@synthesize backendShader = _backendShader;
@synthesize sassData = _sassData;
@synthesize reflection = _reflection;

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                             backendShader:(nvd_shader_t *)shader
                                shaderInfo:(const nvd_shader_info_t *)info
                                     label:(nullable NSString *)label
{
    return [self initWithNVDDevice:device
                     backendShader:shader
                        shaderInfo:info
                             label:label
                        descriptor:nil
                        reflection:nil];
}

- (nullable instancetype)initWithNVDDevice:(NVDMTLDevice *)device
                             backendShader:(nvd_shader_t *)shader
                                shaderInfo:(const nvd_shader_info_t *)info
                                     label:(nullable NSString *)label
                                descriptor:(nullable MTLComputePipelineDescriptor *)descriptor
                                reflection:(nullable MTLComputePipelineReflection *)reflection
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
    _descriptor = [descriptor copy];
    _reflection = reflection;
    _functionHandles = [NSMutableDictionary dictionary];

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

- (MTLResourceID)gpuResourceID
{
    return (MTLResourceID){ (uint64_t)(uintptr_t)_backendShader };
}

- (nullable id<MTLFunctionHandle>)functionHandleWithFunction:(id<MTLFunction>)function
{
    if (!function || (function.device && function.device != _nvdDevice))
        return nil;
    NSString *key = [NSString stringWithFormat:@"%@@%llx", function.name ?: @"",
                     (unsigned long long)nvdStableFunctionId(function)];
    @synchronized (self) {
        NVDMTLFunctionHandle *handle = _functionHandles[key];
        if (!handle) {
            handle = [[NVDMTLFunctionHandle alloc] initWithDevice:_nvdDevice
                                                         function:function
                                                       functionId:nvdStableFunctionId(function)];
            if (handle)
                _functionHandles[key] = handle;
        }
        return handle;
    }
}

- (nullable id<MTLVisibleFunctionTable>)newVisibleFunctionTableWithDescriptor:(MTLVisibleFunctionTableDescriptor *)descriptor
{
    return [[NVDMTLVisibleFunctionTable alloc] initWithDevice:_nvdDevice descriptor:descriptor];
}

- (nullable id<MTLComputePipelineState>)newComputePipelineStateWithAdditionalBinaryFunctions:(NSArray<id<MTLFunction>> *)functions
                                                                                       error:(NSError *__autoreleasing _Nullable *)error
{
    if (!_descriptor) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 2, @"Missing source compute descriptor");
        return nil;
    }
    MTLComputePipelineDescriptor *next = [_descriptor copy];
    MTLLinkedFunctions *lf = next.linkedFunctions ? [next.linkedFunctions copy] : [[MTLLinkedFunctions alloc] init];
    NSMutableArray<id<MTLFunction>> *merged = [NSMutableArray array];
    if (lf.binaryFunctions.count)
        [merged addObjectsFromArray:lf.binaryFunctions];
    if (functions.count)
        [merged addObjectsFromArray:functions];
    lf.binaryFunctions = merged;
    next.linkedFunctions = lf;
    return nvdCompileComputePipeline(_nvdDevice, next, MTLPipelineOptionNone, nil, error);
}

- (NSUInteger)sassSize { return _sassData ? _sassData.length : _info.sass_size; }
- (uint32_t)gprCount { return _info.num_gprs; }
- (uint32_t)instructionCount { return _info.num_instrs; }
- (uint32_t)barrierCount { return _info.num_barriers; }
- (uint32_t)bufferBindingMask { return _info.buffer_binding_mask; }
- (uint32_t)scratchBytes { return _info.scratch_bytes; }
- (uint32_t)smVersion { return _info.sm_version; }

@end

#pragma mark - NVDMTLDepthStencilState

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

#pragma mark - NVDMTLRenderPipelineState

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
    MTLRenderPipelineDescriptor *_descriptor;
    MTLRenderPipelineReflection *_reflection;
    NSMutableDictionary<NSString *, NVDMTLFunctionHandle *> *_functionHandles;
}
@synthesize vertexShader = _vertexShader;
@synthesize fragmentShader = _fragmentShader;
@synthesize pixelFormat = _pixelFormat;
@synthesize premultipliedAlpha = _premultipliedAlpha;
@synthesize vertexLayout = _vertexLayout;
@synthesize reflection = _reflection;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device descriptor:(MTLRenderPipelineDescriptor *)d
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    return [self initWithDevice:device descriptor:d options:MTLPipelineOptionNone reflection:nil error:error];
}

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLRenderPipelineDescriptor *)d
                                options:(MTLPipelineOption)options
                             reflection:(MTLAutoreleasedRenderPipelineReflection *_Nullable)reflection
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (reflection)
        *reflection = nil;
    self = [super init];
    if (!self) return nil;
    _device = device;
    _functionHandles = [NSMutableDictionary dictionary];
    NSErrorDomain errDomain = @"org.nvdriver.NVDMetal";
    NSInteger errCode = 4;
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

    BOOL failOnMiss = (options & MTLPipelineOptionFailOnBinaryArchiveMiss) != 0;
    if (!failure && failOnMiss && d.binaryArchives.count == 0) {
        errDomain = MTLBinaryArchiveDomain;
        errCode = MTLBinaryArchiveErrorCompilationFailure;
        failure = @"MTLPipelineOptionFailOnBinaryArchiveMiss set with no binaryArchives";
    }

    if (!failure) {
        _label = [d.label copy];
        _descriptor = [d copy];
        _pixelFormat = d.colorAttachments[0].pixelFormat;
        _depthAttachmentPixelFormat = d.depthAttachmentPixelFormat;
        _stencilAttachmentPixelFormat = d.stencilAttachmentPixelFormat;
        _premultipliedAlpha = color.blendingEnabled;
        for (unsigned stage = 1; stage <= 2; stage++) {
            id<MTLFunction> fn = stage == 1 ? d.vertexFunction : d.fragmentFunction;
            NSData *air = nvdExtractFunctionBitcode(fn);
            nvd_shader_ir_kind_t kind = [fn isKindOfClass:[NVDMTLFunction class]] ? [(NVDMTLFunction *)fn irKind] : NVD_SHADER_IR_AIR;
            nvd_shader_compile_req_t req = {
                .ir_kind = kind,
                .entry_name = fn.name.UTF8String,
                .ir_bytes = air.bytes,
                .ir_size = air.length,
                .stage = stage,
            };

            NSData *cachedSass = nil;
            nvd_shader_precompiled_t precompiled;
            memset(&precompiled, 0, sizeof(precompiled));
            BOOL stageHit = NO;
            if (d.binaryArchives.count > 0) {
                for (id<MTLBinaryArchive> archive in d.binaryArchives) {
                    if (![archive isKindOfClass:[NVDMTLBinaryArchive class]])
                        continue;
                    if ([(NVDMTLBinaryArchive *)archive lookupPrecompiledForFunction:fn
                                                                     linkedFunctions:nil
                                                                               stage:stage
                                                                             outSass:&cachedSass
                                                                      outPrecompiled:&precompiled]) {
                        stageHit = YES;
                        break;
                    }
                }
                if (!stageHit && failOnMiss) {
                    errDomain = MTLBinaryArchiveDomain;
                    errCode = MTLBinaryArchiveErrorCompilationFailure;
                    failure = @"Render pipeline stage not found in provided binary archives";
                    break;
                }
                if (stageHit && precompiled.sass_bytes && precompiled.sass_size > 0 &&
                    precompiled.has_graphics_header && precompiled.info.sm_version == 75) {
                    req.precompiled = &precompiled;
                }
            }

            nvd_shader_info_t info = {0};
            char message[512] = {0};
            nvd_shader_t *shader = device.backend->ops->shader_compile(device.backend, &req, &info, message, sizeof(message));
            if (!shader) { failure = @(message[0] ? message : "Graphics compilation failed"); break; }
            if (stage == 1) {
                _vertexShader = shader;
                failure = vertexLayout(d.vertexDescriptor, &info, &_vertexLayout);
                if (failure) break;
            } else {
                _fragmentShader = shader;
            }
        }
    }
    if (failure) {
        if (error) *error = nvdPipelineError(errDomain, errCode, failure);
        return nil;
    }

    if (nvdWantsReflection(options)) {
        NSArray<MTLArgument *> *vArgs = nvdBuildReflectionArgumentsForFunction(d.vertexFunction);
        NSArray<MTLArgument *> *fArgs = nvdBuildReflectionArgumentsForFunction(d.fragmentFunction);
        _reflection = [[NVDMTLRenderPipelineReflection alloc] initWithVertexArguments:vArgs
                                                                    fragmentArguments:fArgs];
        if (reflection)
            *reflection = _reflection;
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
- (MTLResourceID)gpuResourceID { return (MTLResourceID){ (uint64_t)(uintptr_t)_vertexShader }; }

- (nullable id<MTLFunctionHandle>)functionHandleWithFunction:(id<MTLFunction>)function stage:(MTLRenderStages)stage
{
    (void)stage;
    if (!function || (function.device && function.device != _device))
        return nil;
    NSString *key = [NSString stringWithFormat:@"%lu:%@@%llx", (unsigned long)stage,
                     function.name ?: @"", (unsigned long long)nvdStableFunctionId(function)];
    @synchronized (self) {
        NVDMTLFunctionHandle *handle = _functionHandles[key];
        if (!handle) {
            handle = [[NVDMTLFunctionHandle alloc] initWithDevice:_device
                                                         function:function
                                                       functionId:nvdStableFunctionId(function)];
            if (handle)
                _functionHandles[key] = handle;
        }
        return handle;
    }
}

- (nullable id<MTLVisibleFunctionTable>)newVisibleFunctionTableWithDescriptor:(MTLVisibleFunctionTableDescriptor *)descriptor
                                                                        stage:(MTLRenderStages)stage
{
    (void)stage;
    return [[NVDMTLVisibleFunctionTable alloc] initWithDevice:_device descriptor:descriptor];
}

- (nullable id<MTLVisibleFunctionTable>)newVisibleFunctionTableFromVertexStageWithDescriptor:(MTLVisibleFunctionTableDescriptor *)descriptor
{
    return [self newVisibleFunctionTableWithDescriptor:descriptor stage:MTLRenderStageVertex];
}

- (nullable id<MTLVisibleFunctionTable>)newVisibleFunctionTableFromFragmentStageWithDescriptor:(MTLVisibleFunctionTableDescriptor *)descriptor
{
    return [self newVisibleFunctionTableWithDescriptor:descriptor stage:MTLRenderStageFragment];
}

- (nullable id<MTLRenderPipelineState>)newRenderPipelineStateWithAdditionalBinaryFunctions:(MTLRenderPipelineFunctionsDescriptor *)additionalBinaryFunctions
                                                                                     error:(NSError *__autoreleasing _Nullable *)error
{
    (void)additionalBinaryFunctions;
    if (!_descriptor) {
        if (error)
            *error = nvdPipelineError(@"org.nvdriver.NVDMetal", 4, @"Missing source render descriptor");
        return nil;
    }
    return [[NVDMTLRenderPipelineState alloc] initWithDevice:_device descriptor:_descriptor error:error];
}

@end
