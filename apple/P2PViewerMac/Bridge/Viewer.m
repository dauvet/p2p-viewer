#import "Viewer.h"
#import "ScanCodes.h"
#import "../Renderer/Decoder.h"
#import "core_ffi.h"
#import <Metal/Metal.h>
#import <QuartzCore/QuartzCore.h>

@interface PVViewer ()
@property(nonatomic) struct PvInput *port;
@property(nonatomic, strong) id localMonitor;
@property(nonatomic, strong) NSTimer *lease;
@property(nonatomic, copy) void (^controlFinished)(void);
@property(nonatomic) BOOL priorMoved;
@property(nonatomic) uint64_t modifiers;
@property(atomic) BOOL cancelled;
@property(atomic, copy) NSString *finalSummary;
@property(atomic, copy) NSString *digits;
@property(nonatomic, copy) void (^challengeBlock)(NSString *, BOOL);
@property(nonatomic, copy) void (^pairedBlock)(void);
@property(nonatomic, copy) void (^statsBlock)(NSString *);
@property(nonatomic, strong) dispatch_semaphore_t answer;
@property(atomic, strong) PVDecoder *decoder;
@property(nonatomic, strong) CADisplayLink *refreshLink;
@property(nonatomic) NSUInteger trialTicks;
@property(nonatomic) double trialStart;
@end

static void found(void *context, const char *name, const char *addr) {
    NSMutableArray *result = (__bridge NSMutableArray *)context;
    [result addObject:[NSString stringWithFormat:@"%s\t%s", name, addr]];
}

static bool challenge(void *context, const char *hash, bool first, uint8_t *pin) {
    PVViewer *viewer = (__bridge PVViewer *)context;
    NSString *fingerprint = [NSString stringWithUTF8String:hash];
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!viewer.cancelled) viewer.challengeBlock(fingerprint, first);
    });
    if (dispatch_semaphore_wait(viewer.answer, dispatch_time(DISPATCH_TIME_NOW, 60LL*NSEC_PER_SEC))) return false;
    NSData *digits = [viewer.digits dataUsingEncoding:NSASCIIStringEncoding];
    viewer.digits = nil;
    if (viewer.cancelled || digits.length != 6) return false;
    memcpy(pin, digits.bytes, 6);
    return true;
}

static void paired(void *context) {
    PVViewer *viewer = (__bridge PVViewer *)context;
    dispatch_async(dispatch_get_main_queue(), ^{
        if (!viewer.cancelled) viewer.pairedBlock();
    });
}

static bool stopped(void *context) {
    PVViewer *viewer = (__bridge PVViewer *)context;
    return viewer.cancelled || viewer.decoder.failure != nil;
}

static bool frame(void *context, const uint8_t *data, uintptr_t length, uint32_t frameID, uint8_t flags) {
    @autoreleasepool {
        PVViewer *viewer = (__bridge PVViewer *)context;
        BOOL ok = [viewer.decoder consume:data length:length flags:flags frameID:frameID];
        NSString *stats = [viewer.decoder statistics];
        if (stats) dispatch_async(dispatch_get_main_queue(), ^{
            if (!viewer.cancelled) viewer.statsBlock(stats);
        });
        return ok;
    }
}

@implementation PVViewer

+ (void)scan:(void (^)(NSArray<NSString *> *, NSString *))completion {
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_UTILITY, 0), ^{
        NSMutableArray *result = [NSMutableArray array];
        char *error = pv_browse((__bridge void *)result, found);
        NSString *message = error ? [NSString stringWithUTF8String:error] : nil;
        pv_error_free(error);
        dispatch_async(dispatch_get_main_queue(), ^{ completion(result, message); });
    });
}

- (CALayer *)makeBackingLayer {
    CAMetalLayer *layer = [CAMetalLayer layer];
    layer.device = MTLCreateSystemDefaultDevice();
    layer.pixelFormat = MTLPixelFormatBGRA8Unorm;
    layer.framebufferOnly = YES;
    layer.displaySyncEnabled = YES;
    layer.maximumDrawableCount = 3;
    return layer;
}

- (BOOL)synchronizedDisplay {
    return ((CAMetalLayer *)self.layer).displaySyncEnabled;
}

- (void)setSynchronizedDisplay:(BOOL)enabled {
    ((CAMetalLayer *)self.layer).displaySyncEnabled = enabled;
}

// A refresh preference only. Never delay incoming video until a display tick.
- (BOOL)highRefresh { return self.refreshLink != nil; }

- (void)setHighRefresh:(BOOL)enabled {
    [self.refreshLink invalidate];
    self.refreshLink = nil;
    if (!enabled || self.cancelled) return;
    CADisplayLink *link = [self displayLinkWithTarget:self selector:@selector(refreshTick:)];
    float rate = MIN(120, MAX(60, self.window.screen.maximumFramesPerSecond));
    link.preferredFrameRateRange = CAFrameRateRangeMake(rate, rate, rate);
    [link addToRunLoop:NSRunLoop.mainRunLoop forMode:NSRunLoopCommonModes];
    self.refreshLink = link;
}

- (void)refreshTick:(CADisplayLink *)link {
    if (self.trialStart && link.timestamp >= self.trialStart && link.timestamp < self.trialStart + 12)
        self.trialTicks++;
}

- (void)beginTrial {
    self.trialTicks = 0;
    self.trialStart = CACurrentMediaTime();
    [self.decoder beginTrial];
}

- (NSString *)finishTrial {
    self.trialStart = 0;
    NSString *result = [self.decoder finishTrial] ?: @"Disconnected";
    if (!self.refreshLink) return result;
    return [result stringByAppendingFormat:@"   link %.1f/s", self.trialTicks / 12.0];
}

- (void)layout {
    [super layout];
    CGSize size = [self convertSizeToBacking:self.bounds.size];
    if (size.width > 0 && size.height > 0) ((CAMetalLayer *)self.layer).drawableSize = size;
}

- (void)viewDidChangeBackingProperties {
    [super viewDidChangeBackingProperties];
    self.needsLayout = YES;
}

- (void)start:(NSString *)address challenge:(void (^)(NSString *, BOOL))ask
       paired:(void (^)(void))ready stats:(void (^)(NSString *))report ended:(void (^)(NSString *))ended {
    self.port = pv_input_new();
    self.wantsLayer = YES;
    CAMetalLayer *layer = (CAMetalLayer *)self.layer;
    self.answer = dispatch_semaphore_create(0);
    self.challengeBlock = ask;
    self.pairedBlock = ready;
    self.statsBlock = report;
    dispatch_async(dispatch_get_global_queue(QOS_CLASS_USER_INTERACTIVE, 0), ^{
        self.decoder = [[PVDecoder alloc] initWithLayer:layer];
        PvCallbacks callbacks = { (__bridge void *)self, challenge, paired, stopped, frame };
        char *error = self.decoder.failure ? NULL : pv_view_control(address.UTF8String, callbacks, self.port);
        NSString *message = self.decoder.failure ?: (error ? [NSString stringWithUTF8String:error] : @"Stream ended");
        pv_error_free(error);
        self.finalSummary = self.decoder.sessionSummary;
        self.decoder = nil;
        dispatch_async(dispatch_get_main_queue(), ^{
            if (!self.cancelled) ended(message);
            self.challengeBlock = nil;
            self.pairedBlock = nil;
            self.statsBlock = nil;
        });
    });
}

- (void)submit:(NSString *)digits {
    self.digits = digits;
    dispatch_semaphore_signal(self.answer);
}

- (NSString *)sessionSummary {
    return self.decoder.sessionSummary ?: self.finalSummary ?: @"";
}

- (void)dealloc {
    pv_input_free(_port);
}

- (void)endControl {
    if (!self.localMonitor) return;
    [NSEvent removeMonitor:self.localMonitor];
    self.localMonitor = nil;
    [NSNotificationCenter.defaultCenter removeObserver:self name:NSWindowDidResignKeyNotification object:nil];
    self.window.acceptsMouseMovedEvents = self.priorMoved;
    [self.lease invalidate];
    self.lease = nil;
    self.modifiers = 0;
    pv_input_send(self.port, 6, 0, 0, 0);
    self.controlFinished();
    self.controlFinished = nil;
}

- (void)lostFocus:(NSNotification *)note {
    [self endControl];
}

- (NSEvent *)forwardEvent:(NSEvent *)event {
    if (!self.window.isKeyWindow || !NSApp.isActive || event.window != self.window) {
        [self endControl];
        return event;
    }
    uint8_t op = 0;
    int32_t value = 0;
    uint16_t x = 0, y = 0;
    switch (event.type) {
        case NSEventTypeKeyDown:
        case NSEventTypeKeyUp:
        case NSEventTypeFlagsChanged: {
            if (event.keyCode == 53) {
                [self endControl];
                return nil;
            }
            value = pv_scan(event.keyCode);
            if (!value) return nil;
            if (event.type == NSEventTypeFlagsChanged) {
                if (event.keyCode < 54 || event.keyCode > 62) return nil;
                uint64_t bit = 1ULL << event.keyCode;
                self.modifiers ^= bit;
                op = (self.modifiers & bit) ? 1 : 2;
            } else op = event.type == NSEventTypeKeyDown ? 1 : 2;
            break;
        }
        default: {
            NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
            double aspect = self.decoder.videoAspect;
            if (aspect <= 0) return event;
            double w = MIN(self.bounds.size.width, self.bounds.size.height * aspect);
            double h = w / aspect;
            NSRect video = NSMakeRect(NSMidX(self.bounds)-w/2, NSMidY(self.bounds)-h/2, w, h);
            if (!NSPointInRect(p, video)) {
                if (event.type == NSEventTypeMouseMoved) return event;
                [self endControl];
                return event;
            }
            x = lround((p.x - video.origin.x) / w * 65535);
            y = lround((NSMaxY(video) - p.y) / h * 65535);
            switch (event.type) {
                case NSEventTypeScrollWheel:
                    op = 5;
                    value = lround(event.scrollingDeltaY * (event.hasPreciseScrollingDeltas ? 4 : 120));
                    if (!value) return nil;
                    break;
                case NSEventTypeLeftMouseDown: case NSEventTypeRightMouseDown: case NSEventTypeOtherMouseDown:
                    op = 3; break;
                case NSEventTypeLeftMouseUp: case NSEventTypeRightMouseUp: case NSEventTypeOtherMouseUp:
                    op = 4; break;
                default: break;
            }
            if (op == 3 || op == 4) {
                if (event.buttonNumber > 2) return nil;
                value = (int32_t)event.buttonNumber + 1;
            }
        }
    }
    if (!pv_input_send(self.port, op, value, x, y)) [self endControl];
    return nil;
}

- (BOOL)beginControl:(void (^)(void))finished {
    NSEventModifierFlags held = NSEventModifierFlagCommand | NSEventModifierFlagOption |
        NSEventModifierFlagControl | NSEventModifierFlagShift;
    if ((NSEvent.modifierFlags & held) || self.localMonitor || !self.window.isKeyWindow || self.decoder.videoAspect <= 0 ||
        !pv_input_send(self.port, 7, 0, 0, 0)) return NO;
    self.controlFinished = finished;
    self.priorMoved = self.window.acceptsMouseMovedEvents;
    self.window.acceptsMouseMovedEvents = YES;
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(lostFocus:)
        name:NSWindowDidResignKeyNotification object:self.window];
    NSEventMask mask = NSEventMaskKeyDown | NSEventMaskKeyUp | NSEventMaskFlagsChanged |
        NSEventMaskMouseMoved | NSEventMaskScrollWheel | NSEventMaskLeftMouseDown | NSEventMaskLeftMouseUp |
        NSEventMaskRightMouseDown | NSEventMaskRightMouseUp | NSEventMaskOtherMouseDown |
        NSEventMaskOtherMouseUp | NSEventMaskLeftMouseDragged | NSEventMaskRightMouseDragged |
        NSEventMaskOtherMouseDragged;
    __weak PVViewer *weak = self;
    self.localMonitor = [NSEvent addLocalMonitorForEventsMatchingMask:mask handler:^NSEvent *(NSEvent *e) {
        PVViewer *viewer = weak;
        return viewer ? [viewer forwardEvent:e] : e;
    }];
    self.lease = [NSTimer timerWithTimeInterval:0.4 repeats:YES block:^(NSTimer *timer) {
        PVViewer *viewer = weak;
        if (!viewer.window.isKeyWindow || !NSApp.isActive || !pv_input_send(viewer.port, 7, 0, 0, 0))
            [viewer endControl];
    }];
    [NSRunLoop.mainRunLoop addTimer:self.lease forMode:NSRunLoopCommonModes];
    return YES;
}

- (void)stop {
    [self endControl];
    self.highRefresh = NO;
    self.cancelled = YES;
    if (self.answer) dispatch_semaphore_signal(self.answer);
}

@end
