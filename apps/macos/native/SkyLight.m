#import "AgentScreenPrivate.h"

#import <dlfcn.h>
#import <limits.h>
#import <mach-o/dyld.h>
#import <mach-o/getsect.h>
#import <mach-o/loader.h>
#import <mach-o/nlist.h>
#import <mach/vm_prot.h>
#import <objc/message.h>
#import <objc/runtime.h>

typedef int32_t (*NewRegionFn)(const CGRect *, void **);
typedef int32_t (*SetEventShapeFn)(uint32_t, CGWindowID, const void *);
typedef void (*ReleaseRegionFn)(void *);
typedef void (*PostToPidFn)(pid_t, CGEventRef);
typedef void (*SetAuthMessageFn)(CGEventRef, id);
typedef void (*SetWindowLocationFn)(CGEventRef, CGPoint);
typedef void (*SetIntegerFieldFn)(CGEventRef, uint32_t, int64_t);
typedef uint32_t (*MainConnectionIDFn)(void);
typedef int32_t (*GetWindowOwnerFn)(uint32_t, uint32_t, uint32_t *);
typedef CFArrayRef (*CopyAssociatedWindowsFn)(uint32_t, CGWindowID);
typedef CFTypeRef (*TransactionCreateFn)(uint32_t);
typedef CFTypeRef (*WindowQueryFn)(uint32_t, CFArrayRef, uint32_t);
typedef CFTypeRef (*CopyQueriedWindowsFn)(CFTypeRef);
typedef bool (*IteratorAdvanceFn)(CFTypeRef);
typedef uint32_t (*IteratorParentFn)(CFTypeRef);
typedef void (*TransactionMoveFn)(CFTypeRef, CGWindowID, CGPoint);
typedef void (*TransactionCommitFn)(CFTypeRef, int32_t);
typedef int32_t (*GetConnectionPSNFn)(uint32_t, SSProcessSerialNumber *);
typedef int32_t (*PostEventRecordToFn)(const SSProcessSerialNumber *, const uint8_t *);
typedef int32_t (*GetFrontProcessFn)(SSProcessSerialNumber *);
typedef int32_t (*GetProcessForPIDFn)(pid_t, SSProcessSerialNumber *);
typedef int32_t (*GetProcessPIDFn)(const SSProcessSerialNumber *, pid_t *);
typedef int32_t (*SameProcessFn)(const SSProcessSerialNumber *, const SSProcessSerialNumber *, Boolean *);
typedef int32_t (*SetFrontProcessFn)(SSProcessSerialNumber *, CGWindowID, uint32_t);
typedef CFArrayRef (*CopySpacesForWindowsFn)(uint32_t, int32_t, CFArrayRef);
typedef int32_t (*GetSpaceManagementModeFn)(uint32_t);
typedef CFArrayRef (*CopyManagedDisplaySpacesFn)(uint32_t);
typedef id (*AuthFactoryFn)(Class, SEL, void *, int32_t, uint32_t);
typedef AXError (*AXGetWindowFn)(AXUIElementRef, CGWindowID *);
typedef void (*PerformBridgedFn)(id);

static struct {
    NewRegionFn newRegion;
    SetEventShapeFn setEventShape;
    ReleaseRegionFn releaseRegion;
    PostToPidFn postToPid;
    SetAuthMessageFn setAuthMessage;
    SetWindowLocationFn setWindowLocation;
    SetIntegerFieldFn setIntegerField;
    MainConnectionIDFn mainConnectionID;
    GetWindowOwnerFn getWindowOwner;
    CopyAssociatedWindowsFn associatedWindows;
    TransactionCreateFn createTransaction;
    WindowQueryFn queryWindows;
    CopyQueriedWindowsFn copyQueriedWindows;
    IteratorAdvanceFn iteratorAdvance;
    IteratorParentFn iteratorParent;
    TransactionMoveFn moveWithGroup;
    TransactionCommitFn commitTransaction;
    GetConnectionPSNFn getConnectionPSN;
    PostEventRecordToFn postEventRecordTo;
    GetFrontProcessFn getFrontProcess;
    GetProcessForPIDFn getProcessForPID;
    GetProcessPIDFn getProcessPID;
    SameProcessFn sameProcess;
    SetFrontProcessFn setFrontProcess;
    CopySpacesForWindowsFn copySpacesForWindows;
    GetSpaceManagementModeFn getSpaceManagementMode;
    CopyManagedDisplaySpacesFn copyManagedDisplaySpaces;
    AXGetWindowFn axGetWindow;
    PerformBridgedFn performBridged;
} SS;

static void *SSFindLocalSymbol(const void *inImage, const char *symbol);

static void SSResolve(void) {
    static dispatch_once_t once;
    dispatch_once(&once, ^{
        void *skylight = dlopen("/System/Library/PrivateFrameworks/SkyLight.framework/SkyLight", RTLD_LAZY | RTLD_GLOBAL);
        SS.newRegion = (NewRegionFn)dlsym(RTLD_DEFAULT, "CGSNewRegionWithRect");
        SS.setEventShape = (SetEventShapeFn)dlsym(RTLD_DEFAULT, "SLSSetWindowEventShape");
        SS.releaseRegion = (ReleaseRegionFn)dlsym(RTLD_DEFAULT, "CGSReleaseRegion");
        SS.postToPid = (PostToPidFn)dlsym(RTLD_DEFAULT, "SLEventPostToPid");
        SS.setAuthMessage = (SetAuthMessageFn)dlsym(RTLD_DEFAULT, "SLEventSetAuthenticationMessage");
        SS.setWindowLocation = (SetWindowLocationFn)dlsym(RTLD_DEFAULT, "CGEventSetWindowLocation");
        SS.setIntegerField = (SetIntegerFieldFn)dlsym(RTLD_DEFAULT, "SLEventSetIntegerValueField");
        SS.mainConnectionID = (MainConnectionIDFn)dlsym(RTLD_DEFAULT, "CGSMainConnectionID");
        SS.getWindowOwner = (GetWindowOwnerFn)dlsym(RTLD_DEFAULT, "SLSGetWindowOwner");
        if (skylight != NULL) {
            SS.associatedWindows = (CopyAssociatedWindowsFn)dlsym(skylight, "SLSCopyAssociatedWindows");
            SS.queryWindows = (WindowQueryFn)dlsym(skylight, "SLSWindowQueryWindows");
            SS.copyQueriedWindows = (CopyQueriedWindowsFn)dlsym(skylight, "SLSWindowQueryResultCopyWindows");
            SS.iteratorAdvance = (IteratorAdvanceFn)dlsym(skylight, "SLSWindowIteratorAdvance");
            SS.iteratorParent = (IteratorParentFn)dlsym(skylight, "SLSWindowIteratorGetParentID");
            SS.createTransaction = (TransactionCreateFn)dlsym(skylight, "SLSTransactionCreate");
            SS.moveWithGroup = (TransactionMoveFn)dlsym(skylight, "SLSTransactionMoveWindowWithGroup");
            SS.commitTransaction = (TransactionCommitFn)dlsym(skylight, "SLSTransactionCommit");
        }
        SS.getConnectionPSN = (GetConnectionPSNFn)dlsym(RTLD_DEFAULT, "SLSGetConnectionPSN");
        SS.postEventRecordTo = (PostEventRecordToFn)dlsym(RTLD_DEFAULT, "SLPSPostEventRecordTo");
        SS.getFrontProcess = (GetFrontProcessFn)dlsym(RTLD_DEFAULT, "_SLPSGetFrontProcess");
        SS.getProcessForPID = (GetProcessForPIDFn)dlsym(RTLD_DEFAULT, "GetProcessForPID");
        SS.getProcessPID = (GetProcessPIDFn)dlsym(RTLD_DEFAULT, "GetProcessPID");
        SS.sameProcess = (SameProcessFn)dlsym(RTLD_DEFAULT, "SameProcess");
        SS.setFrontProcess = (SetFrontProcessFn)dlsym(RTLD_DEFAULT, "_SLPSSetFrontProcessWithOptions");
        SS.copySpacesForWindows = (CopySpacesForWindowsFn)dlsym(RTLD_DEFAULT, "SLSCopySpacesForWindows");
        SS.getSpaceManagementMode = (GetSpaceManagementModeFn)dlsym(RTLD_DEFAULT, "SLSGetSpaceManagementMode");
        SS.copyManagedDisplaySpaces = (CopyManagedDisplaySpacesFn)dlsym(RTLD_DEFAULT, "SLSCopyManagedDisplaySpaces");
        SS.axGetWindow = (AXGetWindowFn)dlsym(RTLD_DEFAULT, "_AXUIElementGetWindow");
        // Moving another app's window between Spaces: macOS 14.5 made
        // SLSMoveWindowsToManagedSpace do nothing for those, and yabai
        // queues this operation instead, through a function SkyLight
        // doesn't export. Pin the anchor specifically to the SkyLight image.
        if (skylight != NULL && objc_getClass("SLSBridgedMoveWindowsToManagedSpaceOperation") != Nil) {
            void *anchor = dlsym(skylight, "SLSMainConnectionID");
            if (anchor != NULL) {
                SS.performBridged = (PerformBridgedFn)SSFindLocalSymbol(
                    anchor,
                    "__ZL54SLSPerformAsynchronousBridgedWindowManagementOperationP47SLSAsynchronousBridgedWindowManagementOperation");
            }
        }
    });
}

// __CGEvent is {CFRuntimeBase, uint32_t, SLSEventRecord *}. Probe the offsets
// cua uses so a layout change degrades to "no auth message" instead of a crash.
static void *SSEventRecord(CGEventRef event) {
    const size_t offsets[] = {24, 32, 16};
    for (size_t i = 0; i < sizeof(offsets) / sizeof(offsets[0]); i++) {
        void *record = NULL;
        memcpy(&record, (const uint8_t *)event + offsets[i], sizeof(record));
        if (record != NULL) return record;
    }
    return NULL;
}

static void SSAttachAuthMessage(pid_t pid, CGEventRef event) {
    if (SS.setAuthMessage == NULL) return;
    Class cls = objc_getClass("SLSEventAuthenticationMessage");
    SEL sel = sel_registerName("messageWithEventRecord:pid:version:");
    // Guard against future macOS versions removing or renaming the private factory.
    if (cls == Nil || !class_respondsToSelector(object_getClass(cls), sel)) return;
    void *record = SSEventRecord(event);
    if (record == NULL) return;
    id message = ((AuthFactoryFn)objc_msgSend)(cls, sel, record, pid, 0);
    if (message != nil) SS.setAuthMessage(event, message);
}

bool SSPostEventToPid(pid_t pid, CGEventRef event, bool authenticate) {
    SSResolve();
    if (SS.postToPid == NULL) return false;
    if (authenticate) SSAttachAuthMessage(pid, event);
    SS.postToPid(pid, event);
    return true;
}

bool SSSetWindowHitRect(CGWindowID windowID, CGRect rect) {
    SSResolve();
    if (!windowID || !SS.mainConnectionID || !SS.newRegion || !SS.setEventShape || !SS.releaseRegion) return false;
    uint32_t cid = SS.mainConnectionID();
    void *region = NULL;
    bool applied = !CGRectIsEmpty(rect) && SS.newRegion(&rect, &region) == 0 && region &&
                   SS.setEventShape(cid, windowID, region) == 0;
    if (region) SS.releaseRegion(region);
    if (!applied) SS.setEventShape(cid, windowID, NULL);
    return applied;
}

bool SSEventSetWindowLocation(CGEventRef event, CGPoint point) {
    SSResolve();
    if (SS.setWindowLocation == NULL) return false;
    SS.setWindowLocation(event, point);
    return true;
}

bool SSEventSetIntegerField(CGEventRef event, uint32_t field, int64_t value) {
    SSResolve();
    if (SS.setIntegerField == NULL) return false;
    SS.setIntegerField(event, field, value);
    return true;
}

bool SSResolveProcess(const SSProcessLookups *lookups, uint32_t connection, CGWindowID windowID,
                      pid_t pid, SSProcessSerialNumber *psn) {
    if (pid <= 0) return false;
    if (windowID != 0 && lookups->windowOwner != NULL && lookups->connectionPSN != NULL &&
        lookups->processPID != NULL) {
        uint32_t owner = 0;
        SSProcessSerialNumber found = {0, 0};
        pid_t actual = 0;
        // Only the window's own process: a remote view service named with its
        // host's window would otherwise be taken for the host.
        if (lookups->windowOwner(connection, windowID, &owner) == 0 && owner != 0 &&
            lookups->connectionPSN(owner, &found) == 0 &&
            lookups->processPID(&found, &actual) == 0 && actual == pid) {
            *psn = found;
            return true;
        }
    }
    SSProcessSerialNumber found = {0, 0};
    if (lookups->processForPID == NULL || lookups->processForPID(pid, &found) != 0) return false;
    *psn = found;
    return true;
}

static bool SSProcessForWindow(CGWindowID windowID, pid_t pid, SSProcessSerialNumber *psn) {
    const SSProcessLookups lookups = {
        .windowOwner = SS.mainConnectionID != NULL ? SS.getWindowOwner : NULL,
        .connectionPSN = SS.getConnectionPSN,
        .processPID = SS.getProcessPID,
        .processForPID = SS.getProcessForPID,
    };
    uint32_t connection = SS.mainConnectionID != NULL ? SS.mainConnectionID() : 0;
    return SSResolveProcess(&lookups, connection, windowID, pid, psn);
}

// Returns 1 when `a` and `b` name the same process, 0 when different, or -1 on
// missing symbol / query failure so callers fail closed.
static int32_t SSSameProcess(const SSProcessSerialNumber *a, const SSProcessSerialNumber *b) {
    if (SS.sameProcess == NULL) return -1;
    Boolean same = 0;
    if (SS.sameProcess(a, b, &same) != 0) return -1;
    return same ? 1 : 0;
}

// 248-byte Carbon event record: an AppKit-defined event (0x0D) whose
// subtype at 0x8a is 0x01, application activated, or 0x02, deactivated.
// AppKit in the target takes 0x01 for its app becoming active and posts
// that to the app, though WindowServer's front app doesn't change (#273).
static void SSFocusRecord(uint8_t record[0xF8], CGWindowID windowID, uint8_t direction) {
    memset(record, 0, 0xF8);
    record[0x04] = 0xF8;
    record[0x08] = 0x0D;
    memcpy(&record[0x3C], &windowID, sizeof(windowID));
    record[0x8A] = direction;
}

static bool SSPostFocusRecord(pid_t pid, pid_t hostPid, CGWindowID windowID, uint8_t direction) {
    SSResolve();
    if (pid <= 0 || hostPid <= 0 || SS.postEventRecordTo == NULL ||
        SS.getFrontProcess == NULL || SS.sameProcess == NULL) {
        return false;
    }

    SSProcessSerialNumber target = {0, 0};
    if (!SSProcessForWindow(windowID, pid, &target)) return false;

    bool hasHost = hostPid != pid;
    SSProcessSerialNumber host = {0, 0};
    if (hasHost) {
        if (SS.getProcessForPID == NULL) return false;
        if (SS.getProcessForPID(hostPid, &host) != 0) return false;
    }

    // Read the live front process after resolving both target and host PSNs so
    // host activation during PSN lookups cannot leave the front check stale.
    SSProcessSerialNumber front = {0, 0};
    if (SS.getFrontProcess(&front) != 0) return false;

    // The front process is the user's. Telling it its window lost focus,
    // as a raise would, ends its text input session: the input method
    // stops composing, and Chinese typing breaks until the user clicks.
    // Only the target hears about focus, and a window of the user's own
    // front app (or a hosted panel whose host app is frontmost, #696) is
    // left alone. Any comparison error fails closed.
    if (SSSameProcess(&front, &target) != 0) return false;
    if (hasHost && SSSameProcess(&front, &host) != 0) return false;
    uint8_t record[0xF8];
    SSFocusRecord(record, windowID, direction);
    return SS.postEventRecordTo(&target, record) == 0;
}

bool SSFocusWithoutRaiseForHost(pid_t pid, pid_t hostPid, CGWindowID windowID) {
    return SSPostFocusRecord(pid, hostPid, windowID, 0x01);
}

// Mouse records located off every window, which make `windowID` key as a click would.
static bool SSPostKeyRecords(const SSProcessSerialNumber *psn, CGWindowID windowID) {
    uint8_t record[0xF8] = {0};
    record[0x04] = 0xF8;
    record[0x3A] = 0x10;
    memcpy(&record[0x3C], &windowID, sizeof(windowID));
    // Finite off-window coordinates: an all-0xFF fill reads as two NaNs.
    double offWindow[2] = {-32000.0, -32000.0};
    memcpy(&record[0x20], offWindow, sizeof(offWindow));
    record[0x08] = 0x01;
    bool down = SS.postEventRecordTo(psn, record) == 0;
    record[0x08] = 0x02;
    return SS.postEventRecordTo(psn, record) == 0 && down;
}

bool SSKeyForHost(pid_t pid, pid_t hostPid, CGWindowID windowID) {
    SSProcessSerialNumber psn = {0, 0};
    return SSIsFrontForHost(pid, hostPid, windowID) == 0 && SSProcessForWindow(windowID, pid, &psn) &&
        SSPostKeyRecords(&psn, windowID);
}

bool SSUnfocusForHost(pid_t pid, pid_t hostPid, CGWindowID windowID) {
    return SSPostFocusRecord(pid, hostPid, windowID, 0x02);
}

bool SSFocusWithoutRaise(pid_t pid, CGWindowID windowID) {
    return SSFocusWithoutRaiseForHost(pid, pid, windowID);
}

int32_t SSIsFrontForHost(pid_t pid, pid_t hostPid, CGWindowID windowID) {
    SSResolve();
    if (pid <= 0 || hostPid <= 0 || SS.getFrontProcess == NULL || SS.sameProcess == NULL) {
        return -1;
    }

    SSProcessSerialNumber target = {0, 0};
    if (!SSProcessForWindow(windowID, pid, &target)) return -1;

    bool hasHost = hostPid != pid;
    SSProcessSerialNumber host = {0, 0};
    if (hasHost) {
        if (SS.getProcessForPID == NULL || SS.getProcessForPID(hostPid, &host) != 0) {
            return -1;
        }
    }

    // Read WindowServer's live front process after resolving target and host
    // PSNs so host activation during PSN lookups cannot leave the check stale.
    SSProcessSerialNumber front = {0, 0};
    if (SS.getFrontProcess(&front) != 0) return -1;

    int32_t targetSame = SSSameProcess(&front, &target);
    if (targetSame < 0) return -1;
    if (targetSame > 0) return 1;

    if (hasHost) {
        int32_t hostSame = SSSameProcess(&front, &host);
        if (hostSame < 0) return -1;
        if (hostSame > 0) return 1;
    }
    return 0;
}

bool SSAXWindowID(AXUIElementRef element, CGWindowID *outWindowID) {
    SSResolve();
    if (SS.axGetWindow == NULL) return false;
    return SS.axGetWindow(element, outWindowID) == kAXErrorSuccess;
}

// SkyLight moves the group with the window, including associated panels
// which may be absent from AXWindows. Only move an isolated window.
static bool SSIsolatedWindow(uint32_t connection, CGWindowID window, pid_t pid) {
    uint32_t owner = 0;
    SSProcessSerialNumber psn = {0, 0};
    pid_t actual = 0;
    if (SS.getWindowOwner(connection, window, &owner) != 0 || owner == 0 ||
        SS.getConnectionPSN(owner, &psn) != 0 || SS.getProcessPID(&psn, &actual) != 0 ||
        actual != pid) return false;
    NSArray *associated = CFBridgingRelease(SS.associatedWindows(connection, window));
    if (![associated isKindOfClass:NSArray.class]) return false;
    return associated.count == 0 ||
        (associated.count == 1 && [@(window) isEqual:associated.firstObject]);
}

bool SSSubmitWindowOrigins(pid_t pid, const SSWindowOrigin *origins, size_t count,
                           SSCommitCheckFn canCommit, void *ctx) {
    if (pid <= 0 || count < 2) return false;
    SSResolve();
    if (!SS.mainConnectionID || !SS.getWindowOwner || !SS.getConnectionPSN ||
        !SS.getProcessPID || !SS.associatedWindows || !SS.createTransaction ||
        !SS.moveWithGroup || !SS.commitTransaction) return false;
    CFTypeRef transaction = NULL;
    @try {
        uint32_t connection = SS.mainConnectionID();
        if (!connection) return false;
        for (size_t i = 0; i < count; i++) {
            if (!SSIsolatedWindow(connection, origins[i].window, pid)) return false;
        }
        transaction = SS.createTransaction(connection);
        if (transaction == NULL) return false;
        for (size_t i = 0; i < count; i++) {
            SS.moveWithGroup(transaction, origins[i].window, origins[i].point);
        }
        if (canCommit != NULL && !canCommit(ctx)) return false;
        SS.commitTransaction(transaction, 0);
        return true;
    } @catch (NSException *exception) {
        return false;
    } @finally {
        if (transaction != NULL) CFRelease(transaction);
    }
}

// The pid of WindowServer's front process, -1 if it can't say.
int SSFrontPid(void) {
    SSResolve();
    SSProcessSerialNumber front = {0, 0};
    if (SS.getFrontProcess == NULL || SS.getFrontProcess(&front) != 0) return -1;
    pid_t pid = -2;
    if (SS.getProcessPID != NULL) SS.getProcessPID(&front, &pid);
    return pid;
}

// Make this process WindowServer's front process, with `windowID` its
// key window: a click in the Viewer activates Agent Screen, a menu bar
// app, without taking that from the app that had it.
bool SSMakeSelfFront(CGWindowID windowID) {
    return SSSetFrontProcess(getpid(), windowID);
}

// Make `pid` WindowServer's front process, with `windowID` its key
// window: the front hold gives the user's app the front back with their
// window key, as their click on it would.
bool SSSetFrontProcess(pid_t pid, CGWindowID windowID) {
    SSResolve();
    SSProcessSerialNumber psn = {0, 0};
    if (SS.setFrontProcess == NULL || SS.getProcessForPID == NULL || SS.getProcessForPID(pid, &psn) != 0) return false;
    // 0x200: user generated.
    return SS.setFrontProcess(&psn, windowID, 0x200) == 0;
}

// Make `windowID` its process `pid`'s key window, as a click on it would:
// a left mouse down and up record, located off every window, posted to the
// process (yabai does the same after making a process front, with the
// location filled with 0xFF). After
// another app activated itself, `SSSetFrontProcess` brings `pid` back as
// the active app with no key window, and keys go nowhere. Posts nothing
// while a mouse button is down or another process is in front.
bool SSMakeKeyWindow(pid_t pid, CGWindowID windowID) {
    SSResolve();
    SSProcessSerialNumber psn = {0, 0};
    if (SS.postEventRecordTo == NULL || SS.getFrontProcess == NULL || SS.getProcessForPID == NULL ||
        SS.getProcessForPID(pid, &psn) != 0) return false;
    // A button the user holds: the records could end their drag or close
    // a popover of theirs. Their own click makes a window key anyway.
    for (CGMouseButton button = kCGMouseButtonLeft; button <= kCGMouseButtonCenter; button++) {
        if (CGEventSourceButtonState(kCGEventSourceStateCombinedSessionState, button)) return false;
    }
    // The user switched apps since the caller looked: that stands.
    SSProcessSerialNumber front = {0, 0};
    if (SS.getFrontProcess(&front) != 0 || memcmp(&front, &psn, sizeof(front)) != 0) return false;
    return SSPostKeyRecords(&psn, windowID);
}

// How many Spaces hold `windowID`, -1 if SkyLight can't say. A window the
// app ordered out, as a closed main window it keeps, is on none; a window
// on another Space is on one the user isn't looking at.
int SSWindowSpaceCount(CGWindowID windowID) {
    SSResolve();
    if (SS.copySpacesForWindows == NULL || SS.mainConnectionID == NULL) return -1;
    NSArray *windows = @[@(windowID)];
    // 0x7: the current Spaces, the others, and the user's.
    CFArrayRef spaces = SS.copySpacesForWindows(SS.mainConnectionID(), 0x7, (__bridge CFArrayRef)windows);
    if (spaces == NULL) return -1;
    int count = (int)CFArrayGetCount(spaces);
    CFRelease(spaces);
    return count;
}


// The window server's Space management mode: 1 while each display has its
// own Spaces ("Displays have separate Spaces" on), 0 while one Space spans
// every display, -1 if SkyLight can't say. Reads only.
int SSSpaceManagementMode(void) {
    SSResolve();
    if (SS.getSpaceManagementMode == NULL || SS.mainConnectionID == NULL) return -1;
    return SS.getSpaceManagementMode(SS.mainConnectionID());
}

// The display identifier of each entry of the window server's managed
// Spaces list, one per line, into `out` of `size` bytes: a display UUID
// per display with separate Spaces, one "Main" for all without. The
// number of entries, or -1 if SkyLight can't say. Reads only.
int SSManagedDisplayIdentifiers(char *out, int size) {
    SSResolve();
    if (SS.copyManagedDisplaySpaces == NULL || SS.mainConnectionID == NULL || out == NULL || size < 1) return -1;
    CFArrayRef list = SS.copyManagedDisplaySpaces(SS.mainConnectionID());
    if (list == NULL) return -1;
    NSMutableArray<NSString *> *names = [NSMutableArray array];
    for (id entry in (__bridge NSArray *)list) {
        if (![entry isKindOfClass:[NSDictionary class]]) continue;
        id name = ((NSDictionary *)entry)[@"Display Identifier"];
        [names addObject:[name isKindOfClass:[NSString class]] ? name : @""];
    }
    CFRelease(list);
    const char *joined = [[names componentsJoinedByString:@"\n"] UTF8String];
    strlcpy(out, joined ? joined : "", (size_t)size);
    return (int)names.count;
}

// The "Displays have separate Spaces" setting as written for the next
// login: com.apple.spaces spans-displays, 1 when one Space spans every
// display, 0 when not, -1 when unset (macOS's default, separate Spaces).
int SSSpansDisplaysSetting(void) {
    CFPropertyListRef value = CFPreferencesCopyAppValue(CFSTR("spans-displays"), CFSTR("com.apple.spaces"));
    if (value == NULL) return -1;
    int result = -1;
    if (CFGetTypeID(value) == CFBooleanGetTypeID()) {
        result = CFBooleanGetValue((CFBooleanRef)value) ? 1 : 0;
    } else if (CFGetTypeID(value) == CFNumberGetTypeID()) {
        int n = 0;
        if (CFNumberGetValue((CFNumberRef)value, kCFNumberIntType, &n)) result = n != 0 ? 1 : 0;
    }
    CFRelease(value);
    return result;
}

// A Space id from a Spaces-list dictionary: ManagedSpaceID, else id64.
static uint64_t SSSpaceID(id space) {
    if (![space isKindOfClass:[NSDictionary class]]) return 0;
    id value = ((NSDictionary *)space)[@"ManagedSpaceID"];
    if (![value isKindOfClass:[NSNumber class]]) value = ((NSDictionary *)space)[@"id64"];
    return [value isKindOfClass:[NSNumber class]] ? [(NSNumber *)value unsignedLongLongValue] : 0;
}

// How many Spaces hold `windowID`, as SSWindowSpaceCount, -1 if SkyLight
// can't say; and into `unshown`, how many of them no display shows now,
// -1 if SkyLight can't say. A window its app closed but keeps stays on
// the Space it was on, which a display still shows; a window on another
// Space is on one no display shows. Reads only.
int SSWindowSpaces(CGWindowID windowID, int *unshown) {
    SSResolve();
    if (unshown != NULL) *unshown = -1;
    if (SS.copySpacesForWindows == NULL || SS.mainConnectionID == NULL) return -1;
    NSArray *windows = @[@(windowID)];
    // 0x7: the current Spaces, the others, and the user's.
    CFArrayRef spaces = SS.copySpacesForWindows(SS.mainConnectionID(), 0x7, (__bridge CFArrayRef)windows);
    if (spaces == NULL) return -1;
    NSArray *held = (__bridge_transfer NSArray *)spaces;
    if (unshown != NULL && SS.copyManagedDisplaySpaces != NULL) {
        CFArrayRef managed = SS.copyManagedDisplaySpaces(SS.mainConnectionID());
        if (managed != NULL) {
            NSMutableSet *shown = [NSMutableSet set];
            for (id entry in (__bridge NSArray *)managed) {
                if (![entry isKindOfClass:[NSDictionary class]]) continue;
                uint64_t spaceID = SSSpaceID(((NSDictionary *)entry)[@"Current Space"]);
                if (spaceID != 0) [shown addObject:@(spaceID)];
            }
            CFRelease(managed);
            int count = 0;
            for (id space in held) {
                if (![shown containsObject:space]) count++;
            }
            *unshown = count;
        }
    }
    return (int)held.count;
}

// The address of a symbol the image holding `inImage` has in its symbol
// table but doesn't export, as yabai finds it; NULL when absent or if any
// Mach-O table bound, runtime range, or executable section check fails.
static void *SSFindLocalSymbol(const void *inImage, const char *symbol) {
    if (inImage == NULL || symbol == NULL) return NULL;
    size_t symlen = strlen(symbol);
    if (symlen == 0) return NULL;
    Dl_info info;
    if (dladdr(inImage, &info) == 0 || info.dli_fbase == NULL) return NULL;
    const struct mach_header_64 *header = (const struct mach_header_64 *)info.dli_fbase;
    if (header->magic != MH_MAGIC_64) return NULL;
    // Establish the mapped __TEXT bound via libmacho before dereferencing any
    // load command, so malformed sizeofcmds can never read past __TEXT.
    unsigned long mappedTextSize = 0;
    const uint8_t *mappedText = getsegmentdata(header, SEG_TEXT, &mappedTextSize);
    if (mappedText != (const uint8_t *)header ||
        mappedTextSize < sizeof(struct mach_header_64) ||
        (uint64_t)header->sizeofcmds > (uint64_t)mappedTextSize - sizeof(struct mach_header_64)) {
        return NULL;
    }
    const struct segment_command_64 *text = NULL, *linkedit = NULL;
    const struct symtab_command *symtab = NULL;
    uintptr_t textStart = (uintptr_t)header;
    uintptr_t cmdsStartAddr = 0, cmdsEndAddr = 0;
    if (__builtin_add_overflow(textStart, sizeof(struct mach_header_64), &cmdsStartAddr)) return NULL;
    if (__builtin_add_overflow(cmdsStartAddr, (uintptr_t)header->sizeofcmds, &cmdsEndAddr)) return NULL;
    const uint8_t *command = (const uint8_t *)cmdsStartAddr;
    const uint8_t *cmdsEnd = (const uint8_t *)cmdsEndAddr;
    for (uint32_t i = 0; i < header->ncmds; i++) {
        if ((size_t)(cmdsEnd - command) < sizeof(struct load_command)) return NULL;
        const struct load_command *load = (const struct load_command *)command;
        if (load->cmdsize < sizeof(struct load_command) ||
            (size_t)(cmdsEnd - command) < load->cmdsize) {
            return NULL;
        }
        if (load->cmd == LC_SEGMENT_64) {
            if (load->cmdsize < sizeof(struct segment_command_64)) return NULL;
            const struct segment_command_64 *segment = (const struct segment_command_64 *)command;
            uint64_t sectBytes = (uint64_t)segment->nsects * sizeof(struct section_64);
            if (sectBytes > load->cmdsize - sizeof(struct segment_command_64)) return NULL;
            if (strncmp(segment->segname, SEG_TEXT, sizeof(segment->segname)) == 0) text = segment;
            if (strncmp(segment->segname, SEG_LINKEDIT, sizeof(segment->segname)) == 0) linkedit = segment;
        } else if (load->cmd == LC_SYMTAB) {
            if (load->cmdsize < sizeof(struct symtab_command)) return NULL;
            symtab = (const struct symtab_command *)command;
        }
        command += load->cmdsize;
    }
    if (text == NULL || linkedit == NULL || symtab == NULL) return NULL;
    if ((text->initprot & VM_PROT_EXECUTE) == 0) return NULL;
    if (text->vmsize < sizeof(struct mach_header_64) ||
        (uint64_t)header->sizeofcmds > text->vmsize - sizeof(struct mach_header_64)) {
        return NULL;
    }
    uintptr_t textEnd = 0;
    if (__builtin_add_overflow(textStart, (uintptr_t)text->vmsize, &textEnd)) return NULL;
    if (linkedit->filesize == 0 || linkedit->vmsize < linkedit->filesize) return NULL;
    if (linkedit->vmaddr < text->vmaddr) return NULL;
    uint64_t leDelta = linkedit->vmaddr - text->vmaddr;
    uintptr_t leAddr = 0, leEndAddr = 0;
    if (__builtin_add_overflow(textStart, (uintptr_t)leDelta, &leAddr)) return NULL;
    if (__builtin_add_overflow(leAddr, (uintptr_t)linkedit->vmsize, &leEndAddr)) return NULL;

    uint64_t leFileStart = linkedit->fileoff;
    uint64_t leFileEnd = 0;
    if (__builtin_add_overflow(leFileStart, linkedit->filesize, &leFileEnd)) return NULL;
    uint64_t symBytes = (uint64_t)symtab->nsyms * sizeof(struct nlist_64);
    if (symtab->symoff < leFileStart || symtab->symoff > leFileEnd ||
        symBytes > leFileEnd - symtab->symoff) {
        return NULL;
    }
    if (symtab->stroff < leFileStart || symtab->stroff > leFileEnd ||
        (uint64_t)symtab->strsize > leFileEnd - symtab->stroff) {
        return NULL;
    }
    uintptr_t symRel = (uintptr_t)(symtab->symoff - leFileStart);
    uintptr_t strRel = (uintptr_t)(symtab->stroff - leFileStart);
    uintptr_t symAddr = 0, strAddr = 0;
    if (__builtin_add_overflow(leAddr, symRel, &symAddr)) return NULL;
    if (__builtin_add_overflow(leAddr, strRel, &strAddr)) return NULL;
    const struct nlist_64 *symbols = (const struct nlist_64 *)symAddr;
    const char *strings = (const char *)strAddr;
    const struct section_64 *textSects = (const struct section_64 *)(text + 1);
    for (uint32_t i = 0; i < symtab->nsyms; i++) {
        uint8_t nType = symbols[i].n_type;
        if ((nType & N_STAB) != 0 || (nType & N_TYPE) != N_SECT) continue;
        uint64_t addr = symbols[i].n_value;
        if (addr < text->vmaddr || addr - text->vmaddr >= text->vmsize) continue;
        uint32_t index = symbols[i].n_un.n_strx;
        if (index == 0 || index >= symtab->strsize) continue;
        size_t avail = (size_t)(symtab->strsize - index);
        if (symlen >= avail) continue;
        if (memcmp(strings + index, symbol, symlen + 1) != 0) continue;
        bool inCodeSection = false;
        for (uint32_t s = 0; s < text->nsects; s++) {
            uint32_t flags = textSects[s].flags;
            if ((flags & (S_ATTR_PURE_INSTRUCTIONS | S_ATTR_SOME_INSTRUCTIONS)) == 0) continue;
            if (addr >= textSects[s].addr && addr - textSects[s].addr < textSects[s].size) {
                inCodeSection = true;
                break;
            }
        }
        if (!inCodeSection) continue;
        uintptr_t resolved = 0;
        if (__builtin_add_overflow(textStart, (uintptr_t)(addr - text->vmaddr), &resolved) ||
            resolved >= textEnd) {
            return NULL;
        }
        return (void *)resolved;
    }
    return NULL;
}

// SLSBridgedMoveWindowsToManagedSpaceOperation's initializer.
@protocol SSBridgedMove
- (instancetype)initWithWindows:(NSArray *)windows spaceID:(uint64_t)spaceID;
@end

// Each display of the window server's managed Spaces list, one per line
// into `out` of `size` bytes: its identifier, the Space it shows, and its
// desktops the user can switch to (type 0, without fullscreen Spaces or
// ones an app made), tab-separated, the desktops comma-separated. Returns
// the required buffer size including the NUL terminator, or -1 if SkyLight
// can't say or `size < 0`. Reads only.
int SSDisplaySpaces(char *out, int size) {
    SSResolve();
    if (SS.copyManagedDisplaySpaces == NULL || SS.mainConnectionID == NULL || size < 0) return -1;
    CFArrayRef list = SS.copyManagedDisplaySpaces(SS.mainConnectionID());
    if (list == NULL) return -1;
    NSArray *displays = (__bridge_transfer NSArray *)list;
    NSMutableArray<NSString *> *lines = [NSMutableArray array];
    for (id entry in displays) {
        if (![entry isKindOfClass:[NSDictionary class]]) continue;
        id name = ((NSDictionary *)entry)[@"Display Identifier"];
        uint64_t current = SSSpaceID(((NSDictionary *)entry)[@"Current Space"]);
        if (![name isKindOfClass:[NSString class]] || current == 0) continue;
        NSMutableArray<NSString *> *user = [NSMutableArray array];
        id spaces = ((NSDictionary *)entry)[@"Spaces"];
        if ([spaces isKindOfClass:[NSArray class]]) {
            for (id space in (NSArray *)spaces) {
                if (![space isKindOfClass:[NSDictionary class]]) continue;
                id type = ((NSDictionary *)space)[@"type"];
                uint64_t spaceID = SSSpaceID(space);
                if ([type isKindOfClass:[NSNumber class]] && [(NSNumber *)type intValue] == 0 && spaceID != 0) {
                    [user addObject:[NSString stringWithFormat:@"%llu", spaceID]];
                }
            }
        }
        [lines addObject:[NSString stringWithFormat:@"%@\t%llu\t%@", name, current,
                                                    [user componentsJoinedByString:@","]]];
    }
    const char *joined = [[lines componentsJoinedByString:@"\n"] UTF8String];
    const char *utf8 = joined ? joined : "";
    size_t len = strlen(utf8);
    if (len >= (size_t)INT_MAX) return -1;
    if (out != NULL && size > 0) {
        strlcpy(out, utf8, (size_t)size);
    }
    return (int)(len + 1);
}

// The ids of the Spaces that hold `windowID`, up to `capacity` into `out`;
// how many hold it, or -1 if SkyLight can't say. Reads only.
int SSWindowSpaceIDs(CGWindowID windowID, uint64_t *out, int capacity) {
    SSResolve();
    if (SS.copySpacesForWindows == NULL || SS.mainConnectionID == NULL) return -1;
    NSArray *windows = @[@(windowID)];
    // 0x7: the current Spaces, the others, and the user's.
    CFArrayRef spaces = SS.copySpacesForWindows(SS.mainConnectionID(), 0x7, (__bridge CFArrayRef)windows);
    if (spaces == NULL) return -1;
    NSArray *held = (__bridge_transfer NSArray *)spaces;
    int count = 0;
    for (id space in held) {
        if (![space isKindOfClass:[NSNumber class]]) continue;
        if (out != NULL && count < capacity) out[count] = [(NSNumber *)space unsignedLongLongValue];
        count++;
    }
    return count;
}

// Ask the window server for one window by id: 1 when it has the window, which
// `*iterator` then holds, retained; 0 when it has none; -1 if unknown.
static int SSQueryWindow(CGWindowID windowID, CFTypeRef *iterator) {
    SSResolve();
    if (SS.mainConnectionID == NULL || SS.queryWindows == NULL || SS.copyQueriedWindows == NULL ||
        SS.iteratorAdvance == NULL) return -1;
    NSArray *windows = @[@(windowID)];
    CFTypeRef query = SS.queryWindows(SS.mainConnectionID(), (__bridge CFArrayRef)windows, 1);
    if (query == NULL) return -1;
    CFTypeRef found = SS.copyQueriedWindows(query);
    CFRelease(query);
    if (found == NULL) return -1;
    if (SS.iteratorAdvance(found)) {
        *iterator = found;
        return 1;
    }
    CFRelease(found);
    return 0;
}

int SSWindowExists(CGWindowID windowID) {
    CFTypeRef iterator = NULL;
    int exists = SSQueryWindow(windowID, &iterator);
    if (iterator != NULL) CFRelease(iterator);
    return exists;
}

// The window `windowID` is attached to, as a sheet to its document, into
// `parent`; 0 when it stands alone. False if SkyLight can't say.
bool SSWindowParent(CGWindowID windowID, CGWindowID *parent) {
    SSResolve();
    CFTypeRef iterator = NULL;
    if (SS.iteratorParent == NULL || SSQueryWindow(windowID, &iterator) != 1) return false;
    *parent = SS.iteratorParent(iterator);
    CFRelease(iterator);
    return true;
}

// Ask the window server to move `windowID`, another app's window, to
// `spaceID`. Asynchronous: the window is there by a later look, if macOS
// lets it move. Nothing is focused, raised or switched. False when this
// macOS lacks the operation.
bool SSMoveWindowToSpace(CGWindowID windowID, uint64_t spaceID) {
    SSResolve();
    if (SS.performBridged == NULL) return false;
    Class cls = objc_getClass("SLSBridgedMoveWindowsToManagedSpaceOperation");
    if (cls == Nil || !class_respondsToSelector(cls, @selector(initWithWindows:spaceID:))) return false;
    // Declared as an init method, so ARC owns what alloc and init return.
    id<SSBridgedMove> operation = [(id<SSBridgedMove>)[cls alloc] initWithWindows:@[@(windowID)] spaceID:spaceID];
    if (operation == nil) return false;
    SS.performBridged(operation);
    return true;
}

// Send `pid` the Reopen Application Apple Event (aevt/rapp), as a click on
// its Dock icon does, without activating it: a chat app such as WeChat
// shows its closed main window for it. No reply is awaited and the target
// never interacts with the user. The OSStatus AESendMessage returned:
// noErr, or why macOS refused, as errAEEventNotPermitted (-1743) where
// Automation consent applies.
int SSSendReopenEvent(pid_t pid) {
    AEAddressDesc target = {typeNull, NULL};
    OSStatus err = AECreateDesc(typeKernelProcessID, &pid, sizeof(pid), &target);
    if (err != noErr) return (int)err;
    AppleEvent event = {typeNull, NULL};
    err = AECreateAppleEvent(kCoreEventClass, kAEReopenApplication, &target,
                             kAutoGenerateReturnID, kAnyTransactionID, &event);
    AEDisposeDesc(&target);
    if (err != noErr) return (int)err;
    err = AESendMessage(&event, NULL, kAENoReply | kAENeverInteract, kAEDefaultTimeout);
    AEDisposeDesc(&event);
    return (int)err;
}
