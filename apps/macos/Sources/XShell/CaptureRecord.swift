// 녹화 화면 (FR-CAP-050–060): 시작 전 옵션 막대, 영역 테두리, 자르기. 그리고 스크롤 캡처 진행 표시.
import AVKit
import AppKit

final class CaptureRecordController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private var bar: CapturePanel?
    private var border: CapturePanel?
    private var trim: NSWindow?
    private var trimView: TrimView?

    init(bridge: CoreBridge) { self.bridge = bridge }
    private func send(_ id: String, _ extra: [String: Any] = [:]) { bridge.capture("record", ["id": id].merging(extra) { a, _ in a }) }

    func apply(_ vm: RecordVm) {
        vm.phase == "setup" ? showBar(vm) : { bar?.orderOut(nil); bar = nil }()
        (vm.phase == "setup" || vm.phase == "recording") && vm.showBorder ? showBorder(vm) : { border?.orderOut(nil); border = nil }()
        if vm.phase == "trim" { showTrim(vm) } else if let w = trim {
            trimView?.stop()
            w.delegate = nil
            w.close()
            trim = nil
            trimView = nil
        }
    }

    private func showBar(_ vm: RecordVm) {
        let isNew = bar == nil
        let p = bar ?? CapturePanel(level: .screenSaver)
        bar = p
        p.takesKeys = true
        p.onKey = { [weak self] e in
            switch Keys.name(e) {
            case "enter": self?.send("start")
            case "escape": self?.send("cancel")
            default: return false
            }
            return true
        }
        let v = CaptureBar()
        var items: [NSView] = vm.toggles.map { b in VmButton(b) { [weak self] in self?.send(b.id) } }
        let start = ButtonVm(id: "start", icon: "icon.capture.record", label: vm.start, on: false, disabled: nil)
        let cancel = ButtonVm(id: "cancel", icon: "", label: vm.cancel, on: false, disabled: nil)
        items += [cancel, start].map { b in VmButton(b, iconOnly: false) { [weak self] in self?.send(b.id) } }
        v.set(items)
        p.contentView = v
        p.place(under: vm.area.cg, size: v.fittingSize)
        p.orderFrontRegardless()
        if isNew { p.makeKey() }
    }

    private func showBorder(_ vm: RecordVm) {
        let p = border ?? CapturePanel(level: .statusBar)
        border = p
        p.ignoresMouseEvents = true
        let v = (p.contentView as? BorderView) ?? BorderView()
        p.contentView = v
        v.color = vm.phase == "recording" && !vm.paused ? Tokens.colorStatusCritical : Tokens.colorBrand
        p.setFrame(Geo.toAppKit(vm.area.cg).insetBy(dx: -BorderView.width, dy: -BorderView.width), display: true)
        p.orderFrontRegardless()
    }

    private func showTrim(_ vm: RecordVm) {
        guard trim == nil else { return }
        let v = TrimView(vm) { [weak self] id, x in self?.send(id, x) }
        let w = NSWindow(contentRect: CGRect(x: 0, y: 0, width: Tokens.captureTrimWidth, height: Tokens.captureTrimHeight),
                         styleMask: [.titled, .closable, .resizable], backing: .buffered, defer: false)
        w.title = vm.rangeLabel
        w.isReleasedWhenClosed = false
        w.contentView = v
        w.delegate = self
        w.center()
        trim = w
        trimView = v
        w.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
    }

    /// 창을 그냥 닫으면 자르지 않고 저장한다. 녹화를 잃지 않게 한다.
    func windowShouldClose(_ w: NSWindow) -> Bool { trimView?.saveAll(); return false }
}

private final class BorderView: NSView {
    static let width: CGFloat = 2
    var color = NSColor.red { didSet { needsDisplay = true } }
    override func draw(_ r: NSRect) {
        let b = NSBezierPath(rect: bounds.insetBy(dx: Self.width / 2, dy: Self.width / 2))
        b.lineWidth = Self.width
        color.setStroke()
        b.stroke()
    }
}

private final class TrimView: NSView {
    private let vm: RecordVm
    private let act: (String, [String: Any]) -> Void
    private let player: AVPlayer
    private let from = NSSlider(), to = NSSlider()
    private let label = NSTextField(labelWithString: "")

    init(_ vm: RecordVm, act: @escaping (String, [String: Any]) -> Void) {
        self.vm = vm
        self.act = act
        player = AVPlayer(url: URL(fileURLWithPath: vm.path))
        super.init(frame: .zero)
        let pv = AVPlayerView()
        pv.player = player
        pv.controlsStyle = .inline
        pv.setContentHuggingPriority(.defaultLow, for: .vertical)
        for (s, v) in [(from, vm.startMs), (to, vm.endMs)] {
            s.minValue = 0
            s.maxValue = Double(vm.durationMs)
            s.doubleValue = Double(v)
            s.target = self
            s.action = #selector(moved(_:))
            s.setAccessibilityLabel(vm.rangeLabel)
        }
        label.font = Tokens.typeMono
        let discard = VmButton(ButtonVm(id: "discard", icon: "", label: vm.discard, on: false, disabled: nil), iconOnly: false) { act("discard", [:]) }
        let save = VmButton(ButtonVm(id: "save", icon: "", label: vm.save, on: false, disabled: nil), iconOnly: false) { [weak self] in
            guard let self else { return }
            act("save", ["start_ms": UInt64(self.from.doubleValue), "end_ms": UInt64(self.to.doubleValue)])
        }
        save.keyEquivalent = "\r"
        let row = NSStackView(views: [label, NSView(), discard, save])
        let all = NSStackView(views: [pv, from, to, row])
        all.orientation = .vertical
        all.spacing = Tokens.space2
        all.edgeInsets = NSEdgeInsets(top: Tokens.space3, left: Tokens.space3, bottom: Tokens.space3, right: Tokens.space3)
        all.translatesAutoresizingMaskIntoConstraints = false
        addSubview(all)
        NSLayoutConstraint.activate([
            all.leadingAnchor.constraint(equalTo: leadingAnchor), all.trailingAnchor.constraint(equalTo: trailingAnchor),
            all.topAnchor.constraint(equalTo: topAnchor), all.bottomAnchor.constraint(equalTo: bottomAnchor),
        ])
        show()
    }
    required init?(coder: NSCoder) { nil }

    func stop() { player.pause() }
    func saveAll() { act("save", ["start_ms": 0, "end_ms": vm.durationMs]) }

    @objc private func moved(_ s: NSSlider) {
        // 겹치지 않게 밀어낸다.
        if s === from { to.doubleValue = max(to.doubleValue, from.doubleValue) } else { from.doubleValue = min(from.doubleValue, to.doubleValue) }
        player.pause()
        player.seek(to: CMTime(value: Int64(s.doubleValue), timescale: 1000), toleranceBefore: .zero, toleranceAfter: .zero)
        show()
    }
    private func show() {
        func t(_ ms: Double) -> String { String(format: "%d:%04.1f", Int(ms / 60_000), (ms / 1000).truncatingRemainder(dividingBy: 60)) }
        label.stringValue = "\(t(from.doubleValue)) – \(t(to.doubleValue))"
    }
}

final class CaptureScrollPanel {
    private let bridge: CoreBridge
    private var panel: CapturePanel?
    private let label = NSTextField(labelWithString: "")
    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: ScrollVm) {
        guard vm.visible else { panel?.orderOut(nil); panel = nil; return }
        label.stringValue = vm.text
        if panel == nil {
            label.font = Tokens.typeBody
            let p = CapturePanel(level: .screenSaver)
            let v = CaptureBar()
            let stop = ButtonVm(id: "stop", icon: "icon.capture.stop", label: vm.stop, on: false, disabled: nil)
            v.set([label, VmButton(stop, iconOnly: false) { [weak self] in self?.bridge.capture("scroll", ["id": "stop"]) }])
            p.contentView = v
            panel = p
        }
        if let p = panel, let v = p.contentView {
            p.place(under: vm.area.cg, size: v.fittingSize)
            p.orderFrontRegardless()
        }
    }
}
