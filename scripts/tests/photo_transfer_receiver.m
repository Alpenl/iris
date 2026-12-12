// Independent AppKit receiver for synthetic devtools tests. This program
// accepts a UUID only, never a pasteboard name. No NSApplication or window.
#import <AppKit/AppKit.h>

static void check(BOOL passed) {
    if (!passed) exit(1);
}

static void image(NSPasteboard *board) {
    check(board.pasteboardItems.count == 1 &&
          [board.pasteboardItems.firstObject.types isEqual:@[NSPasteboardTypePNG]]);
    NSArray<NSImage *> *images = [board readObjectsForClasses:@[NSImage.class] options:@{}];
    check(images.count == 1);
    CGImageRef pixels = [images.firstObject CGImageForProposedRect:NULL context:nil hints:nil];
    check(pixels && CGImageGetWidth(pixels) == 2 && CGImageGetHeight(pixels) == 3);
    uint8_t rgba[24] = {0};
    CGColorSpaceRef cs = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
    CGContextRef ctx = CGBitmapContextCreate(rgba, 2, 3, 8, 8, cs,
                                              (CGBitmapInfo)kCGImageAlphaPremultipliedLast);
    check(ctx != NULL);
    CGContextDrawImage(ctx, CGRectMake(0, 0, 2, 3), pixels);
    CGContextRelease(ctx);
    CGColorSpaceRelease(cs);
    const uint8_t expected[] = {128,128,0,128, 255,0,0,255, 0,0,0,0,
                                0,255,0,255, 0,255,255,255, 0,0,255,255};
    for (NSUInteger i = 0; i < sizeof(expected); ++i)
        check(abs(rgba[i] - expected[i]) <= 1);
    // The parent independently checks the original straight RGBA and PNG chunks.
    NSData *png = [board dataForType:NSPasteboardTypePNG];
    check(png.length > 0 && png.length < 131072);
    check(fwrite(png.bytes, 1, png.length, stdout) == png.length);
}

static void file(NSPasteboard *board, NSString *expected) {
    check(board.pasteboardItems.count == 1 &&
          [board.pasteboardItems.firstObject.types isEqual:@[NSPasteboardTypeFileURL]]);
    NSArray<NSURL *> *urls = [board readObjectsForClasses:@[NSURL.class]
                                options:@{NSPasteboardURLReadingFileURLsOnlyKey:@YES}];
    NSURL *url = urls.firstObject;
    check(urls.count == 1 && url.isFileURL && !url.query && !url.fragment && !url.host.length);
    check([url.path isEqualToString:expected]);
    printf("%lu\n", (unsigned long)urls.count);
}

int main(int argc, char **argv) {
    @autoreleasepool {
        check(argc == 4);
        NSString *op = @(argv[1]);
        NSUUID *token = [[NSUUID alloc] initWithUUIDString:@(argv[2])];
        check(token && [token.UUIDString isEqual:@(argv[2])]);
        NSString *root = NSFileManager.defaultManager.currentDirectoryPath;
        check([root.lastPathComponent hasPrefix:[NSString stringWithFormat:@"iris-transfer-%@-", token.UUIDString]]);
        NSString *name = [@"org.iris.tests.photo259." stringByAppendingString:token.UUIDString];
        NSPasteboard *board = [NSPasteboard pasteboardWithName:name];
        check([board.name isEqualToString:name]);
        if ([op isEqual:@"release"]) [board releaseGlobally];
        else if ([op isEqual:@"revision"]) printf("%ld\n", (long)board.changeCount);
        else if ([op isEqual:@"image"]) image(board);
        else if ([op isEqual:@"file"]) file(board, @(argv[3]));
        else check(NO);
    }
    return 0;
}
