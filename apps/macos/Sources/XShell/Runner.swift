// 부하 애니메이션 아이콘 (specs/05 §4.8). 프레임은 캐릭터마다 한 번만 그려 두고, 재생은 합성기가 한다.
// 그림은 모두 이 파일의 도형으로 만든 X 고유 디자인이다 (FR-MON-082).
import AppKit

struct RunnerVm: Codable, Equatable {
    var active: Bool
    var character: String
    var fps: Float
    var still: Bool
    var load: Float
}

enum RunnerArt {
    static let side: CGFloat = 18
    private static var cache: [String: [CGImage]] = [:]

    static func frames(_ character: String, dark: Bool, scale: CGFloat) -> [CGImage] {
        let key = "\(character)/\(dark)/\(scale)"
        if let f = cache[key] { return f }
        let n = character == "orbit" ? 12 : 8
        let f = (0..<n).compactMap { i in
            image(dark: dark, scale: scale) { draw(character, CGFloat(i) / CGFloat(n), $0) }
        }
        cache[key] = f
        return f
    }

    /// 움직이지 않는 그림: 밑에 부하 막대만 있다 (FR-MON-084).
    static func still(_ character: String, load: CGFloat, dark: Bool, scale: CGFloat) -> CGImage? {
        image(dark: dark, scale: scale) { c in
            c.saveGState()
            c.translateBy(x: 2.5, y: 5)
            c.scaleBy(x: 0.72, y: 0.72)
            draw(character, 0, c)
            c.restoreGState()
            c.setAlpha(0.3)
            c.fill(CGRect(x: 2, y: 1, width: 14, height: 3))
            c.setAlpha(1)
            c.fill(CGRect(x: 2, y: 1, width: 14 * min(max(load, 0), 1), height: 3))
        }
    }

    private static func image(dark: Bool, scale: CGFloat, _ body: (CGContext) -> Void) -> CGImage? {
        let px = Int(side * scale)
        guard let c = CGContext(data: nil, width: px, height: px, bitsPerComponent: 8, bytesPerRow: 0,
                                space: CGColorSpaceCreateDeviceRGB(), bitmapInfo: CGImageAlphaInfo.premultipliedLast.rawValue) else { return nil }
        c.scaleBy(x: scale, y: scale)
        let ink = CGColor(gray: dark ? 1 : 0, alpha: 0.9)
        c.setFillColor(ink)
        c.setStrokeColor(ink)
        c.setLineCap(.round)
        body(c)
        return c.makeImage()
    }

    /// `t`는 한 바퀴 안의 위치 (0–1).
    private static func draw(_ character: String, _ t: CGFloat, _ c: CGContext) {
        switch character {
        case "hopper":
            // 땅에서 눌렸다가 튀어 오르는 방울.
            let y = 4 * t * (1 - t)
            let squash = max(0, 1 - y * 4)
            let w = 8 + 3 * squash, h = 8 - 3 * squash
            c.fillEllipse(in: CGRect(x: 9 - w / 2, y: 3 + y * 6, width: w, height: h))
            ground(c, half: 5 - 2.5 * y)
        case "orbit":
            // 고리를 따라 도는 점.
            c.setLineWidth(1.2)
            c.strokeEllipse(in: CGRect(x: 3.5, y: 3.5, width: 11, height: 11))
            c.fillEllipse(in: CGRect(x: 7.5, y: 7.5, width: 3, height: 3))
            let a = -2 * CGFloat.pi * t + .pi / 2
            c.fillEllipse(in: CGRect(x: 9 + 5.5 * cos(a) - 2.4, y: 9 + 5.5 * sin(a) - 2.4, width: 4.8, height: 4.8))
        default:
            // 모서리로 서며 굴러가는 네모. 1/4바퀴마다 같은 모양이라 끊김 없이 이어진다.
            let s: CGFloat = 8.5, a = t * .pi / 2
            c.saveGState()
            c.translateBy(x: 9, y: 2.6 + s / 2 * (cos(a) + sin(a)))
            c.rotate(by: -a)
            c.addPath(CGPath(roundedRect: CGRect(x: -s / 2, y: -s / 2, width: s, height: s), cornerWidth: 1.6, cornerHeight: 1.6, transform: nil))
            c.fillPath()
            c.restoreGState()
            // 땅의 눈금이 뒤로 흐른다.
            for i in 0..<3 {
                let x = CGFloat(i) * 6 + 6 * (1 - t)
                c.fill(CGRect(x: x, y: 1, width: min(3, side - x), height: 1))
            }
        }
    }

    private static func ground(_ c: CGContext, half: CGFloat) {
        c.fill(CGRect(x: 9 - half, y: 1, width: half * 2, height: 1))
    }
}

/// X 아이콘 버튼 위의 애니메이션 층. 새 상태 항목을 만들지 않는다 (FR-MON-080).
final class RunnerHost: NSView {
    var vm = RunnerVm(active: false, character: "", fps: 0, still: false, load: 0) { didSet { if vm != oldValue { update() } } }
    var shown = false { didSet { if shown != oldValue { isHidden = !shown; update() } } }

    private let art = CALayer()
    private var playing = ""

    init(button: NSStatusBarButton?) {
        super.init(frame: .zero)
        wantsLayer = true
        isHidden = true
        layer?.addSublayer(art)
        guard let button else { return }
        frame = button.bounds
        autoresizingMask = [.width, .height]
        button.addSubview(self)
        // 메뉴바가 보이지 않으면(전체 화면, 자동 숨김) 멈춘다 (FR-MON-084).
        NotificationCenter.default.addObserver(self, selector: #selector(occlusion), name: NSWindow.didChangeOcclusionStateNotification, object: nil)
    }

    required init?(coder: NSCoder) { fatalError() }

    /// 클릭은 버튼이 받는다.
    override func hitTest(_ p: NSPoint) -> NSView? { nil }

    override func layout() {
        super.layout()
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        let s = RunnerArt.side
        art.frame = CGRect(x: (bounds.width - s) / 2, y: (bounds.height - s) / 2, width: s, height: s)
        CATransaction.commit()
    }

    override func viewDidChangeEffectiveAppearance() {
        super.viewDidChangeEffectiveAppearance()
        update()
    }

    override func viewDidChangeBackingProperties() {
        super.viewDidChangeBackingProperties()
        update()
    }

    @objc private func occlusion(_ n: Notification) {
        if (n.object as? NSWindow) === window { update() }
    }

    private func update() {
        let dark = effectiveAppearance.bestMatch(from: [.darkAqua, .vibrantDark, .aqua, .vibrantLight]).map { $0 == .darkAqua || $0 == .vibrantDark } ?? false
        let scale = window?.backingScaleFactor ?? 2
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        defer { CATransaction.commit() }
        guard shown, vm.active else {
            stop()
            art.contents = nil
            return
        }
        if vm.still {
            stop()
            art.contents = RunnerArt.still(vm.character, load: CGFloat(vm.load), dark: dark, scale: scale)
            return
        }
        let key = "\(vm.character)/\(dark)/\(scale)"
        if playing != key {
            stop()
            let frames = RunnerArt.frames(vm.character, dark: dark, scale: scale)
            art.contents = frames.first
            let a = CAKeyframeAnimation(keyPath: "contents")
            a.values = frames
            a.calculationMode = .discrete
            // 1초에 한 프레임으로 두고 층의 속도로 조절한다.
            a.duration = CFTimeInterval(frames.count)
            a.repeatCount = .infinity
            a.isRemovedOnCompletion = false
            art.add(a, forKey: "run")
            playing = key
        }
        let visible = window?.occlusionState.contains(.visible) ?? false
        setSpeed(visible ? vm.fps : 0)
    }

    private func stop() {
        art.removeAllAnimations()
        playing = ""
        art.speed = 1
        art.timeOffset = 0
        art.beginTime = 0
    }

    /// 지금 보이는 프레임을 지키면서 속도만 바꾼다.
    private func setSpeed(_ s: Float) {
        guard art.speed != s else { return }
        let now = CACurrentMediaTime()
        art.timeOffset = art.convertTime(now, from: nil)
        art.beginTime = now
        art.speed = s
    }
}
