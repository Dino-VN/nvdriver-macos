#ifndef NVD_CORE_HPP
#define NVD_CORE_HPP

#include <IOKit/IOFilterInterruptEventSource.h>
#include <IOKit/IOLocks.h>
#include <IOKit/IOService.h>
#include <IOKit/IOWorkLoop.h>
#include <IOKit/pci/IOPCIDevice.h>
#include <kern/thread_call.h>
#include <libkern/OSKextLib.h>

class NVDUserClient;
struct NvdDisplayInfo;

class NVDCore : public IOService {
    OSDeclareDefaultStructors(NVDCore)

public:
    bool init(OSDictionary *dictionary = nullptr) override;
    IOService *probe(IOService *provider, SInt32 *score) override;
    bool start(IOService *provider) override;
    void stop(IOService *provider) override;
    void free() override;
    using IOService::newUserClient;
    IOReturn newUserClient(task_t owningTask, void *securityID, UInt32 type,
                           OSDictionary *properties, IOUserClient **handler) override;
    IOReturn stageFirmwareChunk(uint32_t totalSize, uint32_t offset, const uint8_t *bytes,
                                uint32_t length, uint32_t requestedLevel);
    // The scanout belongs to this live NVDCore session. EDID is optional.
    bool getDisplayScanout(NvdDisplayInfo &info, uint8_t *edid = nullptr,
                           size_t capacity = 0);
    IOReturn callPlatformFunction(const OSSymbol *functionName, bool waitForFunction,
                                  void *param1, void *param2, void *param3,
                                  void *param4) override;

private:
    friend class NVDUserClient;
    IOReturn openRMClient(task_t task, void *securityID, OSDictionary *properties,
                          IOUserClient *mappingOwner, IOUserClient **handler);
    static void requestFirmware(thread_call_param_t owner, thread_call_param_t);
    static void resourceReady(OSKextRequestTag tag, OSReturn result, const void *data,
                              uint32_t size, void *owner);
    static void bootFirmware(thread_call_param_t owner, thread_call_param_t);
    static void pollDisplay(thread_call_param_t owner, thread_call_param_t);
    static bool irqFilter(OSObject *owner, IOFilterInterruptEventSource *source);
    static void irqAction(OSObject *owner, IOInterruptEventSource *source, int count);
    void finishWorker(bool &pending);
    void joinWorker(thread_call_t worker, bool &pending);
    void prepareInterrupt();
    void scheduleDisplayPoll();
    void publishDisplay();
    void syncMetalReadiness();
    void publishDisplayDiagnostics();

    IOPCIDevice *fPciDevice;
    IOLock *fLock;
    thread_call_t fRequestWorker;
    thread_call_t fBootWorker;
    thread_call_t fDisplayWorker;
    OSKextRequestTag fRequestTag;
    OSData *fFirmware;
    uint8_t *fStagedFirmware;
    uint32_t fStagedTotalSize;
    uint32_t fStagedReceived;
    bool fStopping;
    bool fRequestPending;
    bool fBootPending;
    bool fDisplayPending;
    uint8_t fLevel;

    void *fInventory;
    void *fSession;
    NVDUserClient *fClients;
    bool fPciOpen;
    IOWorkLoop *fIrqLoop;
    IOFilterInterruptEventSource *fIrqSource;
};

#endif /* NVD_CORE_HPP */
