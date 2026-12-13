#import <AppKit/AppKit.h>

NS_ASSUME_NONNULL_BEGIN

// All notifications arrive on the main queue. Each view represents one connection.
NS_SWIFT_UI_ACTOR
@interface PVViewer : NSView
+ (BOOL)requestAccessibility NS_SWIFT_NAME(requestAccessibility());
+ (void)scan:(void (^)(NSArray<NSString *> *, NSString * _Nullable))completion;
- (void)start:(NSString *)address
    challenge:(void (^)(NSString *, BOOL))challenge
       paired:(void (^)(void))paired
        stats:(void (^)(NSString *))stats
        ended:(void (^)(NSString *))ended;
- (void)submit:(NSString *)digits;
@property(nonatomic) BOOL synchronizedDisplay;
@property(nonatomic) BOOL highRefresh;
@property(nonatomic, readonly) NSString *sessionSummary;
- (void)beginTrial;
- (NSString *)finishTrial;
@property(nonatomic, readonly) BOOL hasPresentedFrame;
@property(nonatomic, readonly) BOOL controlReady;
@property(nonatomic, readonly) uint8_t inputStatus;
- (void)refreshVideo;
@property(nonatomic) BOOL relativeMouse;
@property(nonatomic) BOOL windowsKeys;
@property(nonatomic) BOOL forwardShortcuts;
@property(nonatomic, readonly) NSString *controlError;
- (BOOL)beginControl:(void (^)(void))finished NS_SWIFT_NAME(beginControl(_:));
- (void)stop;
@end

NS_ASSUME_NONNULL_END
