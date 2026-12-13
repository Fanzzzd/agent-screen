#pragma once

#import <Foundation/Foundation.h>
#import <CoreGraphics/CoreGraphics.h>
#import <CoreVideo/CoreVideo.h>
#import <ApplicationServices/ApplicationServices.h>
#include <stddef.h>
#include <stdint.h>

NS_ASSUME_NONNULL_BEGIN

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

/// CGEventSetWindowLocation. Top-left origin; AppKit reads it relative to
/// the target window when routing scrolls.
bool SSEventSetWindowLocation(CGEventRef event, CGPoint point);

/// SLEventSetIntegerValueField with a raw field index.
bool SSEventSetIntegerField(CGEventRef event, uint32_t field, int64_t value);

/// Make `windowID` the input target of `pid` without raising it or switching
/// Spaces: defocus the current front process, then focus the target window.
bool SSFocusWithoutRaise(pid_t pid, CGWindowID windowID);
bool SSMakeSelfFront(CGWindowID windowID);
/// Make `pid` WindowServer's front process with `windowID` its key window,
/// as the user's click on that window would: the front hold's hand-back.
bool SSSetFrontProcess(pid_t pid, CGWindowID windowID);

// Make `windowID` process `pid`'s key window, as a click on it would.
bool SSMakeKeyWindow(pid_t pid, CGWindowID windowID);
int SSFrontPid(void);

/// _AXUIElementGetWindow: the CGWindowID behind an AX window element.
bool SSAXWindowID(AXUIElementRef element, CGWindowID *outWindowID);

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
/// Ask the window server to move another app's window to a Space, as
/// yabai does since macOS 14.5: asynchronous, never focusing, raising or
/// switching a Space. False when this macOS lacks the operation.
bool SSMoveWindowToSpace(CGWindowID windowID, uint64_t spaceID);

// MARK: - USB iPhone capture (CoreMediaIO + AVFoundation)

typedef void (*ASIosFrameCallback)(CVPixelBufferRef pixelBuffer, void * _Nullable ctx);
typedef void (*ASIosCameraAccessCallback)(int32_t granted, void * _Nullable ctx);

/// Failure codes returned via `err_code_out` from `as_ios_capture_start`.
enum {
    AS_IOS_CAPTURE_OK = 0,
    AS_IOS_CAPTURE_ERR_INVALID_ARG = 1,
    AS_IOS_CAPTURE_ERR_CAMERA_NOT_DETERMINED = 2,
    AS_IOS_CAPTURE_ERR_CAMERA_DENIED = 3,
    AS_IOS_CAPTURE_ERR_CAMERA_RESTRICTED = 4,
    AS_IOS_CAPTURE_ERR_IN_USE = 5,
    AS_IOS_CAPTURE_ERR_AMBIGUOUS = 6,
    AS_IOS_CAPTURE_ERR_NOT_FOUND = 7,
    AS_IOS_CAPTURE_ERR_SESSION = 8,
};

/// Camera TCC status for AVMediaTypeVideo (never AVMediaTypeMuxed):
/// 0 = NotDetermined, 1 = Authorized, 2 = Denied, 3 = Restricted.
int32_t as_ios_camera_auth_status(void);

/// Trigger the camera TCC access prompt safely if NSCameraUsageDescription is present.
/// Returns:
///   0 = prompt requested asynchronously (`callback` will run with granted = 1 or 0),
///   1 = already Authorized (`callback` not called),
///   2 = already Denied (`callback` not called),
///   3 = already Restricted (`callback` not called),
///  -1 = NSCameraUsageDescription missing from main bundle Info.plist (`callback` not called).
int32_t as_ios_request_camera_access(
    ASIosCameraAccessCallback _Nullable callback,
    void * _Nullable ctx);

/// Opt into CoreMediaIO iOS screen capture devices early so `iOSScreenCapture`
/// warms up before the user opens a phone Viewer.
void as_ios_prepare_cmio(void);

/// Start an AVCaptureSession reading the USB-connected iPhone matching `udid`
/// (case-insensitive, hyphens stripped), falling back safely on macOS 26+
/// privacy-scoped CoreMediaIO UUIDs to a unique `device_name` match or sole
/// connected USB iPhone (`total_usb_iphones == 1`). Returns a retained opaque
/// handle, or NULL on failure with a structured `err_code_out` and UTF-8
/// explanation in `err_buf`.
void * _Nullable as_ios_capture_start(
    const char *udid,
    const char * _Nullable device_name,
    uint32_t total_usb_iphones,
    uint32_t fps,
    ASIosFrameCallback callback,
    void * _Nullable ctx,
    int32_t * _Nullable err_code_out,
    char * _Nullable err_buf,
    size_t err_buf_len);

/// Adjust target frame rate live without tearing down the capture session.
/// Returns 0 on success, or non-zero with UTF-8 details in `err_buf`.
int32_t as_ios_capture_set_fps(
    void * _Nullable handle,
    uint32_t fps,
    char * _Nullable err_buf,
    size_t err_buf_len);

/// Non-zero once runtime error, interruption, or device disconnect occurs.
int32_t as_ios_capture_is_broken(void * _Nullable handle);

/// Copy the recorded runtime error / interruption / disconnect reason into `buf`.
/// Returns 1 if a reason was copied, 0 if none was recorded.
int32_t as_ios_capture_broken_reason(
    void * _Nullable handle,
    char * _Nullable buf,
    size_t buf_len);

/// Stop delivering frames, drain the serial delegate queue, stop the session,
/// and remove notification observers.
void as_ios_capture_stop(void * _Nullable handle);

/// Ensure capture is stopped, then release the opaque handle.
void as_ios_capture_destroy(void * _Nullable handle);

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
