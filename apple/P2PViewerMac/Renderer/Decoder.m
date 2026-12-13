#import "Decoder.h"
#import "SessionMetrics.h"
#import "core_ffi.h"
#import <Metal/Metal.h>
#import <VideoToolbox/VideoToolbox.h>
#import <QuartzCore/QuartzCore.h>

static void freeSample(void *context, void *data, size_t size) {
    pv_frame_free(data, size);
}

static CVMetalTextureRef plane(CVMetalTextureCacheRef cache, CVPixelBufferRef image,
                               size_t index, MTLPixelFormat format) {
    CVMetalTextureRef texture = NULL;
    CVMetalTextureCacheCreateTextureFromImage(NULL, cache, image, NULL, format,
        CVPixelBufferGetWidthOfPlane(image, index), CVPixelBufferGetHeightOfPlane(image, index),
        index, &texture);
    return texture;
}

@interface PVDecoder ()
@property(atomic) double videoAspect;
@end

@implementation PVDecoder {
    CAMetalLayer *_layer;
    // Only the serial receive thread touches these. Keep one GPU-backed
    // decoded surface for pointer-only updates on an idle desktop.
    CVPixelBufferRef _lastImage;
    id<MTLTexture> _cursorTexture;
    PvCursor _cursor;
    CVMetalTextureCacheRef _cache;
    id<MTLCommandQueue> _commands;
    id<MTLRenderPipelineState> _pipeline;
    dispatch_semaphore_t _slots;
    VTDecompressionSessionRef _session;
    CMVideoFormatDescriptionRef _format;
    BOOL _hevc;
    unsigned _frames, _presented, _skipped, _errors;
    BOOL _started;
    PVSessionMetrics _metrics;
    double _trialStart;
    NSMutableArray<NSNumber *> *_trialTimes;
    uint32_t _lastID;
    uint64_t _gaps;
    unsigned _received, _draws, _submitted;
    double _waitTime, _afterCommit;
    double _since, _decodeTime, _presentTime, _bytes;
}

- (instancetype)initWithLayer:(CAMetalLayer *)layer {
    if (!(self = [super init])) return nil;
    _layer = layer;
    _slots = dispatch_semaphore_create(2);
    _commands = [layer.device newCommandQueue];
    NSError *error = nil;
    NSURL *url = [NSBundle.mainBundle URLForResource:@"Video" withExtension:@"metal"];
    NSString *source = url ? [NSString stringWithContentsOfURL:url encoding:NSUTF8StringEncoding error:&error] : nil;
    id<MTLLibrary> library = source ? [layer.device newLibraryWithSource:source options:nil error:&error] : nil;
    if (!library || !_commands ||
        CVMetalTextureCacheCreate(NULL, NULL, layer.device, NULL, &_cache) != kCVReturnSuccess) {
        _failure = error.localizedDescription ?: @"Metal device or shader unavailable";
        return self;
    }
    MTLRenderPipelineDescriptor *desc = [MTLRenderPipelineDescriptor new];
    desc.vertexFunction = [library newFunctionWithName:@"screen"];
    desc.fragmentFunction = [library newFunctionWithName:@"videoRGB"];
    desc.colorAttachments[0].pixelFormat = layer.pixelFormat;
    _pipeline = [layer.device newRenderPipelineStateWithDescriptor:desc error:&error];
    if (!_pipeline) _failure = error.localizedDescription ?: @"Metal pipeline creation failed";
    return self;
}

- (void)reset {
    if (_session) {
        VTDecompressionSessionInvalidate(_session);
        CFRelease(_session);
        _session = NULL;
    }
    if (_format) {
        CFRelease(_format);
        _format = NULL;
    }
}

- (void)dealloc {
    [self reset];
    if (_lastImage) CVPixelBufferRelease(_lastImage);
    if (_cache) CFRelease(_cache);
}

- (BOOL)configure:(const uint8_t *)data length:(size_t)length hevc:(BOOL)hevc {
    const uint8_t *sets[3] = {};
    size_t sizes[3] = {};
    size_t count = hevc ? 3 : 2;
    for (size_t pos = 0; pos < length;) {
        if (length - pos < 4) return NO;
        uint32_t size;
        memcpy(&size, data + pos, 4);
        size = CFSwapInt32BigToHost(size);
        pos += 4;
        if (!size || size > length - pos) return NO;
        int index = hevc ? ((data[pos] >> 1) & 63) - 32 : (data[pos] & 31) - 7;
        if (index >= 0 && (size_t)index < count) {
            sets[index] = data + pos;
            sizes[index] = size;
        }
        pos += size;
    }
    for (size_t i = 0; i < count; ++i) if (!sizes[i]) return NO;
    CMVideoFormatDescriptionRef format = NULL;
    OSStatus status = hevc
        ? CMVideoFormatDescriptionCreateFromHEVCParameterSets(NULL, count, sets, sizes, 4, NULL, &format)
        : CMVideoFormatDescriptionCreateFromH264ParameterSets(NULL, count, sets, sizes, 4, &format);
    if (status) return NO;
    if (_session && CMFormatDescriptionEqual(_format, format)) {
        CFRelease(format);
        return YES;
    }
    [self reset];
    _format = format;
    CMVideoDimensions size = CMVideoFormatDescriptionGetDimensions(format);
    self.videoAspect = (double)size.width / size.height;
    _hevc = hevc;
    NSDictionary *spec = @{(__bridge NSString *)kVTVideoDecoderSpecification_RequireHardwareAcceleratedVideoDecoder: @YES};
    NSDictionary *attrs = @{
        (__bridge NSString *)kCVPixelBufferPixelFormatTypeKey: @(kCVPixelFormatType_420YpCbCr8BiPlanarVideoRange),
        (__bridge NSString *)kCVPixelBufferMetalCompatibilityKey: @YES,
        (__bridge NSString *)kCVPixelBufferIOSurfacePropertiesKey: @{}
    };
    status = VTDecompressionSessionCreate(NULL, format, (__bridge CFDictionaryRef)spec,
        (__bridge CFDictionaryRef)attrs, NULL, &_session);
    if (!status) status = VTSessionSetProperty(_session, kVTDecompressionPropertyKey_RealTime, kCFBooleanTrue);
    if (status) _failure = [NSString stringWithFormat:@"VideoToolbox hardware setup failed (%d)", (int)status];
    return !status;
}

- (BOOL)draw:(CVPixelBufferRef)image received:(double)start {
    if (CVPixelBufferGetPlaneCount(image) != 2) {
        _failure = @"Expected NV12 output";
        return NO;
    }
    // Decode every dependency but never build an unbounded presentation queue.
    BOOL video = start > 0;
    if (dispatch_semaphore_wait(_slots, DISPATCH_TIME_NOW)) {
        if (video) _skipped++;
        return NO;
    }
    double before = CACurrentMediaTime();
    id<CAMetalDrawable> drawable = [_layer nextDrawable];
    if (video) {
        _waitTime += CACurrentMediaTime() - before;
        _draws++;
    }
    if (!drawable) {
        dispatch_semaphore_signal(_slots);
        if (video) _skipped++;
        return NO;
    }
    CVMetalTextureRef y = plane(_cache, image, 0, MTLPixelFormatR8Unorm);
    CVMetalTextureRef uv = plane(_cache, image, 1, MTLPixelFormatRG8Unorm);
    id<MTLCommandBuffer> buffer = [_commands commandBuffer];
    MTLRenderPassDescriptor *pass = [MTLRenderPassDescriptor renderPassDescriptor];
    pass.colorAttachments[0].texture = drawable.texture;
    pass.colorAttachments[0].loadAction = MTLLoadActionClear;
    pass.colorAttachments[0].clearColor = MTLClearColorMake(0, 0, 0, 1);
    pass.colorAttachments[0].storeAction = MTLStoreActionStore;
    id<MTLRenderCommandEncoder> enc = [buffer renderCommandEncoderWithDescriptor:pass];
    if (!y || !uv || !enc) {
        [enc endEncoding];
        if (y) CFRelease(y);
        if (uv) CFRelease(uv);
        dispatch_semaphore_signal(_slots);
        _failure = @"Could not render the decoded texture";
        return NO;
    }
    double w = drawable.texture.width, h = drawable.texture.height;
    double iw = CVPixelBufferGetWidth(image), ih = CVPixelBufferGetHeight(image);
    double scale = MIN(w/iw, h/ih);
    [enc setViewport:(MTLViewport){(w-iw*scale)/2, (h-ih*scale)/2, iw*scale, ih*scale, 0, 1}];
    [enc setRenderPipelineState:_pipeline];
    [enc setFragmentTexture:CVMetalTextureGetTexture(y) atIndex:0];
    [enc setFragmentTexture:CVMetalTextureGetTexture(uv) atIndex:1];
    CFTypeRef matrix = CVBufferCopyAttachment(image, kCVImageBufferYCbCrMatrixKey, NULL);
    uint32_t sd = matrix && CFEqual(matrix, kCVImageBufferYCbCrMatrix_ITU_R_601_4);
    if (matrix) CFRelease(matrix);
    [enc setFragmentBytes:&sd length:sizeof(sd) atIndex:0];
    // Position and bitmap already use the source pixel grid. Applying the
    // same viewport as the video handles Retina, DPI and letterboxing.
    int32_t pointer[4] = {0};
    if (_cursorTexture && _cursor.width && _cursor.screen_width == iw && _cursor.screen_height == ih) {
        pointer[0] = _cursor.x;
        pointer[1] = _cursor.y;
        pointer[2] = _cursor.masked ? 2 : 1;
    }
    [enc setFragmentBytes:pointer length:sizeof(pointer) atIndex:1];
    [enc setFragmentTexture:(_cursorTexture ?: CVMetalTextureGetTexture(y)) atIndex:2];
    [enc drawPrimitives:MTLPrimitiveTypeTriangle vertexStart:0 vertexCount:3];
    [enc endEncoding];
    CVPixelBufferRetain(image);
    dispatch_semaphore_t slots = _slots;
    [buffer addCompletedHandler:^(id<MTLCommandBuffer> completed) {
        CFRelease(y);
        CFRelease(uv);
        CVPixelBufferRelease(image);
        dispatch_semaphore_signal(slots);
    }];
    if (!video) {
        [buffer presentDrawable:drawable];
        [buffer commit];
        return YES;
    }
    double submitted = CACurrentMediaTime();
    _submitted++;
    [drawable addPresentedHandler:^(id<MTLDrawable> displayed) {
        if (displayed.presentedTime >= submitted) {
            @synchronized (self) {
                self->_presented++;
                pv_record(&self->_metrics, start, displayed.presentedTime);
                // Attribute presentations by display time, not callback delivery time.
                if (self->_trialTimes && displayed.presentedTime >= self->_trialStart &&
                    displayed.presentedTime < self->_trialStart + 12) {
                    [self->_trialTimes addObject:@((displayed.presentedTime - start) * 1000)];
                }
                self->_afterCommit += displayed.presentedTime - submitted;
                self->_presentTime += displayed.presentedTime - start;
            }
        }
    }];
    [buffer presentDrawable:drawable];
    [buffer commit];
    return YES;
}

- (BOOL)updateCursor:(const PvCursor *)cursor {
    _cursor = *cursor;
    _cursor.bgra = NULL; // The FFI buffer is valid only during this callback.
    if (!cursor->width) {
        _cursorTexture = nil;
    } else if (cursor->bgra) {
        MTLTextureDescriptor *desc = [MTLTextureDescriptor texture2DDescriptorWithPixelFormat:MTLPixelFormatBGRA8Unorm
            width:cursor->width height:cursor->height mipmapped:NO];
        desc.storageMode = MTLStorageModeShared;
        desc.usage = MTLTextureUsageShaderRead;
        // Never overwrite a texture that may still be in a submitted command buffer.
        _cursorTexture = [_layer.device newTextureWithDescriptor:desc];
        [_cursorTexture replaceRegion:MTLRegionMake2D(0, 0, cursor->width, cursor->height)
            mipmapLevel:0 withBytes:cursor->bgra bytesPerRow:4 * cursor->width];
    }
    return !_lastImage || [self draw:_lastImage received:0];
}

- (BOOL)consume:(const uint8_t *)data length:(size_t)length flags:(uint8_t)flags frameID:(uint32_t)frameID {
    double start = CACurrentMediaTime();
    // Start at the first access unit. Pairing time must not dilute the first FPS sample.
    if (!_started) {
        _since = start;
        _started = YES;
    } else {
        uint32_t delta = frameID - _lastID;
        if (delta > 1 && delta < 0x80000000u) _gaps += delta - 1;
    }
    _lastID = frameID;
    _received++;
    BOOL hevc = (flags & 2) != 0;
    if (((flags & 1) && ![self configure:data length:length hevc:hevc]) || !_session || _hevc != hevc) {
        pv_frame_free(data, length);
        if (++_errors >= 3 && !_failure) _failure = @"Missing or invalid codec parameter sets";
        return NO;
    }
    // CoreMedia packs this struct to 4 bytes. Populate the function pointer
    // on the stack to avoid an unaligned arm64 relocation in constant data.
    CMBlockBufferCustomBlockSource source = {0};
    source.version = kCMBlockBufferCustomBlockSourceVersion;
    source.FreeBlock = freeSample;
    CMBlockBufferRef block = NULL;
    OSStatus status = CMBlockBufferCreateWithMemoryBlock(NULL, (void *)data, length, NULL, &source,
                                                        0, length, 0, &block);
    if (status) {
        pv_frame_free(data, length);
        _failure = @"Could not wrap compressed frame";
        return NO;
    }
    CMSampleBufferRef sample = NULL;
    status = CMSampleBufferCreateReady(NULL, block, _format, 1, 0, NULL, 1, &length, &sample);
    CFRelease(block);
    __block BOOL decoded = NO;
    if (!status) {
        // Zero flags: synchronous, no temporal processing or queued B-frames.
        status = VTDecompressionSessionDecodeFrameWithOutputHandler(_session, sample, 0, NULL,
            ^(OSStatus result, VTDecodeInfoFlags info, CVImageBufferRef image, CMTime pts, CMTime duration) {
                if (result || !image) return;
                decoded = YES;
                self->_decodeTime += CACurrentMediaTime() - start;
                CVPixelBufferRetain(image);
                if (self->_lastImage) CVPixelBufferRelease(self->_lastImage);
                self->_lastImage = image;
                [self draw:image received:start];
            });
        CFRelease(sample);
    }
    if (status || !decoded) {
        [self reset];
        if (++_errors >= 3) _failure = [NSString stringWithFormat:@"VideoToolbox decode failed (%d)", (int)status];
        return NO;
    }
    _errors = 0;
    _bytes += length;
    _frames++;
    return YES;
}

static NSString *latencyBin(unsigned bin) {
    return bin == PVOverflow ? @">=100" : [NSString stringWithFormat:@"%.1f", bin / 10.0];
}

- (BOOL)hasPresentedFrame {
    @synchronized (self) {
        return _metrics.count > 0;
    }
}

- (NSString *)sessionSummary {
    PVSessionMetrics snapshot;
    @synchronized (self) {
        snapshot = _metrics;
    }
    if (!snapshot.count) return @"No confirmed presentations";
    NSString *rate = snapshot.last > snapshot.first
        ? [NSString stringWithFormat:@"%.2f FPS", pv_fps(&snapshot)] : @"FPS unavailable";
    return [NSString stringWithFormat:
        @"Shown %llu in %.2f s  ·  %@\nMac only  p50 %@ ms  ·  p95 %@ ms",
        (unsigned long long)snapshot.count, snapshot.last - snapshot.first, rate,
        latencyBin(pv_percentile(&snapshot, 50)), latencyBin(pv_percentile(&snapshot, 95))];
}

- (void)beginTrial {
    @synchronized (self) {
        _trialStart = CACurrentMediaTime();
        _trialTimes = [NSMutableArray arrayWithCapacity:1440];
    }
}

- (NSString *)finishTrial {
    NSArray<NSNumber *> *times;
    @synchronized (self) {
        times = _trialTimes;
        _trialTimes = nil;
    }
    NSUInteger n = times.count;
    if (!n) return @"No presentations";
    times = [times sortedArrayUsingSelector:@selector(compare:)];
    return [NSString stringWithFormat:@"%5.1f FPS   %6.2f / %6.2f ms   n=%lu",
        n / 12.0, times[(n-1)/2].doubleValue, times[(95*n-1)/100].doubleValue, (unsigned long)n];
}

- (NSString *)statistics {
    double now = CACurrentMediaTime(), dt = now - _since;
    if (dt < 1 || !_frames) return nil;
    @synchronized (self) {
        NSString *present = _presented ? [NSString stringWithFormat:@"%.2f", _afterCommit*1000/_presented] : @"-";
        NSString *total = _presented ? [NSString stringWithFormat:@"%.2f", _presentTime*1000/_presented] : @"-";
        NSString *line = [NSString stringWithFormat:
            @"%@  %.1f Mbps  FPS in %.1f  decoded %.1f  sent %.1f  shown %.1f\n"
             "ms  decode %.2f  drawable %.2f  present %@  Mac total %@\n"
             "ID gaps %llu  render skips %u",
            _hevc ? @"HEVC" : @"H.264", _bytes*8e-6/dt, _received/dt, _frames/dt,
            _submitted/dt, _presented/dt, _decodeTime*1000/_frames,
            _draws ? _waitTime*1000/_draws : 0, present, total, (unsigned long long)_gaps, _skipped];
        _since = now;
        _received = _draws = _submitted = _presented = _frames = 0;
        _afterCommit = _waitTime = _decodeTime = _presentTime = _bytes = 0;
        return line;
    }
}
@end
