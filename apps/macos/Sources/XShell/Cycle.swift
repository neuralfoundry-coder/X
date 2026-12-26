// X 아이콘에 켜진 상태를 차례로 보이기 (FR-MNB-007). 무엇을 얼마나 보일지는 코어가 정한다.
// 버튼의 이미지를 타이머로 바꾸면 한 번에 약 25 ms가 든다(macOS 27에서 CPU 약 5%).
// 그래서 그림을 한 번만 넘기고 재생은 합성기에 맡긴다.
import AppKit

final class CycleHost: NSView {
    private let art = CALayer()
    private let side: CGFloat = 18
    private var icons: [String] = []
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

    func set(_ icons: [String], every: TimeInterval) {
        (self.icons, self.every) = (icons, every)
        update()
    }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        art.frame = CGRect(x: (bounds.width - side) / 2, y: (bounds.height - side) / 2, width: side, height: side)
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
        guard active else { return }
        // 부하 애니메이션이 켜져 있으면 기본 그림 차례에 그것이 비친다.
        let frames: [Any] = icons.map { ($0 == "icon.x" && running ? nil : draw($0, dark: dark, scale: scale)) ?? blank as Any }
        art.contents = frames.first
        guard seen else { return }
        art.add(steps("contents", frames), forKey: "cycle")
        if running {
            runner?.layer?.add(steps("opacity", icons.map { $0 == "icon.x" ? 1 : 0 }), forKey: "cycle")
        }
    }

    private func steps(_ path: String, _ values: [Any]) -> CAKeyframeAnimation {
        let a = CAKeyframeAnimation(keyPath: path)
        a.values = values
        a.calculationMode = .discrete
        a.duration = every * Double(values.count)
        a.repeatCount = .infinity
        a.isRemovedOnCompletion = false
        return a
    }

    private lazy var blank: CGImage = canvas(1) { _ in }!

    private func canvas(_ scale: CGFloat, _ body: (CGContext) -> Void) -> CGImage? {
        let px = Int(side * scale)
        guard let c = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        c.scaleBy(x: scale, y: scale)
        body(c)
        return c.makeImage()
    }

    /// 템플릿 이미지를 메뉴바 글자색으로 칠한다. 넓은 기호는 비율을 지켜 줄인다.
    private func draw(_ name: String, dark: Bool, scale: CGFloat) -> CGImage? {
        guard let img = Icons.image(name, size: side) else { return nil }
        return canvas(scale) { c in
            let k = min(1, side / max(img.size.width, img.size.height, 1))
            let (w, h) = (img.size.width * k, img.size.height * k)
            let old = NSGraphicsContext.current
            NSGraphicsContext.current = NSGraphicsContext(cgContext: c, flipped: false)
            img.draw(in: NSRect(x: (side - w) / 2, y: (side - h) / 2, width: w, height: h))
            NSGraphicsContext.current = old
            c.setBlendMode(.sourceIn)
            c.setFillColor(CGColor(gray: dark ? 1 : 0, alpha: 0.9))
            c.fill(CGRect(x: 0, y: 0, width: side, height: side))
        }
    }
}
