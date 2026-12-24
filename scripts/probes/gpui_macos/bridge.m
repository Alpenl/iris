// macOS-only measurement helpers. All UI calls are on the main thread.
// AccessKit and Core Graphics access only this process's test window.
#import <AppKit/AppKit.h>
#include <dlfcn.h>

#include <sys/resource.h>
#include <unistd.h>

static __weak NSView *surface;
static __weak NSWindow *host;
void bind_window(void *view) {
    host = ((__bridge NSView *)view).window;
    surface = (__bridge NSView *)view;
}

double cpu_ms(void) {
    struct rusage r;
    getrusage(RUSAGE_SELF, &r);
    return (r.ru_utime.tv_sec + r.ru_stime.tv_sec) * 1000.0
        + (r.ru_utime.tv_usec + r.ru_stime.tv_usec) / 1000.0;
}

static id slider(id node, int depth) {
    if (!node || depth > 12) return nil;
    if ([[node accessibilityRole] isEqual:NSAccessibilitySliderRole]) return node;
    for (id child in [node accessibilityChildren]) {
        id match = slider(child, depth + 1);
        if (match) return match;
    }
    return nil;
}

static id retainedSlider;
int ax_probe(int action) {
    @autoreleasepool {
        id node = action == 3 ? retainedSlider : slider(host.contentView, 0);
        if (!node) return -1;
        if (action == 2) retainedSlider = node;
        if (action == 3) retainedSlider = nil;
        NSNumber *value = [node accessibilityValue];
        NSString *name = [node accessibilityLabel] ?: [node accessibilityTitle];
        fprintf(stderr, "AX role=%s name=%s value=%s min=%s max=%s enabled=%d focused=%d\n",
                [[node accessibilityRole] UTF8String], [name UTF8String] ?: "-",
                [value.description UTF8String] ?: "-", [[[node accessibilityMinValue] description] UTF8String] ?: "-",
                [[[node accessibilityMaxValue] description] UTF8String] ?: "-",
                [node isAccessibilityEnabled], [node isAccessibilityFocused]);
        if (action != 3 && (![name isEqualToString:@"播放位置"] ||
            [[node accessibilityMinValue] intValue] != 0 ||
            [[node accessibilityMaxValue] intValue] != 240 || ![node isAccessibilityEnabled])) return -2;
        if (action == 1 || action == 3) return [node accessibilityPerformIncrement];
        if (action == -1) return [node accessibilityPerformDecrement];
        return [value intValue];
    }
}

typedef struct {
    int red, blue, green, yellow;
    int x, y;
} Counts;

static int analyze(CGImageRef image, Counts *out) {
    if (!image) return -1;
    size_t w = CGImageGetWidth(image), h = CGImageGetHeight(image);
    CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef ctx = CGBitmapContextCreate(NULL, w, h, 8, w*4, space,
                                           kCGImageAlphaPremultipliedLast | kCGBitmapByteOrder32Big);
    CGColorSpaceRelease(space);
    if (!ctx) return -2;
    CGContextDrawImage(ctx, CGRectMake(0,0,w,h), image);
    const uint8_t *pixels = CGBitmapContextGetData(ctx);
    Counts result = {0};
    // Only the GPUIView content, excluding the system title bar and traffic lights.
    double scale = (double)w / host.frame.size.width;
    size_t rows = MIN(h, (size_t)lround(surface.bounds.size.height * scale));
    // A scaled or cropped window snapshot cannot be compared to native pixel areas.
    static size_t lastWidth, lastHeight, lastRows;
    if (lastWidth != w || lastHeight != h || lastRows != rows) {
        fprintf(stderr, "capture=%zux%zu rows=%zu window=%.0fx%.0f content=%.0fx%.0f scale=%.1f\n",
            w, h, rows, host.frame.size.width, host.frame.size.height,
            surface.bounds.size.width, surface.bounds.size.height, host.backingScaleFactor);
        lastWidth=w; lastHeight=h; lastRows=rows;
    }
    if (fabs(scale - host.backingScaleFactor) > 0.01 ||
        fabs((double)h - host.frame.size.height*host.backingScaleFactor) > 1) {
        CGContextRelease(ctx);
        return -4;
    }
    for (size_t i = (h - rows) * w; i < w*h; ++i) {
        int r=pixels[4*i], g=pixels[4*i+1], b=pixels[4*i+2];
        if (r>180 && g<75 && b<75) result.red++;
        if (b>180 && g<75 && r<75) result.blue++;
        if (g>180 && r<75 && b<75) result.green++;
        if (r>180 && g>180 && b<75) {
            result.yellow++;
            result.x += i % w;
            result.y += i / w;
        }
    }
    if (result.yellow) { result.x /= result.yellow; result.y /= result.yellow; }
    CGContextRelease(ctx);
    *out = result;
    return 1;
}

// The current-process ScreenCaptureKit call returned -3811 when occluded.
// This macOS-only probe samples its own window and never saves a screenshot.
int sample_window(Counts *out) {
    typedef CGImageRef (*Capture)(CGRect, CGWindowListOption, CGWindowID, CGWindowImageOption);
    Capture capture = (Capture)dlsym(RTLD_DEFAULT, "CGWindowListCreateImage");
    if (!capture || !host || host.windowNumber <= 0) return -3;
    CGImageRef img=capture(CGRectNull, kCGWindowListOptionIncludingWindow, (CGWindowID)host.windowNumber, kCGWindowImageBoundsIgnoreFraming);
    int result = analyze(img, out);
    if(img) CGImageRelease(img);
    return result;
}
int visible(void) {return (host.occlusionState & NSWindowOcclusionStateVisible)!=0;}
void tick(void) {
    [surface.layer setNeedsDisplay];
    [surface.layer displayIfNeeded];
}

// Dispatch only to the lab window, without changing the system pointer.
void click_local(double x, double y) {
    NSPoint p = NSMakePoint(x, surface.isFlipped ? y : surface.bounds.size.height-y);
    p = [surface convertPoint:p toView:nil];
    for (int phase=0;phase<2;phase++) {
        NSEvent *event = [NSEvent mouseEventWithType:phase ? NSEventTypeLeftMouseUp : NSEventTypeLeftMouseDown
            location:p modifierFlags:0 timestamp:NSProcessInfo.processInfo.systemUptime
            windowNumber:host.windowNumber context:nil eventNumber:0 clickCount:1 pressure:1];
        [host sendEvent:event];
    }
}
