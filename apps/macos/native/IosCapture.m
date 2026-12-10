// Native macOS CoreMediaIO + AVFoundation 60 FPS capture for USB-connected
// iPhones. Delivers hardware-decoded, IOSurface-backed 420f CVPixelBuffers
// directly into GPUI's Metal surface() pipeline with zero WDA screenshot IPC.
#import "AgentScreenPrivate.h"

#import <AVFoundation/AVFoundation.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreMediaIO/CoreMediaIO.h>
#import <CoreVideo/CoreVideo.h>
#import <IOKit/audio/IOAudioTypes.h>
#import <os/lock.h>
#include <stdatomic.h>
#include <stdio.h>
#include <string.h>

static void ASWriteError(char * _Nullable err_buf, size_t err_buf_len, NSString *msg) {
    if (!err_buf || err_buf_len == 0) return;
    const char *utf8 = msg ? [msg UTF8String] : "unknown CoreMediaIO error";
    if (!utf8) utf8 = "unknown CoreMediaIO error";
    snprintf(err_buf, err_buf_len, "%s", utf8);
}

static NSString *ASFormatFourCC(uint32_t code) {
    char s[5] = {
        (char)((code >> 24) & 0xFF),
        (char)((code >> 16) & 0xFF),
        (char)((code >> 8) & 0xFF),
        (char)(code & 0xFF),
        '\0',
    };
    for (int i = 0; i < 4; i++) {
        if ((unsigned char)s[i] < 0x20 || (unsigned char)s[i] > 0x7E) {
            return [NSString stringWithFormat:@"0x%08x", code];
        }
    }
    return [NSString stringWithFormat:@"'%s'", s];
}

static AVCaptureDeviceDiscoverySession * _Nullable gCmioDiscovery = nil;

static void ASRunOnMainSync(dispatch_block_t block) {
    if ([NSThread isMainThread]) {
        block();
    } else {
        dispatch_sync(dispatch_get_main_queue(), block);
    }
}

/// Must run on the main thread: on macOS 26+, `iOSScreenCapture` only exposes
/// USB iPhones to `AVCaptureDeviceDiscoverySession` instances created and
/// queried on the main queue while the main RunLoop is active.
static void ASInitCmioDiscoveryOnMain(void) {
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        CMIOObjectPropertyAddress addr = {
            kCMIOHardwarePropertyAllowScreenCaptureDevices,
            kCMIOObjectPropertyScopeGlobal,
            kCMIOObjectPropertyElementMain,
        };
        UInt32 allow = 1;
        OSStatus propErr = CMIOObjectSetPropertyData(
            kCMIOObjectSystemObject,
            &addr,
            0,
            NULL,
            sizeof(allow),
            &allow);
        if (propErr != kCMIOHardwareNoError) {
            NSLog(@"[AgentScreen][IosCapture] CMIOObjectSetPropertyData(AllowScreenCaptureDevices) failed: OSStatus=%d",
                  (int)propErr);
        }
        gCmioDiscovery = [AVCaptureDeviceDiscoverySession
            discoverySessionWithDeviceTypes:@[AVCaptureDeviceTypeExternal]
                                  mediaType:AVMediaTypeMuxed
                                   position:AVCaptureDevicePositionUnspecified];
        if (!gCmioDiscovery) {
            NSLog(@"[AgentScreen][IosCapture] AVCaptureDeviceDiscoverySession returned nil for External/Muxed");
        }
    });
}

void as_ios_prepare_cmio(void) {
    if ([NSThread isMainThread]) {
        ASInitCmioDiscoveryOnMain();
    } else {
        dispatch_async(dispatch_get_main_queue(), ^{
            ASInitCmioDiscoveryOnMain();
        });
    }
}

static NSString *ASNormalizeUdidString(NSString * _Nullable raw) {
    if (!raw || raw.length == 0) return @"";
    NSMutableString *out = [NSMutableString stringWithCapacity:raw.length];
    for (NSUInteger i = 0; i < raw.length; i++) {
        unichar c = [raw characterAtIndex:i];
        if (c == '-') continue;
        if (c >= 'A' && c <= 'Z') {
            c = (unichar)(c - 'A' + 'a');
        }
        [out appendFormat:@"%C", c];
    }
    return out;
}

static NSString *ASNormalizeDeviceName(NSString * _Nullable raw) {
    if (!raw || raw.length == 0) return @"";
    NSString *trimmed =
        [raw stringByTrimmingCharactersInSet:[NSCharacterSet whitespaceAndNewlineCharacterSet]];
    // Normalize curly apostrophes (iOS smart quotes) to ASCII apostrophe.
    NSString *norm = [trimmed stringByReplacingOccurrencesOfString:@"\u2019" withString:@"'"];
    norm = [norm stringByReplacingOccurrencesOfString:@"\u2018" withString:@"'"];
    return [norm lowercaseString];
}

static BOOL ASIsWiredIosScreenCaptureDevice(AVCaptureDevice *dev) {
    if (![dev.deviceType isEqualToString:AVCaptureDeviceTypeExternal]) return NO;
    // Continuity Camera exposes AVMediaTypeVideo only; iOSScreenCapture exposes AVMediaTypeMuxed.
    if (![dev hasMediaType:AVMediaTypeMuxed]) return NO;
    // macOS <= 15 reports kIOAudioDeviceTransportTypeUSB ('usb '); macOS 26+
    // iOSScreenCapture DAL plugin reports kIOAudioDeviceTransportTypeOther ('othr')
    // with modelID @"iOS Device". Never accept Bluetooth/wireless transports.
    int32_t t = dev.transportType;
    BOOL okTransport = (t == (int32_t)kIOAudioDeviceTransportTypeUSB) ||
                       (t == (int32_t)kIOAudioDeviceTransportTypeOther);
    if (!okTransport && ![dev.modelID isEqualToString:@"iOS Device"]) {
        return NO;
    }
    return YES;
}

static NSString *ASDescribeDiscoveredDevices(NSArray<AVCaptureDevice *> * _Nullable devices) {
    if (!devices || devices.count == 0) return @"<none>";
    NSMutableArray<NSString *> *parts = [NSMutableArray arrayWithCapacity:devices.count];
    for (AVCaptureDevice *dev in devices) {
        [parts addObject:[NSString stringWithFormat:
            @"{name='%@', id='%@', model='%@', transport=%@, muxed=%d, inUse=%d}",
            dev.localizedName ?: @"",
            dev.uniqueID ?: @"",
            dev.modelID ?: @"",
            ASFormatFourCC((uint32_t)dev.transportType),
            [dev hasMediaType:AVMediaTypeMuxed] ? 1 : 0,
            dev.isInUseByAnotherApplication ? 1 : 0]];
    }
    return [parts componentsJoinedByString:@", "];
}

/// Fail-closed 3-tier matcher:
/// 1) Exact UDID match (macOS <= 15).
/// 2) Unique localizedName match across wired iOS capture candidates (macOS 26+
///    privacy-scoped CoreMediaIO UUIDs, multi-iPhone safe).
/// 3) Sole candidate when `total_usb_iphones == 1` and `candidates.count == 1`.
static AVCaptureDevice * _Nullable ASFindUsbIphoneDevice(
    NSString *targetNormUdid,
    NSString * _Nullable targetName,
    uint32_t totalUsbIphones,
    BOOL * _Nullable outInUseByOther,
    BOOL * _Nullable outAmbiguous,
    NSArray<AVCaptureDevice *> * _Nullable * _Nullable outDiscovered) {
    if (outInUseByOther) *outInUseByOther = NO;
    if (outAmbiguous) *outAmbiguous = NO;

    __block NSArray<AVCaptureDevice *> *discovered = nil;
    ASRunOnMainSync(^{
        ASInitCmioDiscoveryOnMain();
        discovered = [gCmioDiscovery.devices copy];
    });
    if (outDiscovered) *outDiscovered = discovered;

    NSMutableArray<AVCaptureDevice *> *candidates = [NSMutableArray array];
    for (AVCaptureDevice *dev in discovered) {
        if (!ASIsWiredIosScreenCaptureDevice(dev)) continue;
        [candidates addObject:dev];
    }
    if (candidates.count == 0) return nil;

    // Tier 1: exact normalized UDID match.
    AVCaptureDevice *matched = nil;
    for (AVCaptureDevice *dev in candidates) {
        if ([ASNormalizeUdidString(dev.uniqueID) isEqualToString:targetNormUdid]) {
            matched = dev;
            break;
        }
    }

    // Tier 2: unique normalized localizedName match (safe with multiple iPhones
    // as long as no two candidates share the same name).
    if (!matched && targetName.length > 0) {
        NSString *wantName = ASNormalizeDeviceName(targetName);
        NSMutableArray<AVCaptureDevice *> *nameMatches = [NSMutableArray array];
        for (AVCaptureDevice *dev in candidates) {
            if ([ASNormalizeDeviceName(dev.localizedName) isEqualToString:wantName]) {
                [nameMatches addObject:dev];
            }
        }
        if (nameMatches.count == 1) {
            matched = nameMatches[0];
        } else if (nameMatches.count > 1) {
            if (outAmbiguous) *outAmbiguous = YES;
            return nil;
        }
    }

    // Tier 3: sole connected USB iPhone + sole CMIO candidate.
    if (!matched && totalUsbIphones == 1 && candidates.count == 1) {
        matched = candidates[0];
    }

    if (!matched) {
        if (candidates.count > 1 && outAmbiguous) *outAmbiguous = YES;
        return nil;
    }
    if (matched.isInUseByAnotherApplication) {
        if (outInUseByOther) *outInUseByOther = YES;
        return nil;
    }
    return matched;
}

static void ASSelectHighFpsFormatIfAvailable(AVCaptureDevice *device) {
    AVCaptureDeviceFormat *bestFormat = nil;
    int64_t bestPixels = -1;
    double bestMaxFps = 0.0;
    for (AVCaptureDeviceFormat *fmt in device.formats) {
        CMFormatDescriptionRef desc = fmt.formatDescription;
        if (!desc) continue;
        CMVideoDimensions dims = CMVideoFormatDescriptionGetDimensions(desc);
        int64_t pixels = (int64_t)dims.width * (int64_t)dims.height;
        double maxFps = 0.0;
        for (AVFrameRateRange *range in fmt.videoSupportedFrameRateRanges) {
            if (range.maxFrameRate > maxFps) {
                maxFps = range.maxFrameRate;
            }
        }
        if (maxFps >= 59.5) {
            if (pixels > bestPixels || (pixels == bestPixels && maxFps > bestMaxFps)) {
                bestPixels = pixels;
                bestMaxFps = maxFps;
                bestFormat = fmt;
            }
        }
    }
    if (!bestFormat) return;
    NSError *err = nil;
    if ([device lockForConfiguration:&err]) {
        @try {
            device.activeFormat = bestFormat;
        } @catch (NSException *ex) {
            NSLog(@"[AgentScreen][IosCapture] exception setting high-FPS activeFormat on '%@': %@ (%@)",
                  device.localizedName ?: @"", ex.name ?: @"", ex.reason ?: @"no reason");
        }
        [device unlockForConfiguration];
    } else {
        NSLog(@"[AgentScreen][IosCapture] lockForConfiguration failed selecting high-FPS format on '%@': domain=%@ code=%ld (%@)",
              device.localizedName ?: @"",
              err.domain ?: @"",
              (long)err.code,
              err.localizedDescription ?: @"unknown error");
    }
}

static int32_t ASApplyTargetFps(
    AVCaptureDevice *device,
    uint32_t fps,
    char * _Nullable err_buf,
    size_t err_buf_len) {
    uint32_t clamped = fps == 0 ? 15 : (fps > 60 ? 60 : fps);
    double desired = (double)clamped;

    // On macOS 26 iOSScreenCapture DAL plugin, videoSupportedFrameRateRanges is
    // empty and the plugin natively streams at up to 60 FPS; avoid mutating
    // activeVideoMinFrameDuration when no frame rate ranges are advertised.
    NSArray<AVFrameRateRange *> *ranges = device.activeFormat.videoSupportedFrameRateRanges;
    if (ranges.count == 0) {
        return 0;
    }

    double minAllowed = 1e9;
    double maxAllowed = 0.0;
    for (AVFrameRateRange *r in ranges) {
        if (r.minFrameRate < minAllowed) minAllowed = r.minFrameRate;
        if (r.maxFrameRate > maxAllowed) maxAllowed = r.maxFrameRate;
    }
    if (maxAllowed > 0.0) {
        if (desired > maxAllowed) desired = maxAllowed;
        if (desired < minAllowed) desired = minAllowed;
    }
    int32_t timescale = (int32_t)(desired + 0.5);
    if (timescale < 1) timescale = 1;
    CMTime minDuration = CMTimeMake(1, timescale);

    NSError *err = nil;
    if (![device lockForConfiguration:&err]) {
        NSString *msg = [NSString stringWithFormat:
            @"lockForConfiguration failed for %u FPS: %@ (domain=%@ code=%ld)",
            clamped,
            err.localizedDescription ?: @"unknown error",
            err.domain ?: @"",
            (long)err.code];
        NSLog(@"[AgentScreen][IosCapture] %@", msg);
        ASWriteError(err_buf, err_buf_len, msg);
        return -1;
    }

    int32_t rc = 0;
    @try {
        device.activeVideoMinFrameDuration = minDuration;
    } @catch (NSException *ex) {
        NSString *msg = [NSString stringWithFormat:
            @"exception setting %u FPS on '%@': %@ (%@)",
            clamped,
            device.localizedName ?: @"",
            ex.name ?: @"",
            ex.reason ?: @"no reason"];
        NSLog(@"[AgentScreen][IosCapture] %@", msg);
        ASWriteError(err_buf, err_buf_len, msg);
        rc = -2;
    }
    [device unlockForConfiguration];
    return rc;
}

@interface ASIosCaptureHandle : NSObject <AVCaptureVideoDataOutputSampleBufferDelegate> {
@public
    atomic_bool _stopped;
    atomic_bool _broken;
    atomic_bool _loggedMissingImage;
    atomic_bool _loggedBadFormat;
    atomic_bool _loggedNoSurface;
    os_unfair_lock _reasonLock;
    ASIosFrameCallback _callback;
    void *_ctx;
}
@property (strong, nonatomic) AVCaptureSession *session;
@property (strong, nonatomic) AVCaptureDevice *device;
@property (strong, nonatomic) AVCaptureVideoDataOutput *output;
@property (strong, nonatomic) dispatch_queue_t queue;
@property (strong, nonatomic) NSArray<id> *observers;
@property (copy, nonatomic, nullable) NSString *brokenReason;
@end

@implementation ASIosCaptureHandle

- (void)recordBrokenWithReason:(NSString *)reason {
    os_unfair_lock_lock(&_reasonLock);
    if (!self.brokenReason) {
        self.brokenReason = reason;
    }
    os_unfair_lock_unlock(&_reasonLock);
    atomic_store_explicit(&_broken, true, memory_order_release);
}

- (nullable NSString *)copyBrokenReason {
    os_unfair_lock_lock(&_reasonLock);
    NSString *reason = [self.brokenReason copy];
    os_unfair_lock_unlock(&_reasonLock);
    return reason;
}

- (void)captureOutput:(AVCaptureOutput *)output
didOutputSampleBuffer:(CMSampleBufferRef)sampleBuffer
       fromConnection:(AVCaptureConnection *)connection {
    (void)output;
    (void)connection;
    if (atomic_load_explicit(&_stopped, memory_order_acquire)) return;
    CVImageBufferRef pb = CMSampleBufferGetImageBuffer(sampleBuffer);
    if (!pb) {
        if (!atomic_exchange_explicit(&_loggedMissingImage, true, memory_order_acq_rel)) {
            NSLog(@"[AgentScreen][IosCapture] sampleBuffer contained no CVImageBuffer; dropping frame");
        }
        return;
    }
    OSType fmt = CVPixelBufferGetPixelFormatType(pb);
    if (fmt != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange) {
        if (!atomic_exchange_explicit(&_loggedBadFormat, true, memory_order_acq_rel)) {
            NSLog(@"[AgentScreen][IosCapture] unexpected pixel format %@ (expected '420f'); dropping frame",
                  ASFormatFourCC((uint32_t)fmt));
        }
        return;
    }
    if (CVPixelBufferGetIOSurface(pb) == NULL) {
        if (!atomic_exchange_explicit(&_loggedNoSurface, true, memory_order_acq_rel)) {
            NSLog(@"[AgentScreen][IosCapture] 420f CVPixelBuffer has no IOSurface backing; dropping frame");
        }
        return;
    }
    ASIosFrameCallback cb = _callback;
    if (!cb) return;
    CVPixelBufferRetain(pb);
    cb(pb, _ctx);
}

@end

int32_t as_ios_camera_auth_status(void) {
    @autoreleasepool {
        AVAuthorizationStatus status =
            [AVCaptureDevice authorizationStatusForMediaType:AVMediaTypeVideo];
        switch (status) {
            case AVAuthorizationStatusAuthorized:
                return 1;
            case AVAuthorizationStatusNotDetermined:
                return 0;
            case AVAuthorizationStatusRestricted:
                return 3;
            case AVAuthorizationStatusDenied:
            default:
                return 2;
        }
    }
}

int32_t as_ios_request_camera_access(
    ASIosCameraAccessCallback _Nullable callback,
    void * _Nullable ctx) {
    @autoreleasepool {
        // Unbundled test binaries without NSCameraUsageDescription would abort
        // under TCC; report -1 so Rust logs the missing plist key explicitly.
        id desc = [[NSBundle mainBundle] objectForInfoDictionaryKey:@"NSCameraUsageDescription"];
        if (!desc) {
            NSLog(@"[AgentScreen][IosCapture] skipping Camera TCC request: NSCameraUsageDescription missing from main bundle Info.plist");
            return -1;
        }
        int32_t status = as_ios_camera_auth_status();
        if (status != 0) {
            return status;
        }
        [AVCaptureDevice requestAccessForMediaType:AVMediaTypeVideo
                                 completionHandler:^(BOOL granted) {
            NSLog(@"[AgentScreen][IosCapture] Camera TCC access prompt completed: granted=%s",
                  granted ? "YES" : "NO");
            if (callback) {
                callback(granted ? 1 : 0, ctx);
            }
        }];
        return 0;
    }
}

void * _Nullable as_ios_capture_start(
    const char *udid,
    const char * _Nullable device_name,
    uint32_t total_usb_iphones,
    uint32_t fps,
    ASIosFrameCallback callback,
    void * _Nullable ctx,
    int32_t * _Nullable err_code_out,
    char * _Nullable err_buf,
    size_t err_buf_len) {
    @autoreleasepool {
        if (err_code_out) *err_code_out = AS_IOS_CAPTURE_OK;
        if (!udid || udid[0] == '\0' || !callback) {
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_INVALID_ARG;
            ASWriteError(err_buf, err_buf_len, @"missing UDID or frame callback");
            return NULL;
        }
        int32_t auth = as_ios_camera_auth_status();
        if (auth != 1) {
            int32_t code = AS_IOS_CAPTURE_ERR_CAMERA_DENIED;
            NSString *msg = @"macOS Camera permission is denied";
            if (auth == 0) {
                code = AS_IOS_CAPTURE_ERR_CAMERA_NOT_DETERMINED;
                msg = @"macOS Camera permission has not been granted yet";
            } else if (auth == 3) {
                code = AS_IOS_CAPTURE_ERR_CAMERA_RESTRICTED;
                msg = @"macOS Camera permission is restricted by system policy";
            }
            NSLog(@"[AgentScreen][IosCapture] cannot start CoreMediaIO capture for %s: %@ (auth=%d)",
                  udid, msg, (int)auth);
            if (err_code_out) *err_code_out = code;
            ASWriteError(err_buf, err_buf_len, msg);
            return NULL;
        }

        ASRunOnMainSync(^{
            ASInitCmioDiscoveryOnMain();
        });

        NSString *targetNorm = ASNormalizeUdidString([NSString stringWithUTF8String:udid]);
        NSString *targetName =
            (device_name && device_name[0] != '\0') ? [NSString stringWithUTF8String:device_name] : nil;
        if (targetNorm.length == 0) {
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_INVALID_ARG;
            ASWriteError(err_buf, err_buf_len, @"empty normalized UDID");
            return NULL;
        }

        BOOL inUseByOther = NO;
        BOOL ambiguous = NO;
        NSArray<AVCaptureDevice *> *lastDiscovered = nil;
        AVCaptureDevice *device = ASFindUsbIphoneDevice(
            targetNorm, targetName, total_usb_iphones, &inUseByOther, &ambiguous, &lastDiscovered);
        if (!device && !inUseByOther && !ambiguous) {
            // iOSScreenCapture launches lazily on first CMIO opt-in (~0.8-1.2s
            // on macOS 26); allow a bounded 2.0s wait awakened early by connect.
            dispatch_semaphore_t connectedSem = dispatch_semaphore_create(0);
            NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
            id connObs = [nc addObserverForName:AVCaptureDeviceWasConnectedNotification
                                         object:nil
                                          queue:nil
                                     usingBlock:^(NSNotification * _Nonnull note) {
                (void)note;
                dispatch_semaphore_signal(connectedSem);
            }];
            NSDate *deadline = [NSDate dateWithTimeIntervalSinceNow:2.0];
            while (!device && !inUseByOther && !ambiguous && [deadline timeIntervalSinceNow] > 0.0) {
                dispatch_semaphore_wait(
                    connectedSem,
                    dispatch_time(DISPATCH_TIME_NOW, (int64_t)(80 * NSEC_PER_MSEC)));
                device = ASFindUsbIphoneDevice(
                    targetNorm, targetName, total_usb_iphones, &inUseByOther, &ambiguous, &lastDiscovered);
            }
            [nc removeObserver:connObs];
        }

        if (!device) {
            NSString *summary = ASDescribeDiscoveredDevices(lastDiscovered);
            if (inUseByOther) {
                NSLog(@"[AgentScreen][IosCapture] USB iPhone %s ('%@') in use by another app; discovered=[%@]",
                      udid, targetName ?: @"", summary);
                if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_IN_USE;
                ASWriteError(err_buf, err_buf_len, @"USB iPhone screen capture is in use by another app");
            } else if (ambiguous) {
                NSLog(@"[AgentScreen][IosCapture] ambiguous CoreMediaIO match for %s ('%@', usbCount=%u); discovered=[%@]",
                      udid, targetName ?: @"", total_usb_iphones, summary);
                if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_AMBIGUOUS;
                ASWriteError(err_buf, err_buf_len, @"multiple USB iPhones share ambiguous CoreMediaIO identity");
            } else {
                NSLog(@"[AgentScreen][IosCapture] no CoreMediaIO device found for %s ('%@', usbCount=%u); discovered=[%@]",
                      udid, targetName ?: @"", total_usb_iphones, summary);
                if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_NOT_FOUND;
                ASWriteError(err_buf, err_buf_len, @"USB iPhone CoreMediaIO capture device not found");
            }
            return NULL;
        }

        NSError *inputErr = nil;
        AVCaptureDeviceInput *input = [AVCaptureDeviceInput deviceInputWithDevice:device error:&inputErr];
        if (!input) {
            NSString *msg = inputErr
                ? [NSString stringWithFormat:@"%@ (domain=%@ code=%ld)",
                    inputErr.localizedDescription ?: @"could not create AVCaptureDeviceInput",
                    inputErr.domain ?: @"",
                    (long)inputErr.code]
                : @"could not create AVCaptureDeviceInput";
            NSLog(@"[AgentScreen][IosCapture] deviceInputWithDevice failed for '%@': %@",
                  device.localizedName ?: @"", msg);
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
            ASWriteError(err_buf, err_buf_len, msg);
            return NULL;
        }

        AVCaptureSession *session = [[AVCaptureSession alloc] init];
        AVCaptureVideoDataOutput *output = [[AVCaptureVideoDataOutput alloc] init];
        output.alwaysDiscardsLateVideoFrames = YES;

        // Pass ONLY kCVPixelBufferPixelFormatTypeKey = 420f: macOS 26's
        // iOSScreenCapture DAL plugin already produces IOSurface-backed 420f
        // buffers, whereas adding IOSurfaceProperties/MetalCompatibility keys
        // stalls AVCaptureSession startup for ~15s.
        output.videoSettings = @{
            (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        };

        ASIosCaptureHandle *handle = [[ASIosCaptureHandle alloc] init];
        atomic_init(&handle->_stopped, false);
        atomic_init(&handle->_broken, false);
        atomic_init(&handle->_loggedMissingImage, false);
        atomic_init(&handle->_loggedBadFormat, false);
        atomic_init(&handle->_loggedNoSurface, false);
        handle->_reasonLock = OS_UNFAIR_LOCK_INIT;
        handle->_callback = callback;
        handle->_ctx = ctx;

        dispatch_queue_attr_t attr = dispatch_queue_attr_make_with_qos_class(
            DISPATCH_QUEUE_SERIAL,
            QOS_CLASS_USER_INTERACTIVE,
            0);
        dispatch_queue_t queue = dispatch_queue_create("app.agentscreen.ios-cmio-capture", attr);
        handle.session = session;
        handle.device = device;
        handle.output = output;
        handle.queue = queue;

        [output setSampleBufferDelegate:handle queue:queue];

        @try {
            [session beginConfiguration];
            if (![session canAddInput:input]) {
                [session commitConfiguration];
                [output setSampleBufferDelegate:nil queue:NULL];
                NSLog(@"[AgentScreen][IosCapture] AVCaptureSession rejected input for '%@'",
                      device.localizedName ?: @"");
                if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
                ASWriteError(err_buf, err_buf_len, @"AVCaptureSession rejected USB iPhone input");
                return NULL;
            }
            [session addInput:input];

            if (![session canAddOutput:output]) {
                [session commitConfiguration];
                [output setSampleBufferDelegate:nil queue:NULL];
                NSLog(@"[AgentScreen][IosCapture] AVCaptureSession rejected 420f output for '%@'",
                      device.localizedName ?: @"");
                if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
                ASWriteError(err_buf, err_buf_len, @"AVCaptureSession rejected 420f video output");
                return NULL;
            }
            [session addOutput:output];

            AVCaptureConnection *conn = [output connectionWithMediaType:AVMediaTypeVideo];
            if (conn) {
                if (@available(macOS 14.0, *)) {
                    if ([conn isVideoRotationAngleSupported:0.0]) {
                        conn.videoRotationAngle = 0.0;
                    }
                }
            }
            [session commitConfiguration];
        } @catch (NSException *ex) {
            [output setSampleBufferDelegate:nil queue:NULL];
            NSString *msg = [NSString stringWithFormat:@"AVCaptureSession configuration exception: %@ (%@)",
                ex.name ?: @"", ex.reason ?: @"no reason"];
            NSLog(@"[AgentScreen][IosCapture] %@", msg);
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
            ASWriteError(err_buf, err_buf_len, msg);
            return NULL;
        }

        ASSelectHighFpsFormatIfAvailable(device);
        char fpsErrBuf[256] = {0};
        if (ASApplyTargetFps(device, fps, fpsErrBuf, sizeof(fpsErrBuf)) != 0) {
            NSLog(@"[AgentScreen][IosCapture] initial target FPS (%u) setup warning on '%@': %s",
                  fps, device.localizedName ?: @"", fpsErrBuf);
        }

        __weak ASIosCaptureHandle *weakHandle = handle;
        NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
        id errObs = [nc addObserverForName:AVCaptureSessionRuntimeErrorNotification
                                    object:session
                                     queue:nil
                                usingBlock:^(NSNotification * _Nonnull note) {
            NSError *err = note.userInfo[AVCaptureSessionErrorKey];
            NSString *reason = err
                ? [NSString stringWithFormat:@"runtime error: %@ (domain=%@ code=%ld)",
                    err.localizedDescription ?: @"unknown error",
                    err.domain ?: @"",
                    (long)err.code]
                : @"AVCaptureSession runtime error";
            NSLog(@"[AgentScreen][IosCapture] %@", reason);
            ASIosCaptureHandle *strong = weakHandle;
            if (strong) {
                [strong recordBrokenWithReason:reason];
            }
        }];
        id intObs = [nc addObserverForName:AVCaptureSessionWasInterruptedNotification
                                    object:session
                                     queue:nil
                                usingBlock:^(NSNotification * _Nonnull note) {
            NSString *reason = note.userInfo.count > 0
                ? [NSString stringWithFormat:@"capture session interrupted (%@)", note.userInfo]
                : @"capture session interrupted";
            NSLog(@"[AgentScreen][IosCapture] %@", reason);
            ASIosCaptureHandle *strong = weakHandle;
            if (strong) {
                [strong recordBrokenWithReason:reason];
            }
        }];
        id discObs = [nc addObserverForName:AVCaptureDeviceWasDisconnectedNotification
                                     object:device
                                      queue:nil
                                 usingBlock:^(NSNotification * _Nonnull note) {
            AVCaptureDevice *disconnected = [note.object isKindOfClass:[AVCaptureDevice class]]
                ? (AVCaptureDevice *)note.object
                : nil;
            NSString *reason = [NSString stringWithFormat:@"USB capture device '%@' disconnected",
                disconnected.localizedName ?: @"iPhone"];
            NSLog(@"[AgentScreen][IosCapture] %@", reason);
            ASIosCaptureHandle *strong = weakHandle;
            if (strong) {
                [strong recordBrokenWithReason:reason];
            }
        }];
        handle.observers = @[errObs, intObs, discObs];

        @try {
            [session startRunning];
        } @catch (NSException *ex) {
            as_ios_capture_stop((__bridge void *)handle);
            NSString *msg = [NSString stringWithFormat:@"AVCaptureSession startRunning exception: %@ (%@)",
                ex.name ?: @"", ex.reason ?: @"no reason"];
            NSLog(@"[AgentScreen][IosCapture] %@", msg);
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
            ASWriteError(err_buf, err_buf_len, msg);
            return NULL;
        }
        if (!session.isRunning) {
            NSString *recorded = [handle copyBrokenReason];
            as_ios_capture_stop((__bridge void *)handle);
            NSString *msg = recorded
                ? [NSString stringWithFormat:@"AVCaptureSession failed to start running (%@)", recorded]
                : @"AVCaptureSession failed to start running";
            NSLog(@"[AgentScreen][IosCapture] %@", msg);
            if (err_code_out) *err_code_out = AS_IOS_CAPTURE_ERR_SESSION;
            ASWriteError(err_buf, err_buf_len, msg);
            return NULL;
        }

        return (__bridge_retained void *)handle;
    }
}

int32_t as_ios_capture_set_fps(
    void * _Nullable raw,
    uint32_t fps,
    char * _Nullable err_buf,
    size_t err_buf_len) {
    if (!raw) {
        ASWriteError(err_buf, err_buf_len, @"null capture handle");
        return -1;
    }
    @autoreleasepool {
        ASIosCaptureHandle *handle = (__bridge ASIosCaptureHandle *)raw;
        if (atomic_load_explicit(&handle->_stopped, memory_order_acquire)) {
            ASWriteError(err_buf, err_buf_len, @"capture handle already stopped");
            return -1;
        }
        return ASApplyTargetFps(handle.device, fps, err_buf, err_buf_len);
    }
}

int32_t as_ios_capture_is_broken(void * _Nullable raw) {
    if (!raw) return 1;
    ASIosCaptureHandle *handle = (__bridge ASIosCaptureHandle *)raw;
    return atomic_load_explicit(&handle->_broken, memory_order_acquire) ? 1 : 0;
}

int32_t as_ios_capture_broken_reason(
    void * _Nullable raw,
    char * _Nullable buf,
    size_t buf_len) {
    if (!raw || !buf || buf_len == 0) return 0;
    @autoreleasepool {
        ASIosCaptureHandle *handle = (__bridge ASIosCaptureHandle *)raw;
        NSString *reason = [handle copyBrokenReason];
        if (!reason || reason.length == 0) return 0;
        ASWriteError(buf, buf_len, reason);
        return 1;
    }
}

void as_ios_capture_stop(void * _Nullable raw) {
    if (!raw) return;
    @autoreleasepool {
        ASIosCaptureHandle *handle = (__bridge ASIosCaptureHandle *)raw;
        if (atomic_exchange_explicit(&handle->_stopped, true, memory_order_acq_rel)) {
            return;
        }
        NSNotificationCenter *nc = [NSNotificationCenter defaultCenter];
        for (id obs in handle.observers) {
            [nc removeObserver:obs];
        }
        handle.observers = @[];
        [handle.output setSampleBufferDelegate:nil queue:NULL];
        if (handle.queue) {
            dispatch_sync(handle.queue, ^{});
        }
        if (handle.session.isRunning) {
            @try {
                [handle.session stopRunning];
            } @catch (NSException *ex) {
                NSLog(@"[AgentScreen][IosCapture] exception stopping AVCaptureSession: %@ (%@)",
                      ex.name ?: @"", ex.reason ?: @"no reason");
            }
        }
        handle->_callback = NULL;
        handle->_ctx = NULL;
    }
}

void as_ios_capture_destroy(void * _Nullable raw) {
    if (!raw) return;
    @autoreleasepool {
        as_ios_capture_stop(raw);
        ASIosCaptureHandle *handle = (__bridge_transfer ASIosCaptureHandle *)raw;
        (void)handle;
    }
}
