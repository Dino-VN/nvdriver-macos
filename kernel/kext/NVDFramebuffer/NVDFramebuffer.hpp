#ifndef NVD_FRAMEBUFFER_HPP
#define NVD_FRAMEBUFFER_HPP

#include "NVDVblClients.hpp"
#include <IOKit/IOLocks.h>
#include <IOKit/IOTimerEventSource.h>
#include <IOKit/IOWorkLoop.h>
#include <IOKit/graphics/IOFramebuffer.h>
#include <IOKit/pci/IOPCIDevice.h>
#include <pexpert/pexpert.h>

class NVDFramebuffer : public IOFramebuffer {
    OSDeclareDefaultStructors(NVDFramebuffer)

public:
    bool init(OSDictionary *dictionary = nullptr) override;
    IOService *probe(IOService *provider, SInt32 *score) override;
    bool start(IOService *provider) override;
    void stop(IOService *provider) override;
    void free() override;
    IOReturn callPlatformFunction(const OSSymbol *functionName, bool waitForFunction,
                                  void *param1, void *param2, void *param3,
                                  void *param4) override;

    bool isConsoleDevice(void) override;
    IOReturn enableController(void) override;

    IODeviceMemory *getApertureRange(IOPixelAperture aperture) override;
    IODeviceMemory *getVRAMRange(void) override;

    const char *getPixelFormats(void) override;
    IOItemCount getDisplayModeCount(void) override;
    IOReturn getDisplayModes(IODisplayModeID *allDisplayModes) override;
    IOReturn getInformationForDisplayMode(IODisplayModeID displayMode,
                                          IODisplayModeInformation *info) override;
    UInt64 getPixelFormatsForDisplayMode(IODisplayModeID displayMode,
                                         IOIndex depth) override;
    IOReturn getPixelInformation(IODisplayModeID displayMode, IOIndex depth,
                                 IOPixelAperture aperture,
                                 IOPixelInformation *pixelInfo) override;
    IOReturn getCurrentDisplayMode(IODisplayModeID *displayMode,
                                   IOIndex *depth) override;
    IOReturn getStartupDisplayMode(IODisplayModeID *displayMode,
                                   IOIndex *depth) override;
    IOReturn setDisplayMode(IODisplayModeID displayMode,
                            IOIndex depth) override;
    IOReturn getTimingInfoForDisplayMode(IODisplayModeID displayMode,
                                         IOTimingInformation *info) override;

    IOReturn setCLUTWithEntries(IOColorEntry *colors, UInt32 index,
                                UInt32 numEntries, IOOptionBits options) override;
    IOReturn setGammaTable(UInt32 channelCount, UInt32 dataCount,
                           UInt32 dataWidth, void *data, bool syncToVBL) override;
    IOReturn setGammaTable(UInt32 channelCount, UInt32 dataCount,
                           UInt32 dataWidth, void *data) override;

    IOItemCount getConnectionCount(void) override;
    IOReturn getAttribute(IOSelect attribute, uintptr_t *value) override;
    IOReturn setAttribute(IOSelect attribute, uintptr_t value) override;
    IOReturn getAttributeForConnection(IOIndex connectIndex, IOSelect attribute,
                                       uintptr_t *value) override;
    IOReturn setAttributeForConnection(IOIndex connectIndex, IOSelect attribute,
                                       uintptr_t value) override;
    IOReturn connectFlags(IOIndex connectIndex, IODisplayModeID displayMode,
                          IOOptionBits *flags) override;

    bool hasDDCConnect(IOIndex connectIndex) override;
    IOReturn getDDCBlock(IOIndex connectIndex, UInt32 blockNumber,
                         IOSelect blockType, IOOptionBits options,
                         UInt8 *data, IOByteCount *length) override;

    IOReturn registerForInterruptType(IOSelect interruptType,
                                      IOFBInterruptProc proc, OSObject *target,
                                      void *ref, void **interruptRef) override;
#pragma clang diagnostic push
#pragma clang diagnostic ignored "-Woverloaded-virtual"
    IOReturn unregisterInterrupt(void *interruptRef) override;
#pragma clang diagnostic pop
    IOReturn setInterruptState(void *interruptRef, UInt32 state) override;

private:
    struct InterruptSlot {
        IOSelect type;
        IOFBInterruptProc proc;
        OSObject *target;
        void *ref;
        bool registered;
        bool enabled;
    };

    struct ModeEntry {
        IODisplayModeID id;
        uint64_t pixelClockHz;
        uint32_t width;
        uint32_t height;
        uint32_t stride;
        uint32_t refreshMilliHz;
        uint32_t hBlank;
        uint32_t hSyncOffset;
        uint32_t hSyncWidth;
        uint32_t vBlank;
        uint32_t vSyncOffset;
        uint32_t vSyncWidth;
        uint32_t flags;
    };

    static bool isDisabledByBootArg();
    bool loadBootConsoleInfo();
    void initBootModeEntry();
    IOService *copySiblingNvdCore();
    void syncFromNvdCore();
    bool findModeLocked(IODisplayModeID displayMode, ModeEntry &out) const;
    void updateVblIntervalLocked(uint32_t refreshMilliHz);
    void setupVblTimer();
    void teardownVblTimer();
    void armVblLocked(bool periodic);
    static void vblTimerFired(OSObject *owner, IOTimerEventSource *sender);

    static constexpr IODisplayModeID kStage1DisplayModeID = 1;
    static constexpr uint64_t kStage1VblIntervalNS = 16666667ULL; // ~60 Hz synthetic VBL
    static constexpr UInt32 kStage1RefreshRateHz = 60;
    static constexpr size_t kMaxModes = 32;
    static constexpr size_t kMaxEdidBytes = 2048;

    IOPCIDevice *fPciDevice;
    IODeviceMemory *fBar1Range;
    PE_Video fBootVideo;
    IOByteCount fFbSize;
    IOByteCount fMaxApertureBytes;
    bool fFbValid;
    bool fControllerEnabled;
    bool fStage2Synced;

    ModeEntry fModes[kMaxModes];
    uint32_t fModeCount;
    uint8_t fEdid[kMaxEdidBytes];
    uint32_t fEdidLen;
    uint32_t fSyncPollDivider;

    IODisplayModeID fCurrentMode;
    IOIndex fCurrentDepth;
    uintptr_t fPowerState;
    bool fConnectionEnabled;
    bool fCaptured;
    bool fStopping;

    IOLock *fLock;
    IOWorkLoop *fWorkLoop;
    IOTimerEventSource *fVblTimer;
    uint64_t fVblIntervalTicks;
    uint64_t fNextVblDeadline;
    bool fVblArmed;
    using VblClients = NVDVblClients<IOFBInterruptProc, OSObject *>;
    VblClients fVblClients;
    InterruptSlot fConnectSlot;
};

#endif /* NVD_FRAMEBUFFER_HPP */
