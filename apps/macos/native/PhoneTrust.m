#import "AgentScreenPrivate.h"
#include <dlfcn.h>

// MobileDevice owns the host identity and the pair record shared with Finder.
// Load it only when an unpaired USB phone needs a Trust dialog.
typedef struct {
    CFArrayRef (*devices)(void);
    uint32_t (*interfaceType)(CFTypeRef);
    CFStringRef (*identifier)(CFTypeRef);
    uint32_t (*connect)(CFTypeRef);
    uint32_t (*pair)(CFTypeRef);
    uint32_t (*disconnect)(CFTypeRef);
} MobileDevice;

uint32_t ASPairUSBDevice(const char *udid) {
    static MobileDevice api;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *lib = dlopen("/System/Library/PrivateFrameworks/MobileDevice.framework/MobileDevice",
                           RTLD_LAZY | RTLD_LOCAL);
        if (!lib) return;
        api.devices = dlsym(lib, "AMDCreateDeviceList");
        api.interfaceType = dlsym(lib, "AMDeviceGetInterfaceType");
        api.identifier = dlsym(lib, "AMDeviceCopyDeviceIdentifier");
        api.connect = dlsym(lib, "AMDeviceConnect");
        api.pair = dlsym(lib, "AMDevicePair");
        api.disconnect = dlsym(lib, "AMDeviceDisconnect");
    });
    if (!api.devices || !api.interfaceType || !api.identifier ||
        !api.connect || !api.pair || !api.disconnect) return UINT32_MAX;

    @autoreleasepool {
        NSString *target = [NSString stringWithUTF8String:udid];
        NSArray *devices = CFBridgingRelease(api.devices());
        for (id device in devices) {
            CFTypeRef ref = (__bridge CFTypeRef)device;
            if (api.interfaceType(ref) != 1) continue; // kAMDeviceInterfaceConnectionTypeDirect
            NSString *identifier = CFBridgingRelease(api.identifier(ref));
            if (![identifier isEqualToString:target]) continue;
            uint32_t status = api.connect(ref);
            if (status != 0) return status;
            status = api.pair(ref);
            api.disconnect(ref);
            return status;
        }
        return 0xe8000084; // kAMDDeviceDisconnectedError
    }
}
