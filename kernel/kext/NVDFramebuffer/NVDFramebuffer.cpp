#include "NVDFramebuffer.hpp"

#include <IOKit/IOLib.h>
#include <kern/thread.h>
#include <IOKit/IOPlatformExpert.h>
#include <libkern/c++/OSArray.h>
#include <libkern/c++/OSData.h>
#include <libkern/c++/OSDictionary.h>
#include <libkern/c++/OSIterator.h>
#include <libkern/c++/OSNumber.h>
#include <libkern/c++/OSSymbol.h>
#include <libkern/libkern.h>

namespace {

uint64_t readDictNumber(const OSDictionary *dict, const char *key, uint64_t fallback = 0) {
    if (!dict) {
        return fallback;
    }
    auto *num = OSDynamicCast(OSNumber, dict->getObject(key));
    return num ? num->unsigned64BitValue() : fallback;
}

uint32_t roundedHz(uint32_t refreshMilliHz) {
    return (refreshMilliHz + 500U) / 1000U;
}

} // namespace

#define super IOFramebuffer
OSDefineMetaClassAndStructors(NVDFramebuffer, IOFramebuffer)

bool NVDFramebuffer::isDisabledByBootArg() {
    int value = 0;
    if (PE_parse_boot_argn("-nvdoff", &value, sizeof(value))) {
        return true;
    }
    if (PE_parse_boot_argn("-nvdfboff", &value, sizeof(value))) {
        return true;
    }
    // Opt-in until Stage 1 has been validated on hardware: without it macOS
    // keeps Apple's own boot framebuffer (the known-good fallback).
    value = 0;
    if (!PE_parse_boot_argn("nvdfb", &value, sizeof(value)) || value == 0) {
        return true;
    }
    return false;
}

bool NVDFramebuffer::init(OSDictionary *dictionary) {
    if (!super::init(dictionary)) {
        return false;
    }
    fPciDevice = nullptr;
    fBar1Range = nullptr;
    bzero(&fBootVideo, sizeof(fBootVideo));
    fFbSize = 0;
    fMaxApertureBytes = 0;
    fFbValid = false;
    fControllerEnabled = false;
    fStage2Synced = false;
    bzero(fModes, sizeof(fModes));
    fModeCount = 0;
    bzero(fEdid, sizeof(fEdid));
    fEdidLen = 0;
    fSyncPollDivider = 0;

    fCurrentMode = kStage1DisplayModeID;
    fCurrentDepth = 0;
    fPowerState = kIODisplayPowerStateOn;
    fConnectionEnabled = true;
    fCaptured = false;
    fStopping = false;

    fLock = nullptr;
    fWorkLoop = nullptr;
    fVblTimer = nullptr;
    fVblIntervalTicks = 0;
    fNextVblDeadline = 0;
    fVblArmed = false;
    bzero(&fConnectSlot, sizeof(fConnectSlot));
    return true;
}

IOService *NVDFramebuffer::probe(IOService *provider, SInt32 *score) {
    if (isDisabledByBootArg()) {
        IOLog("NVDFramebuffer: disabled (needs nvdfb=1; -nvdoff/-nvdfboff override)\n");
        return nullptr;
    }
    return super::probe(provider, score);
}

bool NVDFramebuffer::loadBootConsoleInfo() {
    IOPlatformExpert *platform = getPlatform();
    if (!platform) {
        IOLog("NVDFramebuffer: getPlatform() returned null\n");
        return false;
    }

    PE_Video video;
    bzero(&video, sizeof(video));
    if (platform->getConsoleInfo(&video) != kIOReturnSuccess) {
        IOLog("NVDFramebuffer: getConsoleInfo() failed\n");
        return false;
    }

    // XNU / bootloader PE_Video.v_baseAddr may carry low flag bits (bit 0 observed
    // set on TU106: 0x840000001 vs BAR1 0x840000000). Passing an unaligned base to
    // IODeviceMemory::withRange() shifts every 32-bit pixel by +1 byte, putting
    // A=0xFF into the next pixel's Blue channel.
    video.v_baseAddr &= ~static_cast<unsigned long>(0xfffUL);

    if (video.v_baseAddr == 0 || video.v_width == 0 || video.v_height == 0 ||
        video.v_rowBytes == 0) {
        IOLog("NVDFramebuffer: invalid boot GOP console info "
              "(base=%#lx width=%lu height=%lu rowBytes=%lu depth=%lu)\n",
              video.v_baseAddr, video.v_width, video.v_height,
              video.v_rowBytes, video.v_depth);
        return false;
    }

    const unsigned long depth = (video.v_depth == 0) ? 32UL : video.v_depth;
    if (depth != 32UL) {
        IOLog("NVDFramebuffer: unsupported boot GOP depth %lu (expected 32)\n",
              depth);
        return false;
    }

    if (video.v_width > (UINT32_MAX / 4U) ||
        video.v_rowBytes < (video.v_width * 4UL) ||
        video.v_rowBytes > (UINT64_MAX / video.v_height)) {
        IOLog("NVDFramebuffer: inconsistent GOP geometry "
              "(width=%lu height=%lu rowBytes=%lu)\n",
              video.v_width, video.v_height, video.v_rowBytes);
        return false;
    }

    const uint64_t fbSize =
        static_cast<uint64_t>(video.v_rowBytes) * static_cast<uint64_t>(video.v_height);
    if (fbSize == 0) {
        return false;
    }

    fBootVideo = video;
    fBootVideo.v_depth = depth;
    fFbSize = static_cast<IOByteCount>(fbSize);
    fMaxApertureBytes = fFbSize;
    fFbValid = true;
    initBootModeEntry();
    return true;
}

void NVDFramebuffer::initBootModeEntry() {
    constexpr uint32_t kNominalHBlank = 160;
    constexpr uint32_t kNominalHSyncOffset = 48;
    constexpr uint32_t kNominalHSyncWidth = 32;
    constexpr uint32_t kNominalVBlank = 45;
    constexpr uint32_t kNominalVSyncOffset = 3;
    constexpr uint32_t kNominalVSyncWidth = 5;

    const uint32_t w = static_cast<uint32_t>(fBootVideo.v_width);
    const uint32_t h = static_cast<uint32_t>(fBootVideo.v_height);
    ModeEntry boot = {};
    boot.id = kStage1DisplayModeID;
    boot.width = w;
    boot.height = h;
    boot.stride = static_cast<uint32_t>(fBootVideo.v_rowBytes);
    boot.refreshMilliHz = kStage1RefreshRateHz * 1000U;
    boot.hBlank = kNominalHBlank;
    boot.hSyncOffset = kNominalHSyncOffset;
    boot.hSyncWidth = kNominalHSyncWidth;
    boot.vBlank = kNominalVBlank;
    boot.vSyncOffset = kNominalVSyncOffset;
    boot.vSyncWidth = kNominalVSyncWidth;
    boot.pixelClockHz =
        static_cast<uint64_t>(w + kNominalHBlank) *
        static_cast<uint64_t>(h + kNominalVBlank) *
        static_cast<uint64_t>(kStage1RefreshRateHz);
    boot.flags = 3U; // +hsync, +vsync
    fModes[0] = boot;
    fModeCount = 1;
}

IOService *NVDFramebuffer::copySiblingNvdCore() {
    if (!fPciDevice) {
        return nullptr;
    }
    auto *children = fPciDevice->getChildIterator(gIOServicePlane);
    if (!children) {
        return nullptr;
    }
    IOService *found = nullptr;
    while (auto *obj = children->getNextObject()) {
        auto *service = OSDynamicCast(IOService, obj);
        const char *name = service ? service->getName(gIOServicePlane) : nullptr;
        if (name && strcmp(name, "NVDCore") == 0) {
            service->retain();
            found = service;
            break;
        }
    }
    children->release();
    return found;
}

void NVDFramebuffer::syncFromNvdCore() {
    if (!fLock || fStopping) {
        return;
    }
    IOService *core = copySiblingNvdCore();
    if (!core) {
        return;
    }

    OSObject *dispProp = core->copyProperty("NVDDisplay");
    OSObject *modesProp = core->copyProperty("NVDDisplayModes");
    core->release();

    auto *dispDict = OSDynamicCast(OSDictionary, dispProp);
    auto *modesArr = OSDynamicCast(OSArray, modesProp);
    if (!dispDict) {
        if (dispProp) {
            dispProp->release();
        }
        if (modesProp) {
            modesProp->release();
        }
        return;
    }

    auto *edidData = OSDynamicCast(OSData, dispDict->getObject("EDID"));
    const uint32_t edidLen =
        (edidData && edidData->getLength() >= 128 && edidData->getLength() <= kMaxEdidBytes)
            ? static_cast<uint32_t>(edidData->getLength())
            : 0U;

    const uint64_t bar1Limit = fBar1Range ? static_cast<uint64_t>(fBar1Range->getLength())
                                          : static_cast<uint64_t>(fFbSize);

    IOFBInterruptProc connectProc = nullptr;
    OSObject *connectTarget = nullptr;
    void *connectRef = nullptr;
    bool notifyConnect = false;
    uint32_t newModeCount = 0;

    IOLockLock(fLock);
    const bool hadStage2 = fStage2Synced;
    const uint32_t prevModeCount = fModeCount;
    const bool edidChanged = (edidLen != fEdidLen) ||
        (edidLen > 0 && bcmp(fEdid, edidData->getBytesNoCopy(), edidLen) != 0);
    if (edidLen > 0) {
        bcopy(edidData->getBytesNoCopy(), fEdid, edidLen);
        fEdidLen = edidLen;
    }

    // Keep mode 1 as the boot GOP geometry (updating its EDID timing if matched).
    ModeEntry table[kMaxModes];
    bzero(table, sizeof(table));
    table[0] = fModes[0];
    table[0].id = kStage1DisplayModeID;
    uint32_t count = 1;
    const uint32_t activeWidth = static_cast<uint32_t>(readDictNumber(dispDict, "Width"));
    const uint32_t activeHeight = static_cast<uint32_t>(readDictNumber(dispDict, "Height"));
    const uint32_t activeRefresh = static_cast<uint32_t>(readDictNumber(dispDict, "RefreshMilliHz"));
    uint64_t maxAperture = static_cast<uint64_t>(fFbSize);

    if (modesArr) {
        const unsigned int rawCount = modesArr->getCount();
        for (unsigned int i = 0; i < rawCount; ++i) {
            auto *md = OSDynamicCast(OSDictionary, modesArr->getObject(i));
            if (!md) {
                continue;
            }
            ModeEntry entry = {};
            entry.pixelClockHz = readDictNumber(md, "PixelClockHz");
            entry.width = static_cast<uint32_t>(readDictNumber(md, "Width"));
            entry.height = static_cast<uint32_t>(readDictNumber(md, "Height"));
            entry.stride = static_cast<uint32_t>(readDictNumber(md, "Stride"));
            entry.refreshMilliHz = static_cast<uint32_t>(readDictNumber(md, "RefreshMilliHz"));
            entry.hBlank = static_cast<uint32_t>(readDictNumber(md, "HBlank"));
            entry.hSyncOffset = static_cast<uint32_t>(readDictNumber(md, "HSyncOffset"));
            entry.hSyncWidth = static_cast<uint32_t>(readDictNumber(md, "HSyncWidth"));
            entry.vBlank = static_cast<uint32_t>(readDictNumber(md, "VBlank"));
            entry.vSyncOffset = static_cast<uint32_t>(readDictNumber(md, "VSyncOffset"));
            entry.vSyncWidth = static_cast<uint32_t>(readDictNumber(md, "VSyncWidth"));
            entry.flags = static_cast<uint32_t>(readDictNumber(md, "Flags", 3U));

            if (!entry.width || !entry.height || entry.stride < entry.width * 4U ||
                !entry.refreshMilliHz) {
                continue;
            }
            // The display engine currently adopts the firmware raster and
            // cannot safely modeset a second timing while WindowServer is
            // active. Publish the running timing only until C57D modeset
            // completion is proven on hardware. This prevents WindowServer
            // from selecting an EDID refresh such as 74.973 Hz and sending
            // the Core channel back into WAIT_FOR_UPD.
            if (entry.width != activeWidth || entry.height != activeHeight ||
                roundedHz(entry.refreshMilliHz) != roundedHz(activeRefresh)) {
                continue;
            }
            const uint64_t bytes =
                static_cast<uint64_t>(entry.stride) * static_cast<uint64_t>(entry.height);
            if (bytes == 0 || bytes > bar1Limit) {
                continue;
            }
            if (bytes > maxAperture) {
                maxAperture = bytes;
            }

            // If this matches mode 1's resolution + ~refresh, upgrade mode 1's timing in place.
            if (entry.width == table[0].width && entry.height == table[0].height &&
                roundedHz(entry.refreshMilliHz) == roundedHz(table[0].refreshMilliHz)) {
                entry.id = kStage1DisplayModeID;
                entry.stride = table[0].stride;
                table[0] = entry;
                continue;
            }

            bool duplicate = false;
            for (uint32_t j = 0; j < count; ++j) {
                if (table[j].width == entry.width && table[j].height == entry.height &&
                    roundedHz(table[j].refreshMilliHz) == roundedHz(entry.refreshMilliHz)) {
                    duplicate = true;
                    break;
                }
            }
            if (!duplicate && count < kMaxModes) {
                entry.id = static_cast<IODisplayModeID>(count + 1U);
                table[count++] = entry;
            }
        }
    }

    bcopy(table, fModes, sizeof(table));
    fModeCount = count;
    for (uint32_t i = 0; i < count; ++i) {
        if (table[i].width == activeWidth && table[i].height == activeHeight &&
            roundedHz(table[i].refreshMilliHz) == roundedHz(activeRefresh)) {
            fCurrentMode = table[i].id;
            updateVblIntervalLocked(activeRefresh);
            break;
        }
    }
    fMaxApertureBytes = static_cast<IOByteCount>(maxAperture);
    fStage2Synced = (fEdidLen >= 128U);
    newModeCount = fModeCount;

    const bool changed = (!hadStage2 && fStage2Synced) || edidChanged || (fModeCount != prevModeCount);
    if (changed && !fStopping &&
        fConnectSlot.registered && fConnectSlot.enabled && fConnectSlot.proc) {
        connectProc = fConnectSlot.proc;
        connectTarget = fConnectSlot.target;
        connectRef = fConnectSlot.ref;
        notifyConnect = true;
    }
    IOLockUnlock(fLock);

    if (dispProp) {
        dispProp->release();
    }
    if (modesProp) {
        modesProp->release();
    }

    if (changed && fStage2Synced) {
        setProperty("NVDStage", 2U, 32);
        // A late EDID may arrive after accelerator discovery. Notify only
        // our PCI sibling and never while holding the framebuffer lock.
        if (!hadStage2 && fPciDevice) {
            if (auto *children = fPciDevice->getChildIterator(gIOServicePlane)) {
                while (auto *obj = children->getNextObject()) {
                    auto *service = OSDynamicCast(IOService, obj);
                    if (!service || !service->metaCast("NVDAccel2") || service->isInactive()) continue;
                    auto *enabled = service->copyProperty("NVDDisplayPipeEnabled");
                    if (enabled == kOSBooleanTrue) service->requestProbe(1);
                    if (enabled) enabled->release();
                }
                children->release();
            }
        }
        IOLog("NVDFramebuffer: synced Stage 2 display (%u modes, %u-byte EDID) from NVDCore (notify=%d)\n",
              newModeCount, edidLen, notifyConnect ? 1 : 0);
    }
    if (notifyConnect && connectProc) {
        connectProc(connectTarget, connectRef);
    }
}

IOReturn NVDFramebuffer::callPlatformFunction(const OSSymbol *functionName, bool waitForFunction,
                                              void *param1, void *param2, void *param3,
                                              void *param4) {
    if (functionName && functionName->isEqualTo("NVDFramebufferSyncDisplay")) {
        syncFromNvdCore();
        return kIOReturnSuccess;
    }
    return super::callPlatformFunction(functionName, waitForFunction, param1, param2, param3, param4);
}

bool NVDFramebuffer::findModeLocked(IODisplayModeID displayMode, ModeEntry &out) const {
    for (uint32_t i = 0; i < fModeCount && i < kMaxModes; ++i) {
        if (fModes[i].id == displayMode) {
            out = fModes[i];
            return true;
        }
    }
    return false;
}

void NVDFramebuffer::updateVblIntervalLocked(uint32_t refreshMilliHz) {
    uint64_t intervalNS = kStage1VblIntervalNS;
    if (refreshMilliHz >= 24000U && refreshMilliHz <= 500000U) {
        intervalNS = 1000000000000ULL / static_cast<uint64_t>(refreshMilliHz);
    }
    nanoseconds_to_absolutetime(intervalNS, &fVblIntervalTicks);
}

bool NVDFramebuffer::start(IOService *provider) {
    if (isDisabledByBootArg()) {
        IOLog("NVDFramebuffer: disabled (needs nvdfb=1; -nvdoff/-nvdfboff override)\n");
        return false;
    }

    if (!loadBootConsoleInfo()) {
        return false;
    }

    fLock = IOLockAlloc();
    if (!fLock) {
        IOLog("NVDFramebuffer: failed to allocate lock\n");
        return false;
    }

    fPciDevice = OSDynamicCast(IOPCIDevice, provider);
    if (fPciDevice) {
        // Read-only BAR1 lookup; Stage 1 must not open IOPCIDevice or touch BAR0.
        fBar1Range = fPciDevice->getDeviceMemoryWithRegister(kIOPCIConfigBaseAddress1);
        if (fBar1Range) {
            const IOPhysicalAddress bar1Start = fBar1Range->getPhysicalAddress();
            const IOPhysicalLength bar1Len = fBar1Range->getLength();
            const IOPhysicalAddress gopStart =
                static_cast<IOPhysicalAddress>(fBootVideo.v_baseAddr);
            const IOPhysicalAddress gopEnd = gopStart + fFbSize;
            const IOPhysicalAddress bar1End = bar1Start + bar1Len;
            if (gopStart >= bar1Start && gopEnd >= gopStart &&
                bar1End >= bar1Start && gopEnd <= bar1End) {
                setProperty("NVDVerifiedBAR1", kOSBooleanTrue);
                IOLog("NVDFramebuffer: GOP 0x%llx+0x%llx verified inside BAR1 0x%llx+0x%llx\n",
                      static_cast<unsigned long long>(gopStart),
                      static_cast<unsigned long long>(fFbSize),
                      static_cast<unsigned long long>(bar1Start),
                      static_cast<unsigned long long>(bar1Len));
            } else {
                IOLog("NVDFramebuffer: warning: GOP 0x%llx+0x%llx outside BAR1 0x%llx+0x%llx\n",
                      static_cast<unsigned long long>(gopStart),
                      static_cast<unsigned long long>(fFbSize),
                      static_cast<unsigned long long>(bar1Start),
                      static_cast<unsigned long long>(bar1Len));
            }
        }
    }

    const uint64_t memSize = fBar1Range ? fBar1Range->getLength() : fFbSize;
    setProperty(kIOFBMemorySizeKey, memSize, 64);
    setProperty("AAPL,boot-display", kOSBooleanTrue);
    setProperty("NVDStage", 1U, 32);

    IOLog("NVDFramebuffer: Stage 1 GOP %lux%lu@32 stride=%lu base=%#lx size=%llu\n",
          fBootVideo.v_width, fBootVideo.v_height, fBootVideo.v_rowBytes,
          fBootVideo.v_baseAddr, static_cast<unsigned long long>(fFbSize));

    if (!super::start(provider)) {
        teardownVblTimer();
        fPciDevice = nullptr;
        fBar1Range = nullptr;
        IOLockFree(fLock);
        fLock = nullptr;
        return false;
    }

    // Ensure the synthetic VBL timer is attached if super::start() created the workloop
    // after enableController() ran.
    setupVblTimer();
    syncFromNvdCore();
    return true;
}

void NVDFramebuffer::stop(IOService *provider) {
    teardownVblTimer();
    fBar1Range = nullptr;
    fPciDevice = nullptr;
    fControllerEnabled = false;
    super::stop(provider);
}

void NVDFramebuffer::free() {
    teardownVblTimer();
    if (fLock) {
        IOLockFree(fLock);
        fLock = nullptr;
    }
    super::free();
}

void NVDFramebuffer::setupVblTimer() {
    IOLockLock(fLock);
    const bool skip = fStopping || fVblTimer;
    IOLockUnlock(fLock);
    if (skip) return;
    IOWorkLoop *wl = getWorkLoop();
    if (!wl) {
        return;
    }
    IOTimerEventSource *timer =
        IOTimerEventSource::timerEventSource(this, &NVDFramebuffer::vblTimerFired);
    if (!timer) {
        IOLog("NVDFramebuffer: failed to create VBL timer event source\n");
        return;
    }
    if (wl->addEventSource(timer) != kIOReturnSuccess) {
        IOLog("NVDFramebuffer: failed to add VBL timer to workloop\n");
        timer->release();
        return;
    }

    timer->enable();
    IOLockLock(fLock);
    if (fStopping || fVblTimer) {
        IOLockUnlock(fLock);
        wl->removeEventSource(timer);
        timer->release();
        return;
    }
    if (!fVblIntervalTicks) {
        nanoseconds_to_absolutetime(kStage1VblIntervalNS, &fVblIntervalTicks);
    }
    wl->retain();
    fWorkLoop = wl;
    fVblTimer = timer;
    armVblLocked(false);
    IOLockUnlock(fLock);
}

void NVDFramebuffer::armVblLocked(bool periodic) {
    // IOTimerEventSource.h: wakeAtTime is one-shot. Let an outstanding
    // timeout expire quietly after the last disable. Only teardown cancels
    // it, outside fLock. A second consumer never resets the first deadline.
    if (!fVblTimer || fVblArmed || fStopping || !fVblIntervalTicks ||
        !fVblClients.active()) return;
    uint64_t now = 0;
    clock_get_uptime(&now);
    uint64_t next = periodic ? fNextVblDeadline + fVblIntervalTicks : 0;
    if (next <= now) next = now + fVblIntervalTicks;
    fNextVblDeadline = next;
    fVblArmed = fVblTimer->wakeAtTime(next) == kIOReturnSuccess;
}

void NVDFramebuffer::teardownVblTimer() {
    if (!fLock) return;
    IOLockLock(fLock);
    fStopping = true;
    fConnectSlot.enabled = false;
    auto *timer = fVblTimer;
    auto *loop = fWorkLoop;
    fVblTimer = nullptr;
    fWorkLoop = nullptr;
    fVblArmed = false;
    IOLockUnlock(fLock);

    if (timer) {
        timer->cancelTimeout();
        timer->disable();
        if (loop) loop->removeEventSource(timer);
        timer->release();
    }
    if (loop) loop->release();
}

void NVDFramebuffer::vblTimerFired(OSObject *owner, IOTimerEventSource *sender) {
    auto *self = OSDynamicCast(NVDFramebuffer, owner);
    if (!self || !self->fLock) return;

    IOLockLock(self->fLock);
    if (self->fStopping || sender != self->fVblTimer) {
        IOLockUnlock(self->fLock);
        return;
    }
    // IOAccelDisplayPipe::displayModeDidChange (25G342 SKC 0x14baf70f)
    // registers an independent VBL callback alongside IOFramebuffer.
    void *pending[VblClients::count];
    for (unsigned i = 0; i < VblClients::count; ++i) {
        pending[i] = self->fVblClients.pending(i);
    }
    for (unsigned i = 0; i < VblClients::count && !self->fStopping; ++i) {
        VblClients::Callback callback;
        if (!self->fVblClients.begin(i, pending[i], current_thread(), callback)) continue;
        IOLockUnlock(self->fLock);
        callback.proc(callback.target, callback.ref);
        IOLockLock(self->fLock);
        self->fVblClients.finish(i);
        IOLockWakeup(self->fLock, &self->fVblClients, false);
    }

    bool shouldSync = false;
    if (!self->fStopping && !self->fStage2Synced && self->fVblClients.active() &&
        ++self->fSyncPollDivider >= 60U) {
        self->fSyncPollDivider = 0;
        shouldSync = true;
    }
    self->fVblArmed = false;
    self->armVblLocked(true);
    IOLockUnlock(self->fLock);

    if (shouldSync) self->syncFromNvdCore();
}

bool NVDFramebuffer::isConsoleDevice(void) {
    return fFbValid;
}

IOReturn NVDFramebuffer::enableController(void) {
    if (isDisabledByBootArg() || !fFbValid) {
        return kIOReturnNoDevice;
    }
    fCurrentMode = kStage1DisplayModeID;
    fCurrentDepth = 0;
    fPowerState = kIODisplayPowerStateOn;
    fConnectionEnabled = true;
    fControllerEnabled = true;
    setupVblTimer();
    return kIOReturnSuccess;
}

IODeviceMemory *NVDFramebuffer::getApertureRange(IOPixelAperture aperture) {
    if (aperture != kIOFBSystemAperture || !fFbValid ||
        fBootVideo.v_baseAddr == 0 || fFbSize == 0) {
        return nullptr;
    }
    IOByteCount size = fFbSize;
    if (fLock) {
        IOLockLock(fLock);
        if (fMaxApertureBytes > size) {
            size = fMaxApertureBytes;
        }
        IOLockUnlock(fLock);
    }
    if (fBar1Range && size > fBar1Range->getLength()) {
        size = fBar1Range->getLength();
    }
    return IODeviceMemory::withRange(
        static_cast<IOPhysicalAddress>(fBootVideo.v_baseAddr),
        static_cast<IOPhysicalLength>(size));
}

IODeviceMemory *NVDFramebuffer::getVRAMRange(void) {
    if (fBar1Range) {
        fBar1Range->retain();
        return fBar1Range;
    }
    return getApertureRange(kIOFBSystemAperture);
}

const char *NVDFramebuffer::getPixelFormats(void) {
    static const char kPixelFormats[] = IO32BitDirectPixels "\0";
    return kPixelFormats;
}

IOItemCount NVDFramebuffer::getDisplayModeCount(void) {
    if (!fFbValid) {
        return 0;
    }
    if (!fStage2Synced) {
        syncFromNvdCore();
    }
    IOLockLock(fLock);
    const IOItemCount count = fModeCount;
    IOLockUnlock(fLock);
    return count;
}

IOReturn NVDFramebuffer::getDisplayModes(IODisplayModeID *allDisplayModes) {
    if (!allDisplayModes) {
        return kIOReturnBadArgument;
    }
    if (!fFbValid) {
        return kIOReturnNotReady;
    }
    if (!fStage2Synced) {
        syncFromNvdCore();
    }
    IOLockLock(fLock);
    for (uint32_t i = 0; i < fModeCount && i < kMaxModes; ++i) {
        allDisplayModes[i] = fModes[i].id;
    }
    IOLockUnlock(fLock);
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::getInformationForDisplayMode(
    IODisplayModeID displayMode, IODisplayModeInformation *info) {
    if (!info) {
        return kIOReturnBadArgument;
    }
    if (!fFbValid) {
        return kIOReturnNotReady;
    }
    ModeEntry entry = {};
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    IOLockUnlock(fLock);
    if (!found) {
        return kIOReturnUnsupported;
    }

    bzero(info, sizeof(*info));
    info->nominalWidth = entry.width;
    info->nominalHeight = entry.height;
    info->refreshRate = static_cast<IOFixed1616>(
        (static_cast<uint64_t>(entry.refreshMilliHz) * 65536ULL + 500ULL) / 1000ULL);
    info->maxDepthIndex = 0;
    info->flags = kDisplayModeValidFlag | kDisplayModeSafeFlag;
    if (displayMode == kStage1DisplayModeID) {
        info->flags |= kDisplayModeDefaultFlag;
    }
    return kIOReturnSuccess;
}

UInt64 NVDFramebuffer::getPixelFormatsForDisplayMode(IODisplayModeID displayMode,
                                                     IOIndex depth) {
    // Matches Apple IOBootFramebuffer::getPixelFormatsForDisplayMode (returns 1) and
    // IONDRVFramebuffer::getPixelFormatsForDisplayMode (returns 1ULL << depth) in
    // SystemKernelExtensions.kc. Returning 0 leaves depth 0 with no format bit in
    // getPixelFormats(), which causes WindowServer to emit big-endian ARGB pixels.
    if (!fFbValid || depth != 0) {
        return 0;
    }
    ModeEntry entry = {};
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    IOLockUnlock(fLock);
    return found ? 1ULL : 0ULL;
}

IOReturn NVDFramebuffer::getPixelInformation(IODisplayModeID displayMode,
                                             IOIndex depth,
                                             IOPixelAperture aperture,
                                             IOPixelInformation *pixelInfo) {
    if (!pixelInfo) {
        return kIOReturnBadArgument;
    }
    if (!fFbValid || depth != 0 || aperture != kIOFBSystemAperture) {
        return kIOReturnUnsupported;
    }
    ModeEntry entry = {};
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    IOLockUnlock(fLock);
    if (!found) {
        return kIOReturnUnsupported;
    }

    bzero(pixelInfo, sizeof(*pixelInfo));
    pixelInfo->bytesPerRow = entry.stride;
    pixelInfo->bytesPerPlane = 0;
    pixelInfo->bitsPerPixel = 32;
    pixelInfo->pixelType = kIORGBDirectPixels;
    pixelInfo->componentCount = 3;
    pixelInfo->bitsPerComponent = 8;
    pixelInfo->componentMasks[0] = 0x00ff0000U;
    pixelInfo->componentMasks[1] = 0x0000ff00U;
    pixelInfo->componentMasks[2] = 0x000000ffU;
    strlcpy(pixelInfo->pixelFormat, IO32BitDirectPixels,
            sizeof(pixelInfo->pixelFormat));
    pixelInfo->flags = 0;
    pixelInfo->activeWidth = entry.width;
    pixelInfo->activeHeight = entry.height;
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::getCurrentDisplayMode(IODisplayModeID *displayMode,
                                               IOIndex *depth) {
    if (!displayMode || !depth) {
        return kIOReturnBadArgument;
    }
    IOLockLock(fLock);
    *displayMode = fCurrentMode;
    *depth = fCurrentDepth;
    IOLockUnlock(fLock);
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::getStartupDisplayMode(IODisplayModeID *displayMode,
                                               IOIndex *depth) {
    if (!displayMode || !depth) {
        return kIOReturnBadArgument;
    }
    *displayMode = kStage1DisplayModeID;
    *depth = 0;
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::setDisplayMode(IODisplayModeID displayMode,
                                        IOIndex depth) {
    if (!fFbValid) {
        return kIOReturnNotReady;
    }
    if (depth != 0) {
        return kIOReturnUnsupported;
    }
    ModeEntry entry = {};
    IODisplayModeID prevMode = 0;
    bool synced = false;
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    prevMode = fCurrentMode;
    synced = fStage2Synced;
    IOLockUnlock(fLock);
    if (!found) {
        return kIOReturnUnsupported;
    }
    if (displayMode == prevMode) {
        return kIOReturnSuccess;
    }
    if (synced) {
        IOService *core = copySiblingNvdCore();
        if (!core) {
            return kIOReturnNotReady;
        }
        const IOReturn ret = core->callPlatformFunction(
            "NVDCoreSetDisplayMode",
            false,
            reinterpret_cast<void *>(static_cast<uintptr_t>(entry.width)),
            reinterpret_cast<void *>(static_cast<uintptr_t>(entry.height)),
            reinterpret_cast<void *>(static_cast<uintptr_t>(entry.refreshMilliHz)),
            nullptr);
        core->release();
        if (ret != kIOReturnSuccess) {
            IOLog("NVDFramebuffer: modeset %ux%u@%u mHz rejected by NVDCore (%#x)\n",
                  entry.width, entry.height, entry.refreshMilliHz, ret);
            return ret;
        }
    } else if (displayMode != kStage1DisplayModeID) {
        return kIOReturnNotReady;
    }

    IOLockLock(fLock);
    fCurrentMode = displayMode;
    fCurrentDepth = depth;
    updateVblIntervalLocked(entry.refreshMilliHz);
    IOLockUnlock(fLock);
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::getTimingInfoForDisplayMode(
    IODisplayModeID displayMode, IOTimingInformation *info) {
    if (!info) {
        return kIOReturnBadArgument;
    }
    if (!fFbValid) {
        return kIOReturnNotReady;
    }
    ModeEntry entry = {};
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    IOLockUnlock(fLock);
    if (!found) {
        return kIOReturnUnsupported;
    }

    bzero(info, sizeof(*info));
    info->appleTimingID = kIOTimingIDInvalid;
    info->flags = kIODetailedTimingValid;

    auto &dt = info->detailedInfo.v2;
    dt.signalConfig = kIODigitalSignal;
    dt.pixelClock = entry.pixelClockHz;
    dt.minPixelClock = entry.pixelClockHz;
    dt.maxPixelClock = entry.pixelClockHz;
    dt.horizontalActive = entry.width;
    dt.horizontalBlanking = entry.hBlank;
    dt.horizontalSyncOffset = entry.hSyncOffset;
    dt.horizontalSyncPulseWidth = entry.hSyncWidth;
    dt.verticalActive = entry.height;
    dt.verticalBlanking = entry.vBlank;
    dt.verticalSyncOffset = entry.vSyncOffset;
    dt.verticalSyncPulseWidth = entry.vSyncWidth;
    dt.horizontalSyncConfig = (entry.flags & 1U) ? kIOSyncPositivePolarity : 0;
    dt.verticalSyncConfig = (entry.flags & 2U) ? kIOSyncPositivePolarity : 0;
    dt.numLinks = 1;
    dt.pixelEncoding = kIOPixelEncodingRGB444;
    dt.bitsPerColorComponent = kIOBitsPerColorComponent8;
    dt.colorimetry = kIOColorimetryNativeRGB;
    dt.dynamicRange = kIODynamicRangeSDR;
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::setCLUTWithEntries(IOColorEntry *, UInt32, UInt32,
                                            IOOptionBits) {
    // Matches Apple IOBootFramebuffer::setCLUTWithEntries (returns kIOReturnSuccess).
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::setGammaTable(UInt32, UInt32, UInt32, void *, bool) {
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::setGammaTable(UInt32, UInt32, UInt32, void *) {
    return kIOReturnSuccess;
}

IOItemCount NVDFramebuffer::getConnectionCount(void) {
    return 1;
}

IOReturn NVDFramebuffer::getAttribute(IOSelect attribute, uintptr_t *value) {
    if (!value) {
        return kIOReturnBadArgument;
    }
    switch (attribute) {
    case kIOPowerAttribute:
        *value = fPowerState;
        return kIOReturnSuccess;
    case kIOHardwareCursorAttribute:
        *value = 0;
        return kIOReturnSuccess;
    case kIOFBDisplayState:
        *value = kIOFBDisplayState_AlreadyActive;
        return kIOReturnSuccess;
    case kIOFBVariableRefreshRate:
        *value = 0;
        return kIOReturnSuccess;
    default:
        return super::getAttribute(attribute, value);
    }
}

IOReturn NVDFramebuffer::setAttribute(IOSelect attribute, uintptr_t value) {
    switch (attribute) {
    case kIOPowerAttribute: {
        const uintptr_t prev = fPowerState;
        if (value != kIODisplayPowerStateOn && prev == kIODisplayPowerStateOn) {
            handleEvent(kIOFBNotifyWillPowerOff, nullptr);
        }
        fPowerState = value;
        if (value == kIODisplayPowerStateOn && prev != kIODisplayPowerStateOn) {
            handleEvent(kIOFBNotifyDidPowerOn, nullptr);
        }
        return kIOReturnSuccess;
    }
    default:
        return super::setAttribute(attribute, value);
    }
}

IOReturn NVDFramebuffer::getAttributeForConnection(IOIndex connectIndex,
                                                   IOSelect attribute,
                                                   uintptr_t *value) {
    if (connectIndex != 0) {
        return kIOReturnBadArgument;
    }
    switch (attribute) {
    case kConnectionEnable:
    case kConnectionCheckEnable:
        if (!value) {
            return kIOReturnBadArgument;
        }
        *value = fConnectionEnabled ? 1 : 0;
        return kIOReturnSuccess;
    case kConnectionFlags:
        if (!value) {
            return kIOReturnBadArgument;
        }
        *value = 0;
        return kIOReturnSuccess;
    case kConnectionSupportsAppleSense:
        // Stage 1 passthrough has no legacy 3-pin Apple analog sense.
        return kIOReturnUnsupported;
    case kConnectionSupportsHLDDCSense:
        return kIOReturnSuccess;
    default:
        return super::getAttributeForConnection(connectIndex, attribute, value);
    }
}

IOReturn NVDFramebuffer::setAttributeForConnection(IOIndex connectIndex,
                                                   IOSelect attribute,
                                                   uintptr_t value) {
    if (connectIndex != 0) {
        return kIOReturnBadArgument;
    }
    switch (attribute) {
    case kConnectionEnable:
        fConnectionEnabled = (value != 0);
        return kIOReturnSuccess;
    case kIOCapturedAttribute:
        fCaptured = (value != 0);
        return kIOReturnSuccess;
    case kConnectionPower:
        return kIOReturnSuccess;
    case kConnectionProbe:
        syncFromNvdCore();
        return kIOReturnSuccess;
    default:
        return super::setAttributeForConnection(connectIndex, attribute, value);
    }
}

IOReturn NVDFramebuffer::connectFlags(IOIndex connectIndex,
                                      IODisplayModeID displayMode,
                                      IOOptionBits *flags) {
    if (connectIndex != 0 || !flags) {
        return kIOReturnBadArgument;
    }
    if (!fFbValid) {
        return kIOReturnNotReady;
    }
    ModeEntry entry = {};
    IOLockLock(fLock);
    const bool found = findModeLocked(displayMode, entry);
    IOLockUnlock(fLock);
    if (!found) {
        return kIOReturnUnsupported;
    }
    *flags = kDisplayModeValidFlag | kDisplayModeSafeFlag;
    if (displayMode == kStage1DisplayModeID) {
        *flags |= kDisplayModeDefaultFlag;
    }
    return kIOReturnSuccess;
}

bool NVDFramebuffer::hasDDCConnect(IOIndex connectIndex) {
    if (connectIndex != 0 || !fFbValid || !fLock) {
        return false;
    }
    if (!fStage2Synced) {
        syncFromNvdCore();
    }
    IOLockLock(fLock);
    const bool hasEdid = (fEdidLen >= 128U);
    IOLockUnlock(fLock);
    return hasEdid;
}

IOReturn NVDFramebuffer::getDDCBlock(IOIndex connectIndex, UInt32 blockNumber,
                                     IOSelect blockType, IOOptionBits,
                                     UInt8 *data, IOByteCount *length) {
    if (connectIndex != 0 || !data || !length || !fLock) {
        return kIOReturnBadArgument;
    }
    if (blockType != kIODDCBlockTypeEDID || blockNumber == 0 || *length < 128U) {
        return kIOReturnUnsupported;
    }
    if (!fStage2Synced) {
        syncFromNvdCore();
    }
    IOLockLock(fLock);
    const bool ok = (blockNumber <= fEdidLen / 128U);
    if (ok) {
        const uint32_t offset = (blockNumber - 1U) * 128U;
        bcopy(fEdid + offset, data, 128U);
    }
    IOLockUnlock(fLock);
    if (!ok) {
        return kIOReturnUnsupported;
    }
    *length = 128U;
    return kIOReturnSuccess;
}

IOReturn NVDFramebuffer::registerForInterruptType(IOSelect interruptType,
                                                  IOFBInterruptProc proc,
                                                  OSObject *target, void *ref,
                                                  void **interruptRef) {
    if (!proc || !interruptRef || !fLock) {
        return kIOReturnBadArgument;
    }

    *interruptRef = nullptr;
    IOLockLock(fLock);
    IOReturn status = kIOReturnSuccess;
    if (fStopping) {
        status = kIOReturnOffline;
    } else if (interruptType == kIOFBVBLInterruptType) {
        *interruptRef = fVblClients.install(proc, target, ref);
        if (!*interruptRef) status = kIOReturnBusy;
    } else if (interruptType == kIOFBConnectInterruptType) {
        if (fConnectSlot.registered) {
            status = kIOReturnBusy;
        } else {
            // IOFramebuffer expects connection notifications on registration.
            fConnectSlot = {interruptType, proc, target, ref, true, true};
            *interruptRef = &fConnectSlot;
        }
    } else {
        status = kIOReturnUnsupported;
    }
    IOLockUnlock(fLock);
    return status;
}

IOReturn NVDFramebuffer::unregisterInterrupt(void *interruptRef) {
    if (!interruptRef || !fLock) return kIOReturnBadArgument;
    IOLockLock(fLock);
    IOReturn status = kIOReturnSuccess;
    if (interruptRef == &fConnectSlot) {
        fConnectSlot = {};
    } else if (fVblClients.remove(interruptRef)) {
        // The callback target and ref are borrowed. Once we return a caller
        // on another thread can destroy them immediately.
        while (fVblClients.mustDrain(interruptRef, current_thread())) {
            IOLockSleep(fLock, &fVblClients, THREAD_UNINT);
        }
    } else {
        status = kIOReturnBadArgument;
    }
    IOLockUnlock(fLock);
    return status;
}

IOReturn NVDFramebuffer::setInterruptState(void *interruptRef, UInt32 state) {
    if (!interruptRef || !fLock) return kIOReturnBadArgument;
    IOLockLock(fLock);
    IOReturn status = kIOReturnSuccess;
    const bool enable = state != kDisabledInterruptState && !fStopping;
    if (interruptRef == &fConnectSlot) {
        if (!fConnectSlot.registered) status = kIOReturnNotReady;
        else fConnectSlot.enabled = enable;
    } else if (!fVblClients.setEnabled(interruptRef, enable)) {
        status = kIOReturnBadArgument;
    } else if (enable) {
        armVblLocked(false);
    }
    IOLockUnlock(fLock);
    return status;
}
