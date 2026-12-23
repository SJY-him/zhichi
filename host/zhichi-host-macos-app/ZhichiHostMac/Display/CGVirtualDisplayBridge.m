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
    NSUInteger _maxPixelsWide;
    NSUInteger _maxPixelsHigh;
    double _refreshRate;
    BOOL _hiDPI;
}

@synthesize displayID = _displayID;
@synthesize pixelWidth = _pixelWidth;
@synthesize pixelHeight = _pixelHeight;
@synthesize refreshRate = _refreshRate;
@synthesize hiDPI = _hiDPI;

static void AddUniqueMode(NSMutableArray *modes,
                          NSMutableSet<NSString *> *seen,
                          Class modeCls,
                          NSUInteger w,
                          NSUInteger h,
                          double rate,
                          NSUInteger maxW,
                          NSUInteger maxH) {
    if (w < 640 || h < 480 || w > maxW || h > maxH) {
        return;
    }
    NSString *key = [NSString stringWithFormat:@"%lux%lu@%.0f", (unsigned long)w, (unsigned long)h, rate];
    if ([seen containsObject:key]) {
        return;
    }
    id mode = [(id<ZCCGVirtualDisplayMode>)[modeCls alloc] initWithWidth:w
                                                                  height:h
                                                             refreshRate:rate];
    if (mode) {
        [seen addObject:key];
        [modes addObject:mode];
    }
}

static void AddHiDPIPair(NSMutableArray *modes,
                         NSMutableSet<NSString *> *seen,
                         Class modeCls,
                         NSUInteger logicalW,
                         NSUInteger logicalH,
                         double rate,
                         NSUInteger maxW,
                         NSUInteger maxH) {
    NSUInteger lw = logicalW & ~(NSUInteger)1;
    NSUInteger lh = logicalH & ~(NSUInteger)1;
    NSUInteger pw = lw * 2;
    NSUInteger ph = lh * 2;
    if (pw > maxW || ph > maxH) {
        return;
    }
    // Register both the 2x backing pixel size and 1x logical size so CoreGraphics
    // exposes a true 2x Retina HiDPI mode for (lw x lh) rather than blurry 1x scaling.
    AddUniqueMode(modes, seen, modeCls, pw, ph, rate, maxW, maxH);
    AddUniqueMode(modes, seen, modeCls, lw, lh, rate, maxW, maxH);
    if (rate > 60.5) {
        AddUniqueMode(modes, seen, modeCls, pw, ph, 60.0, maxW, maxH);
        AddUniqueMode(modes, seen, modeCls, lw, lh, 60.0, maxW, maxH);
    }
}

static void RecommendedDefaultLogicalSize(NSUInteger pixelWidth,
                                          NSUInteger pixelHeight,
                                          BOOL hiDPI,
                                          NSUInteger *outLogicalW,
                                          NSUInteger *outLogicalH) {
    if (!hiDPI) {
        *outLogicalW = pixelWidth;
        *outLogicalH = pixelHeight;
        return;
    }
    if (pixelWidth == 2560 && pixelHeight == 1600) {
        // 1680x1050 @2x (3360x2100 -> downsampled to 2560x1600): sharp Retina + spacious workspace.
        *outLogicalW = 1680;
        *outLogicalH = 1050;
        return;
    }
    if (pixelWidth == 2560 && pixelHeight == 1440) {
        *outLogicalW = 1600;
        *outLogicalH = 900;
        return;
    }
    *outLogicalW = pixelWidth / 2;
    *outLogicalH = pixelHeight / 2;
}

static id MakeSettings(NSUInteger pixelWidth,
                       NSUInteger pixelHeight,
                       double refreshRate,
                       BOOL hiDPI,
                       NSUInteger maxW,
                       NSUInteger maxH) {
    Class modeCls = NSClassFromString(@"CGVirtualDisplayMode");
    Class settingsCls = NSClassFromString(@"CGVirtualDisplaySettings");
    if (!modeCls || !settingsCls) {
        return nil;
    }

    NSMutableArray *modes = [NSMutableArray array];
    NSMutableSet<NSString *> *seen = [NSMutableSet set];
    double rate = refreshRate > 1.0 ? refreshRate : 60.0;

    if (hiDPI && pixelWidth >= 1280 && pixelHeight >= 720) {
        NSUInteger defW = 0, defH = 0;
        RecommendedDefaultLogicalSize(pixelWidth, pixelHeight, YES, &defW, &defH);
        AddHiDPIPair(modes, seen, modeCls, defW, defH, rate, maxW, maxH);

        if (pixelWidth == 2560 && pixelHeight == 1600) {
            // Complete 16:10 Retina HiDPI ladder (all rendered at true 2x and cleanly downsampled to 2560x1600)
            const NSUInteger ladder[][2] = {
                {1920, 1200}, // 2x = 3840x2400
                {1728, 1080}, // 2x = 3456x2160 (MacBook Pro 16" native)
                {1680, 1050}, // 2x = 3360x2100
                {1600, 1000}, // 2x = 3200x2000
                {1440,  900}, // 2x = 2880x1800
                {1280,  800}, // 2x = 2560x1600
            };
            for (size_t i = 0; i < sizeof(ladder) / sizeof(ladder[0]); i++) {
                AddHiDPIPair(modes, seen, modeCls, ladder[i][0], ladder[i][1], rate, maxW, maxH);
            }
        } else if (pixelWidth == 2560 && pixelHeight == 1440) {
            // Complete 16:9 2K Retina HiDPI ladder
            const NSUInteger ladder[][2] = {
                {1920, 1080}, // 2x = 3840x2160
                {1792, 1008}, // 2x = 3584x2016
                {1600,  900}, // 2x = 3200x1800
                {1440,  810}, // 2x = 2880x1620
                {1280,  720}, // 2x = 2560x1440
            };
            for (size_t i = 0; i < sizeof(ladder) / sizeof(ladder[0]); i++) {
                AddHiDPIPair(modes, seen, modeCls, ladder[i][0], ladder[i][1], rate, maxW, maxH);
            }
        } else {
            // Generic aspect-preserving HiDPI ladder for iPad Air / 3K / 4K / custom displays
            const double factors[] = {0.75, 0.675, 0.65625, 0.625, 0.5625, 0.50};
            for (size_t i = 0; i < sizeof(factors) / sizeof(factors[0]); i++) {
                NSUInteger lw = ((NSUInteger)llround((double)pixelWidth * factors[i])) & ~(NSUInteger)1;
                NSUInteger lh = ((NSUInteger)llround((double)pixelHeight * factors[i])) & ~(NSUInteger)1;
                AddHiDPIPair(modes, seen, modeCls, lw, lh, rate, maxW, maxH);
            }
        }
    }

    // Always include native 1x resolution as well
    AddUniqueMode(modes, seen, modeCls, pixelWidth, pixelHeight, rate, maxW, maxH);
    if (rate > 60.5) {
        AddUniqueMode(modes, seen, modeCls, pixelWidth, pixelHeight, 60.0, maxW, maxH);
    }

    id<ZCCGVirtualDisplaySettings> settings = [[settingsCls alloc] init];
    settings.hiDPI = hiDPI ? 1 : 0;
    settings.modes = modes;
    return settings;
}

static void SelectBestDisplayMode(CGDirectDisplayID displayID,
                                  NSUInteger targetPixelW,
                                  NSUInteger targetPixelH,
                                  double targetRefreshRate,
                                  BOOL wantHiDPI) {
    if (displayID == kCGNullDirectDisplay) {
        return;
    }
    NSDictionary *opts = @{ (__bridge NSString *)kCGDisplayShowDuplicateLowResolutionModes : @YES };
    CFArrayRef modes = CGDisplayCopyAllDisplayModes(displayID, (__bridge CFDictionaryRef)opts);
    if (!modes) {
        return;
    }

    NSUInteger targetLogicalW = 0, targetLogicalH = 0;
    RecommendedDefaultLogicalSize(targetPixelW, targetPixelH, wantHiDPI, &targetLogicalW, &targetLogicalH);
    NSUInteger desiredBackingW = wantHiDPI ? (targetLogicalW * 2) : targetPixelW;
    NSUInteger desiredBackingH = wantHiDPI ? (targetLogicalH * 2) : targetPixelH;

    CGDisplayModeRef exactMode = NULL;
    double exactRate = -1.0;
    CGDisplayModeRef fallbackHiDPI = NULL;
    double fallbackHiDPIRate = -1.0;
    CGDisplayModeRef fallbackNative = NULL;
    double fallbackNativeRate = -1.0;

    CFIndex count = CFArrayGetCount(modes);
    for (CFIndex i = 0; i < count; i++) {
        CGDisplayModeRef m = (CGDisplayModeRef)CFArrayGetValueAtIndex(modes, i);
        size_t pw = CGDisplayModeGetPixelWidth(m);
        size_t ph = CGDisplayModeGetPixelHeight(m);
        size_t lw = CGDisplayModeGetWidth(m);
        size_t lh = CGDisplayModeGetHeight(m);
        double rate = CGDisplayModeGetRefreshRate(m);
        double score = (targetRefreshRate > 60.5 && rate > 0.0) ? -fabs(rate - targetRefreshRate) : rate;

        if (pw == desiredBackingW && ph == desiredBackingH && lw == targetLogicalW && lh == targetLogicalH) {
            if (!exactMode || score > exactRate) {
                exactMode = m;
                exactRate = score;
            }
        }
        if (wantHiDPI && pw == targetPixelW && ph == targetPixelH && lw == targetPixelW / 2 && lh == targetPixelH / 2) {
            if (!fallbackHiDPI || score > fallbackHiDPIRate) {
                fallbackHiDPI = m;
                fallbackHiDPIRate = score;
            }
        }
        if (pw == targetPixelW && ph == targetPixelH) {
            if (!fallbackNative || score > fallbackNativeRate) {
                fallbackNative = m;
                fallbackNativeRate = score;
            }
        }
    }

    CGDisplayModeRef chosen = exactMode ?: (fallbackHiDPI ?: fallbackNative);
    if (chosen) {
        CGDisplaySetDisplayMode(displayID, chosen, NULL);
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

    // Reserve up to 5120x3200 (or 6016x3384 for 4K) so 1920x1200@2x (3840x2400) and
    // 1728x1080@2x / 1680x1050@2x can all run as genuine 2x Retina HiDPI modes.
    unsigned int maxW = (unsigned int)MIN((NSUInteger)6016, MAX((NSUInteger)5120, pixelWidth * 2));
    unsigned int maxH = (unsigned int)MIN((NSUInteger)3384, MAX((NSUInteger)3200, pixelHeight * 2));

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

    id settings = MakeSettings(pixelWidth, pixelHeight, refreshRate, hiDPI, maxW, maxH);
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
    _maxPixelsWide = maxW;
    _maxPixelsHigh = maxH;
    _refreshRate = refreshRate > 1.0 ? refreshRate : 60.0;
    _hiDPI = hiDPI;

    SelectBestDisplayMode(_displayID, pixelWidth, pixelHeight, _refreshRate, hiDPI);
    return self;
}

- (BOOL)applyPixelWidth:(NSUInteger)pixelWidth
            pixelHeight:(NSUInteger)pixelHeight
            refreshRate:(double)refreshRate
                  hiDPI:(BOOL)hiDPI
                  error:(NSError * _Nullable * _Nullable)error {
    if (!_display || pixelWidth > _maxPixelsWide || pixelHeight > _maxPixelsHigh) {
        if (error) {
            *error = [NSError errorWithDomain:@"ZhichiHostMac"
                                         code:-13
                                     userInfo:@{ NSLocalizedDescriptionKey : @"需要重建虚拟显示器" }];
        }
        return NO;
    }
    id settings = MakeSettings(pixelWidth, pixelHeight, refreshRate, hiDPI, _maxPixelsWide, _maxPixelsHigh);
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
    _refreshRate = refreshRate > 1.0 ? refreshRate : 60.0;
    _hiDPI = hiDPI;
    SelectBestDisplayMode(_displayID, pixelWidth, pixelHeight, _refreshRate, hiDPI);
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
