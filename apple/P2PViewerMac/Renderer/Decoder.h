#import <Foundation/Foundation.h>
#import <QuartzCore/CAMetalLayer.h>

#import "core_ffi.h"
@interface PVDecoder : NSObject
@property(atomic, readonly) double videoAspect;
@property(nonatomic, readonly) BOOL hasPresentedFrame;
@property(nonatomic, readonly) NSString *failure;
- (instancetype)initWithLayer:(CAMetalLayer *)layer;
// Consumes the Rust allocation in all cases. Called only by the receive thread.
- (BOOL)consume:(const uint8_t *)data length:(size_t)length flags:(uint8_t)flags frameID:(uint32_t)frameID;
- (BOOL)updateCursor:(const PvCursor *)cursor;
- (NSString *)statistics;
@property(nonatomic, readonly) NSString *sessionSummary;
- (void)beginTrial;
- (NSString *)finishTrial;
@end
