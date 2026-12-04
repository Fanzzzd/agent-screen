// H.264 decoding for Android phone streams (scrcpy). VideoToolbox decodes on
// the GPU into IOSurface-backed 420f pixel buffers, the same kind SCStream
// delivers, so GPUI draws them without a copy. No windows or input APIs.
#import <CoreMedia/CoreMedia.h>
#import <CoreVideo/CoreVideo.h>
#import <Foundation/Foundation.h>
#import <VideoToolbox/VideoToolbox.h>
#include <stdlib.h>
#include <string.h>

typedef struct {
    CMVideoFormatDescriptionRef format;
    VTDecompressionSessionRef session;
    CFDataRef sps;
    CFDataRef pps;
} ASVideoDecoder;

static void ASVideoDecoderOutput(void *decoderRefCon, void *frameRefCon, OSStatus status,
                                 VTDecodeInfoFlags flags, CVImageBufferRef image, CMTime pts,
                                 CMTime duration) {
    (void)decoderRefCon;
    (void)flags;
    (void)pts;
    (void)duration;
    CVPixelBufferRef *slot = (CVPixelBufferRef *)frameRefCon;
    if (!slot || status != noErr || !image) return;
    if (*slot) CVPixelBufferRelease(*slot);
    *slot = CVPixelBufferRetain(image);
}

static void ASVideoDecoderDropSession(ASVideoDecoder *dec) {
    if (dec->session) {
        VTDecompressionSessionWaitForAsynchronousFrames(dec->session);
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
    if (dec->sps) {
        CFRelease(dec->sps);
        dec->sps = NULL;
    }
    if (dec->pps) {
        CFRelease(dec->pps);
        dec->pps = NULL;
    }
}

static OSStatus ASVideoDecoderMakeSession(ASVideoDecoder *dec) {
    ASVideoDecoderDropSession(dec);
    if (!dec->format) return kVTParameterErr;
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
        dec->session = NULL;
        return status;
    }
    VTSessionSetProperty(dec->session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    return noErr;
}

void *ASVideoDecoderCreate(void) {
    return calloc(1, sizeof(ASVideoDecoder));
}

void ASVideoDecoderDestroy(void *raw) {
    if (!raw) return;
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    ASVideoDecoderDropFormat(dec);
    free(dec);
}

static bool ASSameData(CFDataRef data, const uint8_t *bytes, size_t len) {
    return data && (size_t)CFDataGetLength(data) == len &&
           memcmp(CFDataGetBytePtr(data), bytes, len) == 0;
}

// Set the stream's SPS and PPS (NAL units without start codes). The same
// pair again keeps the running session; a new pair (a rotation or a new
// size) replaces it. Returns an OSStatus.
int32_t ASVideoDecoderConfigureH264(void *raw, const uint8_t *sps, size_t sps_len,
                                    const uint8_t *pps, size_t pps_len) {
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    if (!dec || !sps || !pps || !sps_len || !pps_len) return kVTParameterErr;
    if (dec->session && ASSameData(dec->sps, sps, sps_len) && ASSameData(dec->pps, pps, pps_len)) {
        return noErr;
    }
    ASVideoDecoderDropFormat(dec);
    const uint8_t *sets[2] = {sps, pps};
    const size_t sizes[2] = {sps_len, pps_len};
    OSStatus status = CMVideoFormatDescriptionCreateFromH264ParameterSets(
        kCFAllocatorDefault, 2, sets, sizes, 4, &dec->format);
    if (status != noErr) {
        dec->format = NULL;
        return status;
    }
    status = ASVideoDecoderMakeSession(dec);
    if (status != noErr) {
        ASVideoDecoderDropFormat(dec);
        return status;
    }
    dec->sps = CFDataCreate(kCFAllocatorDefault, sps, (CFIndex)sps_len);
    dec->pps = CFDataCreate(kCFAllocatorDefault, pps, (CFIndex)pps_len);
    return noErr;
}

// Decode one access unit in AVCC form (4-byte big-endian lengths) and
// return the retained frame, or NULL when the decoder gave none. Decoding
// is synchronous, so the frame is ready on return. `status_out` gets the
// OSStatus; after an invalid session (sleep, GPU change) the session is
// rebuilt and the caller should ask for a key frame.
CVPixelBufferRef ASVideoDecoderDecodeAvcc(void *raw, const uint8_t *data, size_t len,
                                          int32_t *status_out) {
    ASVideoDecoder *dec = (ASVideoDecoder *)raw;
    OSStatus status = kVTParameterErr;
    CVPixelBufferRef frame = NULL;
    if (!dec || !dec->session || !data || !len) goto done;

    CMBlockBufferRef block = NULL;
    status = CMBlockBufferCreateWithMemoryBlock(kCFAllocatorDefault, NULL, len, kCFAllocatorDefault,
                                                NULL, 0, len, kCMBlockBufferAssureMemoryNowFlag,
                                                &block);
    if (status != noErr) goto done;
    status = CMBlockBufferReplaceDataBytes(data, block, 0, len);
    if (status != noErr) {
        CFRelease(block);
        goto done;
    }
    CMSampleBufferRef sample = NULL;
    const size_t sample_sizes[1] = {len};
    status = CMSampleBufferCreateReady(kCFAllocatorDefault, block, dec->format, 1, 0, NULL, 1,
                                       sample_sizes, &sample);
    CFRelease(block);
    if (status != noErr) goto done;
    CFArrayRef attachments = CMSampleBufferGetSampleAttachmentsArray(sample, true);
    if (attachments && CFArrayGetCount(attachments) > 0) {
        CFMutableDictionaryRef first =
            (CFMutableDictionaryRef)CFArrayGetValueAtIndex(attachments, 0);
        CFDictionarySetValue(first, kCMSampleAttachmentKey_DisplayImmediately, kCFBooleanTrue);
    }

    VTDecodeInfoFlags info = 0;
    status = VTDecompressionSessionDecodeFrame(dec->session, sample, 0, &frame, &info);
    CFRelease(sample);
    if (status == kVTInvalidSessionErr) {
        if (frame) {
            CVPixelBufferRelease(frame);
            frame = NULL;
        }
        ASVideoDecoderMakeSession(dec);
    }

done:
    if (status_out) *status_out = status;
    return frame;
}
