#import "AgentScreenPrivate.h"

#import <dlfcn.h>

typedef uint32_t (*MainConnectionFn)(void);
typedef int32_t (*NewConnectionFn)(int32_t, uint32_t *);
typedef int32_t (*ReleaseConnectionFn)(uint32_t);
typedef int32_t (*NewRegionFn)(const CGRect *, void **);
typedef int32_t (*NewWindowFn)(uint32_t, int32_t, float, float, void *, CGWindowID *);
typedef uint64_t (*AddTrackingRegionFn)(uint32_t, CGWindowID, uint64_t, void *);
typedef int32_t (*RemoveRegionFn)(uint32_t, uint64_t);

// A connection takes tracking region ids from WindowServer 1,000 at a time,
// so only a new connection's first id shows how far the ids have come.
uint64_t SSNextTrackingRegion(void) {
    static NewConnectionFn newConnection;
    static ReleaseConnectionFn releaseConnection;
    static AddTrackingRegionFn addRegion;
    static RemoveRegionFn removeRegion;
    static void *shape;
    static CGWindowID window;
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        MainConnectionFn mainConnection = (MainConnectionFn)dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        NewRegionFn newRegion = (NewRegionFn)dlsym(RTLD_DEFAULT, "CGSNewRegionWithRect");
        NewWindowFn newWindow = (NewWindowFn)dlsym(RTLD_DEFAULT, "SLSNewWindow");
        newConnection = (NewConnectionFn)dlsym(RTLD_DEFAULT, "SLSNewConnection");
        releaseConnection = (ReleaseConnectionFn)dlsym(RTLD_DEFAULT, "SLSReleaseConnection");
        addRegion = (AddTrackingRegionFn)dlsym(RTLD_DEFAULT, "SLSAddTrackingRegion");
        removeRegion = (RemoveRegionFn)dlsym(RTLD_DEFAULT, "SLSRemoveStructuralRegion");
        if (!mainConnection || !newRegion || !newWindow || !newConnection || !releaseConnection ||
            !addRegion || !removeRegion) return;
        // The region needs a window. This one is never ordered in.
        const CGRect rect = CGRectMake(0, 0, 1, 1);
        if (newRegion(&rect, &shape) != 0 || shape == NULL) return;
        if (newWindow(mainConnection(), 2, 0, 0, shape, &window) != 0) window = 0;
    });
    uint32_t connection = 0;
    if (window == 0 || newConnection(0, &connection) != 0) return 0;
    uint64_t region = addRegion(connection, window, 0, shape);
    if (region != 0) removeRegion(connection, region);
    releaseConnection(connection);
    return region;
}
