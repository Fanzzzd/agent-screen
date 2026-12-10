// VideoToolbox hardware decoders (H.264 for Android scrcpy, HEVC for iOS 27+
// CoreDevice displayservice, JPEG for iOS WDA MJPEG) and Accelerate/vImage SIMD
// 420f conversion. Every decoder emits IOSurface-backed 420f CVPixelBuffers
// directly so GPUI's Metal surface() draws frames with zero CPU copies. No
// windows or input APIs.
#import "AgentScreenPrivate.h"

#import <Accelerate/Accelerate.h>
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdatomic.h>
#include <stdlib.h>
#include <string.h>
#include <time.h>

typedef struct {
    _Atomic uint64_t last_ns;
    _Atomic uint64_t suppressed;
} ASLogThrottle;

static uint64_t ASMonotonicNs(void) {
    return clock_gettime_nsec_np(CLOCK_UPTIME_RAW);
}

static bool ASThrottleShouldLog(ASLogThrottle *throttle, uint64_t interval_ns, uint64_t *suppressed_out) {
    uint64_t now = ASMonotonicNs();
    uint64_t prev = atomic_load_explicit(&throttle->last_ns, memory_order_acquire);
    if (prev != 0 && now > prev && (now - prev) < interval_ns) {
        atomic_fetch_add_explicit(&throttle->suppressed, 1, memory_order_relaxed);
        return false;
    }
    if (atomic_compare_exchange_strong_explicit(
            &throttle->last_ns, &prev, now, memory_order_acq_rel, memory_order_acquire)) {
        uint64_t sup = atomic_exchange_explicit(&throttle->suppressed, 0, memory_order_acq_rel);
        if (suppressed_out) *suppressed_out = sup;
        return true;
    }
    atomic_fetch_add_explicit(&throttle->suppressed, 1, memory_order_relaxed);
    return false;
}

static const uint64_t AS_LOG_INTERVAL_NS = 5ULL * 1000000000ULL;
static ASLogThrottle gDecodeErrThrottle = {0, 0};
static ASLogThrottle gVImageErrThrottle = {0, 0};

typedef struct {
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef session;
    CFDataRef vps;
    CFDataRef sps;
    CFDataRef pps;
    const char *codec_label;
} ASVideoDecoder;

static const char *ASVideoDecoderCodecLabel(const ASVideoDecoder *dec) {
    return (dec && dec->codec_label) ? dec->codec_label : "H.264";
}

typedef struct {
    CVPixelBufferRef frame;
    OSStatus status;
} ASDecodeResult;

static void ASVideoDecoderOutput(void *decoderRefCon, void *frameRefCon, OSStatus status,
                                 VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts,
                                 CMTime duration) {
    (void)decoderRefCon;
    (void)flags;
    (void)pts;
    (void)duration;
    ASDecodeResult *result = (ASDecodeResult *)frameRefCon;
    if (!result) return;
    result->status = status;
    if (status != noErr || !image) return;
    if (result->frame) CVPixelBufferRelease(result->frame);
    result->frame = CVPixelBufferRetain(image);
}

static void ASConfigureRealtimeSession(VTDecompressionSessionRef session, const char *label) {
    if (!session) return;
    OSStatus rtStatus = VTSessionSetProperty(
        session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    if (rtStatus != noErr && rtStatus != kVTPropertyNotSupportedErr) {
        NSLog(@"[AgentScreen][VideoDecoder] %s VTSessionSetProperty(RealTime) failed: OSStatus=%d",
              label, (int)rtStatus);
    }
    NSNumber *minBuffers = @4;
    OSStatus poolStatus = VTSessionSetProperty(
        session,
        kVTDecompressionPropertyKey_OutputPoolRequestedMinimumBufferCount,
        (__bridge CFNumberRef)minBuffers);
    if (poolStatus != noErr && poolStatus != kVTPropertyNotSupportedErr) {
        NSLog(@"[AgentScreen][VideoDecoder] %s VTSessionSetProperty(OutputPoolRequestedMinimumBufferCount) failed: OSStatus=%d",
              label, (int)poolStatus);
    }
}

static void ASVideoDecoderDropSession(ASVideoDecoder *dec) {
    if (dec->session) {
        OSStatus waitStatus = VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        if (waitStatus != noErr) {
            NSLog(@"[AgentScreen][VideoDecoder] %s WaitForAsynchronousFrames failed during teardown: OSStatus=%d",
                  ASVideoDecoderCodecLabel(dec), (int)waitStatus);
        }
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
}

static void ASVideoDecoderDropFormat(ASVideoDecoder *dec) {
    ASVideoDecoderDropSession(dec);
    if (dec->format) {
        CFRelease(dec->format);
        dec->format = NULL;
    }
    if (dec->vps) {
        CFRelease(dec->vps);
        dec->vps = NULL;
    }
    if (dec->sps) {
        CFRelease(dec->sps);
        dec->sps = NULL;
    }
    if (dec->pps) {
        CFRelease(dec->pps);
        dec->pps = NULL;
    }
    dec->codec_label = NULL;
}

static OSStatus ASVideoDecoderMakeSession(ASVideoDecoder *dec) {
    ASVideoDecoderDropSession(dec);
    if (!dec->format) return kVTParameterErr;
    const char *label = ASVideoDecoderCodecLabel(dec);
    NSDictionary *spec = @{
        (id)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: @YES,
    };
    NSDictionary *attributes = @{
        (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (id)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (id)kCVPixelBufferMetalCompatibilityKey: @YES,
    };
    VTDecompressionOutputCallbackRecord callback = {ASVideoDecoderOutput, NULL};
    OSStatus status = VTDecompressionSessionCreate(
        kCFAllocatorDefault, dec->format, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)attributes, &callback, &dec->session);
    if (status != noErr) {
        NSLog(@"[AgentScreen][VideoDecoder] %s VTDecompressionSessionCreate failed: OSStatus=%d",
              label, (int)status);
        dec->session = NULL;
        return status;
    }
    ASConfigureRealtimeSession(dec->session, label);
    return noErr;
}

void *ASVideoDecoderCreate(void) {
    return calloc(1, sizeof(ASVideoDecoder));
}

void ASVideoDecoderDestroy(void * _Nullable raw) {
    if (!raw) return;
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    ASVideoDecoderDropFormat(dec);
    free(dec);
}

static bool ASSameData(CFDataRef data, const uint8_t *bytes, size_t len) {
    return data && (size_t)CFDataGetLength(data) == len &&
           memcmp(CFDataGetBytePtr(data), bytes, len) == 0;
}

// Set the stream's SPS and PPS (NAL units without start codes). Identical sets
// or compatible updates accepted by the running session keep it alive without
// tearing down the GPU decoder pool.
int32_t ASVideoDecoderConfigureH264(void * _Nullable raw, const uint8_t *sps, size_t sps_len,
                                    const uint8_t *pps, size_t pps_len) {
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    if (!dec || !sps || !pps || !sps_len || !pps_len) return kVTParameterErr;
    if (dec->session && !dec->vps && ASSameData(dec->sps, sps, sps_len) &&
        ASSameData(dec->pps, pps, pps_len)) {
        return noErr;
    }

    const uint8_t *sets[2] = {sps, pps};
    const size_t sizes[2] = {sps_len, pps_len};
    CMVideoFormatDescriptionRef newFormat = NULL;
    OSStatus status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault, 2, sets, sizes, 4, &newFormat);
    if (status != noErr || !newFormat) {
        OSStatus ret = status != noErr ? status : kVTParameterErr;
        NSLog(@"[AgentScreen][VideoDecoder] CMVideoFormatDescriptionCreateFromH264ParameterSets failed: OSStatus=%d (sps=%zu, pps=%zu)",
              (int)ret, sps_len, pps_len);
        if (newFormat) CFRelease(newFormat);
        return ret;
    }

    if (dec->session && VTDecompressionSessionCanAcceptFormatDescription(dec->session, newFormat)) {
        if (dec->format) CFRelease(dec->format);
        dec->format = newFormat;
        dec->codec_label = "H.264";
        if (dec->vps) {
            CFRelease(dec->vps);
            dec->vps = NULL;
        }
        if (dec->sps) CFRelease(dec->sps);
        if (dec->pps) CFRelease(dec->pps);
        dec->sps = CFDataCreate(kCFAllocatorDefault, sps, (CFIndex)sps_len);
        dec->pps = CFDataCreate(kCFAllocatorDefault, pps, (CFIndex)pps_len);
        return noErr;
    }

    ASVideoDecoderDropFormat(dec);
    dec->format = newFormat;
    dec->codec_label = "H.264";
    status = ASVideoDecoderMakeSession(dec);
    if (status != noErr) {
        ASVideoDecoderDropFormat(dec);
        return status;
    }
    dec->sps = CFDataCreate(kCFAllocatorDefault, sps, (CFIndex)sps_len);
    dec->pps = CFDataCreate(kCFAllocatorDefault, pps, (CFIndex)pps_len);
    return noErr;
}

// Set the stream's VPS, SPS, and PPS (HEVC NAL units without start codes).
// Identical sets or compatible updates accepted by the running session keep
// it alive without tearing down the GPU decoder pool.
int32_t ASVideoDecoderConfigureHEVC(void * _Nullable raw, const uint8_t *vps, size_t vps_len,
                                    const uint8_t *sps, size_t sps_len,
                                    const uint8_t *pps, size_t pps_len) {
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    if (!dec || !vps || !sps || !pps || !vps_len || !sps_len || !pps_len) {
        return kVTParameterErr;
    }
    if (dec->session && ASSameData(dec->vps, vps, vps_len) &&
        ASSameData(dec->sps, sps, sps_len) && ASSameData(dec->pps, pps, pps_len)) {
        return noErr;
    }

    const uint8_t *sets[3] = {vps, sps, pps};
    const size_t sizes[3] = {vps_len, sps_len, pps_len};
    CMVideoFormatDescriptionRef newFormat = NULL;
    OSStatus status = CMVideoFormatDescriptionCreateFromHEVCParameterSets(
        kCFAllocatorDefault, 3, sets, sizes, 4, NULL, &newFormat);
    if (status != noErr || !newFormat) {
        OSStatus ret = status != noErr ? status : kVTParameterErr;
        NSLog(@"[AgentScreen][VideoDecoder] CMVideoFormatDescriptionCreateFromHEVCParameterSets failed: OSStatus=%d (vps=%zu, sps=%zu, pps=%zu)",
              (int)ret, vps_len, sps_len, pps_len);
        if (newFormat) CFRelease(newFormat);
        return ret;
    }

    if (dec->session && VTDecompressionSessionCanAcceptFormatDescription(dec->session, newFormat)) {
        if (dec->format) CFRelease(dec->format);
        dec->format = newFormat;
        dec->codec_label = "HEVC";
        if (dec->vps) CFRelease(dec->vps);
        if (dec->sps) CFRelease(dec->sps);
        if (dec->pps) CFRelease(dec->pps);
        dec->vps = CFDataCreate(kCFAllocatorDefault, vps, (CFIndex)vps_len);
        dec->sps = CFDataCreate(kCFAllocatorDefault, sps, (CFIndex)sps_len);
        dec->pps = CFDataCreate(kCFAllocatorDefault, pps, (CFIndex)pps_len);
        return noErr;
    }

    ASVideoDecoderDropFormat(dec);
    dec->format = newFormat;
    dec->codec_label = "HEVC";
    status = ASVideoDecoderMakeSession(dec);
    if (status != noErr) {
        ASVideoDecoderDropFormat(dec);
        return status;
    }
    dec->vps = CFDataCreate(kCFAllocatorDefault, vps, (CFIndex)vps_len);
    dec->sps = CFDataCreate(kCFAllocatorDefault, sps, (CFIndex)sps_len);
    dec->pps = CFDataCreate(kCFAllocatorDefault, pps, (CFIndex)pps_len);
    return noErr;
}

static CVPixelBufferRef _Nullable ASDecodeBlockSync(
    VTDecompressionSessionRef session,
    CMVideoFormatDescriptionRef format,
    const char *codec_label,
    const uint8_t *data,
    size_t len,
    OSStatus *status_out) {
    OSStatus status = kVTParameterErr;
    CVPixelBufferRef frame = NULL;
    const char *failed_stage = NULL;

    // Zero-copy wrapper over caller's buffer: safe because decode is synchronous
    // (`decodeFlags = 0`) and `sample` + `block` are released before returning.
    CMBlockBufferRef block = NULL;
    status = CMBlockBufferCreateWithMemoryBlock(
        kCFAllocatorDefault,
        (void *)data,
        len,
        kCFAllocatorNull,
        NULL,
        0,
        len,
        0,
        &block);
    if (status != noErr || !block) {
        failed_stage = "CMBlockBufferCreateWithMemoryBlock";
        goto done;
    }

    CMSampleBufferRef sample = NULL;
    const size_t sample_sizes[1] = {len};
    status = CMSampleBufferCreateReady(
        kCFAllocatorDefault, block, format, 1, 0, NULL, 1, sample_sizes, &sample);
    CFRelease(block);
    if (status != noErr || !sample) {
        failed_stage = "CMSampleBufferCreateReady";
        goto done;
    }

    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFMutableDictionaryRef first =
            (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFDictionarySetValue(first, kCMSampleAttachmentKey_DisplayImmediately, kCFBooleanTrue);
    }

    ASDecodeResult result = {NULL, noErr};
    VTDecodeInfoFlags info = 0;
    status = VTDecompressionSessionDecodeFrame(session, sample, 0, &result, &info);
    CFRelease(sample);
    frame = result.frame;
    if (status != noErr) {
        failed_stage = "VTDecompressionSessionDecodeFrame";
    } else if (result.status != noErr) {
        status = result.status;
        failed_stage = "VTDecompressionOutputCallback";
    } else if (!frame) {
        failed_stage = "VTDecompressionOutputCallback(no frame)";
    }

done:
    if (failed_stage && status != kVTInvalidSessionErr) {
        uint64_t suppressed = 0;
        if (ASThrottleShouldLog(&gDecodeErrThrottle, AS_LOG_INTERVAL_NS, &suppressed)) {
            NSLog(@"[AgentScreen][VideoDecoder] %s %s failed: OSStatus=%d (len=%zu, suppressed=%llu)",
                  codec_label, failed_stage, (int)status, len, (unsigned long long)suppressed);
        }
    }
    if (status_out) *status_out = status;
    return frame;
}

// Decode one access unit in AVCC/HVCC form (4-byte big-endian lengths) and
// return the retained frame, or NULL when the decoder gave none. Decoding
// is synchronous, so the frame is ready on return. `status_out` gets the
// OSStatus; after an invalid session (sleep, GPU change) the session is
// rebuilt and the caller should ask for a key frame.
CVPixelBufferRef _Nullable ASVideoDecoderDecodeAvcc(void * _Nullable raw, const uint8_t *data,
                                                    size_t len, int32_t * _Nullable status_out) {
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    OSStatus status = kVTParameterErr;
    CVPixelBufferRef frame = NULL;
    if (!dec || !dec->session || !data || !len) goto done;

    const char *label = ASVideoDecoderCodecLabel(dec);
    frame = ASDecodeBlockSync(dec->session, dec->format, label, data, len, &status);
    if (status == kVTInvalidSessionErr) {
        if (frame) {
            CVPixelBufferRelease(frame);
            frame = NULL;
        }
        OSStatus rebuildStatus = ASVideoDecoderMakeSession(dec);
        if (rebuildStatus != noErr) {
            NSLog(@"[AgentScreen][VideoDecoder] %s session rebuild after kVTInvalidSessionErr failed: OSStatus=%d",
                  label, (int)rebuildStatus);
        } else {
            NSLog(@"[AgentScreen][VideoDecoder] %s session rebuilt after kVTInvalidSessionErr; awaiting keyframe",
                  label);
        }
    }

done:
    if (status_out) *status_out = status;
    return frame;
}

// MARK: - Hardware JPEG -> 420f decoder (VideoToolbox kCMVideoCodecType_JPEG)

typedef struct {
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef session;
    uint32_t src_w;
    uint32_t src_h;
    uint32_t dst_w;
    uint32_t dst_h;
} ASJpegDecoder;

static void ASJpegDecoderDropSession(ASJpegDecoder *dec) {
    if (dec->session) {
        OSStatus waitStatus = VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
        if (waitStatus != noErr) {
            NSLog(@"[AgentScreen][VideoDecoder] JPEG WaitForAsynchronousFrames failed during teardown: OSStatus=%d",
                  (int)waitStatus);
        }
        VTDecompressionSessionInvalidate(dec->session);
        CFRelease(dec->session);
        dec->session = NULL;
    }
}

static OSStatus ASJpegDecoderMakeSession(ASJpegDecoder *dec) {
    ASJpegDecoderDropSession(dec);
    if (!dec->format) return kVTParameterErr;
    NSDictionary *spec = @{
        (id)kVTVideoDecoderSpecification_EnableHardwareAcceleratedVideoDecoder: @YES,
    };
    NSDictionary *attributes = @{
        (id)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarFullRange),
        (id)kCVPixelBufferWidthKey: @(dec->dst_w),
        (id)kCVPixelBufferHeightKey: @(dec->dst_h),
        (id)kCVPixelBufferIOSurfacePropertiesKey: @{},
        (id)kCVPixelBufferMetalCompatibilityKey: @YES,
    };
    VTDecompressionOutputCallbackRecord callback = {ASVideoDecoderOutput, NULL};
    OSStatus status = VTDecompressionSessionCreate(
        kCFAllocatorDefault,
        dec->format,
        (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)attributes,
        &callback,
        &dec->session);
    if (status != noErr) {
        NSLog(@"[AgentScreen][VideoDecoder] JPEG VTDecompressionSessionCreate failed for %ux%u->%ux%u: OSStatus=%d",
              dec->src_w, dec->src_h, dec->dst_w, dec->dst_h, (int)status);
        dec->session = NULL;
        return status;
    }
    ASConfigureRealtimeSession(dec->session, "JPEG");
    return noErr;
}

void * _Nullable ASJpegDecoderCreate(uint32_t src_w, uint32_t src_h, uint32_t dst_w, uint32_t dst_h,
                                     int32_t * _Nullable status_out) {
    if (status_out) *status_out = noErr;
    if (src_w == 0 || src_h == 0 || dst_w < 2 || dst_h < 2) {
        if (status_out) *status_out = kVTParameterErr;
        NSLog(@"[AgentScreen][VideoDecoder] ASJpegDecoderCreate rejected invalid dims %ux%u->%ux%u",
              src_w, src_h, dst_w, dst_h);
        return NULL;
    }
    ASJpegDecoder *dec = calloc(1, sizeof(ASJpegDecoder));
    if (!dec) {
        if (status_out) *status_out = kVTAllocationFailedErr;
        NSLog(@"[AgentScreen][VideoDecoder] ASJpegDecoderCreate allocation failed");
        return NULL;
    }
    dec->src_w = src_w;
    dec->src_h = src_h;
    dec->dst_w = dst_w;
    dec->dst_h = dst_h;

    OSStatus status = CMVideoFormatDescriptionCreate(
        kCFAllocatorDefault,
        kCMVideoCodecType_JPEG,
        (int32_t)src_w,
        (int32_t)src_h,
        NULL,
        &dec->format);
    if (status != noErr || !dec->format) {
        OSStatus ret = status != noErr ? status : kVTParameterErr;
        if (status_out) *status_out = ret;
        NSLog(@"[AgentScreen][VideoDecoder] CMVideoFormatDescriptionCreate(JPEG %ux%u) failed: OSStatus=%d",
              src_w, src_h, (int)ret);
        ASJpegDecoderDestroy(dec);
        return NULL;
    }
    status = ASJpegDecoderMakeSession(dec);
    if (status != noErr) {
        if (status_out) *status_out = status;
        ASJpegDecoderDestroy(dec);
        return NULL;
    }
    return dec;
}

void ASJpegDecoderDestroy(void * _Nullable raw) {
    if (!raw) return;
    ASJpegDecoder *dec = (ASJpegDecoder *)raw;
    ASJpegDecoderDropSession(dec);
    if (dec->format) {
        CFRelease(dec->format);
        dec->format = NULL;
    }
    free(dec);
}

CVPixelBufferRef _Nullable ASJpegDecoderDecode(void * _Nullable raw, const uint8_t *data,
                                               size_t len, int32_t * _Nullable status_out) {
    ASJpegDecoder *dec = (ASJpegDecoder *)raw;
    OSStatus status = kVTParameterErr;
    CVPixelBufferRef frame = NULL;
    if (!dec || !dec->session || !data || !len) goto done;

    frame = ASDecodeBlockSync(dec->session, dec->format, "JPEG", data, len, &status);
    if (status == kVTInvalidSessionErr) {
        if (frame) {
            CVPixelBufferRelease(frame);
            frame = NULL;
        }
        OSStatus rebuildStatus = ASJpegDecoderMakeSession(dec);
        if (rebuildStatus == noErr) {
            NSLog(@"[AgentScreen][VideoDecoder] JPEG session rebuilt after kVTInvalidSessionErr; retrying frame");
            frame = ASDecodeBlockSync(dec->session, dec->format, "JPEG", data, len, &status);
        } else {
            NSLog(@"[AgentScreen][VideoDecoder] JPEG session rebuild after kVTInvalidSessionErr failed: OSStatus=%d",
                  (int)rebuildStatus);
            status = rebuildStatus;
        }
    }
    if (frame) {
        OSType fmt = CVPixelBufferGetPixelFormatType(frame);
        bool hasSurface = CVPixelBufferGetIOSurface(frame) != NULL;
        if (fmt != kCVPixelFormatType_420YpCbCr8BiPlanarFullRange || !hasSurface) {
            uint64_t suppressed = 0;
            if (ASThrottleShouldLog(&gDecodeErrThrottle, AS_LOG_INTERVAL_NS, &suppressed)) {
                NSLog(@"[AgentScreen][VideoDecoder] JPEG decoded buffer incompatible (fmt=0x%08x, hasIOSurface=%d, suppressed=%llu)",
                      (uint32_t)fmt, hasSurface ? 1 : 0, (unsigned long long)suppressed);
            }
            CVPixelBufferRelease(frame);
            frame = NULL;
            status = kVTPixelTransferNotSupportedErr;
        }
    }

done:
    if (status_out) *status_out = status;
    return frame;
}

// MARK: - Accelerate / vImage SIMD conversion & scaling

static const vImage_ARGBToYpCbCr * _Nullable ASFullRange601ConversionInfo(void) {
    static vImage_ARGBToYpCbCr sInfo;
    static bool sReady = false;
    static dispatch_once_t onceToken;
    dispatch_once(&onceToken, ^{
        vImage_YpCbCrPixelRange fullRange = {
            .Yp_bias = 0,
            .CbCr_bias = 128,
            .YpRangeMax = 255,
            .CbCrRangeMax = 255,
            .YpMax = 255,
            .YpMin = 0,
            .CbCrMax = 255,
            .CbCrMin = 0,
        };
        vImage_Error err = vImageConvert_ARGBToYpCbCr_GenerateConversion(
            kvImage_ARGBToYpCbCrMatrix_ITU_R_601_4,
            &fullRange,
            &sInfo,
            kvImageARGB8888,
            kvImage420Yp8_CbCr8,
            kvImageNoFlags);
        if (err != kvImageNoError) {
            NSLog(@"[AgentScreen][VideoDecoder] vImageConvert_ARGBToYpCbCr_GenerateConversion failed: %ld",
                  (long)err);
        }
        sReady = (err == kvImageNoError);
    });
    return sReady ? &sInfo : NULL;
}

int32_t ASConvertPixelsTo420f(const uint8_t *src, size_t width, size_t height, size_t src_bpr,
                              const uint8_t *permute, CVPixelBufferRef dst_pb) {
    if (!src || !permute || !dst_pb || width < 2 || height < 2) {
        return (int32_t)kvImageNullPointerArgument;
    }
    const vImage_ARGBToYpCbCr *info = ASFullRange601ConversionInfo();
    if (!info) return (int32_t)kvImageInternalError;

    CVReturn lockErr = CVPixelBufferLockBaseAddress(dst_pb, 0);
    if (lockErr != kCVReturnSuccess) {
        uint64_t suppressed = 0;
        if (ASThrottleShouldLog(&gVImageErrThrottle, AS_LOG_INTERVAL_NS, &suppressed)) {
            NSLog(@"[AgentScreen][VideoDecoder] CVPixelBufferLockBaseAddress failed: CVReturn=%d (suppressed=%llu)",
                  (int)lockErr, (unsigned long long)suppressed);
        }
        return (int32_t)lockErr;
    }

    void *yBase = CVPixelBufferGetBaseAddressOfPlane(dst_pb, 0);
    void *uvBase = CVPixelBufferGetBaseAddressOfPlane(dst_pb, 1);
    vImage_Error err = kvImageNullPointerArgument;
    if (yBase && uvBase) {
        vImage_Buffer srcBuf = {
            .data = (void *)src,
            .height = (vImagePixelCount)height,
            .width = (vImagePixelCount)width,
            .rowBytes = src_bpr,
        };
        vImage_Buffer dstYp = {
            .data = yBase,
            .height = (vImagePixelCount)CVPixelBufferGetHeightOfPlane(dst_pb, 0),
            .width = (vImagePixelCount)CVPixelBufferGetWidthOfPlane(dst_pb, 0),
            .rowBytes = CVPixelBufferGetBytesPerRowOfPlane(dst_pb, 0),
        };
        vImage_Buffer dstCbCr = {
            .data = uvBase,
            .height = (vImagePixelCount)CVPixelBufferGetHeightOfPlane(dst_pb, 1),
            .width = (vImagePixelCount)CVPixelBufferGetWidthOfPlane(dst_pb, 1),
            .rowBytes = CVPixelBufferGetBytesPerRowOfPlane(dst_pb, 1),
        };
        err = vImageConvert_ARGB8888To420Yp8_CbCr8(
            &srcBuf, &dstYp, &dstCbCr, info, permute, kvImageNoFlags);
    }
    CVReturn unlockErr = CVPixelBufferUnlockBaseAddress(dst_pb, 0);
    if (unlockErr != kCVReturnSuccess || err != kvImageNoError) {
        uint64_t suppressed = 0;
        if (ASThrottleShouldLog(&gVImageErrThrottle, AS_LOG_INTERVAL_NS, &suppressed)) {
            NSLog(@"[AgentScreen][VideoDecoder] ASConvertPixelsTo420f failed: vImage=%ld unlock=%d (dims=%zux%zu, suppressed=%llu)",
                  (long)err, (int)unlockErr, width, height, (unsigned long long)suppressed);
        }
    }
    return (int32_t)err;
}

int32_t ASScalePixelsARGB8888(const uint8_t *src, size_t src_w, size_t src_h, size_t src_bpr,
                              uint8_t *dst, size_t dst_w, size_t dst_h, size_t dst_bpr) {
    if (!src || !dst || src_w == 0 || src_h == 0 || dst_w == 0 || dst_h == 0) {
        return (int32_t)kvImageNullPointerArgument;
    }
    vImage_Buffer srcBuf = {
        .data = (void *)src,
        .height = (vImagePixelCount)src_h,
        .width = (vImagePixelCount)src_w,
        .rowBytes = src_bpr,
    };
    vImage_Buffer dstBuf = {
        .data = dst,
        .height = (vImagePixelCount)dst_h,
        .width = (vImagePixelCount)dst_w,
        .rowBytes = dst_bpr,
    };
    vImage_Error err = vImageScale_ARGB8888(&srcBuf, &dstBuf, NULL, kvImageNoFlags);
    if (err != kvImageNoError) {
        uint64_t suppressed = 0;
        if (ASThrottleShouldLog(&gVImageErrThrottle, AS_LOG_INTERVAL_NS, &suppressed)) {
            NSLog(@"[AgentScreen][VideoDecoder] vImageScale_ARGB8888 failed: %ld (%zux%zu->%zux%zu, suppressed=%llu)",
                  (long)err, src_w, src_h, dst_w, dst_h, (unsigned long long)suppressed);
        }
    }
    return (int32_t)err;
}
