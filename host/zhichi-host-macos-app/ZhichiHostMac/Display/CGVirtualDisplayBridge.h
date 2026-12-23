#import <CoreGraphics/CoreGraphics.h>
#import <Foundation/Foundation.h>

NS_ASSUME_NONNULL_BEGIN

/// Safe runtime bridge to Apple CoreGraphics' built-in CGVirtualDisplay classes.
/// Uses NSClassFromString so linking never depends on private SDK TBD symbols.
@interface ZhichiVirtualDisplayHandle : NSObject

@property (nonatomic, readonly) CGDirectDisplayID displayID;
@property (nonatomic, readonly) NSUInteger pixelWidth;
@property (nonatomic, readonly) NSUInteger pixelHeight;
@property (nonatomic, readonly) double refreshRate;
@property (nonatomic, readonly) BOOL hiDPI;

/// Creates and activates a virtual display with the requested physical pixel dimensions.
/// When `hiDPI` is YES, registers a 2x Retina logical mode (pixelWidth/2 x pixelHeight/2)
/// so macOS renders crisp HiDPI typography at exact pixelWidth x pixelHeight output.
- (nullable instancetype)initWithName:(NSString *)name
                           pixelWidth:(NSUInteger)pixelWidth
                          pixelHeight:(NSUInteger)pixelHeight
                          refreshRate:(double)refreshRate
                                hiDPI:(BOOL)hiDPI
                                error:(NSError * _Nullable * _Nullable)error;

/// Updates resolution / HiDPI on an existing virtual display without tearing it down.
- (BOOL)applyPixelWidth:(NSUInteger)pixelWidth
            pixelHeight:(NSUInteger)pixelHeight
            refreshRate:(double)refreshRate
                  hiDPI:(BOOL)hiDPI
                  error:(NSError * _Nullable * _Nullable)error;

/// Releases the underlying CGVirtualDisplay immediately.
- (void)invalidate;

@end

NS_ASSUME_NONNULL_END
