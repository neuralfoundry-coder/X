// 고정 창 (FR-CAP-040–043). 끌어 옮기고, 스크롤로 크기, ⌥스크롤로 불투명도, 오른쪽 클릭으로 메뉴.
import AppKit

final class CapturePins {
    private let bridge: CoreBridge
    private var pins: [Int64: (panel: CapturePanel, view: PinView)] = [:]
    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: PinsVm) {
        let ids = Set(vm.items.map(\.id))
        for (id, p) in pins where !ids.contains(id) { p.panel.orderOut(nil); pins[id] = nil }
        for p in vm.items {
            let isNew = pins[p.id] == nil
            let (panel, view) = pins[p.id] ?? make(p.id)
            view.apply(p)
            panel.alphaValue = p.opacity
            panel.ignoresMouseEvents = p.clickThrough
            let f = Geo.toAppKit(p.frame.cg)
            if panel.frame != f { panel.setFrame(f, display: true) }
            if isNew {
                pins[p.id] = (panel, view)
                panel.orderFrontRegardless()
                // 캡처에서 고정 창을 남길지 정할 때 코어가 쓴다.
                bridge.capture("pin", ["id": p.id, "action": "window", "number": panel.windowNumber])
            }
        }
    }

    private func make(_ id: Int64) -> (CapturePanel, PinView) {
        let p = CapturePanel(level: .floating)
        p.takesKeys = true
        p.hasShadow = true
        let v = PinView { [weak self] a, extra in
            self?.bridge.capture("pin", ["id": id, "action": a].merging(extra) { a, _ in a })
        }
        p.contentView = v
        p.initialFirstResponder = v
        return (p, v)
    }
}

private final class PinView: NSView {
    private let act: (String, [String: Any]) -> Void
    private let slot = FrameSlot()
    private var vm: PinVm?
    private var grab: CGPoint?
    /// 모서리를 끌면 맞은편 모서리를 두고 비율대로 크기를 바꾼다.
    private var anchor: CGPoint?

    init(act: @escaping (String, [String: Any]) -> Void) {
        self.act = act
        super.init(frame: .zero)
        wantsLayer = true
        layer?.contentsGravity = .resize
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.separatorColor.cgColor
        setAccessibilityElement(true)
        setAccessibilityRole(.image)
    }
    required init?(coder: NSCoder) { nil }

    func apply(_ p: PinVm) {
        vm = p
        slot.set(p.image)
        layer?.contents = slot.image
        setAccessibilityLabel(p.label)
        setAccessibilityCustomActions(p.menu.filter { $0.disabled == nil }.map { b in
            NSAccessibilityCustomAction(name: b.label) { [weak self] in self?.act(b.id, [:]); return true }
        })
    }

    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }

    override func mouseDown(with e: NSEvent) {
        window?.makeKey()
        if e.clickCount == 2 { act("close", [:]); return }
        let p = e.locationInWindow, f = window?.frame ?? .zero, z = Tokens.captureHandle * 2
        let left = p.x < z, right = p.x > bounds.width - z, bottom = p.y < z, top = p.y > bounds.height - z
        grab = p
        anchor = (left || right) && (top || bottom) ? CGPoint(x: left ? f.maxX : f.minX, y: bottom ? f.maxY : f.minY) : nil
    }
    override func mouseDragged(with e: NSEvent) {
        guard let g = grab, let w = window else { return }
        let m = NSEvent.mouseLocation
        if let a = anchor {
            let ratio = bounds.height / max(bounds.width, 1)
            let width = max(abs(m.x - a.x), abs(m.y - a.y) / max(ratio, 0.001), Tokens.space6)
            let size = CGSize(width: width, height: width * ratio)
            w.setFrame(CGRect(x: m.x < a.x ? a.x - size.width : a.x, y: m.y < a.y ? a.y - size.height : a.y, width: size.width, height: size.height), display: true)
            return
        }
        w.setFrameOrigin(CGPoint(x: m.x - g.x, y: m.y - g.y))
    }
    override func mouseUp(with e: NSEvent) { if grab != nil { grab = nil; anchor = nil; moved() } }

    private func moved() {
        guard let f = window?.frame else { return }
        let r = Geo.toCore(f)
        act("moved", ["x": r.minX, "y": r.minY, "w": r.width])
    }

    override func scrollWheel(with e: NSEvent) {
        let d = e.scrollingDeltaY * (e.hasPreciseScrollingDeltas ? 0.004 : 0.05)
        guard d != 0 else { return }
        if e.modifierFlags.contains(.option) {
            act("opacity", ["value": (vm?.opacity ?? 1) + d])
        } else {
            act("zoom", ["factor": 1 + d])
        }
    }
    override func magnify(with e: NSEvent) { act("zoom", ["factor": 1 + e.magnification]) }

    override func menu(for e: NSEvent) -> NSMenu? {
        let m = NSMenu()
        m.autoenablesItems = false
        for b in vm?.menu ?? [] {
            let i = NSMenuItem(title: b.label, action: #selector(pick(_:)), keyEquivalent: "")
            i.target = self
            i.representedObject = b.id
            i.image = Icons.image(b.icon)
            i.state = b.on ? .on : .off
            i.isEnabled = b.disabled == nil
            m.addItem(i)
        }
        return m
    }
    @objc private func pick(_ i: NSMenuItem) { if let id = i.representedObject as? String { act(id, [:]) } }

    override func keyDown(with e: NSEvent) {
        let step: CGFloat = e.modifierFlags.contains(.shift) ? 10 : 1
        var d = CGPoint.zero
        switch Keys.name(e) {
        case "escape", "delete": return act("close", [:])
        case "left": d.x = -step
        case "right": d.x = step
        case "up": d.y = step
        case "down": d.y = -step
        default: return super.keyDown(with: e)
        }
        guard let w = window else { return }
        w.setFrameOrigin(CGPoint(x: w.frame.minX + d.x, y: w.frame.minY + d.y))
        moved()
    }
    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard e.modifierFlags.contains(.command) else { return false }
        switch Keys.name(e) {
        case "c": act("copy", [:])
        case "s": act("save", [:])
        case "w": act("close", [:])
        default: return false
        }
        return true
    }
}
