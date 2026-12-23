// Compares PDFs the way macOS draws them (Quartz) and the text it reads out of them (PDFKit).
//
//   swiftc -O tools/pdfcmp.swift -o .scratch/pdfcmp
//   pdfcmp a.pdf b.pdf [--png page.png] [--scale 2] [--out DIR]   numbers, one line per page
//   pdfcmp --text a.pdf                                          the text
//   pdfcmp --draw a.pdf page out.png [scale]                     one page
import CoreGraphics
import Foundation
import ImageIO
import PDFKit
import UniformTypeIdentifiers

struct Pixels { var w: Int, h: Int, px: [UInt8] }

func context(_ w: Int, _ h: Int, _ px: UnsafeMutableRawPointer?) -> CGContext {
    CGContext(data: px, width: w, height: h, bitsPerComponent: 8, bytesPerRow: w * 4, space: CGColorSpace(name: CGColorSpace.sRGB)!,
              bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
}
func draw(_ page: CGPDFPage, _ scale: Double) -> Pixels {
    let box = page.getBoxRect(.mediaBox)
    let w = max(1, Int((box.width * scale).rounded())), h = max(1, Int((box.height * scale).rounded()))
    var p = Pixels(w: w, h: h, px: [UInt8](repeating: 255, count: w * h * 4))
    p.px.withUnsafeMutableBytes { raw in
        let c = context(w, h, raw.baseAddress)
        c.interpolationQuality = .high
        // Real fonts get fatter with it, glyphs drawn as shapes do not.
        c.setShouldSmoothFonts(false)
        // And they are put on whole pixels unless told not to be.
        c.setAllowsFontSubpixelPositioning(true)
        c.setShouldSubpixelPositionFonts(true)
        c.setAllowsFontSubpixelQuantization(false)
        c.setShouldSubpixelQuantizeFonts(false)
        c.scaleBy(x: scale, y: scale)
        c.translateBy(x: -box.minX, y: -box.minY)
        c.drawPDFPage(page)
    }
    return p
}
func load(_ path: String) -> Pixels? {
    guard let s = CGImageSourceCreateWithURL(URL(fileURLWithPath: path) as CFURL, nil), let i = CGImageSourceCreateImageAtIndex(s, 0, nil) else { return nil }
    var p = Pixels(w: i.width, h: i.height, px: [UInt8](repeating: 255, count: i.width * i.height * 4))
    p.px.withUnsafeMutableBytes { raw in
        let c = context(p.w, p.h, raw.baseAddress)
        c.draw(i, in: CGRect(x: 0, y: 0, width: p.w, height: p.h))
    }
    return p
}
func save(_ p: Pixels, _ path: String) {
    var q = p
    let img = q.px.withUnsafeMutableBytes { context(p.w, p.h, $0.baseAddress).makeImage()! }
    let d = CGImageDestinationCreateWithURL(URL(fileURLWithPath: path) as CFURL, UTType.png.identifier as CFString, 1, nil)!
    CGImageDestinationAddImage(d, img, nil)
    CGImageDestinationFinalize(d)
}
/// Mean difference of a channel, and the share of pixels off by more than 32.
func diff(_ a: Pixels, _ b: Pixels, _ heat: String?) -> (Double, Double) {
    if a.w != b.w || a.h != b.h { return (999, 100) }
    var sum = 0, off = 0
    var o = Pixels(w: a.w, h: a.h, px: [UInt8](repeating: 255, count: a.px.count))
    for i in 0..<(a.w * a.h) {
        var m = 0
        for k in 0..<3 {
            let d = abs(Int(a.px[i * 4 + k]) - Int(b.px[i * 4 + k]))
            sum += d
            m = max(m, d)
        }
        if m > 32 { off += 1 }
        let v = UInt8(255 - min(255, m * 4))
        o.px[i * 4] = v; o.px[i * 4 + 1] = v; o.px[i * 4 + 2] = v
    }
    if let heat { save(o, heat) }
    let n = Double(a.w * a.h)
    return (Double(sum) / n / 3, Double(off) * 100 / n)
}
func f(_ x: Double) -> String { String(format: "%.3f", x) }

var args = Array(CommandLine.arguments.dropFirst())
func option(_ name: String) -> String? {
    guard let i = args.firstIndex(of: name), i + 1 < args.count else { return nil }
    let v = args[i + 1]
    args.removeSubrange(i...i + 1)
    return v
}
if args.first == "--text" {
    guard let d = PDFDocument(url: URL(fileURLWithPath: args[1])) else { print("cannot open"); exit(1) }
    for i in 0..<d.pageCount { print(d.page(at: i)?.string ?? "") }
    exit(0)
}
if args.first == "--draw" {
    guard let d = CGPDFDocument(URL(fileURLWithPath: args[1]) as CFURL), let p = d.page(at: Int(args[2])!) else { print("cannot open"); exit(1) }
    save(draw(p, args.count > 4 ? Double(args[4])! : 2), args[3])
    exit(0)
}
let png = option("--png"), scale = Double(option("--scale") ?? "2")!, out = option("--out")
guard args.count == 2, let a = CGPDFDocument(URL(fileURLWithPath: args[0]) as CFURL), let b = CGPDFDocument(URL(fileURLWithPath: args[1]) as CFURL) else {
    print("cannot open \(args)")
    exit(1)
}
let ta = PDFDocument(url: URL(fileURLWithPath: args[0])), tb = PDFDocument(url: URL(fileURLWithPath: args[1]))
let name = URL(fileURLWithPath: args[0]).deletingPathExtension().lastPathComponent
if a.numberOfPages != b.numberOfPages { print("pages \(a.numberOfPages) \(b.numberOfPages)") }
for i in 1...max(1, min(a.numberOfPages, b.numberOfPages)) {
    guard let pa = a.page(at: i), let pb = b.page(at: i) else { print("page \(i) missing"); continue }
    let x = draw(pa, scale), y = draw(pb, scale)
    let base = out.map { "\($0)/\(name)-\(i)" }
    if let base { save(x, base + "-a.png"); save(y, base + "-b.png") }
    let (m, o) = diff(x, y, base.map { $0 + "-heat.png" })
    var line = "\(name) p\(i) a-b \(f(m)) \(f(o))%"
    if let png, let z = load(png) {
        let (ma, oa) = diff(x, z, nil), (mb, ob) = diff(y, z, base.map { $0 + "-heatpng.png" })
        line += "  a-png \(f(ma)) \(f(oa))%  b-png \(f(mb)) \(f(ob))%"
    }
    let sa = (ta?.page(at: i - 1)?.string ?? "").split(whereSeparator: \.isWhitespace).joined(separator: " ")
    let sb = (tb?.page(at: i - 1)?.string ?? "").split(whereSeparator: \.isWhitespace).joined(separator: " ")
    line += sa == sb ? "  text same (\(sa.count))" : "  text DIFFERS (\(sa.count), \(sb.count))"
    print(line)
}
