#import "Viewer.h"
#import <ApplicationServices/ApplicationServices.h>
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
@property(nonatomic) BOOL lockedPointer;
@property(nonatomic) uint16_t totalX, totalY;
@property(nonatomic) double fractionX, fractionY;
@property(nonatomic) CFMachPortRef shortcutTap;
@property(nonatomic) CFRunLoopSourceRef tapSource;
@property(nonatomic) uint64_t shortcutKeys;
@property(nonatomic, copy) NSString *controlError;
- (void)endControl;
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

static bool cursorUpdate(void *context, const PvCursor *cursor) {
    @autoreleasepool {
        PVViewer *viewer = (__bridge PVViewer *)context;
        return [viewer.decoder updateCursor:cursor];
    }
}

@implementation PVViewer

+ (BOOL)requestAccessibility {
    if (AXIsProcessTrusted()) return YES;
    NSDictionary *options = @{(__bridge NSString *)kAXTrustedCheckOptionPrompt: @YES};
    return AXIsProcessTrustedWithOptions((__bridge CFDictionaryRef)options);
}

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
    CAMetalLayer *layer = (CAMetalLayer *)self.layer;
    if (size.width > 0 && size.height > 0 && !CGSizeEqualToSize(size, layer.drawableSize)) {
        layer.drawableSize = size;
        pv_redraw(self.port);
    }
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
        char *error = self.decoder.failure ? NULL : pv_view_cursor(address.UTF8String, callbacks, self.port, cursorUpdate);
        NSString *message = self.decoder.failure ?: (error ? [NSString stringWithUTF8String:error] : @"Stream ended");
        pv_error_free(error);
        self.finalSummary = self.decoder.sessionSummary;
        self.decoder = nil;
        dispatch_async(dispatch_get_main_queue(), ^{
            [self endControl];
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

static CGEventRef shortcut(CGEventTapProxy proxy, CGEventType type, CGEventRef event, void *context) {
    PVViewer *viewer = (__bridge PVViewer *)context;
    if (type == kCGEventTapDisabledByTimeout || type == kCGEventTapDisabledByUserInput ||
        !viewer.window.isKeyWindow || !NSApp.isActive) {
        [viewer endControl];
        return event;
    }
    // Only handle the opted-in shortcuts. Normal typing stays in the window monitor.
    int64_t key = CGEventGetIntegerValueField(event, kCGKeyboardEventKeycode);
    uint64_t held = viewer.shortcutKeys;
    if (!pv_shortcut(&held, key, type == kCGEventKeyDown,
                     (CGEventGetFlags(event) & kCGEventFlagMaskCommand) != 0)) return event;
    viewer.shortcutKeys = held;
    if (!pv_input_send(viewer.port, type == kCGEventKeyDown ? 1 : 2, pv_scan((uint16_t)key), 0, 0))
        [viewer endControl];
    return NULL;
}

- (void)restoreDevices {
    if (self.shortcutTap) {
        CFMachPortInvalidate(self.shortcutTap);
        if (self.tapSource) {
            CFRunLoopRemoveSource(CFRunLoopGetMain(), self.tapSource, kCFRunLoopCommonModes);
            CFRelease(self.tapSource);
            self.tapSource = NULL;
        }
        CFRelease(self.shortcutTap);
        self.shortcutTap = NULL;
        self.shortcutKeys = 0;
    }
    if (self.lockedPointer) {
        CGAssociateMouseAndMouseCursorPosition(true);
        [NSCursor unhide];
        self.lockedPointer = NO;
    }
}

- (void)endControl {
    [self restoreDevices];
    if (!self.controlFinished) return;
    if (self.localMonitor) [NSEvent removeMonitor:self.localMonitor];
    self.localMonitor = nil;
    [NSNotificationCenter.defaultCenter removeObserver:self name:NSWindowDidResignKeyNotification object:nil];
    [NSNotificationCenter.defaultCenter removeObserver:self name:NSApplicationDidResignActiveNotification object:nil];
    self.window.acceptsMouseMovedEvents = self.priorMoved;
    [self.lease invalidate];
    self.lease = nil;
    self.modifiers = 0;
    pv_input_send(self.port, 6, 0, 0, 0);
    void (^finished)(void) = self.controlFinished;
    self.controlFinished = nil;
    finished();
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
            value = pv_mapped_scan(event.keyCode, self.windowsKeys);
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
            if (self.lockedPointer) {
                if (event.type == NSEventTypeMouseMoved || event.type == NSEventTypeLeftMouseDragged ||
                    event.type == NSEventTypeRightMouseDragged || event.type == NSEventTypeOtherMouseDragged) {
                    double fx = self.fractionX, fy = self.fractionY;
                    self.totalX = pv_motion(self.totalX, event.deltaX, &fx);
                    self.totalY = pv_motion(self.totalY, event.deltaY, &fy);
                    self.fractionX = fx;
                    self.fractionY = fy;
                }
                x = self.totalX;
                y = self.totalY;
            } else {
                NSPoint p = [self convertPoint:event.locationInWindow fromView:nil];
                double aspect = self.decoder.videoAspect;
                NSRect bounds = self.bounds;
                if (!pv_point(p.x - NSMinX(bounds), p.y - NSMinY(bounds), NSWidth(bounds),
                              NSHeight(bounds), aspect, self.isFlipped, &x, &y)) {
                    if (event.type == NSEventTypeMouseMoved) return event;
                    [self endControl];
                    return event;
                }
            }
            switch (event.type) {
                case NSEventTypeScrollWheel:
                    op = 5;
                    value = pv_scroll(event.scrollingDeltaY, event.hasPreciseScrollingDeltas);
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
                if (self.lockedPointer) op = op == 3 ? 9 : 10;
            } else if (self.lockedPointer && op == 0) {
                op = 11;
            }
        }
    }
    if (!pv_input_send(self.port, op, value, x, y)) [self endControl];
    return nil;
}

- (BOOL)hasPresentedFrame { return self.decoder.hasPresentedFrame; }
- (uint8_t)inputStatus { return pv_input_status(self.port); }
- (BOOL)controlReady { return pv_control_ready(self.port); }
- (void)refreshVideo { pv_refresh_video(self.port); }

- (BOOL)beginControl:(void (^)(void))finished {
    NSEventModifierFlags held = NSEventModifierFlagCommand | NSEventModifierFlagOption |
        NSEventModifierFlagControl | NSEventModifierFlagShift;
    self.controlError = @"Start win-host control, wait for video and release modifier keys.";
    if ((NSEvent.modifierFlags & held) || self.localMonitor || !self.window.isKeyWindow || !self.hasPresentedFrame ||
        !NSApp.isActive) return NO;
    if (self.relativeMouse && !pv_cursor_ready(self.port)) {
        self.controlError = @"Waiting for Windows cursor support. Update win-host or turn off Lock pointer.";
        return NO;
    }
    if (self.forwardShortcuts) {
        self.shortcutTap = CGEventTapCreate(kCGSessionEventTap, kCGHeadInsertEventTap,
            kCGEventTapOptionDefault, CGEventMaskBit(kCGEventKeyDown) | CGEventMaskBit(kCGEventKeyUp),
            shortcut, (__bridge void *)self);
        if (self.shortcutTap)
            self.tapSource = CFMachPortCreateRunLoopSource(NULL, self.shortcutTap, 0);
        if (!self.tapSource) {
            [self restoreDevices];
            if (![PVViewer requestAccessibility]) {
                self.controlError = @"Allow P2P Viewer in Privacy & Security > Accessibility, then retry control.";
            } else {
                self.controlError = @"Shortcut capture failed. Turn off shortcut forwarding and retry control.";
            }
            return NO;
        }
        CFRunLoopAddSource(CFRunLoopGetMain(), self.tapSource, kCFRunLoopCommonModes);
    }
    self.totalX = self.totalY = 0;
    self.fractionX = self.fractionY = 0;
    if (self.relativeMouse) {
        if (CGAssociateMouseAndMouseCursorPosition(false) != kCGErrorSuccess) {
            [self restoreDevices];
            self.controlError = @"Cannot lock the pointer. Try absolute mode.";
            return NO;
        }
        self.lockedPointer = YES;
        [NSCursor hide];
    }
    if (!pv_input_send(self.port, self.lockedPointer ? 8 : 7, 0, 0, 0)) {
        [self restoreDevices];
        if (self.relativeMouse) self.controlError = @"Relative mode requires a current win-host control session.";
        return NO;
    }
    self.controlFinished = finished;
    self.priorMoved = self.window.acceptsMouseMovedEvents;
    self.window.acceptsMouseMovedEvents = YES;
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(lostFocus:)
        name:NSWindowDidResignKeyNotification object:self.window];
    [NSNotificationCenter.defaultCenter addObserver:self selector:@selector(lostFocus:)
        name:NSApplicationDidResignActiveNotification object:NSApp];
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
    if (!self.localMonitor) {
        self.controlError = @"Could not monitor keyboard and pointer events. Try control again.";
        [self endControl];
        return NO;
    }
    self.lease = [NSTimer timerWithTimeInterval:0.4 repeats:YES block:^(NSTimer *timer) {
        PVViewer *viewer = weak;
        if (!viewer.window.isKeyWindow || !NSApp.isActive || (viewer.lockedPointer && !pv_cursor_ready(viewer.port)) || !pv_input_send(viewer.port, viewer.lockedPointer ? 8 : 7, 0, viewer.totalX, viewer.totalY))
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
