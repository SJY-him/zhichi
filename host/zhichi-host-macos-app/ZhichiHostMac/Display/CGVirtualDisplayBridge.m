#import "CGVirtualDisplayBridge.h"

@protocol ZCCGVirtualDisplayMode <NSObject>
- (instancetype)initWithWidth:(NSUInteger)width
                       height:(NSUInteger)height
                  refreshRate:(double)refreshRate;
@end

@protocol ZCCGVirtualDisplaySettings <NSObject>
@property (nonatomic) unsigned int hiDPI;
@property (nonatomic, copy) NSArray *modes;
@end

@protocol ZCCGVirtualDisplayDescriptor <NSObject>
@property (nonatomic, copy) NSString *name;
@property (nonatomic) unsigned int vendorID;
@property (nonatomic) unsigned int productID;
@property (nonatomic) unsigned int serialNum;
@property (nonatomic) unsigned int maxPixelsWide;
@property (nonatomic) unsigned int maxPixelsHigh;
@property (nonatomic) CGSize sizeInMillimeters;
@property (nonatomic) CGPoint redPrimary;
@property (nonatomic) CGPoint greenPrimary;
@property (nonatomic) CGPoint bluePrimary;
@property (nonatomic) CGPoint whitePoint;
@property (nonatomic, strong) dispatch_queue_t queue;
@property (nonatomic, copy, nullable) void (^terminationHandler)(id display, id error);
@end

@protocol ZCCGVirtualDisplay <NSObject>
@property (nonatomic, readonly) CGDirectDisplayID displayID;
- (nullable instancetype)initWithDescriptor:(id)descriptor;
- (BOOL)applySettings:(id)settings;
@end

@implementation ZhichiVirtualDisplayHandle {
    id<ZCCGVirtualDisplay> _display;
    CGDirectDisplayID _displayID;
    NSUInteger _pixelWidth;
    NSUInteger _pixelHeight;
    BOOL _hiDPI;
}

@synthesize displayID = _displayID;
@synthesize pixelWidth = _pixelWidth;
@synthesize pixelHeight = _pixelHeight;
@synthesize hiDPI = _hiDPI;

static id MakeSettings(NSUInteger pixelWidth, NSUInteger pixelHeight, double refreshRate, BOOL hiDPI) {
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!modeCls || !settingsCls) {
        return nil;
    }

    NSMutableArray *modes = [NSMutableArray array];
    double rate = refreshRate > 1.0 ? refreshRate : 60.0;

    if (hiDPI && pixelWidth >= 1280 && pixelHeight >= 720) {
        NSUInteger logicalW = pixelWidth / 2;
        NSUInteger logicalH = pixelHeight / 2;
        id retinaMode = [(id<ZCCGVirtualDisplayMode>)[modeCls alloc] initWithWidth:logicalW
                                                                            height:logicalH
                                                                       refreshRate:rate];
        if (retinaMode) {
            [modes addObject:retinaMode];
        }
    }

    id nativeMode = [(id<ZCCGVirtualDisplayMode>)[modeCls alloc] initWithWidth:pixelWidth
                                                                        height:pixelHeight
                                                                   refreshRate:rate];
    if (nativeMode) {
        [modes addObject:nativeMode];
    }

    id<ZCCGVirtualDisplaySettings> settings = [[settingsCls alloc] init];
    settings.hiDPI = hiDPI ? 1 : 0;
    settings.modes = modes;
    return settings;
}

static void SelectBestDisplayMode(CGDirectDisplayID displayID, NSUInteger targetPixelW, NSUInteger targetPixelH, BOOL wantHiDPI) {
    if (displayID == kCGNullDirectDisplay) {
        return;
    }
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes : @YES };
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(displayID, (__bridge CFDictionaryRef)opts);
    if (!modes) {
        return;
    }

    CGDisplayModeRef bestMode = NULL;
    NSUInteger targetLogicalW = wantHiDPI ? (targetPixelW / 2) : targetPixelW;
    NSUInteger targetLogicalH = wantHiDPI ? (targetPixelH / 2) : targetPixelH;

    CFIndex count = CFArrayGetCount(modes);
    for (CFIndex i = 0; i < count; i++) {
        CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        size_t pw = CGDisplayModeGetPixelWidth(m);
        size_t ph = CGDisplayModeGetPixelHeight(m);
        size_t lw = CGDisplayModeGetWidth(m);
        size_t lh = CGDisplayModeGetHeight(m);

        if (pw == targetPixelW && ph == targetPixelH && lw == targetLogicalW && lh == targetLogicalH) {
            bestMode = m;
            break;
        }
        if (!bestMode && pw == targetPixelW && ph == targetPixelH) {
            bestMode = m;
        }
    }

    if (bestMode) {
        CGDisplaySetDisplayMode(displayID, bestMode, NULL);
    }
    CFRelease(modes);
}

- (nullable instancetype)initWithName:(NSString *)name
                           pixelWidth:(NSUInteger)pixelWidth
                          pixelHeight:(NSUInteger)pixelHeight
                          refreshRate:(double)refreshRate
                                hiDPI:(BOOL)hiDPI
                                error:(NSError * _Nullable * _Nullable)error {
    self = [super init];
    if (!self) {
        return nil;
    }

    Class descCls = NSClassFromString(@"CGVirtualDisplayDescriptor");
    Class displayCls = NSClassFromString(@"CGVirtualDisplay");
    if (!descCls || !displayCls) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-10
                                     userInfo:@{ NSLocalizedDescriptionKey : @"当前系统不支持 CGVirtualDisplay" }];
        }
        return nil;
    }

    // Reserve 3840x2400 max pixel canvas so resolution switches can happen live in-place.
    unsigned int maxW = (unsigned int)MAX((NSUInteger)3840, pixelWidth);
    unsigned int maxH = (unsigned int)MAX((NSUInteger)2400, pixelHeight);

    id<ZCCGVirtualDisplayDescriptor> desc = [[descCls alloc] init];
    desc.name = name.length > 0 ? name : @"Zhichi Virtual Display";
    desc.vendorID = 0x5A43;
    desc.productID = 0x0001;
    desc.serialNum = 0x0001;
    desc.maxPixelsWide = maxW;
    desc.maxPixelsHigh = maxH;
    // Physical size around ~200 PPI to encourage macOS HiDPI Retina scaling.
    desc.sizeInMillimeters = CGSizeMake((CGFloat)pixelWidth / 200.0 * 25.4,
                                        (CGFloat)pixelHeight / 200.0 * 25.4);
    // Standard Rec.709 / sRGB chromaticity primaries
    desc.redPrimary = CGPointMake(0.64, 0.33);
    desc.greenPrimary = CGPointMake(0.30, 0.60);
    desc.bluePrimary = CGPointMake(0.15, 0.06);
    desc.whitePoint = CGPointMake(0.3127, 0.3290);
    desc.queue = dispatch_get_main_queue();

    id<ZCCGVirtualDisplay> display = [(id<ZCCGVirtualDisplay>)[displayCls alloc] initWithDescriptor:desc];
    if (!display || display.displayID == kCGNullDirectDisplay) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-11
                                     userInfo:@{ NSLocalizedDescriptionKey : @"创建虚拟显示器失败" }];
        }
        return nil;
    }

    id settings = MakeSettings(pixelWidth, pixelHeight, refreshRate, hiDPI);
    if (!settings || ![display applySettings:settings]) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-12
                                     userInfo:@{ NSLocalizedDescriptionKey : @"应用虚拟显示器分辨率失败" }];
        }
        return nil;
    }

    _display = display;
    _displayID = display.displayID;
    _pixelWidth = pixelWidth;
    _pixelHeight = pixelHeight;
    _hiDPI = hiDPI;

    SelectBestDisplayMode(_displayID, pixelWidth, pixelHeight, hiDPI);
    return self;
}

- (BOOL)applyPixelWidth:(NSUInteger)pixelWidth
            pixelHeight:(NSUInteger)pixelHeight
            refreshRate:(double)refreshRate
                  hiDPI:(BOOL)hiDPI
                  error:(NSError * _Nullable * _Nullable)error {
    if (!_display) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-13
                                     userInfo:@{ NSLocalizedDescriptionKey : @"虚拟显示器未初始化" }];
        }
        return NO;
    }
    id settings = MakeSettings(pixelWidth, pixelHeight, refreshRate, hiDPI);
    if (!settings || ![_display applySettings:settings]) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-14
                                     userInfo:@{ NSLocalizedDescriptionKey : @"更新虚拟显示器分辨率失败" }];
        }
        return NO;
    }
    _pixelWidth = pixelWidth;
    _pixelHeight = pixelHeight;
    _hiDPI = hiDPI;
    SelectBestDisplayMode(_displayID, pixelWidth, pixelHeight, hiDPI);
    return YES;
}

- (void)invalidate {
    _display = nil;
    _displayID = kCGNullDirectDisplay;
}

- (void)dealloc {
    [self invalidate];
}

@end
