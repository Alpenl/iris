#import <QuickLookThumbnailing/QuickLookThumbnailing.h>
#include <fcntl.h>
#include <sys/stat.h>
#include <unistd.h>
#include <string>

namespace iris {
struct Source {
    int fd;
    int read(uint8_t* data, int count) { return int(::read(fd, data, count)); }
    int64_t size() {
        struct stat st{};
        return fstat(fd, &st) == 0 && S_ISREG(st.st_mode) ? st.st_size : -1;
    }
    int64_t seek(int64_t offset, int origin) { return lseek(fd, offset, origin); }
};

} // namespace iris
#include "decode.hpp"

static QLThumbnailReply* thumbnail(NSURL* url, CGSize limit, CGFloat scale) {
    double side = std::max(limit.width, limit.height) * scale;
    if (!url.isFileURL || !std::isfinite(side) || !(side > 0) || !(scale > 0)) return nil;
    // Open the URL granted by Quick Look. Do not follow links or block on named pipes.
    int fd = open(url.fileSystemRepresentation, O_RDONLY | O_NOFOLLOW | O_CLOEXEC | O_NONBLOCK);
    if (fd < 0) return nil;
    iris::Image image;
    iris::Input input{{fd}};
    bool ok = false;
    try {
        ok = input.source.size() > 0 &&
             iris::Decode{}.extract(input, int(std::min(1024., std::ceil(side))), image);
    } catch (...) {
        ok = false;
    }
    close(fd);
    if (!ok) return nil;

    double ratio = std::min(limit.width / image.width, limit.height / image.height);
    CGSize size = CGSizeMake(image.width * ratio, image.height * ratio);
    NSData* data = [NSData dataWithBytes:image.bgra.data() length:image.bgra.size() * 4];
    size_t width = image.width, height = image.height;
    return [QLThumbnailReply replyWithContextSize:size drawingBlock:^BOOL(CGContextRef ctx) {
        CGDataProviderRef provider = CGDataProviderCreateWithCFData((__bridge CFDataRef)data);
        CGColorSpaceRef space = CGColorSpaceCreateWithName(kCGColorSpaceSRGB);
        CGImageRef frame = CGImageCreate(width, height, 8, 32, width * 4, space,
            CGBitmapInfo(kCGBitmapByteOrder32Little) | CGBitmapInfo(kCGImageAlphaNoneSkipFirst),
            provider, nullptr, false, kCGRenderingIntentDefault);
        CGColorSpaceRelease(space);
        CGDataProviderRelease(provider);
        if (!frame) return NO;
        CGContextDrawImage(ctx, CGRectMake(0, 0, size.width, size.height), frame);
        CGImageRelease(frame);
        return YES;
    }];
}

@interface IrisThumbnailProvider : QLThumbnailProvider
@end
@implementation IrisThumbnailProvider
- (void)provideThumbnailForFileRequest:(QLFileThumbnailRequest*)request
                     completionHandler:(void (^)(QLThumbnailReply*, NSError*))handler {
    QLThumbnailReply* reply = thumbnail(request.fileURL, request.maximumSize, request.scale);
    handler(reply, reply ? nil : [NSError errorWithDomain:NSCocoaErrorDomain
        code:NSFileReadCorruptFileError userInfo:nil]);
}
@end
