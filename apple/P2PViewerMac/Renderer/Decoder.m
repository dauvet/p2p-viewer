#import "Decoder.h"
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

@implementation PVDecoder {
    CAMetalLayer *_layer;
    CVMetalTextureCacheRef _cache;
    id<MTLCommandQueue> _commands;
    id<MTLRenderPipelineState> _pipeline;
    dispatch_semaphore_t _slots;
    VTDecompressionSessionRef _session;
    CMVideoFormatDescriptionRef _format;
    BOOL _hevc;
    unsigned _frames, _presented, _skipped, _errors;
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
    _since = CACurrentMediaTime();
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

- (void)draw:(CVPixelBufferRef)image received:(double)start {
    if (CVPixelBufferGetPlaneCount(image) != 2) {
        _failure = @"Expected NV12 output";
        return;
    }
    // Decode every dependency but never build an unbounded presentation queue.
    if (dispatch_semaphore_wait(_slots, DISPATCH_TIME_NOW)) { _skipped++; return; }
    id<CAMetalDrawable> drawable = [_layer nextDrawable];
    if (!drawable) {
        dispatch_semaphore_signal(_slots);
        _skipped++;
        return;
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
        return;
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
    [drawable addPresentedHandler:^(id<MTLDrawable> displayed) {
        if (displayed.presentedTime >= start) {
            @synchronized (self) {
                self->_presented++;
                self->_presentTime += displayed.presentedTime - start;
            }
        }
    }];
    [buffer presentDrawable:drawable];
    [buffer commit];
}

- (BOOL)consume:(const uint8_t *)data length:(size_t)length flags:(uint8_t)flags {
    double start = CACurrentMediaTime();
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

- (NSString *)statistics {
    double now = CACurrentMediaTime(), dt = now - _since;
    if (dt < 1 || !_frames) return nil;
    @synchronized (self) {
        NSString *line = [NSString stringWithFormat:
            @"%@   %.1f fps shown   %.1f Mbps   decode %.2f ms   Mac to screen %@   skipped %u",
            _hevc ? @"HEVC" : @"H.264", _presented/dt, _bytes*8e-6/dt, _decodeTime*1000/_frames,
            _presented ? [NSString stringWithFormat:@"%.2f ms", _presentTime*1000/_presented] : @"—", _skipped];
        _since = now;
        _presented = _frames = 0;
        _decodeTime = _presentTime = _bytes = 0;
        return line;
    }
}
@end
