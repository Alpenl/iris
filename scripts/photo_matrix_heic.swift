// ImageIO helper for photo_matrix.py. Inspect the main image and embedded item
// separately, since generating a thumbnail from the main image proves nothing
// about the presence, orientation or content of the embedded item.
import Foundation
import ImageIO
import UniformTypeIdentifiers

struct Job: Decodable {
    let source: String?
    let path: String
    let orientation: Int
    let embed: Bool
}

struct Failure: Error, CustomStringConvertible {
    let description: String
    init(_ message: String) { description = message }
}

func load(_ path: String) throws -> CGImageSource {
    let url = URL(fileURLWithPath: path) as CFURL
    guard let source = CGImageSourceCreateWithURL(url, nil) else { throw Failure("Invalid image source") }
    return source
}

func write(_ image: CGImage, to path: String, type: UTType, options: [CFString: Any] = [:]) throws {
    let url = URL(fileURLWithPath: path) as CFURL
    guard let dest = CGImageDestinationCreateWithURL(url, type.identifier as CFString, 1, nil) else {
        throw Failure("Image destination unavailable")
    }
    CGImageDestinationAddImage(dest, image, options as CFDictionary)
    guard CGImageDestinationFinalize(dest) else { throw Failure("Cannot write image") }
}

func inspect(_ job: Job, output: String) throws -> [String: Any] {
    if let input = job.source {
        guard let image = CGImageSourceCreateImageAtIndex(try load(input), 0, nil) else {
            throw Failure("No source pixels")
        }
        try write(image, to: job.path, type: .heic, options: [
            kCGImagePropertyOrientation: job.orientation, kCGImageDestinationEmbedThumbnail: job.embed,
        ])
    }
    let source = try load(job.path)
    guard CGImageSourceGetType(source) as String? == UTType.heic.identifier,
          let props = CGImageSourceCopyPropertiesAtIndex(source, 0, nil) as? [CFString: Any],
          let image = CGImageSourceCreateImageAtIndex(source, 0, [
            kCGImageSourceShouldCacheImmediately: true,
          ] as CFDictionary), CGImageSourceGetStatusAtIndex(source, 0) == .statusComplete,
          let main = CGImageSourceCreateThumbnailAtIndex(source, 0, [
            kCGImageSourceCreateThumbnailFromImageAlways: true,
            kCGImageSourceCreateThumbnailWithTransform: true,
            kCGImageSourceThumbnailMaxPixelSize: 384,
          ] as CFDictionary) else { throw Failure("HEIC decode failed") }
    try write(main, to: output + "-main.png", type: .png)
    let embedded = CGImageSourceCreateThumbnailAtIndex(source, 0, [
        kCGImageSourceThumbnailMaxPixelSize: 512,
        kCGImageSourceCreateThumbnailFromImageAlways: false,
        kCGImageSourceCreateThumbnailFromImageIfAbsent: false,
        kCGImageSourceCreateThumbnailWithTransform: true,
    ] as CFDictionary)
    if let item = embedded { try write(item, to: output + "-embedded.png", type: .png) }
    return ["size": [image.width, image.height], "orientation": props[kCGImagePropertyOrientation] ?? 1,
            "embedded": embedded != nil]
}

do {
    let input = FileHandle.standardInput.readDataToEndOfFile()
    let jobs = try JSONDecoder().decode([Job].self, from: input)
    let result = try jobs.enumerated().map { index, job in
        try autoreleasepool { try inspect(job, output: CommandLine.arguments[1] + "/\(index)") }
    }
    FileHandle.standardOutput.write(try JSONSerialization.data(withJSONObject: result))
} catch {
    FileHandle.standardError.write(Data("ImageIO fixture error: \(error)\n".utf8))
    exit(1)
}
