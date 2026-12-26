// X 아이콘에 배터리, CPU 같은 정보를 차례로 보이기 (FR-MNB-007). 무엇을 얼마나 보일지는 코어가 정한다.
// 버튼의 이미지를 타이머로 바꾸면 한 번에 약 25 ms가 든다(macOS 27에서 CPU 약 5%).
// 그래서 그림을 한 번만 넘기고 재생은 합성기에 맡긴다.
import AppKit

final class CycleHost: NSView {
    private let art = CALayer()
    private let side: CGFloat = 18
    private var icons: [CycleVm] = []
    private var every: TimeInterval = 0
    private var playing = ""
    private weak var runner: RunnerHost?
    /// 돌기 시작하거나 멈출 때. 버튼의 그림을 비우거나 되돌린다.
    var changed: () -> Void = {}

    init(button: NSStatusBarButton?, runner: RunnerHost) {
        self.runner = runner
        super.init(frame: .zero)
        wantsLayer = true
        layer?.addSublayer(art)
        guard let button else { return }
        frame = button.bounds
        autoresizingMask = [.width, .height]
        button.addSubview(self)
        NotificationCenter.default.addObserver(self, selector: #selector(occlusion), name: NSWindow.didChangeOcclusionStateNotification, object: nil)
        NSWorkspace.shared.notificationCenter.addObserver(
            self, selector: #selector(update), name: NSWorkspace.accessibilityDisplayOptionsDidChangeNotification, object: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// 클릭은 버튼이 받는다.
    override func hitTest(_ p: NSPoint) -> NSView? { nil }

    /// "동작 줄이기"가 켜져 있으면 돌리지 않는다.
    var active: Bool { icons.count > 1 && every > 0 && !NSWorkspace.shared.accessibilityDisplayShouldReduceMotion }

    func set(_ icons: [CycleVm], every: TimeInterval) {
        (self.icons, self.every) = (icons, every)
        update()
    }

    private static let font = NSFont.monospacedDigitSystemFont(ofSize: 12, weight: .medium)
    private let gap: CGFloat = 4

    /// 가장 긴 것에 맞춘 폭. 차례가 바뀔 때 옆 아이콘이 밀리지 않는다.
    var width: CGFloat {
        let t = icons.map { $0.text.isEmpty ? 0 : ceil(($0.text as NSString).size(withAttributes: [.font: Self.font]).width) + gap }.max() ?? 0
        return side + t
    }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        art.frame = CGRect(x: (bounds.width - width) / 2, y: (bounds.height - side) / 2, width: width, height: side)
        CATransaction.commit()
    }

    override func viewDidChangeEffectiveAppearance() { super.viewDidChangeEffectiveAppearance(); update() }
    override func viewDidChangeBackingProperties() { super.viewDidChangeBackingProperties(); update() }
    @objc private func occlusion(_ n: Notification) { if (n.object as? NSWindow) === window { update() } }

    @objc func update() {
        let dark = effectiveAppearance.bestMatch(from: [.darkAqua, .vibrantDark, .aqua, .vibrantLight]).map { $0 == .darkAqua || $0 == .vibrantDark } ?? false
        let scale = window?.backingScaleFactor ?? 2
        let seen = window?.occlusionState.contains(.visible) ?? false
        let running = runner?.vm.active ?? false
        let key = active && seen ? "\(icons)/\(every)/\(dark)/\(scale)/\(running)" : ""
        defer { changed() }
        guard key != playing else { return }
        playing = key
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        art.removeAnimation(forKey: "cycle")
        runner?.layer?.removeAnimation(forKey: "cycle")
        art.contents = nil
        needsLayout = true
        guard active else { return }
        // 부하 애니메이션이 켜져 있으면 기본 그림 차례에 그것이 비친다.
        let frames: [Any] = icons.map { ($0.icon == "icon.x" && running ? nil : draw($0, dark: dark, scale: scale)) ?? blank as Any }
        art.contents = frames.first
        guard seen else { return }
        art.add(steps("contents", frames), forKey: "cycle")
        if running {
            runner?.layer?.add(steps("opacity", icons.map { $0.icon == "icon.x" ? 1 : 0 }), forKey: "cycle")
        }
    }

    private func steps(_ path: String, _ values: [Any]) -> CAKeyframeAnimation {
        let a = CAKeyframeAnimation(keyPath: path)
        a.values = values
        a.calculationMode = .discrete
        a.duration = every * Double(values.count)
        a.repeatCount = .infinity
        a.isRemovedOnCompletion = false
        // 값이 바뀌어 새로 그려도 보던 차례에서 잇는다.
        a.timeOffset = CACurrentMediaTime().truncatingRemainder(dividingBy: a.duration)
        return a
    }

    private var blank: CGImage { canvas(1) { _ in }! }

    private func canvas(_ scale: CGFloat, _ body: (CGContext) -> Void) -> CGImage? {
        guard let c = CGContext(data: nil, width: Int(width * scale), height: Int(side * scale), bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        c.scaleBy(x: scale, y: scale)
        body(c)
        return c.makeImage()
    }

    /// 상태나 항목의 색. OS의 동적 색이라 메뉴바의 밝기에 맞는 값이 나온다.
    private static func tint(_ tone: String?) -> NSColor? {
        switch tone {
        case "ok": return .systemGreen
        case "warning", "paused": return .systemOrange
        case "critical": return .systemRed
        case "cyan": return .systemCyan
        case "purple": return .systemPurple
        case "teal": return .systemTeal
        case "pink": return .systemPink
        case "mint": return .systemMint
        case "yellow": return .systemYellow
        case "indigo": return .systemIndigo
        case "blue": return .systemBlue
        case "gray": return .systemGray
        default: return nil
        }
    }

    /// 아이콘은 상태의 색, 값은 메뉴바 글자색으로 칠한다. 주의와 위험은 값도 같은 색이다. 값이 없으면 아이콘을 가운데에 둔다.
    private func draw(_ f: CycleVm, dark: Bool, scale: CGFloat) -> CGImage? {
        guard let img = Icons.image(f.icon, size: 16) else { return nil }
        return canvas(scale) { c in
            let k = min(1, side / max(img.size.width, img.size.height, 1))
            let (w, h) = (img.size.width * k, img.size.height * k)
            let old = NSGraphicsContext.current
            NSGraphicsContext.current = NSGraphicsContext(cgContext: c, flipped: false)
            img.draw(in: NSRect(x: f.text.isEmpty ? (width - w) / 2 : (side - w) / 2, y: (side - h) / 2, width: w, height: h))
            let plain = NSColor(white: dark ? 1 : 0, alpha: 0.9)
            var tint = plain
            effectiveAppearance.performAsCurrentDrawingAppearance {
                guard let t = Self.tint(f.tone) else { return }
                // 어두운 메뉴바에서는 짙은 색이 묻힌다. 조금 밝힌다.
                let c = t.usingColorSpace(.sRGB) ?? t
                tint = dark ? c.blended(withFraction: f.tone == "indigo" || f.tone == "blue" ? 0.5 : 0.25, of: .white) ?? c : c.blended(withFraction: 0.15, of: .black) ?? c
            }
            c.saveGState()
            c.clip(to: CGRect(x: 0, y: 0, width: f.text.isEmpty ? width : side + gap / 2, height: side))
            c.setBlendMode(.sourceIn)
            c.setFillColor(tint.cgColor)
            c.fill(CGRect(x: 0, y: 0, width: width, height: side))
            c.restoreGState()
            let loud = f.tone == "warning" || f.tone == "critical"
            let text = f.text as NSString, at: [NSAttributedString.Key: Any] = [.font: Self.font, .foregroundColor: loud ? tint : plain]
            text.draw(at: NSPoint(x: side + gap, y: (side - text.size(withAttributes: at).height) / 2), withAttributes: at)
            NSGraphicsContext.current = old
        }
    }
}
