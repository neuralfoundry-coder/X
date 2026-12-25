// 캡처 화면들이 함께 쓰는 것: 라우팅, 코어 이미지 빌리기, 좌표 변환, 떠 있는 패널, 버튼.
import AppKit

final class CaptureController {
    private let bridge: CoreBridge
    private lazy var overlay = CaptureOverlayController(bridge: bridge)
    private lazy var countdown = CaptureCountdown(bridge: bridge)
    private lazy var thumbs = CaptureThumbs(bridge: bridge)
    private lazy var pins = CapturePins(bridge: bridge)
    private lazy var editor = CaptureEditorController(bridge: bridge)
    private lazy var record = CaptureRecordController(bridge: bridge)
    private lazy var scroll = CaptureScrollPanel(bridge: bridge)
    private lazy var dialogs = CaptureDialogs(bridge: bridge)

    init(bridge: CoreBridge) { self.bridge = bridge }

    func route(_ kind: String, _ json: String) {
        switch kind {
        case "capture.overlay": if let vm = VM.decode(OverlayVm.self, json) { overlay.apply(vm) }
        case "capture.countdown": if let vm = VM.decode(CountdownVm.self, json) { countdown.apply(vm) }
        case "capture.thumbs": if let vm = VM.decode(ThumbsVm.self, json) { thumbs.apply(vm) }
        case "capture.pins": if let vm = VM.decode(PinsVm.self, json) { pins.apply(vm) }
        case "capture.editor": if let vm = VM.decode(CaptureEditorVm.self, json) { editor.apply(vm) }
        case "capture.record": if let vm = VM.decode(RecordVm.self, json) { record.apply(vm) }
        case "capture.scroll": if let vm = VM.decode(ScrollVm.self, json) { scroll.apply(vm) }
        case "capture.permission": if let vm = VM.decode(PermissionVm.self, json) { dialogs.permission(vm) }
        case "capture.history": if let vm = VM.decode(HistoryVm.self, json) { dialogs.history(vm) }
        case "capture.code": if let vm = VM.decode(CodeVm.self, json) { dialogs.code(vm) }
        case "capture.shutter": Shutter.play()
        default: NSLog("X: 알 수 없는 뷰 \(kind)")
        }
    }
}

extension CoreBridge {
    func capture(_ surface: String, _ intent: [String: Any]) {
        moduleIntent("capture", surface: surface, json: VM.json(intent))
    }
}

enum Shutter {
    private static let sound: NSSound? = {
        let p = "/System/Library/Components/CoreAudio.component/Contents/SharedSupport/SystemSounds/system/Screen Capture.aif"
        return NSSound(contentsOfFile: p, byReference: true) ?? NSSound(named: "Pop")
    }()
    static func play() { sound?.stop(); sound?.play() }
}

/// 코어가 가진 이미지를 복사하지 않고 그린다 (ADR-004). CGImage가 사라질 때 돌려준다.
enum Frames {
    static func image(_ r: FrameRef?) -> CGImage? {
        guard let r, r.id != 0, let l = frameAcquire(id: r.id) else { return nil }
        guard let p = UnsafeRawPointer(bitPattern: UInt(l.ptr)),
              let info = UnsafeMutableRawPointer(bitPattern: UInt(r.id)),
              let data = CGDataProvider(dataInfo: info, data: p, size: Int(l.len), releaseData: { info, _, _ in
                  if let info { frameRelease(id: UInt64(UInt(bitPattern: info))) }
              })
        else { frameRelease(id: r.id); return nil }
        return CGImage(width: Int(l.w), height: Int(l.h), bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: Int(l.w) * 4,
                       space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
                       provider: data, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
    }
}

/// 같은 이미지를 매번 새로 빌리지 않게 한다.
final class FrameSlot {
    private var ref: FrameRef?
    private(set) var image: CGImage?
    func set(_ r: FrameRef?) {
        if r == ref && image != nil { return }
        ref = r
        image = Frames.image(r)
    }
}

extension CGContext {
    /// 뒤집힌 뷰(왼쪽 위 원점)에 이미지를 바로 그린다.
    func drawTopLeft(_ img: CGImage, in r: CGRect) {
        saveGState()
        translateBy(x: r.minX, y: r.maxY)
        scaleBy(x: 1, y: -1)
        draw(img, in: CGRect(origin: .zero, size: r.size))
        restoreGState()
    }
}

extension NSColor {
    convenience init(rgba c: [UInt8]) {
        let v = c.count == 4 ? c.map { CGFloat($0) / 255 } : [0, 0, 0, 1]
        self.init(srgbRed: v[0], green: v[1], blue: v[2], alpha: v[3])
    }
    var rgba: [Int] {
        guard let c = usingColorSpace(.sRGB) else { return [0, 0, 0, 255] }
        return [c.redComponent, c.greenComponent, c.blueComponent, c.alphaComponent].map { Int(($0 * 255).rounded()) }
    }
}

/// 코어는 왼쪽 위 원점의 전역 논리 좌표를, AppKit은 주 화면 왼쪽 아래 원점을 쓴다.
enum Geo {
    static var primaryHeight: CGFloat { NSScreen.screens.first?.frame.height ?? 0 }
    static func toAppKit(_ r: CGRect) -> CGRect { CGRect(x: r.minX, y: primaryHeight - r.maxY, width: r.width, height: r.height) }
    static func toCore(_ r: CGRect) -> CGRect { toAppKit(r) }
    static func toCore(_ p: CGPoint) -> CGPoint { CGPoint(x: p.x, y: primaryHeight - p.y) }
    static func screen(for r: CGRect) -> NSScreen? {
        let c = CGPoint(x: r.midX, y: r.midY)
        return NSScreen.screens.first { $0.frame.contains(c) } ?? NSScreen.main
    }
}

/// 앱을 앞으로 가져오지 않고 뜨는 패널.
final class CapturePanel: NSPanel {
    var takesKeys = false
    var onKey: ((NSEvent) -> Bool)?
    override var canBecomeKey: Bool { takesKeys }

    init(level: NSWindow.Level) {
        super.init(contentRect: .zero, styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        self.level = level
        isOpaque = false
        backgroundColor = .clear
        hasShadow = false
        hidesOnDeactivate = false
        isReleasedWhenClosed = false
        animationBehavior = .none
        collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
    }

    override func constrainFrameRect(_ r: NSRect, to screen: NSScreen?) -> NSRect { r }
    override func keyDown(with e: NSEvent) { if onKey?(e) != true { super.keyDown(with: e) } }
}

enum Keys {
    /// 한글 자판에서도 글쇠 위치로 글자를 얻는다.
    private static let ansi: [UInt16: String] = [
        0: "a", 1: "s", 2: "d", 3: "f", 4: "h", 5: "g", 6: "z", 7: "x", 8: "c", 9: "v", 11: "b", 12: "q", 13: "w", 14: "e", 15: "r",
        16: "y", 17: "t", 31: "o", 32: "u", 34: "i", 35: "p", 37: "l", 38: "j", 40: "k", 45: "n", 46: "m", 30: "]", 33: "[",
        24: "=", 27: "-", 29: "0",
    ]
    static func name(_ e: NSEvent) -> String {
        switch e.keyCode {
        case 123: return "left"
        case 124: return "right"
        case 125: return "down"
        case 126: return "up"
        case 36, 76: return "enter"
        case 53: return "escape"
        case 49: return "space"
        case 51, 117: return "delete"
        default:
            if let c = e.charactersIgnoringModifiers?.lowercased(), c.count == 1, c.first!.isASCII { return c }
            return ansi[e.keyCode] ?? ""
        }
    }
}

/// 뷰 모델의 버튼 하나.
final class VmButton: NSButton {
    private var run: (() -> Void)?

    convenience init(_ vm: ButtonVm, iconOnly: Bool = true, run: @escaping () -> Void) {
        self.init(frame: .zero)
        self.run = run
        bezelStyle = .regularSquare
        isBordered = !iconOnly
        if !iconOnly { bezelStyle = .rounded }
        let img = vm.icon.isEmpty ? nil : Icons.image(vm.icon, size: Tokens.captureButtonIcon)
        if iconOnly, let img {
            image = img
            imagePosition = .imageOnly
        } else {
            title = vm.label
            image = img
            imagePosition = img == nil ? .noImage : .imageLeading
        }
        if vm.on { contentTintColor = .controlAccentColor }
        isEnabled = vm.disabled == nil
        toolTip = vm.disabled.flatMap { $0.isEmpty ? nil : "\(vm.label) — \($0)" } ?? vm.label
        setAccessibilityLabel(vm.label)
        if vm.on { setAccessibilityValue("1") }
        target = self
        action = #selector(tap)
        if iconOnly {
            translatesAutoresizingMaskIntoConstraints = false
            widthAnchor.constraint(equalToConstant: Tokens.captureButtonSize).isActive = true
            heightAnchor.constraint(equalToConstant: Tokens.captureButtonSize).isActive = true
        }
    }
    @objc private func tap() { run?() }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }
}

/// 둥근 반투명 막대 (오버레이 도구, 녹화 옵션, 스크롤 진행).
final class CaptureBar: NSVisualEffectView {
    let row = NSStackView()
    init() {
        super.init(frame: .zero)
        material = .hudWindow
        state = .active
        wantsLayer = true
        layer?.cornerRadius = Tokens.radiusMedium
        layer?.masksToBounds = true
        row.spacing = Tokens.space1
        row.edgeInsets = NSEdgeInsets(top: Tokens.space1, left: Tokens.space2, bottom: Tokens.space1, right: Tokens.space2)
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor), row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.topAnchor.constraint(equalTo: topAnchor), row.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
    }
    required init?(coder: NSCoder) { nil }
    func set(_ views: [NSView]) {
        row.arrangedSubviews.forEach { $0.removeFromSuperview() }
        views.forEach(row.addArrangedSubview)
    }
    /// 빈 곳을 눌러도 아래로 넘기지 않는다.
    override func mouseDown(with e: NSEvent) {}
}

extension CapturePanel {
    /// `area`(전역 논리 좌표) 아래에, 자리가 없으면 안쪽 아래에 놓는다.
    func place(under area: CGRect, size: CGSize) {
        let r = Geo.toAppKit(area)
        let v = Geo.screen(for: r)?.visibleFrame ?? r
        var y = r.minY - size.height - Tokens.space3
        if y < v.minY { y = max(r.minY, v.minY) + Tokens.space3 }
        let x = min(max(r.midX - size.width / 2, v.minX), max(v.maxX - size.width, v.minX))
        setFrame(CGRect(x: x, y: y, width: size.width, height: size.height), display: true)
    }
}
