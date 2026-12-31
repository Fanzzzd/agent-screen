#pragma once

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <ApplicationServices/ApplicationServices.h>
#include <stddef.h>
#include <stdint.h>

NS_ASSUME_NONNULL_BEGIN

// Requests trust for the USB device with this identifier. Returns a MobileDevice status.
uint32_t ASPairUSBDevice(const char *udid);

// MARK: - CGVirtualDisplay (private CoreGraphics classes)
//
// The same interface DeskPad and BetterDisplay use. A display exists for as
// long as its CGVirtualDisplay object is alive.

@class CGVirtualDisplay;

@interface CGVirtualDisplayDescriptor : NSObject
@property (retain, nonatomic, nullable) dispatch_queue_t queue;
@property (copy, nonatomic) NSString *name;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int vendorID;
@property (copy, nonatomic, nullable) void (^terminationHandler)(id _Nullable, CGVirtualDisplay *_Nullable);
@end

@interface CGVirtualDisplayMode : NSObject
@property (readonly, nonatomic) unsigned int width;
@property (readonly, nonatomic) unsigned int height;
@property (readonly, nonatomic) double refreshRate;
- (instancetype)initWithWidth:(unsigned int)width height:(unsigned int)height refreshRate:(double)refreshRate;
@end

@interface CGVirtualDisplaySettings : NSObject
@property (retain, nonatomic) NSArray<CGVirtualDisplayMode *> *modes;
@property (nonatomic) unsigned int hiDPI;
@end

@interface CGVirtualDisplay : NSObject
@property (readonly, nonatomic) CGDirectDisplayID displayID;
- (nullable instancetype)initWithDescriptor:(CGVirtualDisplayDescriptor *)descriptor;
- (BOOL)applySettings:(CGVirtualDisplaySettings *)settings;
@end

// MARK: - Background input (SkyLight)
//
// Posts events to one process without the HID tap, so the real cursor stays
// where the user left it. Recipe ported from trycua/cua (MIT), which follows
// yabai's focus-without-raise pattern. Every function returns false when a
// symbol does not resolve so callers can fall back to public API.

/// SLEventPostToPid. `authenticate` attaches an SLSEventAuthenticationMessage,
/// which Chromium-class targets require for keyboard events on macOS 15+.
bool SSPostEventToPid(pid_t pid, CGEventRef event, bool authenticate);

/// Restrict mouse events to a window-local, top-left rectangle.
bool SSSetWindowHitRect(CGWindowID windowID, CGRect rect);

/// CGEventSetWindowLocation. Top-left origin; AppKit reads it relative to
/// the target window when routing scrolls.
bool SSEventSetWindowLocation(CGEventRef event, CGPoint point);

/// The id WindowServer would give the first tracking region of a process that
/// starts now, or 0 when a symbol does not resolve.
uint64_t SSNextTrackingRegion(void);

/// SLEventSetIntegerValueField with a raw field index.
bool SSEventSetIntegerField(CGEventRef event, uint32_t field, int64_t value);

typedef struct {
    uint32_t high;
    uint32_t low;
} SSProcessSerialNumber;

/// The system lookups `SSResolveProcess` asks; a missing one is NULL. Each
/// returns 0 on success.
typedef struct {
    int32_t (*windowOwner)(uint32_t connection, uint32_t window, uint32_t *owner);
    int32_t (*connectionPSN)(uint32_t owner, SSProcessSerialNumber *psn);
    int32_t (*processPID)(const SSProcessSerialNumber *psn, pid_t *pid);
    int32_t (*processForPID)(pid_t pid, SSProcessSerialNumber *psn);
} SSProcessLookups;

/// The serial number of process `pid`, through its window `windowID` when that
/// window is confirmed to be its own, and by pid otherwise (0 for no window).
/// A hosted panel's service paired with its host's window is still the service.
/// False, with `psn` untouched, when no lookup answers.
bool SSResolveProcess(const SSProcessLookups *lookups, uint32_t connection, CGWindowID windowID,
                      pid_t pid, SSProcessSerialNumber *psn);

/// Make `windowID` the input target of `pid` without raising it or switching
/// Spaces: defocus the current front process, then focus the target window.
bool SSFocusWithoutRaise(pid_t pid, CGWindowID windowID);
/// Like `SSFocusWithoutRaise`, also aborting when a hosted panel's host app
/// (`hostPid`) is WindowServer's front process (#696).
bool SSFocusWithoutRaiseForHost(pid_t pid, pid_t hostPid, CGWindowID windowID);
/// Make `windowID` the key window of `pid`, a background app that takes
/// itself for active. Raises nothing. False when `pid` or `hostPid` is in front.
bool SSKeyForHost(pid_t pid, pid_t hostPid, CGWindowID windowID);
/// Undo `SSFocusWithoutRaiseForHost`: AppKit in `pid` takes its app for
/// inactive again. Same refusals.
bool SSUnfocusForHost(pid_t pid, pid_t hostPid, CGWindowID windowID);
/// Live WindowServer frontmost state for `pid` (via its own `windowID`, or 0 when
/// that isn't known) and `hostPid`,
/// resolving both PSNs before reading the front process (#696):
/// returns 0 when confirmed background (neither target nor host is front),
/// 1 when target or host is front, or -1 when front state cannot be determined
/// (invalid pid, missing symbol, or failed PSN/front/comparison lookup).
int32_t SSIsFrontForHost(pid_t pid, pid_t hostPid, CGWindowID windowID);
bool SSMakeSelfFront(CGWindowID windowID);
/// Make `pid` WindowServer's front process with `windowID` its key window,
/// as the user's click on that window would: the front hold's hand-back.
bool SSSetFrontProcess(pid_t pid, CGWindowID windowID);

// Make `windowID` process `pid`'s key window, as a click on it would.
bool SSMakeKeyWindow(pid_t pid, CGWindowID windowID);
int SSFrontPid(void);

/// _AXUIElementGetWindow: the CGWindowID behind an AX window element.
bool SSAXWindowID(AXUIElementRef element, CGWindowID *outWindowID);

typedef struct {
    CGWindowID window;
    CGPoint point;
} SSWindowOrigin;

typedef bool (*SSCommitCheckFn)(void *ctx);

/// True means a transaction was submitted. Verify each window separately.
/// `canCommit` (when non-NULL) runs immediately before `SLSTransactionCommit`;
/// returning false discards the transaction without committing.
bool SSSubmitWindowOrigins(pid_t pid, const SSWindowOrigin *origins, size_t count,
                           SSCommitCheckFn canCommit, void *ctx);

/// SLSCopySpacesForWindows: how many Spaces hold a window, -1 if unknown.
int SSWindowSpaceCount(CGWindowID windowID);
/// As SSWindowSpaceCount, with how many of those Spaces no display shows
/// into `unshown`, -1 if unknown.
int SSWindowSpaces(CGWindowID windowID, int *unshown);

/// SLSGetSpaceManagementMode: 1 with separate Spaces per display, 0 with
/// one Space across all, -1 if unknown.
int SSSpaceManagementMode(void);
/// SLSCopyManagedDisplaySpaces: each entry's display identifier, one per
/// line, into `out`; the number of entries, -1 if unknown.
int SSManagedDisplayIdentifiers(char *out, int size);
/// com.apple.spaces spans-displays: 1, 0, or -1 when unset.
int SSSpansDisplaysSetting(void);
/// SLSCopyManagedDisplaySpaces: one line per display into `out`, its
/// identifier, a tab, its current Space, a tab, and its type-0 Spaces
/// comma-separated; returns required buffer size including NUL, or -1 if unknown.
int SSDisplaySpaces(char *out, int size);
/// SLSCopySpacesForWindows: the ids of the Spaces that hold a window, up to
/// `capacity`, into `out`; how many hold it, -1 if unknown.
int SSWindowSpaceIDs(CGWindowID windowID, uint64_t *out, int capacity);
/// SLSWindowQueryWindows: whether the window server has a window: 1 for one
/// that is open, minimized, hidden or ordered out, 0 for one that closed, -1
/// if unknown.
int SSWindowExists(CGWindowID windowID);
/// SLSWindowIteratorGetParentID: the window that `windowID` is attached to,
/// 0 for none, into `parent`. False if unknown.
bool SSWindowParent(CGWindowID windowID, CGWindowID *parent);
/// Ask the window server to move another app's window to a Space, as
/// yabai does since macOS 14.5: asynchronous, never focusing, raising or
/// switching a Space. False when this macOS lacks the operation.
bool SSMoveWindowToSpace(CGWindowID windowID, uint64_t spaceID);

// MARK: - VideoToolbox hardware decoders (H.264 + HEVC + JPEG)

void *ASVideoDecoderCreate(void);
void ASVideoDecoderDestroy(void * _Nullable raw);
int32_t ASVideoDecoderConfigureH264(void * _Nullable raw, const uint8_t *sps, size_t sps_len,
                                    const uint8_t *pps, size_t pps_len);
int32_t ASVideoDecoderConfigureHEVC(void * _Nullable raw, const uint8_t *vps, size_t vps_len,
                                    const uint8_t *sps, size_t sps_len,
                                    const uint8_t *pps, size_t pps_len);
CVPixelBufferRef _Nullable ASVideoDecoderDecodeAvcc(void * _Nullable raw, const uint8_t *data, size_t len,
                                                    int32_t * _Nullable status_out);

void * _Nullable ASJpegDecoderCreate(uint32_t src_w, uint32_t src_h, uint32_t dst_w, uint32_t dst_h,
                                     int32_t * _Nullable status_out);
void ASJpegDecoderDestroy(void * _Nullable raw);
CVPixelBufferRef _Nullable ASJpegDecoderDecode(void * _Nullable raw, const uint8_t *data, size_t len,
                                               int32_t * _Nullable status_out);

/// Accelerate/vImage full-range BT.601 8-bit 4-channel -> 420f conversion.
/// `permute` maps destination `[A, R, G, B]` to source byte indices
/// (`{3, 2, 1, 0}` for BGRA, `{3, 0, 1, 2}` for RGBA). Returns 0 on success.
int32_t ASConvertPixelsTo420f(const uint8_t *src, size_t width, size_t height, size_t src_bpr,
                              const uint8_t *permute, CVPixelBufferRef dst_pb);

/// Accelerate/vImage 8-bit 4-channel resize. Returns 0 on success.
int32_t ASScalePixelsARGB8888(const uint8_t *src, size_t src_w, size_t src_h, size_t src_bpr,
                              uint8_t *dst, size_t dst_w, size_t dst_h, size_t dst_bpr);

NS_ASSUME_NONNULL_END
