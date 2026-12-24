import AppKit
import QuickLookThumbnailing
import UniformTypeIdentifiers

let url = URL(fileURLWithPath: CommandLine.arguments[1])
guard UTType(filenameExtension: url.pathExtension)?.identifier == CommandLine.arguments[2] else {
    exit(2)
}
let request = QLThumbnailGenerator.Request(fileAt: url, size: CGSize(width: 256, height: 256),
                                          scale: 1, representationTypes: .thumbnail)
QLThumbnailGenerator.shared.generateBestRepresentation(for: request) { image, error in
    guard let image, image.type == .thumbnail else {
        print(String(describing: error))
        exit(1)
    }
    let bitmap = NSBitmapImageRep(cgImage: image.cgImage)
    guard bitmap.pixelsWide == 256, bitmap.pixelsHigh == 144,
          let top = bitmap.colorAt(x: 128, y: 36)?.usingColorSpace(.sRGB),
          let bottom = bitmap.colorAt(x: 128, y: 108)?.usingColorSpace(.sRGB),
          top.redComponent > 0.9, top.blueComponent < 0.1,
          bottom.blueComponent > 0.9, bottom.redComponent < 0.1 else {
        print("Incorrect size, orientation or colors")
        exit(3)
    }
    print("Quick Look returned the expected 256 x 144 frame")
    exit(0)
}
DispatchQueue.global().asyncAfter(deadline: .now() + 10) { exit(4) }
dispatchMain()
