/* SPDX-License-Identifier: MIT
 *
 * NVDMTLIOCommandQueue, NVDMTLIOCommandBuffer, NVDMTLIOFileHandle:
 * Metal 3 Fast Resource Loading with raw file I/O and Apple libcompression
 * decompression (both Apple MTLIOCompressionContext chunked pack format and
 * raw libcompression streams for Zlib, LZFSE, LZ4, LZMA, and LZBitmap).
 *
 * Reference: Apple macOS 26.5 SDK Metal/MTLIOCommandQueue.h,
 * Metal/MTLIOCommandBuffer.h, Metal/MTLIOCompressor.h, and <compression.h>.
 */

#import "NVDMTLMetal3.h"

#include <compression.h>
#include <errno.h>
#include <fcntl.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <sys/stat.h>
#include <unistd.h>

static NSError *nvdMakeIOError(MTLIOError code, NSString *message)
{
    return [NSError errorWithDomain:MTLIOErrorDomain
                               code:code
                           userInfo:@{ NSLocalizedDescriptionKey : message ?: @"Metal IO error" }];
}

static BOOL nvdPreadExact(int fd, void *dst, size_t size, uint64_t offset)
{
    uint8_t *out = (uint8_t *)dst;
    size_t remaining = size;
    uint64_t pos = offset;
    while (remaining > 0) {
        ssize_t n = pread(fd, out, remaining, (off_t)pos);
        if (n < 0) {
            if (errno == EINTR)
                continue;
            return NO;
        }
        if (n == 0)
            return NO;
        out += (size_t)n;
        remaining -= (size_t)n;
        pos += (uint64_t)n;
    }
    return YES;
}

static BOOL nvdCompressionAlgorithmForMethod(MTLIOCompressionMethod method,
                                             BOOL packContainer,
                                             compression_algorithm *outAlg)
{
    switch (method) {
    case MTLIOCompressionMethodZlib:
        *outAlg = COMPRESSION_ZLIB;
        return YES;
    case MTLIOCompressionMethodLZFSE:
        *outAlg = COMPRESSION_LZFSE;
        return YES;
    case MTLIOCompressionMethodLZ4:
        /* Measured on macOS 26.7.3: MTLIOCompressionContext writes raw LZ4 blocks
         * inside its chunk table; standalone libcompression streams use COMPRESSION_LZ4. */
        *outAlg = packContainer ? COMPRESSION_LZ4_RAW : COMPRESSION_LZ4;
        return YES;
    case MTLIOCompressionMethodLZMA:
        *outAlg = COMPRESSION_LZMA;
        return YES;
    case MTLIOCompressionMethodLZBitmap:
        *outAlg = COMPRESSION_LZBITMAP;
        return YES;
    default:
        return NO;
    }
}

/* --------------------------------------------------------------------------
 * Apple MTLIOCompressionContext pack container (measured on macOS 26.7.3):
 *   uint64_t magic;       // 0x00000000badc0feeULL
 *   uint64_t chunkSize;   // uncompressed bytes per chunk (except last chunk)
 *   uint64_t chunkCount;
 *   struct { uint64_t flags; uint64_t offset; uint64_t size; } chunks[chunkCount];
 *   // flags: 0 = stored raw, 1 = compressed with codec
 * -------------------------------------------------------------------------- */

static const uint64_t kNVDMTLIOPackMagic = 0x00000000badc0feeULL;

typedef struct {
    uint64_t flags;
    uint64_t offset;
    uint64_t size;
} nvd_io_chunk_t;

/* --------------------------------------------------------------------------
 * NVDMTLIOFileHandle
 * -------------------------------------------------------------------------- */

@implementation NVDMTLIOFileHandle {
    NSURL *_url;
    NSString *_label;
    int _fd;
    uint64_t _fileSize;
    BOOL _isCompressed;
    MTLIOCompressionMethod _compressionMethod;

    /* Chunked pack format state (when _isPackContainer == YES) */
    BOOL _isPackContainer;
    uint64_t _chunkSize;
    uint64_t _chunkCount;
    nvd_io_chunk_t *_chunks;

    /* Fallback decoded cache for non-chunked raw libcompression streams */
    NSData *_decodedStream;
}

@synthesize url = _url;
@synthesize label = _label;
@synthesize isCompressed = _isCompressed;
@synthesize compressionMethod = _compressionMethod;

- (nullable instancetype)initCommonWithURL:(NSURL *)url
                                compressed:(BOOL)compressed
                         compressionMethod:(MTLIOCompressionMethod)method
                                     error:(NSError *__autoreleasing _Nullable *)error
{
    if (!url || !url.isFileURL || !url.path.length) {
        if (error) *error = nvdMakeIOError(MTLIOErrorURLInvalid, @"Invalid or non-file URL for MTLIOFileHandle");
        return nil;
    }
    compression_algorithm alg = COMPRESSION_LZ4_RAW;
    if (compressed && !nvdCompressionAlgorithmForMethod(method, YES, &alg)) {
        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Unsupported MTLIOCompressionMethod");
        return nil;
    }

    int fd = open(url.fileSystemRepresentation, O_RDONLY);
    if (fd < 0) {
        if (error) {
            NSString *msg = [NSString stringWithFormat:@"Failed to open '%@': %s", url.path, strerror(errno)];
            *error = nvdMakeIOError(MTLIOErrorURLInvalid, msg);
        }
        return nil;
    }

    struct stat st;
    if (fstat(fd, &st) != 0 || !S_ISREG(st.st_mode)) {
        close(fd);
        if (error) *error = nvdMakeIOError(MTLIOErrorURLInvalid, @"MTLIOFileHandle URL does not refer to a regular file");
        return nil;
    }

    self = [super init];
    if (!self) {
        close(fd);
        return nil;
    }
    _url = [url copy];
    _fd = fd;
    _fileSize = (uint64_t)st.st_size;
    _isCompressed = compressed;
    _compressionMethod = method;

    if (compressed) {
        if (_fileSize >= 24) {
            uint64_t hdr[3] = {0, 0, 0};
            if (nvdPreadExact(_fd, hdr, sizeof(hdr), 0) && hdr[0] == kNVDMTLIOPackMagic) {
                uint64_t chunkSize = hdr[1];
                uint64_t chunkCount = hdr[2];
                if (chunkSize == 0 || chunkSize > (256ULL * 1024 * 1024) ||
                    chunkCount > ((_fileSize - 24) / sizeof(nvd_io_chunk_t))) {
                    if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Corrupt MTLIO compressed container header");
                    return nil;
                }
                if (chunkCount > 0) {
                    _chunks = (nvd_io_chunk_t *)calloc((size_t)chunkCount, sizeof(nvd_io_chunk_t));
                    if (!_chunks) {
                        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Out of memory reading MTLIO chunk table");
                        return nil;
                    }
                    if (!nvdPreadExact(_fd, _chunks, (size_t)chunkCount * sizeof(nvd_io_chunk_t), 24)) {
                        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Truncated MTLIO chunk table");
                        return nil;
                    }
                    for (uint64_t i = 0; i < chunkCount; i++) {
                        if (_chunks[i].offset > _fileSize || _chunks[i].size > _fileSize - _chunks[i].offset) {
                            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"MTLIO chunk extends past end of file");
                            return nil;
                        }
                    }
                }
                _isPackContainer = YES;
                _chunkSize = chunkSize;
                _chunkCount = chunkCount;
            }
        }
    }

    return self;
}

- (nullable instancetype)initWithURL:(NSURL *)url error:(NSError *__autoreleasing _Nullable *)error
{
    return [self initCommonWithURL:url compressed:NO compressionMethod:MTLIOCompressionMethodLZ4 error:error];
}

- (nullable instancetype)initWithURL:(NSURL *)url
                   compressionMethod:(MTLIOCompressionMethod)compressionMethod
                               error:(NSError *__autoreleasing _Nullable *)error
{
    return [self initCommonWithURL:url compressed:YES compressionMethod:compressionMethod error:error];
}

- (void)dealloc
{
    if (_fd >= 0) {
        close(_fd);
        _fd = -1;
    }
    free(_chunks);
    _chunks = NULL;
}

- (nullable NSData *)decodeRawStreamError:(NSError *__autoreleasing _Nullable *)error
{
    @synchronized (self) {
        if (_decodedStream)
            return _decodedStream;
        if (_fileSize == 0) {
            _decodedStream = [NSData data];
            return _decodedStream;
        }
        uint8_t *compressedBuf = (uint8_t *)malloc((size_t)_fileSize);
        if (!compressedBuf) {
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Out of memory reading compressed file");
            return nil;
        }
        if (!nvdPreadExact(_fd, compressedBuf, (size_t)_fileSize, 0)) {
            free(compressedBuf);
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Failed to read compressed file");
            return nil;
        }

        compression_algorithm primaryAlg = COMPRESSION_LZ4;
        nvdCompressionAlgorithmForMethod(_compressionMethod, NO, &primaryAlg);

        /* Try decoding with progressively larger destination buffers. */
        size_t dstCap = (size_t)_fileSize * 4;
        if (dstCap < 4096) dstCap = 4096;
        const size_t maxCap = 512ULL * 1024 * 1024;
        uint8_t *dstBuf = NULL;
        size_t decoded = 0;

        for (int attempt = 0; attempt < 2 && decoded == 0; attempt++) {
            compression_algorithm alg = (attempt == 0) ? primaryAlg : COMPRESSION_LZ4_RAW;
            if (attempt == 1 && _compressionMethod != MTLIOCompressionMethodLZ4)
                break;
            size_t cap = dstCap;
            while (cap <= maxCap) {
                dstBuf = (uint8_t *)malloc(cap);
                if (!dstBuf) break;
                size_t n = compression_decode_buffer(dstBuf, cap, compressedBuf, (size_t)_fileSize, NULL, alg);
                if (n > 0 && n < cap) {
                    decoded = n;
                    break;
                }
                free(dstBuf);
                dstBuf = NULL;
                if (n == 0)
                    break;
                cap *= 2;
            }
        }
        free(compressedBuf);

        if (!dstBuf || decoded == 0) {
            free(dstBuf);
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Failed to decompress MTLIO stream");
            return nil;
        }
        _decodedStream = [NSData dataWithBytesNoCopy:dstBuf length:decoded freeWhenDone:YES];
        return _decodedStream;
    }
}

- (BOOL)readBytes:(void *)destination
             size:(NSUInteger)size
           offset:(NSUInteger)offset
            error:(NSError *__autoreleasing _Nullable *)error
{
    if (size == 0)
        return YES;
    if (!destination) {
        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Destination pointer is NULL");
        return NO;
    }

    if (!_isCompressed) {
        if (offset > _fileSize || size > _fileSize - offset) {
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Read extends past end of raw MTLIO file");
            return NO;
        }
        if (!nvdPreadExact(_fd, destination, size, offset)) {
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Short read from raw MTLIO file");
            return NO;
        }
        return YES;
    }

    if (_isPackContainer) {
        compression_algorithm alg = COMPRESSION_LZ4_RAW;
        if (!nvdCompressionAlgorithmForMethod(_compressionMethod, YES, &alg)) {
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Unsupported compression codec");
            return NO;
        }

        uint8_t *outPtr = (uint8_t *)destination;
        NSUInteger remaining = size;
        uint64_t curOff = offset;

        uint8_t *chunkPlain = (uint8_t *)malloc((size_t)_chunkSize);
        if (!chunkPlain) {
            if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Out of memory allocating decompression buffer");
            return NO;
        }

        BOOL ok = YES;
        while (remaining > 0) {
            uint64_t chunkIdx = curOff / _chunkSize;
            uint64_t inChunkOff = curOff % _chunkSize;
            if (chunkIdx >= _chunkCount) {
                if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Read extends past end of compressed MTLIO container");
                ok = NO;
                break;
            }
            nvd_io_chunk_t chunk = _chunks[chunkIdx];
            size_t decodedLen = 0;

            if (chunk.flags == 0) {
                if (chunk.size > _chunkSize || !nvdPreadExact(_fd, chunkPlain, (size_t)chunk.size, chunk.offset)) {
                    if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Failed reading uncompressed chunk from MTLIO container");
                    ok = NO;
                    break;
                }
                decodedLen = (size_t)chunk.size;
            } else {
                uint8_t *compBuf = (uint8_t *)malloc((size_t)chunk.size);
                if (!compBuf) {
                    if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Out of memory reading compressed chunk");
                    ok = NO;
                    break;
                }
                BOOL readOK = nvdPreadExact(_fd, compBuf, (size_t)chunk.size, chunk.offset);
                if (readOK) {
                    decodedLen = compression_decode_buffer(chunkPlain, (size_t)_chunkSize,
                                                           compBuf, (size_t)chunk.size,
                                                           NULL, alg);
                }
                free(compBuf);
                if (!readOK || decodedLen == 0) {
                    if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Failed decompressing MTLIO chunk");
                    ok = NO;
                    break;
                }
            }

            if (inChunkOff >= decodedLen) {
                if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Read offset exceeds decompressed chunk length");
                ok = NO;
                break;
            }
            size_t avail = decodedLen - (size_t)inChunkOff;
            size_t toCopy = remaining < avail ? remaining : avail;
            memcpy(outPtr, chunkPlain + inChunkOff, toCopy);
            outPtr += toCopy;
            curOff += toCopy;
            remaining -= toCopy;
        }

        free(chunkPlain);
        return ok;
    }

    /* Non-chunked raw libcompression stream fallback */
    NSData *plain = [self decodeRawStreamError:error];
    if (!plain)
        return NO;
    if (offset > plain.length || size > plain.length - offset) {
        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Read extends past end of decompressed MTLIO stream");
        return NO;
    }
    memcpy(destination, (const uint8_t *)plain.bytes + offset, size);
    return YES;
}

@end

/* --------------------------------------------------------------------------
 * Internal IO Command Op
 * -------------------------------------------------------------------------- */

typedef NS_ENUM(NSInteger, NVDMTLIOOpKind) {
    NVDMTLIOOpLoadBytes = 0,
    NVDMTLIOOpLoadBuffer = 1,
    NVDMTLIOOpLoadTexture = 2,
    NVDMTLIOOpWaitEvent = 3,
    NVDMTLIOOpSignalEvent = 4,
    NVDMTLIOOpBarrier = 5,
};

@interface NVDMTLIOOp : NSObject
@property (nonatomic) NVDMTLIOOpKind kind;
@property (nonatomic) void *rawPtr;
@property (nonatomic, strong, nullable) id<MTLBuffer> buffer;
@property (nonatomic, strong, nullable) id<MTLTexture> texture;
@property (nonatomic, strong, nullable) id<MTLIOFileHandle> sourceHandle;
@property (nonatomic) NSUInteger sourceOffset;
@property (nonatomic) NSUInteger destOffset;
@property (nonatomic) NSUInteger size;
@property (nonatomic) NSUInteger slice;
@property (nonatomic) NSUInteger level;
@property (nonatomic) MTLSize textureSize;
@property (nonatomic) NSUInteger sourceBytesPerRow;
@property (nonatomic) NSUInteger sourceBytesPerImage;
@property (nonatomic) MTLOrigin destinationOrigin;
@property (nonatomic, strong, nullable) id<MTLSharedEvent> event;
@property (nonatomic) uint64_t eventValue;
@end

@implementation NVDMTLIOOp
@end

@interface NVDMTLIOStatusCopy : NSObject
@property (nonatomic, strong) id<MTLBuffer> buffer;
@property (nonatomic) NSUInteger offset;
@end

@implementation NVDMTLIOStatusCopy
@end

/* --------------------------------------------------------------------------
 * NVDMTLIOCommandBuffer
 * -------------------------------------------------------------------------- */

@interface NVDMTLIOCommandBuffer ()
- (void)executeOnQueue;
@end

@interface NVDMTLIOCommandQueue ()
- (void)submitCommandBuffer:(NVDMTLIOCommandBuffer *)cmdBuf;
@end

@implementation NVDMTLIOCommandBuffer {
    NVDMTLIOCommandQueue *_queue;
    BOOL _retainedReferences;
    NSString *_label;
    NSMutableArray<NVDMTLIOOp *> *_ops;
    NSMutableArray<NVDMTLIOStatusCopy *> *_statusCopies;
    NSMutableArray<MTLIOCommandBufferHandler> *_completedHandlers;
    NSMutableArray<NSString *> *_debugGroups;
    NSMutableArray *_retainedObjects;
    _Atomic(MTLIOStatus) _status;
    _Atomic(BOOL) _cancelRequested;
    BOOL _enqueued;
    BOOL _committed;
    NSError *_error;
    dispatch_group_t _completedGroup;
    BOOL _completedLeft;
}

@synthesize label = _label;

- (nullable instancetype)initWithQueue:(NVDMTLIOCommandQueue *)queue
                    retainedReferences:(BOOL)retainedReferences
{
    if (!queue)
        return nil;
    self = [super init];
    if (!self)
        return nil;
    _queue = queue;
    _retainedReferences = retainedReferences;
    _ops = [NSMutableArray array];
    _statusCopies = [NSMutableArray array];
    _completedHandlers = [NSMutableArray array];
    _debugGroups = [NSMutableArray array];
    _retainedObjects = retainedReferences ? [NSMutableArray array] : nil;
    atomic_init(&_status, MTLIOStatusPending);
    atomic_init(&_cancelRequested, NO);
    _completedGroup = dispatch_group_create();
    dispatch_group_enter(_completedGroup);
    return self;
}

- (void)dealloc
{
    if (_completedGroup && !_completedLeft) {
        _completedLeft = YES;
        dispatch_group_leave(_completedGroup);
    }
}

- (void)retainIfNeeded:(id _Nullable)obj
{
    if (_retainedReferences && obj)
        [_retainedObjects addObject:obj];
}

- (MTLIOStatus)status
{
    return atomic_load_explicit(&_status, memory_order_acquire);
}

- (nullable NSError *)error
{
    @synchronized (self) { return _error; }
}

- (void)addCompletedHandler:(MTLIOCommandBufferHandler)block
{
    if (!block)
        return;
    BOOL alreadyDone = NO;
    @synchronized (self) {
        MTLIOStatus st = atomic_load_explicit(&_status, memory_order_acquire);
        if (st != MTLIOStatusPending) {
            alreadyDone = YES;
        } else {
            [_completedHandlers addObject:[block copy]];
        }
    }
    if (alreadyDone)
        block(self);
}

- (void)loadBytes:(void *)pointer
             size:(NSUInteger)size
     sourceHandle:(id<MTLIOFileHandle>)sourceHandle
sourceHandleOffset:(NSUInteger)sourceHandleOffset
{
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpLoadBytes;
    op.rawPtr = pointer;
    op.size = size;
    op.sourceHandle = sourceHandle;
    op.sourceOffset = sourceHandleOffset;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:sourceHandle];
        [_ops addObject:op];
    }
}

- (void)loadBuffer:(id<MTLBuffer>)buffer
            offset:(NSUInteger)offset
              size:(NSUInteger)size
      sourceHandle:(id<MTLIOFileHandle>)sourceHandle
sourceHandleOffset:(NSUInteger)sourceHandleOffset
{
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpLoadBuffer;
    op.buffer = buffer;
    op.destOffset = offset;
    op.size = size;
    op.sourceHandle = sourceHandle;
    op.sourceOffset = sourceHandleOffset;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:buffer];
        [self retainIfNeeded:sourceHandle];
        [_ops addObject:op];
    }
}

- (void)loadTexture:(id<MTLTexture>)texture
              slice:(NSUInteger)slice
              level:(NSUInteger)level
               size:(MTLSize)size
  sourceBytesPerRow:(NSUInteger)sourceBytesPerRow
sourceBytesPerImage:(NSUInteger)sourceBytesPerImage
  destinationOrigin:(MTLOrigin)destinationOrigin
       sourceHandle:(id<MTLIOFileHandle>)sourceHandle
 sourceHandleOffset:(NSUInteger)sourceHandleOffset
{
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpLoadTexture;
    op.texture = texture;
    op.slice = slice;
    op.level = level;
    op.textureSize = size;
    op.sourceBytesPerRow = sourceBytesPerRow;
    op.sourceBytesPerImage = sourceBytesPerImage;
    op.destinationOrigin = destinationOrigin;
    op.sourceHandle = sourceHandle;
    op.sourceOffset = sourceHandleOffset;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:texture];
        [self retainIfNeeded:sourceHandle];
        [_ops addObject:op];
    }
}

- (void)copyStatusToBuffer:(id<MTLBuffer>)buffer offset:(NSUInteger)offset
{
    if (!buffer)
        return;
    NVDMTLIOStatusCopy *sc = [[NVDMTLIOStatusCopy alloc] init];
    sc.buffer = buffer;
    sc.offset = offset;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:buffer];
        [_statusCopies addObject:sc];
    }
}

- (void)waitForEvent:(id<MTLSharedEvent>)event value:(uint64_t)value
{
    if (!event)
        return;
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpWaitEvent;
    op.event = event;
    op.eventValue = value;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:event];
        [_ops addObject:op];
    }
}

- (void)signalEvent:(id<MTLSharedEvent>)event value:(uint64_t)value
{
    if (!event)
        return;
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpSignalEvent;
    op.event = event;
    op.eventValue = value;
    @synchronized (self) {
        if (_committed) return;
        [self retainIfNeeded:event];
        [_ops addObject:op];
    }
}

- (void)addBarrier
{
    NVDMTLIOOp *op = [[NVDMTLIOOp alloc] init];
    op.kind = NVDMTLIOOpBarrier;
    @synchronized (self) {
        if (_committed) return;
        [_ops addObject:op];
    }
}

- (void)pushDebugGroup:(NSString *)string
{
    @synchronized (self) {
        if (string) [_debugGroups addObject:[string copy]];
    }
}

- (void)popDebugGroup
{
    @synchronized (self) {
        if (_debugGroups.count > 0) [_debugGroups removeLastObject];
    }
}

- (void)enqueue
{
    @synchronized (self) {
        _enqueued = YES;
    }
}

- (void)tryCancel
{
    atomic_store_explicit(&_cancelRequested, YES, memory_order_release);
}

- (void)commit
{
    @synchronized (self) {
        if (_committed)
            return;
        _enqueued = YES;
        _committed = YES;
    }
    [_queue submitCommandBuffer:self];
}

- (void)waitUntilCompleted
{
    dispatch_group_wait(_completedGroup, DISPATCH_TIME_FOREVER);
}

- (void)finishWithStatus:(MTLIOStatus)finalStatus error:(nullable NSError *)err
{
    NSArray<MTLIOCommandBufferHandler> *handlers = nil;
    NSArray<NVDMTLIOStatusCopy *> *statusCopies = nil;

    @synchronized (self) {
        _error = err;
        atomic_store_explicit(&_status, finalStatus, memory_order_release);
        handlers = [_completedHandlers copy];
        [_completedHandlers removeAllObjects];
        statusCopies = [_statusCopies copy];
    }

    for (NVDMTLIOStatusCopy *sc in statusCopies) {
        if (!sc.buffer || !sc.buffer.contents)
            continue;
        if (sc.offset <= sc.buffer.length && sizeof(MTLIOStatus) <= sc.buffer.length - sc.offset) {
            MTLIOStatus stVal = finalStatus;
            memcpy((uint8_t *)sc.buffer.contents + sc.offset, &stVal, sizeof(stVal));
            if (sc.buffer.storageMode == MTLStorageModeManaged)
                [sc.buffer didModifyRange:NSMakeRange(sc.offset, sizeof(stVal))];
        } else if (sc.offset <= sc.buffer.length && sizeof(uint32_t) <= sc.buffer.length - sc.offset) {
            uint32_t stVal = (uint32_t)finalStatus;
            memcpy((uint8_t *)sc.buffer.contents + sc.offset, &stVal, sizeof(stVal));
            if (sc.buffer.storageMode == MTLStorageModeManaged)
                [sc.buffer didModifyRange:NSMakeRange(sc.offset, sizeof(stVal))];
        }
    }

    for (MTLIOCommandBufferHandler handler in handlers) {
        handler(self);
    }

    @synchronized (self) {
        if (!_completedLeft) {
            _completedLeft = YES;
            dispatch_group_leave(_completedGroup);
        }
    }
}

- (void)executeOnQueue
{
    NSArray<NVDMTLIOOp *> *ops = nil;
    @synchronized (self) {
        ops = [_ops copy];
    }

    MTLIOStatus finalStatus = MTLIOStatusComplete;
    NSError *finalError = nil;

    for (NVDMTLIOOp *op in ops) {
        if (atomic_load_explicit(&_cancelRequested, memory_order_acquire)) {
            finalStatus = MTLIOStatusCancelled;
            break;
        }

        switch (op.kind) {
        case NVDMTLIOOpBarrier:
            /* Commands execute in-order within this buffer; barrier separates phases. */
            break;

        case NVDMTLIOOpWaitEvent: {
            id<MTLSharedEvent> ev = op.event;
            while (ev.signaledValue < op.eventValue) {
                if (atomic_load_explicit(&_cancelRequested, memory_order_acquire)) {
                    finalStatus = MTLIOStatusCancelled;
                    break;
                }
                [ev waitUntilSignaledValue:op.eventValue timeoutMS:10];
            }
            break;
        }

        case NVDMTLIOOpSignalEvent:
            op.event.signaledValue = op.eventValue;
            break;

        case NVDMTLIOOpLoadBytes: {
            if (![op.sourceHandle isKindOfClass:[NVDMTLIOFileHandle class]]) {
                finalStatus = MTLIOStatusError;
                finalError = nvdMakeIOError(MTLIOErrorInternal, @"Invalid MTLIOFileHandle");
                break;
            }
            NSError *ioErr = nil;
            if (![(NVDMTLIOFileHandle *)op.sourceHandle readBytes:op.rawPtr
                                                             size:op.size
                                                           offset:op.sourceOffset
                                                            error:&ioErr]) {
                finalStatus = MTLIOStatusError;
                finalError = ioErr ?: nvdMakeIOError(MTLIOErrorInternal, @"loadBytes failed");
            }
            break;
        }

        case NVDMTLIOOpLoadBuffer: {
            if (![op.sourceHandle isKindOfClass:[NVDMTLIOFileHandle class]] ||
                !op.buffer || op.buffer.device != _queue.nvdDevice || !op.buffer.contents ||
                op.destOffset > op.buffer.length || op.size > op.buffer.length - op.destOffset) {
                finalStatus = MTLIOStatusError;
                finalError = nvdMakeIOError(MTLIOErrorInternal, @"Invalid destination buffer or range for loadBuffer");
                break;
            }
            NSError *ioErr = nil;
            uint8_t *dst = (uint8_t *)op.buffer.contents + op.destOffset;
            if (![(NVDMTLIOFileHandle *)op.sourceHandle readBytes:dst
                                                             size:op.size
                                                           offset:op.sourceOffset
                                                            error:&ioErr]) {
                finalStatus = MTLIOStatusError;
                finalError = ioErr ?: nvdMakeIOError(MTLIOErrorInternal, @"loadBuffer failed");
                break;
            }
            if (op.buffer.storageMode == MTLStorageModeManaged)
                [op.buffer didModifyRange:NSMakeRange(op.destOffset, op.size)];
            break;
        }

        case NVDMTLIOOpLoadTexture: {
            if (![op.sourceHandle isKindOfClass:[NVDMTLIOFileHandle class]] ||
                !op.texture || op.texture.device != _queue.nvdDevice ||
                op.textureSize.width == 0 || op.textureSize.height == 0 || op.textureSize.depth == 0) {
                finalStatus = MTLIOStatusError;
                finalError = nvdMakeIOError(MTLIOErrorInternal, @"Invalid texture or extent for loadTexture");
                break;
            }
            NSUInteger bpp = 4;
            if ([op.texture isKindOfClass:[NVDMTLTexture class]]) {
                NSUInteger tb = [(NVDMTLTexture *)op.texture texelBytes];
                if (tb > 0) bpp = tb;
            }
            NSUInteger rowBytes = op.sourceBytesPerRow ? op.sourceBytesPerRow : (op.textureSize.width * bpp);
            NSUInteger imgBytes = op.sourceBytesPerImage ? op.sourceBytesPerImage : (rowBytes * op.textureSize.height);
            NSUInteger totalBytes = (op.textureSize.depth > 1)
                ? (imgBytes * (op.textureSize.depth - 1) + rowBytes * (op.textureSize.height - 1) + op.textureSize.width * bpp)
                : ((op.textureSize.height > 1)
                    ? (rowBytes * (op.textureSize.height - 1) + op.textureSize.width * bpp)
                    : (op.textureSize.width * bpp));

            id<MTLIOScratchBuffer> scratchObj = nil;
            void *stagingPtr = NULL;
            BOOL freeStaging = NO;

            id<MTLIOScratchBufferAllocator> alloc = _queue.scratchBufferAllocator;
            if (alloc) {
                scratchObj = [alloc newScratchBufferWithMinimumSize:totalBytes];
                /* Per MTLIOCommandQueue.h: returning nil cancels the command buffer. */
                if (!scratchObj || !scratchObj.buffer || !scratchObj.buffer.contents ||
                    scratchObj.buffer.length < totalBytes) {
                    finalStatus = MTLIOStatusCancelled;
                    break;
                }
                stagingPtr = scratchObj.buffer.contents;
            } else {
                stagingPtr = malloc(totalBytes);
                if (!stagingPtr) {
                    finalStatus = MTLIOStatusError;
                    finalError = nvdMakeIOError(MTLIOErrorInternal, @"Out of memory allocating texture staging buffer");
                    break;
                }
                freeStaging = YES;
            }

            NSError *ioErr = nil;
            BOOL ok = [(NVDMTLIOFileHandle *)op.sourceHandle readBytes:stagingPtr
                                                                  size:totalBytes
                                                                offset:op.sourceOffset
                                                                 error:&ioErr];
            if (ok) {
                MTLRegion region = MTLRegionMake3D(op.destinationOrigin.x,
                                                   op.destinationOrigin.y,
                                                   op.destinationOrigin.z,
                                                   op.textureSize.width,
                                                   op.textureSize.height,
                                                   op.textureSize.depth);
                [op.texture replaceRegion:region
                              mipmapLevel:op.level
                                    slice:op.slice
                                withBytes:stagingPtr
                              bytesPerRow:rowBytes
                            bytesPerImage:imgBytes];
            } else {
                finalStatus = MTLIOStatusError;
                finalError = ioErr ?: nvdMakeIOError(MTLIOErrorInternal, @"loadTexture read failed");
            }

            if (freeStaging)
                free(stagingPtr);
            scratchObj = nil;
            break;
        }
        }

        if (finalStatus != MTLIOStatusComplete)
            break;
    }

    if (finalStatus == MTLIOStatusComplete && atomic_load_explicit(&_cancelRequested, memory_order_acquire))
        finalStatus = MTLIOStatusCancelled;

    [self finishWithStatus:finalStatus error:finalError];
}

@end

/* --------------------------------------------------------------------------
 * NVDMTLIOCommandQueue
 * -------------------------------------------------------------------------- */

@implementation NVDMTLIOCommandQueue {
    NVDMTLDevice *_nvdDevice;
    NSString *_label;
    MTLIOCommandQueueType _type;
    MTLIOPriority _priority;
    NSUInteger _maxCommandBufferCount;
    NSUInteger _maxCommandsInFlight;
    id<MTLIOScratchBufferAllocator> _scratchBufferAllocator;
    dispatch_queue_t _workQueue;
    dispatch_semaphore_t _inFlightSemaphore;
}

@synthesize nvdDevice = _nvdDevice;
@synthesize label = _label;
@synthesize type = _type;
@synthesize priority = _priority;
@synthesize maxCommandBufferCount = _maxCommandBufferCount;
@synthesize maxCommandsInFlight = _maxCommandsInFlight;
@synthesize scratchBufferAllocator = _scratchBufferAllocator;

- (nullable instancetype)initWithDevice:(NVDMTLDevice *)device
                             descriptor:(MTLIOCommandQueueDescriptor *)descriptor
                                  error:(NSError *__autoreleasing _Nullable *)error
{
    if (!device || !descriptor) {
        if (error) *error = nvdMakeIOError(MTLIOErrorInternal, @"Invalid device or MTLIOCommandQueueDescriptor");
        return nil;
    }
    self = [super init];
    if (!self)
        return nil;

    _nvdDevice = device;
    _type = descriptor.type;
    _priority = descriptor.priority;
    _maxCommandBufferCount = descriptor.maxCommandBufferCount ? descriptor.maxCommandBufferCount : 64;
    _maxCommandsInFlight = descriptor.maxCommandsInFlight;
    _scratchBufferAllocator = descriptor.scratchBufferAllocator;

    dispatch_qos_class_t qos = QOS_CLASS_DEFAULT;
    if (_priority == MTLIOPriorityHigh) qos = QOS_CLASS_USER_INITIATED;
    else if (_priority == MTLIOPriorityLow) qos = QOS_CLASS_UTILITY;

    dispatch_queue_attr_t baseAttr = (_type == MTLIOCommandQueueTypeConcurrent)
        ? DISPATCH_QUEUE_CONCURRENT : DISPATCH_QUEUE_SERIAL;
    dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(baseAttr, qos, 0);
    _workQueue = dispatch_queue_create(_type == MTLIOCommandQueueTypeConcurrent
                                       ? "org.nvdriver.NVDMetal.io.concurrent"
                                       : "org.nvdriver.NVDMetal.io.serial",
                                       attr);
    if (_maxCommandsInFlight > 0)
        _inFlightSemaphore = dispatch_semaphore_create((long)_maxCommandsInFlight);
    return self;
}

- (void)enqueueBarrier
{
    if (_type == MTLIOCommandQueueTypeConcurrent) {
        dispatch_barrier_async(_workQueue, ^{});
    }
}

- (id<MTLIOCommandBuffer>)commandBuffer
{
    return [[NVDMTLIOCommandBuffer alloc] initWithQueue:self retainedReferences:YES];
}

- (id<MTLIOCommandBuffer>)commandBufferWithUnretainedReferences
{
    return [[NVDMTLIOCommandBuffer alloc] initWithQueue:self retainedReferences:NO];
}

- (void)submitCommandBuffer:(NVDMTLIOCommandBuffer *)cmdBuf
{
    dispatch_semaphore_t sem = _inFlightSemaphore;
    dispatch_async(_workQueue, ^{
        if (sem)
            dispatch_semaphore_wait(sem, DISPATCH_TIME_FOREVER);
        @autoreleasepool {
            [cmdBuf executeOnQueue];
        }
        if (sem)
            dispatch_semaphore_signal(sem);
    });
}

@end
