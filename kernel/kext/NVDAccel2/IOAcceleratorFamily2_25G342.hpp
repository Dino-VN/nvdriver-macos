// SPDX-License-Identifier: MIT
#pragma once

#include <IOKit/graphics/IOAccelerator.h>
#include <IOKit/IOUserClient.h>

#if !defined(__x86_64__)
#error "These declarations describe IOAcceleratorFamily2 487.4.4 on x86_64 build 25G342"
#endif

class IOAccel2DContext2;
class IOAccelBlockFence;
class IOAccelCLContext2;
class IOAccelCommandDescriptor;
class IOAccelCommandQueue;
class IOAccelContext2;
class IOAccelContextEventFence;
class IOAccelDevice2;
class IOAccelDisplayMachine;
class IOAccelDisplayPipe;
class IOAccelDrawable2;
class IOAccelEventMachine2;
class IOAccelEventQueue;
class IOAccelGLContext2;
class IOAccelMemory;
class IOAccelMemoryMap;
class IOAccelRemoteMemory;
class IOAccelResource2;
class IOAccelShared2;
class IOAccelSharedUserClient2;
class IOAccelStatistics2;
class IOAccelSurface;
class IOAccelSysMemory;
class IOAccelTask;
class IOAccelEventFence;
class IOAccelDeviceShmem;
class IOAccelSegmentResourceList;
struct IOAccelSegmentResourceListHeader;
struct IOAccelKernelCommand;
enum eIOAccelCommandQueuePriority : unsigned int;
class IOAccelVidMemory;
class IOAccelVideoContext2;
class IOBufferMemoryDescriptor;
class IODMACommand;
class IOFramebuffer;
class IOMemoryDescriptor;
class IOPCIDevice;
class IORangeAllocator;
class IOSurface;
struct IOAccelAllocationInfo;
struct IOAccelClientSharedRO;
struct IOAccelClientSharedRW;
struct IOAccelEvent;
struct vendevtBarrierRec;
struct vendevtCommandRec;
class IOAccelChannel2;
class IOAccelDisplayPipeTransaction2;
struct IOAccelDisplayPipeScaler;
struct IOAccelGetResourceInfoReturnData;
struct IOAccelNewResourceArgs;
struct IOAccelResourcePrivate;

// IOAccelSurface is a concrete family-owned user client on 25G342.  The
// family allocates it through its metaclass from IOGraphicsAccelerator2's
// type-0 path, so this declaration intentionally exposes only the inherited
// IOUserClient ABI.  The family supplies the concrete vtable and all surface
// selectors.  The measured 0x1338 instance size keeps compile-time layout
// checks honest without copying private implementation fields.
class IOAccelSurface : public IOUserClient {
    OSDeclareAbstractStructors(IOAccelSurface)

private:
    alignas(8) unsigned char familyStorage_[0x1338 - sizeof(IOUserClient)];
};

static_assert(sizeof(IOAccelSurface) == 0x1338);
static_assert(alignof(IOAccelSurface) == 8);


// The family initializes this structure. Only offset 0 is accessed here.
// SKC: IOGraphicsAccelerator2::initializeConfigStructure and
// AppleParavirtAccelerator::populateAccelConfig.
struct IOAccelConfig {
    const char *driverName;
};

// Inherited virtuals for which only the parameter ABI has been measured.
// An incomplete result type prevents calling them through these declarations.
struct IOAccelUnmeasuredResult;

// All inherited slots, including destructor and metaclass slots, are listed in
// IOAcceleratorFamily2_25G342.vtables.tsv. The SDK supplies slots 0–265.
// Private slot declarations below are ordered by the x86_64 SKC address point.
class IOGraphicsAccelerator2 : public IOAccelerator {
    OSDeclareAbstractStructors(IOGraphicsAccelerator2)

public:
    using IOAccelerator::newUserClient;
    void free() override;
    IOReturn setProperties(OSObject *) override;
    bool requestTerminate(IOService *, IOOptionBits) override;
    bool didTerminate(IOService *, IOOptionBits, bool *) override;
    IOReturn configureReport(IOReportChannelList *, IOReportConfigureAction, void *, void *) override;
    IOReturn updateReport(IOReportChannelList *, IOReportUpdateAction, void *, void *) override;
    bool start(IOService *) override;
    void stop(IOService *) override;
    bool terminate(IOOptionBits) override;
    bool finalize(IOOptionBits) override;
    IOWorkLoop *getWorkLoop() const override;
    IOReturn requestProbe(IOOptionBits) override;
    IOReturn message(UInt32, IOService *, void *) override;
    IOReturn newUserClient(task_t, void *, UInt32, IOUserClient **) override;

protected:
    void enableAccelerator();

    virtual void acceleratorDidLock(const char *, int); // 266
    virtual void acceleratorWillUnlock(const char *, int); // 267
    virtual unsigned long long tmpTotalVRAM(); // 268
    virtual unsigned long long totalTextureMemory(); // 269
    virtual bool isIdle(); // 270
    virtual IOMemoryDescriptor *getStampMemory(unsigned int *) = 0; // 271
    virtual IOAccelEventMachine2 *createEventMachine(); // 272
    virtual IOAccelEventMachine2 *newEventMachine() = 0; // 273
    virtual IOAccelClientSharedRO *newClientSharedRO(); // 274
    virtual IOAccelClientSharedRW *newClientSharedRW(); // 275
    virtual void deleteClientSharedRO(IOAccelClientSharedRO *); // 276
    virtual void deleteClientSharedRW(IOAccelClientSharedRW *); // 277
    virtual IOAccelShared2 *createShared(task_t); // 278
    virtual IOAccelSysMemory *createSysMemory(); // 279
    virtual IOAccelVidMemory *createVidMemory(IOAccelShared2 *, IOAccelResource2 *, unsigned long long, void *); // 280
    virtual IOAccelMemoryMap *createMemoryMap(IOAccelTask *, IOAccelMemory *, unsigned int); // 281
    virtual IOAccelResource2 *createResource(IOAccelShared2 *, unsigned int); // 282
    virtual IOAccelCommandDescriptor *createCommandDescriptor(); // 283
    virtual void deleteCommandDescriptor(IOAccelCommandDescriptor *); // 284
    virtual IOAccelBlockFence *newBlockFence(); // 285
    virtual void scrubEvents(); // 286
    virtual IOAccelDrawable2 *createDrawable(IOAccelSurface *, IOAccelShared2 *, bool); // 287
    virtual unsigned int resourceTypeForIOSurface(IOSurface *); // 288
    virtual IOAccelDisplayPipe *createDisplayPipe(IOFramebuffer *, unsigned int); // 289
    virtual IOMemoryDescriptor *createMemoryDescriptorWithAddressRange( // 290
        unsigned long long, unsigned long long, unsigned int, task_t);
    virtual IOMemoryDescriptor *createMemoryDescriptorWithPersistentMemoryDescriptor(IOMemoryDescriptor *); // 291
    virtual IOBufferMemoryDescriptor *createBufferMemoryDescriptorWithOptions( // 292
        unsigned int, unsigned long, unsigned long);
    virtual IOBufferMemoryDescriptor *createBufferMemoryDescriptorInTaskWithOptions( // 293
        task_t, unsigned int, unsigned long, unsigned long);
    virtual void freeAllGPUMappings(); // 294
    virtual bool freeWaitToPrepareVidMemory(IOAccelVidMemory *, bool, bool); // 295
    virtual bool freeWaitToPrepareVidMap(IOAccelMemoryMap *, bool, bool); // 296
    virtual void unwireAllVidMemory(); // 297
    virtual void freeAllVidMemoryMappings(); // 298
    virtual IOAccelUnmeasuredResult pageoffSurfaceInLinear(); // 299
    virtual bool freeWaitToPrepareSysMemory(IOAccelSysMemory *, bool); // 300
    virtual bool freeWaitToPrepareSysMap(IOAccelMemoryMap *, bool); // 301
    virtual void collectGartWirings(); // 302
    virtual void unwireAllSysMemory(); // 303
    virtual void freeAllSysMemoryMappings(); // 304
    virtual unsigned long long getMaxSingleSysMemorySize(); // 305
    virtual unsigned long long getMaxWiredSysMemorySize(); // 306
    virtual IOAccelTask *createUserGPUTask() = 0; // 307
    virtual void acceleratorFinalize(); // 308
    virtual bool submitSwapCopy(IOAccelEvent *, IOAccelResource2 *, IOAccelResource2 *); // 309
    virtual void populateAccelConfig(IOAccelConfig *) = 0; // 310
    virtual unsigned long long calcMaxGPUPhysicalMemoryBytes(unsigned long long); // 311
    virtual bool configureDevice(IOPCIDevice *) = 0; // 312
    virtual void teardownDevice(IOPCIDevice *) = 0; // 313
    virtual IOAccelTask *createKernelGPUTask() = 0; // 314
    virtual void systemWillSleep(); // 315
    virtual void systemDidWake(); // 316
    virtual void systemWillChangeSpeed(); // 317
    virtual void systemDidChangeSpeed(); // 318
    virtual bool configIsHeadless(); // 319
    virtual IOAccelDisplayMachine *newDisplayMachine() = 0; // 320
    virtual IOAccelShared2 *newShared(); // 321
    virtual IOAccelSharedUserClient2 *newSharedUserClient(); // 322
    virtual IOAccelDevice2 *newDevice(); // 323
    virtual IOAccelGLContext2 *newGLContext() = 0; // 324
    virtual IOAccelCLContext2 *newCLContext() = 0; // 325
    virtual IOAccelSurface *newSurface() = 0; // 326
    virtual IOAccel2DContext2 *new2DContext() = 0; // 327
    virtual IOAccelVideoContext2 *newVideoContext() = 0; // 328
    virtual IOAccelDisplayPipe *newDisplayPipe(); // 329
    virtual IOAccelDrawable2 *newDrawable(); // 330
    virtual IOAccelContext2 *newContext(unsigned int); // 331
    virtual IOAccelSysMemory *newSysMemory() = 0; // 332
    virtual IOAccelVidMemory *newVidMemory() = 0; // 333
    virtual IOAccelResource2 *newResource() = 0; // 334
    virtual IOAccelCommandDescriptor *newCommandDescriptor(); // 335
    virtual IOAccelStatistics2 *newStatistics(); // 336
    virtual IOAccelMemoryMap *newMemoryMap() = 0; // 337
    virtual unsigned long long getMaxResourceSize(); // 338
    virtual IOAccelRemoteMemory *newRemoteMemory(); // 339
    virtual IOAccelRemoteMemory *createRemoteMemory(IOAccelShared2 *, unsigned long long, unsigned int, unsigned int); // 340
    virtual IOAccelContextEventFence *newContextEventFence(); // 341
    virtual IODMACommand *createIODMACommand(); // 342
    virtual void triage(char **, unsigned long long *); // 343
    virtual void _RESERVEDIOGraphicsAccelerator3(); // 344
    virtual void _RESERVEDIOGraphicsAccelerator4(); // 345
    virtual void _RESERVEDIOGraphicsAccelerator5(); // 346
    virtual void describeDriverAllocations(IOAccelAllocationInfo *); // 347
    virtual IOAccelCommandQueue *newCommandQueue(); // 348
    virtual void ktraceStateChanged(); // 349

private:
    unsigned char familyStorage_[0xdd8 - 0x88];
};

// The MetaClass constructors in IOGraphicsFamily and IOAcceleratorFamily2
// pass 0x88 and 0xdd8, respectively, to OSMetaClass::OSMetaClass.
static_assert(sizeof(IOAccelerator) == 0x88);
static_assert(sizeof(IOGraphicsAccelerator2) == 0xdd8);
static_assert(alignof(IOGraphicsAccelerator2) == 8);

class IOAccelDisplayMachine : public IOService {
    OSDeclareAbstractStructors(IOAccelDisplayMachine)

protected:
    using IOService::init;
    using IOService::start;
    using IOService::stop;
    void free() override;

public:
    virtual void init(IOGraphicsAccelerator2 *); // 266
    virtual bool start(IOPCIDevice *); // 267
    virtual void stop(); // 268
    virtual bool displayModeWillChange() = 0; // 269
    virtual bool displayModeDidChange() = 0; // 270

protected:
    virtual IOAccelVidMemory *initFramebufferResource( // 271
        unsigned int, unsigned int, IOFramebuffer *, IOAccelResource2 *);
    virtual void destroyFramebufferResource(unsigned int, unsigned int, IOFramebuffer *, IOAccelResource2 *); // 272
    virtual void triage(char **, unsigned long long *); // 273
    virtual void _RESERVEDIOAccelDisplayMachine1(); // 274
    virtual void _RESERVEDIOAccelDisplayMachine2(); // 275
    virtual void _RESERVEDIOAccelDisplayMachine3(); // 276
    virtual void _RESERVEDIOAccelDisplayMachine4(); // 277
    virtual void _RESERVEDIOAccelDisplayMachine5(); // 278
    virtual IOAccelUnmeasuredResult framebuffer_will_power_off(unsigned int); // 279
    virtual IOAccelUnmeasuredResult framebuffer_did_power_on(unsigned int); // 280
    virtual bool display_mode_will_change(unsigned int); // 281
    virtual bool display_mode_did_change(unsigned int); // 282
    virtual bool found_framebuffer(IOFramebuffer *); // 283

private:
    unsigned char familyStorage_[0x178 - 0x88];
};

// 25G342 SystemKC MetaClass constructors and memory-slots.tsv. The family
// calls slot 35 after the accelerator's slot 332 returns a new instance.
// Opaque results are inherited only, never called by NVD.
class IOAccelMemory : public OSObject {
    OSDeclareAbstractStructors(IOAccelMemory)

public:
    void release() const override;

protected:
    using OSObject::init;
    void free() override;
    virtual bool init(IOGraphicsAccelerator2 *); // 35
public:
    virtual unsigned long long getLength() const; // 36
protected:
    virtual IOAccelUnmeasuredResult getDirtySize() const = 0;
    virtual IOAccelUnmeasuredResult getResidentSize() const = 0;
    virtual IOAccelUnmeasuredResult createMappingInTask(IOAccelTask *, unsigned int);
    virtual IOAccelMemoryMap *createMappingInTaskAtAddressLength(
        IOAccelTask *, unsigned int, unsigned long long, unsigned long long);
    virtual bool prepare();
    virtual void complete();
    virtual unsigned long long getPhysicalSegment(unsigned long long, unsigned long long *) = 0;
    virtual IOAccelUnmeasuredResult setPurgeable(unsigned int, unsigned int *) = 0;
    virtual IOAccelUnmeasuredResult setTag(unsigned int) = 0;
    virtual IOAccelUnmeasuredResult getTag() = 0;
    virtual IOAccelUnmeasuredResult matchForReuse(void *, unsigned long long) = 0;
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory0();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory1();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory2();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory3();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory4();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelMemory5();
    virtual IOAccelUnmeasuredResult wire() = 0; // 54
    virtual IOAccelUnmeasuredResult unwire() = 0;
    virtual IOAccelUnmeasuredResult orphanIt();
    virtual IOAccelUnmeasuredResult unorphanIt(IOAccelShared2 *);
    virtual IOAccelUnmeasuredResult increment_wire_count() = 0;
    virtual IOAccelUnmeasuredResult decrement_wire_count() = 0;

private:
    alignas(8) unsigned char familyStorage_[0xb0 - sizeof(OSObject)];
};

class IOAccelSysMemory : public IOAccelMemory {
    OSDeclareAbstractStructors(IOAccelSysMemory)

public:
    // Borrowed while the family holds the memory. 25G342 withMemoryDescriptor
    // retains at 0x14bb9ae7, free releases at 0x14bb9024.
    IOMemoryDescriptor *memoryDescriptor() const
    {
        IOMemoryDescriptor *descriptor;
        __builtin_memcpy(&descriptor, reinterpret_cast<const char *>(this) + 0xd0, sizeof(descriptor));
        return descriptor;
    }

protected:
    using IOAccelMemory::init;
    void free() override;
    bool init(IOGraphicsAccelerator2 *) override;
    IOAccelUnmeasuredResult getDirtySize() const override;
    IOAccelUnmeasuredResult getResidentSize() const override;
    void complete() override;
    unsigned long long getPhysicalSegment(unsigned long long, unsigned long long *) override;
    IOAccelUnmeasuredResult setPurgeable(unsigned int, unsigned int *) override;
    IOAccelUnmeasuredResult setTag(unsigned int) override;
    IOAccelUnmeasuredResult getTag() override;
    IOAccelUnmeasuredResult matchForReuse(void *, unsigned long long) override;
    IOAccelUnmeasuredResult wire() override;
    IOAccelUnmeasuredResult unwire() override;
    IOAccelUnmeasuredResult orphanIt() override;
    IOAccelUnmeasuredResult unorphanIt(IOAccelShared2 *) override;
    IOAccelUnmeasuredResult increment_wire_count() override;
    IOAccelUnmeasuredResult decrement_wire_count() override;
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory0();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory1();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory2();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory3();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory4();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelSysMemory5();
private:
    alignas(8) unsigned char systemStorage_[0x198 - sizeof(IOAccelMemory)];
};

static_assert(sizeof(IOAccelMemory) == 0xb0 && alignof(IOAccelMemory) == 8);
static_assert(sizeof(IOAccelSysMemory) == 0x198 && alignof(IOAccelSysMemory) == 8);

// 25G342 IOAccelVidMemory::MetaClass and memory-slots.tsv. Only
// withPhysicalAddress creates a wired, already-owned scanout allocation.
class IOAccelVidMemory : public IOAccelMemory {
    OSDeclareAbstractStructors(IOAccelVidMemory)

public:
    static IOAccelVidMemory *withPhysicalAddress(IOGraphicsAccelerator2 *, unsigned long long,
                                                unsigned long long);
protected:
    using IOAccelMemory::init;
    void free() override;
    IOAccelUnmeasuredResult getDirtySize() const override;
    IOAccelUnmeasuredResult getResidentSize() const override;
public:
    bool prepare() override;
    void complete() override;
protected:
    unsigned long long getPhysicalSegment(unsigned long long, unsigned long long *) override = 0;
    IOAccelUnmeasuredResult setPurgeable(unsigned int, unsigned int *) override;
    IOAccelUnmeasuredResult setTag(unsigned int) override;
    IOAccelUnmeasuredResult getTag() override;
    IOAccelUnmeasuredResult matchForReuse(void *, unsigned long long) override;
    IOAccelUnmeasuredResult wire() override;
    IOAccelUnmeasuredResult unwire() override;
    IOAccelUnmeasuredResult orphanIt() override;
    IOAccelUnmeasuredResult unorphanIt(IOAccelShared2 *) override;
    IOAccelUnmeasuredResult increment_wire_count() override;
    IOAccelUnmeasuredResult decrement_wire_count() override;
    virtual bool init(IOGraphicsAccelerator2 *, IOAccelShared2 *, IOAccelResource2 *,
                      unsigned long long, void *); // 60
    virtual bool allocPhysical() = 0;
    virtual void deallocPhysical() = 0;
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory0();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory1();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory2();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory3();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory4();
    virtual IOAccelUnmeasuredResult _RESERVEDIOAccelVidMemory5();

private:
    alignas(8) unsigned char videoStorage_[0x110 - sizeof(IOAccelMemory)];
};
static_assert(sizeof(IOAccelVidMemory) == 0x110 && alignof(IOAccelVidMemory) == 8);

// IOAccelResource2 487.4.4 on 25G342. Parameter ABI and slot order were
// measured in SystemKC and cross-checked against AppleParavirtResource.
// Unknown result ABIs remain opaque and cannot be called from this header.
class IOAccelResource2 : public OSObject {
    OSDeclareAbstractStructors(IOAccelResource2)

public:
    int getRetainCount() const override;
    void retain() const override;
    void release() const override;

protected:
    using OSObject::init;
    void free() override;
    virtual IOAccelUnmeasuredResult initSurfaceBuffer(IOAccelSurface *, unsigned int, unsigned int, unsigned int, unsigned int, unsigned int); // 35
    virtual IOAccelUnmeasuredResult allocMemory(IOAccelShared2 *); // 36
    virtual IOAccelUnmeasuredResult allocDataBufferMemory(IOAccelShared2 *, bool, unsigned int); // 37
    virtual IOAccelUnmeasuredResult allocFallbackMemory(); // 38

public:
    virtual bool init(IOGraphicsAccelerator2 *, IOAccelShared2 *, unsigned int); // 39

protected:
    virtual IOAccelUnmeasuredResult initialize(IOAccelNewResourceArgs *, unsigned long long); // 40
    virtual IOAccelUnmeasuredResult initClientShared(IOAccelClientSharedRO *, IOAccelClientSharedRW *); // 41
    virtual IOAccelUnmeasuredResult termClientShared(IOAccelClientSharedRO *, IOAccelClientSharedRW *); // 42
    virtual IOAccelUnmeasuredResult copyResourcePrivate(IOAccelResourcePrivate *); // 43
    virtual IOAccelUnmeasuredResult sharedRelease(IOAccelShared2 *); // 44
    virtual IOAccelUnmeasuredResult dirtyLevel(unsigned int, unsigned int); // 45
    virtual bool prepare(); // 46
    virtual void complete(); // 47
    virtual IOAccelUnmeasuredResult load(); // 48
    virtual IOAccelUnmeasuredResult unload(); // 49
    virtual IOAccelUnmeasuredResult addToChannel(IOAccelChannel2 *, unsigned int); // 50
    virtual IOAccelUnmeasuredResult removeFromChannel(IOAccelChannel2 *); // 51
    virtual IOAccelUnmeasuredResult fallback(); // 52
    virtual IOAccelUnmeasuredResult getResourceInfo(IOAccelGetResourceInfoReturnData *, unsigned int *); // 53
    virtual void pageon(IOAccelEvent *, bool); // 54
    virtual void pageon(IOAccelEvent *, bool, unsigned long long); // 55
    virtual void pageoff(IOAccelEvent *, bool, bool *); // 56
    virtual void pageoff(IOAccelEvent *, bool, bool *, unsigned long long); // 57
    virtual void rebuildPagingBuffer() = 0; // 58
    virtual IOAccelUnmeasuredResult getMemoryAllocParameter(); // 59
    virtual unsigned long long getLevelOffset(unsigned char, unsigned char, int *) = 0; // 60
    virtual unsigned long long getBackingLevelOffset(unsigned char, unsigned char, int *) = 0; // 61
    virtual void calculateIOSurfaceDeviceCacheVRAMBytes(unsigned long long *, unsigned long long *) = 0; // 62
    virtual bool addToAperture() = 0; // 63
    virtual void removeFromAperture() = 0; // 64
    virtual IOMemoryDescriptor *getApertureMemoryDescriptor(unsigned long long *) = 0; // 65
    virtual IOAccelUnmeasuredResult dirtyFaceLevels(unsigned int, unsigned int); // 66
    virtual IOAccelUnmeasuredResult dirtyBufferRange(unsigned int, unsigned int); // 67
    virtual IOAccelUnmeasuredResult zeroVidMemory(IOAccelEvent *, unsigned long long); // 68
    virtual IOAccelUnmeasuredResult scrubEvents(); // 69
    virtual IOAccelUnmeasuredResult dirtyBufferRange(unsigned long long, unsigned long long); // 70
    virtual IOAccelUnmeasuredResult dirtyVendorCommand(unsigned int, unsigned long long); // 71
    virtual void _RESERVEDIOAccelResource2(); // 72
    virtual void _RESERVEDIOAccelResource3(); // 73
    virtual void _RESERVEDIOAccelResource4(); // 74
    virtual void _RESERVEDIOAccelResource5(); // 75
    virtual void pageoffIfNeeded(unsigned int, unsigned int); // 76
    virtual void pageonIfNeeded(); // 77
    virtual IOAccelUnmeasuredResult gartEvent(); // 78

private:
    alignas(8) unsigned char familyStorage_[0x180 - 0x10];
};

// IOAccelDisplayPipe's concrete family implementation has 306 slots and a
// 0x318-byte instance. Its init requires a non-null framebuffer resource.
class IOAccelDisplayPipe : public IOService {
    OSDeclareDefaultStructors(IOAccelDisplayPipe)

protected:
    using IOService::init;
    void free() override;

public:
    bool isActive() const;
    IOFramebuffer *getFramebuffer() const;
    IOAccelResource2 *getFramebufferResource(unsigned int) const;
    virtual bool init(IOGraphicsAccelerator2 *, IOAccelDisplayMachine *, IOFramebuffer *, unsigned int); // 266

protected:
    virtual IOAccelVidMemory *initFramebufferResource(unsigned int, IOAccelResource2 *); // 267
    virtual void destroyFramebufferResource(unsigned int, IOAccelResource2 *); // 268
    virtual void displayModeWillChange(); // 269
    virtual void displayModeDidChange(); // 270
    virtual IOAccelUnmeasuredResult enableVBLInterrupt(); // 271
    virtual void disableVBLInterrupt(); // 272
    virtual IOAccelUnmeasuredResult enableTransactionInterrupt(); // 273
    virtual void disableTransactionInterrupt(); // 274
    virtual IOAccelDisplayPipeTransaction2 *newDisplayPipeTransaction(); // 275
    virtual IOReturn validateTransaction(IOAccelDisplayPipeTransaction2 *); // 276
    virtual IOReturn performTransaction(IOAccelDisplayPipeTransaction2 *); // 277
    virtual bool isTransactionComplete(IOAccelDisplayPipeTransaction2 *); // 278
    virtual IOAccelUnmeasuredResult submitTransaction(IOAccelDisplayPipeTransaction2 *); // 279
    virtual IOReturn getDisplayModePipeScalerSetup(IOAccelDisplayPipeScaler *); // 280
    virtual IOWorkLoop *createWorkLoop(); // 281
    virtual IOAccelUnmeasuredResult copyCapabilities(); // 282
    virtual void beginTransaction(IOAccelEvent *); // 283
    virtual void signalTransactionComplete(IOAccelEvent *); // 284
    virtual void framebufferTerminated(); // 285
    virtual void wsaaEnterDefer(int); // 286
    virtual void wsaaWillExitDefer(int); // 287
    virtual void wsaaDidExitDefer(int); // 288
    virtual void wsaaWillEnterDefer(int); // 289
    virtual void wsaaDidEnterDefer(int); // 290
    virtual void willPowerOff(); // 291
    virtual void didPowerOn(); // 292
    virtual void logTransactionTimeoutDiagnosisReport(); // 293
    virtual IOAccelUnmeasuredResult getStampIndex() const; // 294
    virtual void triage(char **, unsigned long long *); // 295
    virtual void _RESERVEDIOAccelDisplayPipe1(); // 296
    virtual void _RESERVEDIOAccelDisplayPipe2(); // 297
    virtual void _RESERVEDIOAccelDisplayPipe3(); // 298
    virtual void _RESERVEDIOAccelDisplayPipe4(); // 299
    virtual void _RESERVEDIOAccelDisplayPipe5(); // 300
    virtual void _RESERVEDIOAccelDisplayPipe6(); // 301
    virtual void _RESERVEDIOAccelDisplayPipe7(); // 302
    virtual IOAccelUnmeasuredResult framebuffer_will_power_off(); // 303
    virtual IOAccelUnmeasuredResult framebuffer_did_power_on(); // 304
    virtual IOAccelUnmeasuredResult framebuffer_terminated(); // 305

private:
    unsigned char familyStorage_[0x318 - 0x88];
};

static_assert(sizeof(IOAccelResource2) == 0x180 && alignof(IOAccelResource2) == 8);
static_assert(sizeof(IOAccelDisplayPipe) == 0x318 && alignof(IOAccelDisplayPipe) == 8);

class IOAccelEventMachine2 : public OSObject {
    OSDeclareAbstractStructors(IOAccelEventMachine2)

protected:
    using OSObject::init;
    void free() override;

public:
    virtual bool init(IOGraphicsAccelerator2 *, unsigned int, int); // 35

protected:
    virtual const char *getClientTestEventFunc() = 0; // 36
    virtual int getNumStamps(); // 37
    virtual void setStampBaseAddress(volatile unsigned int *); // 38
    virtual unsigned int getStampOffset(int); // 39
    virtual IOAccelUnmeasuredResult initEvent(IOAccelEvent *) = 0; // 40
    virtual IOAccelUnmeasuredResult cleanEvent(IOAccelEvent *) = 0; // 41
    virtual IOAccelUnmeasuredResult finishStamp(int) = 0; // 42
    virtual IOAccelUnmeasuredResult finishAllStamps() = 0; // 43
    virtual IOAccelUnmeasuredResult testStamp(int) = 0; // 44
    virtual IOAccelUnmeasuredResult testAllStamps() = 0; // 45
    virtual IOAccelUnmeasuredResult testAllStampsUnlocked() = 0; // 46
    virtual IOAccelUnmeasuredResult finishEventUnlocked(IOAccelEvent *) = 0; // 47
    virtual IOAccelUnmeasuredResult testEventUnlocked(IOAccelEvent *) = 0; // 48
    virtual IOAccelUnmeasuredResult finishEvent(IOAccelEvent *) = 0; // 49
    virtual IOAccelUnmeasuredResult testEvent(IOAccelEvent *) = 0; // 50
    virtual IOAccelUnmeasuredResult finishEventExcluding(IOAccelEvent *, int) = 0; // 51
    virtual IOAccelUnmeasuredResult testEventExcluding(IOAccelEvent *, int) = 0; // 52
    virtual IOAccelUnmeasuredResult moveEvent(IOAccelEvent *, IOAccelEvent *) = 0; // 53
    virtual IOAccelUnmeasuredResult copyEvent(IOAccelEvent *, IOAccelEvent *) = 0; // 54
    virtual IOAccelUnmeasuredResult mergeEvent(IOAccelEvent *, IOAccelEvent *) = 0; // 55
    virtual IOAccelUnmeasuredResult copyEventExcluding(IOAccelEvent *, IOAccelEvent *, int) = 0; // 56
    virtual IOAccelUnmeasuredResult mergeEventExcluding(IOAccelEvent *, IOAccelEvent *, int) = 0; // 57
    virtual IOAccelUnmeasuredResult setEventStamp(int, IOAccelEvent *) = 0; // 58
    virtual IOAccelUnmeasuredResult incrementStamp(int) = 0; // 59
    virtual IOAccelUnmeasuredResult writeStampCommand(int, IOAccelEventQueue *, vendevtCommandRec *) = 0; // 60
    virtual IOAccelUnmeasuredResult writeEventStampCommand( // 61
        int, IOAccelEventQueue *, IOAccelEvent *, vendevtCommandRec *) = 0;
    virtual IOAccelUnmeasuredResult writeEventBarrierCommand( // 62
        IOAccelEventQueue *, IOAccelEvent *, vendevtBarrierRec *, int) = 0;
    virtual IOAccelUnmeasuredResult logCommandSubmission(int) = 0; // 63
    virtual IOAccelUnmeasuredResult stampIsIncremented() = 0; // 64
    virtual IOAccelUnmeasuredResult getStamp(int) = 0; // 65
    virtual void checkGPUProgress() = 0; // 66
    virtual IOAccelUnmeasuredResult checkChannelProgress(int) = 0; // 67
    virtual IOAccelUnmeasuredResult eventTimeout(int) = 0; // 68
    virtual IOAccelUnmeasuredResult signalStamp(int, unsigned int); // 69
    virtual void collectAllLiveEventIfNeeded(); // 70
    virtual IOReturn waitForStamp(int, unsigned int, unsigned int *); // 71
    virtual void enableStampInterrupt(int); // 72
    virtual void disableStampInterrupt(int); // 73
    virtual void deviceTerminatedUnlocked(); // 74
    virtual void enableEventStampInterrupts(const IOAccelEvent *) = 0; // 75
    virtual void disableEventStampInterrupts(const IOAccelEvent *) = 0; // 76
    virtual void stop(); // 77
    virtual void scrubEvent(IOAccelEvent *) = 0; // 78
    virtual void triage(char **, unsigned long long *) = 0; // 79
    virtual void _RESERVEDIOAccelEventMachine2(); // 80
    virtual void _RESERVEDIOAccelEventMachine3(); // 81
    virtual void _RESERVEDIOAccelEventMachine4(); // 82
    virtual void _RESERVEDIOAccelEventMachine5(); // 83

private:
    // IOAccelEventMachine2::init starts at 0x10. Align the storage to avoid
    // reusing OSObject's four bytes of tail padding.
    alignas(8) unsigned char familyStorage_[0xf0 - 0x10];
};

class IOAccelEventMachineFast2 : public IOAccelEventMachine2 {
    OSDeclareAbstractStructors(IOAccelEventMachineFast2)

protected:
    bool init(IOGraphicsAccelerator2 *, unsigned int, int) override;
    void free() override;
    const char *getClientTestEventFunc() override;
    IOAccelUnmeasuredResult initEvent(IOAccelEvent *) override;
    IOAccelUnmeasuredResult cleanEvent(IOAccelEvent *) override;
    IOAccelUnmeasuredResult finishStamp(int) override;
    IOAccelUnmeasuredResult finishAllStamps() override;
    IOAccelUnmeasuredResult testStamp(int) override;
    IOAccelUnmeasuredResult testAllStamps() override;
    IOAccelUnmeasuredResult testAllStampsUnlocked() override;
    IOAccelUnmeasuredResult finishEventUnlocked(IOAccelEvent *) override;
    IOAccelUnmeasuredResult testEventUnlocked(IOAccelEvent *) override;
    IOAccelUnmeasuredResult finishEvent(IOAccelEvent *) override;
    IOAccelUnmeasuredResult testEvent(IOAccelEvent *) override;
    IOAccelUnmeasuredResult finishEventExcluding(IOAccelEvent *, int) override;
    IOAccelUnmeasuredResult testEventExcluding(IOAccelEvent *, int) override;
    IOAccelUnmeasuredResult moveEvent(IOAccelEvent *, IOAccelEvent *) override;
    IOAccelUnmeasuredResult copyEvent(IOAccelEvent *, IOAccelEvent *) override;
    IOAccelUnmeasuredResult mergeEvent(IOAccelEvent *, IOAccelEvent *) override;
    IOAccelUnmeasuredResult copyEventExcluding(IOAccelEvent *, IOAccelEvent *, int) override;
    IOAccelUnmeasuredResult mergeEventExcluding(IOAccelEvent *, IOAccelEvent *, int) override;
    IOAccelUnmeasuredResult setEventStamp(int, IOAccelEvent *) override;
    IOAccelUnmeasuredResult incrementStamp(int) override;
    IOAccelUnmeasuredResult writeStampCommand(int, IOAccelEventQueue *, vendevtCommandRec *) override;
    IOAccelUnmeasuredResult writeEventStampCommand(int, IOAccelEventQueue *, IOAccelEvent *, vendevtCommandRec *) override;
    IOAccelUnmeasuredResult writeEventBarrierCommand(IOAccelEventQueue *, IOAccelEvent *, vendevtBarrierRec *, int) override;
    IOAccelUnmeasuredResult logCommandSubmission(int) override;
    IOAccelUnmeasuredResult stampIsIncremented() override;
    IOAccelUnmeasuredResult getStamp(int) override;
    void checkGPUProgress() override;
    IOAccelUnmeasuredResult checkChannelProgress(int) override;
    IOAccelUnmeasuredResult eventTimeout(int) override;
    void deviceTerminatedUnlocked() override;
    void enableEventStampInterrupts(const IOAccelEvent *) override;
    void disableEventStampInterrupts(const IOAccelEvent *) override;
    void scrubEvent(IOAccelEvent *) override;
    void triage(char **, unsigned long long *) override;

    virtual void writeStamp(int, vendevtCommandRec *, unsigned int) = 0; // 84
    virtual void prepareBarrier(vendevtBarrierRec *) = 0; // 85
    virtual bool completeBarrier(vendevtBarrierRec *) = 0; // 86
    virtual void writeBarrierElement(vendevtBarrierRec *, int, unsigned int) = 0; // 87
    virtual IOReturn waitForAnyStamp(IOAccelEvent *, int *); // 88
    virtual void _RESERVEDIOAccelEventMachineFast0(); // 89
    virtual void _RESERVEDIOAccelEventMachineFast1(); // 90
    virtual void _RESERVEDIOAccelEventMachineFast2(); // 91
    virtual void _RESERVEDIOAccelEventMachineFast3(); // 92
    virtual void _RESERVEDIOAccelEventMachineFast4(); // 93
    virtual void _RESERVEDIOAccelEventMachineFast5(); // 94

private:
    alignas(8) unsigned char familyStorage_[0xd30 - 0xf0];
};

class IOAccelTask : public OSObject {
    OSDeclareDefaultStructors(IOAccelTask)

public:
    using OSObject::init;
    void release() const override;
    virtual bool init(IOGraphicsAccelerator2 *, unsigned int, IORangeAllocator **); // 35

protected:
    void free() override;
    virtual bool freeToAllocGPUAddress(IOAccelMemoryMap *); // 36
    virtual void freeAllGPUMappings(); // 37
    virtual void freeAllSysMemoryMappings(); // 38
    virtual void freeAllVidMemoryMappings(); // 39
    virtual unsigned long long allocate(const IOAccelMemoryMap *); // 40
    virtual void deallocate(const IOAccelMemoryMap *, unsigned long long); // 41
    virtual bool reserve(unsigned int, unsigned long long, unsigned long long); // 42
    virtual void describeDriverAllocations(IOAccelAllocationInfo *); // 43
    virtual void _RESERVEDIOAccelTask0(); // 44
    virtual void _RESERVEDIOAccelTask1(); // 45
    virtual void _RESERVEDIOAccelTask2(); // 46
    virtual void _RESERVEDIOAccelTask3(); // 47
    virtual void _RESERVEDIOAccelTask4(); // 48
    virtual void _RESERVEDIOAccelTask5(); // 49
    virtual bool freeWaitToAllocGPUAddress(IOAccelMemoryMap *, bool); // 50

private:
    // IOAccelTask::init stores its accelerator pointer at offset 0x10.
    alignas(8) unsigned char familyStorage_[0x258 - 0x10];
};

static_assert(sizeof(IOService) == 0x88);
static_assert(sizeof(OSObject) == 0x10);
static_assert(sizeof(IOAccelDisplayMachine) == 0x178 && alignof(IOAccelDisplayMachine) == 8);
static_assert(sizeof(IOAccelEventMachine2) == 0xf0 && alignof(IOAccelEventMachine2) == 8);
static_assert(sizeof(IOAccelEventMachineFast2) == 0xd30 && alignof(IOAccelEventMachineFast2) == 8);
static_assert(sizeof(IOAccelTask) == 0x258 && alignof(IOAccelTask) == 8);

// SystemKC 25G342, IOAccelSubmitter2 and IOAccelCommandQueue vtables.
class IOAccelSubmitter2 : public IOUserClient {
    OSDeclareAbstractStructors(IOAccelSubmitter2)

public:
    bool start(IOService *) override;
    void stop(IOService *) override;

protected:
    virtual task_t getOwningTask() const = 0; // 300
    virtual IOAccelTask *getGPUTask() const = 0;
    virtual int getOwningTaskPid() const = 0;
    virtual IOAccelUnmeasuredResult affectedByHardwareReset(bool, unsigned int) = 0;
    virtual IOAccelUnmeasuredResult retireCommandBuffer(IOAccelEventFence *);
    virtual bool shouldHardwareCommandNooped() = 0;
    virtual IOAccelUnmeasuredResult orphanClientMappings(OSSet *);
    virtual IOAccelUnmeasuredResult setProtectionOptions(unsigned long long);
    virtual IOAccelUnmeasuredResult setSubmissionError(unsigned int);
    virtual void _RESERVEDIOAccelSubmitter0();
    virtual void _RESERVEDIOAccelSubmitter1();
    virtual void _RESERVEDIOAccelSubmitter2();
    virtual void _RESERVEDIOAccelSubmitter3();
    virtual void _RESERVEDIOAccelSubmitter4();
    virtual void _RESERVEDIOAccelSubmitter5();
    virtual bool isOpportunisticWorkload() const; // 315

private:
    alignas(8) unsigned char familyStorage_[0x568 - sizeof(IOUserClient)];
};

class IOAccelCommandQueue : public IOAccelSubmitter2 {
    OSDeclareDefaultStructors(IOAccelCommandQueue)

public:
    bool start(IOService *) override;
    void stop(IOService *) override;
    bool finalize(IOOptionBits) override;
    bool attach(IOService *) override;
    IOReturn externalMethod(uint32_t, IOExternalMethodArguments *,
                            IOExternalMethodDispatch *, OSObject *, void *) override;
    IOReturn clientClose() override;
    IOReturn connectClient(IOUserClient *) override;

protected:
    void free() override;
    task_t getOwningTask() const override;
    IOAccelTask *getGPUTask() const override;
    int getOwningTaskPid() const override;
    IOAccelUnmeasuredResult affectedByHardwareReset(bool, unsigned int) override;
    IOAccelUnmeasuredResult retireCommandBuffer(IOAccelEventFence *) override;
    bool shouldHardwareCommandNooped() override;
    IOAccelUnmeasuredResult setSubmissionError(unsigned int) override;
    bool isOpportunisticWorkload() const override;
    virtual bool commandQueueStart(); // 316
    virtual void commandQueueStop();
    virtual IOAccelUnmeasuredResult parseSegmentList(IOAccelShared2 *, const IOAccelSegmentResourceListHeader *);
    virtual IOAccelUnmeasuredResult processSegment(IOAccelSegmentResourceList *, const IOAccelKernelCommand *, const IOAccelKernelCommand *);
    virtual IOAccelUnmeasuredResult processSegmentKernelCommands(IOAccelSegmentResourceList *, const IOAccelKernelCommand *, const IOAccelKernelCommand *);
    virtual IOAccelUnmeasuredResult processSegmentKernelCommand(IOAccelSegmentResourceList *, const IOAccelKernelCommand *, const IOAccelKernelCommand *);
    virtual void beginCoalescedSegment();
    virtual void endCoalescedSegment();
    virtual IOAccelUnmeasuredResult processCommandBuffer(unsigned int, unsigned int);
    virtual IOAccelUnmeasuredResult setPriority(eIOAccelCommandQueuePriority);
    virtual IOAccelUnmeasuredResult parseSegmentList(IOAccelShared2 *, const IOAccelSegmentResourceListHeader *, IOAccelDeviceShmem *);
    virtual IOAccelUnmeasuredResult processKernelCommands(const IOAccelKernelCommand *, const IOAccelKernelCommand *);
    virtual IOAccelUnmeasuredResult processKernelCommand(const IOAccelKernelCommand *, const IOAccelKernelCommand *);
    virtual void _RESERVEDIOAccelCommandQueue0();
    virtual void _RESERVEDIOAccelCommandQueue1();
    virtual void _RESERVEDIOAccelCommandQueue2();
    virtual void _RESERVEDIOAccelCommandQueue3();
    virtual void _RESERVEDIOAccelCommandQueue4();
    virtual void _RESERVEDIOAccelCommandQueue5();
    virtual bool canSubmitCommandBuffer();
    virtual void pauseSubmitCommandBuffer(); // 336

private:
    alignas(8) unsigned char familyStorage_[0x6a8 - 0x568];
};

static_assert(sizeof(IOAccelSubmitter2) == 0x568 && alignof(IOAccelSubmitter2) == 8);
static_assert(sizeof(IOAccelCommandQueue) == 0x6a8 && alignof(IOAccelCommandQueue) == 8);
