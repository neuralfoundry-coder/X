// X 앱 아이콘 원본. `swift design/icons/app-icon.swift <나온 .iconset 폴더>` 뒤 `iconutil -c icns`로 X.icns를 만든다.
import AppKit

let out = URL(fileURLWithPath: CommandLine.arguments[1])
let space = CGColorSpace(name: CGColorSpace.sRGB)!
func color(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: a)
}
func draw(_ px: Int) -> CGImage {
    let c = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    c.scaleBy(x: CGFloat(px) / 1024, y: CGFloat(px) / 1024)
    let box = CGRect(x: 100, y: 100, width: 824, height: 824)
    let plate = CGPath(roundedRect: box, cornerWidth: 186, cornerHeight: 186, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -12), blur: 28, color: color(0x000000, 0.3))
    c.addPath(plate); c.setFillColor(color(0x1B2A4A)); c.fillPath()
    c.restoreGState()
    c.addPath(plate); c.clip()
    let g = CGGradient(colorsSpace: space, colors: [color(0x2F4C8C), color(0x121A30)] as CFArray, locations: [0, 1])!
    c.drawLinearGradient(g, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    // 여러 도구가 한곳에서 만난다는 뜻의 두 획. 가운데에서 서로 비켜 간다.
    c.setLineCap(.round); c.setLineWidth(104)
    c.setStrokeColor(color(0xF4F7FF))
    c.move(to: CGPoint(x: 330, y: 694)); c.addLine(to: CGPoint(x: 694, y: 330)); c.strokePath()
    c.setStrokeColor(color(0x5AD1C4))
    c.move(to: CGPoint(x: 694, y: 694)); c.addLine(to: CGPoint(x: 586, y: 586)); c.strokePath()
    c.move(to: CGPoint(x: 438, y: 438)); c.addLine(to: CGPoint(x: 330, y: 330)); c.strokePath()
    return c.makeImage()!
}
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        try NSBitmapImageRep(cgImage: draw(base * scale)).representation(using: .png, properties: [:])!.write(to: out.appendingPathComponent(name))
    }
}
