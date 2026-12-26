// X 앱 아이콘 원본. `swift design/icons/app-icon.swift <나온 .iconset 폴더>` 뒤 `iconutil -c icns`로 X.icns를 만든다.
import AppKit

let out = URL(fileURLWithPath: CommandLine.arguments[1])
let space = CGColorSpace(name: CGColorSpace.sRGB)!
func color(_ hex: UInt32, _ a: CGFloat = 1) -> CGColor {
    CGColor(srgbRed: CGFloat(hex >> 16 & 255) / 255, green: CGFloat(hex >> 8 & 255) / 255, blue: CGFloat(hex & 255) / 255, alpha: a)
}
/// 한 대각선의 두 모서리는 뾰족하고 나머지 둘은 둥근 잎.
func leaf(_ r: CGRect, risingDiagonal: Bool) -> CGPath {
    let round = r.width * 0.5, sharp = r.width * 0.12
    let (a, b) = risingDiagonal ? (sharp, round) : (round, sharp)
    let p = CGMutablePath()
    p.move(to: CGPoint(x: r.midX, y: r.minY))
    p.addArc(tangent1End: CGPoint(x: r.maxX, y: r.minY), tangent2End: CGPoint(x: r.maxX, y: r.midY), radius: b)
    p.addArc(tangent1End: CGPoint(x: r.maxX, y: r.maxY), tangent2End: CGPoint(x: r.midX, y: r.maxY), radius: a)
    p.addArc(tangent1End: CGPoint(x: r.minX, y: r.maxY), tangent2End: CGPoint(x: r.minX, y: r.midY), radius: b)
    p.addArc(tangent1End: CGPoint(x: r.minX, y: r.minY), tangent2End: CGPoint(x: r.midX, y: r.minY), radius: a)
    p.closeSubpath()
    return p
}
func draw(_ px: Int) -> CGImage {
    let c = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0, space: space,
                      bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue)!
    c.scaleBy(x: CGFloat(px) / 1024, y: CGFloat(px) / 1024)
    let box = CGRect(x: 100, y: 100, width: 824, height: 824)
    let plate = CGPath(roundedRect: box, cornerWidth: 186, cornerHeight: 186, transform: nil)
    c.saveGState()
    c.setShadow(offset: CGSize(width: 0, height: -12), blur: 28, color: color(0x000000, 0.3))
    c.addPath(plate); c.setFillColor(color(0x3A4DC0)); c.fillPath()
    c.restoreGState()
    c.addPath(plate); c.clip()
    let g = CGGradient(colorsSpace: space, colors: [color(0x4A6CF0), color(0x2A2F8F)] as CFArray, locations: [0, 1])!
    c.drawLinearGradient(g, start: CGPoint(x: 512, y: 924), end: CGPoint(x: 512, y: 100), options: [])
    // 네 잎: 여러 도구가 한곳에 모인다는 뜻. 대각선으로 뻗은 끝이 X를 암시한다.
    // 획으로 그린 X는 닫기·오류 표시로 읽히므로 쓰지 않는다. 메뉴바 마크(XShell/Icons.swift)와 같은 비율이다.
    let mark = CGRect(x: 292, y: 292, width: 440, height: 440), gap: CGFloat = 44, h = (mark.width - gap) / 2
    for (i, j) in [(0, 0), (1, 0), (0, 1), (1, 1)] {
        let r = CGRect(x: mark.minX + CGFloat(i) * (h + gap), y: mark.minY + CGFloat(j) * (h + gap), width: h, height: h)
        c.addPath(leaf(r, risingDiagonal: i == j))
        c.setFillColor(i == 1 && j == 1 ? color(0x5AD1C4) : color(0xF4F7FF))
        c.fillPath()
    }
    return c.makeImage()!
}
for base in [16, 32, 128, 256, 512] {
    for scale in [1, 2] {
        let name = scale == 1 ? "icon_\(base)x\(base).png" : "icon_\(base)x\(base)@2x.png"
        try NSBitmapImageRep(cgImage: draw(base * scale)).representation(using: .png, properties: [:])!.write(to: out.appendingPathComponent(name))
    }
}
