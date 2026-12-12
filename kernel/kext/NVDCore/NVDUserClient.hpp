#ifndef NVD_USER_CLIENT_HPP
#define NVD_USER_CLIENT_HPP

#include <IOKit/IOUserClient.h>

class NVDCore;
class IOSharedDataQueue;
class NVDClientMemory;

class NVDUserClient : public IOUserClient {
    OSDeclareDefaultStructors(NVDUserClient)

public:
    bool initWithTask(task_t task, void *securityID, UInt32 type, OSDictionary *properties) override;
    bool start(IOService *provider) override;
    void stop(IOService *provider) override;
    void free() override;
    IOService *getService() override;
    IOReturn clientClose() override;
    using IOUserClient::callPlatformFunction;
    IOReturn callPlatformFunction(const OSSymbol *, bool, void *, void *, void *, void *) override;
    IOReturn externalMethod(uint32_t selector, IOExternalMethodArguments *args,
                            IOExternalMethodDispatch *dispatch = nullptr,
                            OSObject *target = nullptr, void *reference = nullptr) override;
    IOReturn clientMemoryForType(UInt32 type, IOOptionBits *options,
                                 IOMemoryDescriptor **memory) override;
    IOReturn registerNotificationPort(mach_port_t port, UInt32 type,
                                      io_user_reference_t refCon) override;

    NVDClientMemory *createMappingDescriptor(IOMemoryDescriptor *buffer,
                                            IOByteCount offset, IOByteCount length);
    void *allocateSystemDma(uint64_t bytes);
    IOUserClient *mappingOwner() { return fMappingOwner ? fMappingOwner : this; }

private:
    friend class NVDCore;
    void closeLocked();
    bool ensureEventQueueLocked();

    task_t fOwningTask = nullptr;
    NVDCore *fOwner = nullptr;
    // A proxy queue closes its private RM client before tearing down its maps.
    IOUserClient *fMappingOwner = nullptr;
    NVDUserClient *fNextClient = nullptr;
    void *fClient = nullptr;
    IOSharedDataQueue *fEventQueue = nullptr;
    NVDClientMemory *fEventMapping = nullptr;
    mach_port_t fNotificationPort = MACH_PORT_NULL;
};

#endif
