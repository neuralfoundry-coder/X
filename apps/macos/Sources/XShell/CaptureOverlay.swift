// 영역 선택 오버레이 (specs/08 §7). 판정은 모두 코어의 선택 모델이 하고 여기서는 입력을 넘기고 상태를 그린다.
import AppKit
import Carbon.HIToolbox

final class CaptureOverlayController {
    private let bridge: CoreBridge
    private var session: UInt64?
    private var selection: CaptureSelection?
    private var panels: [CapturePanel] = []
    private var views: [OverlayView] = []

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: OverlayVm) {
        guard vm.visible else {
            if vm.session == session { close() }
            return
        }
        if vm.session == session, let s = selection { return handle(s.setMode(init: vm.`init`)) }
        close()
        guard let sel = captureSelection(init: vm.`init`) else {
            return bridge.capture("overlay", ["session": vm.session, "outcome": ["outcome": "cancel"]])
        }
        session = vm.session
        selection = sel
        for d in vm.displays {
            let v = OverlayView(display: d, vm: vm)
            v.send = { [weak self] f in if let s = self?.selection { self?.handle(f(s)) } }
            let p = CapturePanel(level: .screenSaver)
            p.takesKeys = true
            p.acceptsMouseMovedEvents = true
            p.setFrame(Geo.toAppKit(d.frame.cg), display: false)
            p.contentView = v
            p.initialFirstResponder = v
            panels.append(p)
            views.append(v)
        }
        handle(sel.state())
        panels.forEach { $0.orderFrontRegardless() }
        let mouse = NSEvent.mouseLocation
        (panels.first { NSMouseInRect(mouse, $0.frame, false) } ?? panels.first)?.makeKey()
        NSCursor.crosshair.set()
    }

    private func handle(_ json: String) {
        guard let st = VM.decode(SelectState.self, json), let session else { return }
        views.forEach { $0.show(st) }
        if let c = st.copyColor { bridge.capture("overlay", ["copy_color": c]) }
        // 결과는 뜯어보지 않고 그대로 돌려준다.
        if let o = (try? JSONSerialization.jsonObject(with: Data(json.utf8))) as? [String: Any], let out = o["outcome"] as? [String: Any] {
            bridge.capture("overlay", ["session": session, "outcome": out])
        }
    }

    private func close() {
        panels.forEach { $0.orderOut(nil); $0.contentView = nil }
        panels = []
        views = []
        selection = nil
        session = nil
        NSCursor.arrow.set()
    }
}

private final class OverlayView: NSView {
    var send: (((CaptureSelection) -> String) -> Void)?
    private let origin: CGPoint
    private let frozen = FrameSlot()
    private let hint: String?
    private var state: SelectState?
    private let bar = CaptureBar()
    private let ratio = NSPopUpButton()

    init(display d: OverlayDisplayVm, vm: OverlayVm) {
        origin = d.frame.cg.origin
        hint = vm.hint
        super.init(frame: CGRect(origin: .zero, size: d.frame.cg.size))
        if vm.freeze { frozen.set(d.image) }
        var items: [NSView] = vm.toolbar.map { b in
            VmButton(b) { [weak self] in self?.send?({ $0.action(id: b.id) }) }
        }
        if vm.ratios.count > 1 {
            ratio.addItems(withTitles: vm.ratios)
            ratio.bezelStyle = .inline
            ratio.target = self
            ratio.action = #selector(pickRatio)
            items.append(ratio)
        }
        bar.set(items)
        bar.isHidden = true
        addSubview(bar)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseMoved, .mouseEnteredAndExited, .cursorUpdate, .activeAlways, .inVisibleRect], owner: self))
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
        setAccessibilityLabel(vm.hint ?? "")
    }
    required init?(coder: NSCoder) { nil }

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }
    override func cursorUpdate(with e: NSEvent) { NSCursor.crosshair.set() }
    override func mouseEntered(with e: NSEvent) { window?.makeKey(); NSCursor.crosshair.set() }

    func show(_ s: SelectState) {
        state = s
        let at = local(s.toolbarAt)
        bar.isHidden = !s.toolbar || !bounds.contains(CGPoint(x: at.x, y: min(max(at.y, 0), bounds.maxY - 1)))
        if !bar.isHidden {
            if ratio.numberOfItems > s.ratio { ratio.selectItem(at: s.ratio) }
            let z = bar.fittingSize
            bar.frame = CGRect(x: min(max(at.x - z.width / 2, 0), max(bounds.width - z.width, 0)),
                               y: min(max(at.y, 0), max(bounds.height - z.height, 0)), width: z.width, height: z.height)
        }
        setAccessibilityValue([s.size, s.loupe?.color ?? "", s.ruler?.label ?? ""].filter { !$0.isEmpty }.joined(separator: ", "))
        needsDisplay = true
    }

    private func local(_ p: [Double]) -> CGPoint { p.count == 2 ? CGPoint(x: p[0] - origin.x, y: p[1] - origin.y) : .zero }
    private func local(_ r: CaptureRectVm) -> CGRect { r.cg.offsetBy(dx: -origin.x, dy: -origin.y) }

    // ───────── 입력 ─────────

    private func at(_ e: NSEvent) -> (Double, Double, Bool, Bool) {
        // 끌면서 다른 화면으로 나가도 전역 좌표가 이어진다.
        let p = convert(e.locationInWindow, from: nil)
        return (p.x + origin.x, p.y + origin.y, e.modifierFlags.contains(.shift), e.modifierFlags.contains(.option))
    }
    private func move(_ e: NSEvent) { let (x, y, s, a) = at(e); send?({ $0.pointerMove(x: x, y: y, shift: s, alt: a) }) }
    private func down(_ e: NSEvent) {
        let (x, y, s, a) = at(e)
        send?({ $0.pointerDown(x: x, y: y, button: UInt32(e.buttonNumber), clicks: UInt32(e.clickCount), shift: s, alt: a) })
    }
    override func mouseMoved(with e: NSEvent) { move(e) }
    override func mouseDragged(with e: NSEvent) { move(e) }
    override func mouseDown(with e: NSEvent) { down(e) }
    override func rightMouseDown(with e: NSEvent) { down(e) }
    override func mouseUp(with e: NSEvent) { let (x, y, s, a) = at(e); send?({ $0.pointerUp(x: x, y: y, shift: s, alt: a) }) }
    override func keyDown(with e: NSEvent) {
        let (n, m) = (Keys.name(e), e.modifierFlags)
        if !n.isEmpty { send?({ $0.key(name: n, shift: m.contains(.shift), alt: m.contains(.option), command: m.contains(.command)) }) }
    }
    override func performKeyEquivalent(with e: NSEvent) -> Bool { keyDown(with: e); return true }
    @objc private func pickRatio() { let i = UInt32(max(ratio.indexOfSelectedItem, 0)); send?({ $0.setRatio(index: i) }) }

    // ───────── 그리기 ─────────

    override func draw(_ dirty: NSRect) {
        guard let c = NSGraphicsContext.current?.cgContext, let s = state else { return }
        if let img = frozen.image { c.drawTopLeft(img, in: bounds) }
        let shown = (s.rect ?? s.highlight).map(local)
        // 완전히 투명한 곳은 클릭이 아래 창으로 넘어가므로 늘 조금은 칠한다.
        NSColor.black.withAlphaComponent(0.004).setFill()
        bounds.fill(using: .sourceOver)
        if s.mode == "area" || s.mode == "window" {
            let path = NSBezierPath(rect: bounds)
            if let r = shown { path.appendRect(r) }
            path.windingRule = .evenOdd
            Tokens.colorOverlayDim.setFill()
            path.fill()
        }
        if let r = shown {
            Tokens.colorBrand.setStroke()
            let b = NSBezierPath(rect: r.insetBy(dx: -0.5, dy: -0.5))
            b.lineWidth = s.rect == nil ? 2 : 1
            b.stroke()
            for h in s.handles.map(local) {
                let q = NSBezierPath(ovalIn: CGRect(x: h.x - Tokens.captureHandle / 2, y: h.y - Tokens.captureHandle / 2,
                                                    width: Tokens.captureHandle, height: Tokens.captureHandle))
                NSColor.white.setFill()
                q.fill()
                q.stroke()
            }
            if !s.size.isEmpty, bounds.intersects(r) { tag(s.size, at: local(s.sizeAt)) }
        }
        let p = local(s.crosshair)
        if s.rect == nil, s.mode != "window", bounds.contains(p) {
            NSColor.white.withAlphaComponent(0.6).setFill()
            CGRect(x: p.x, y: 0, width: 0.5, height: bounds.height).fill(using: .difference)
            CGRect(x: 0, y: p.y, width: bounds.width, height: 0.5).fill(using: .difference)
        }
        if let r = s.ruler { ruler(r) }
        if let l = s.loupe { loupe(l, c) }
        if let h = hint, s.rect == nil {
            let z = h.size(withAttributes: Self.text)
            tag(h, at: CGPoint(x: bounds.midX - z.width / 2, y: bounds.height - Tokens.hudBottomOffset))
        }
    }

    private static let text: [NSAttributedString.Key: Any] = [.font: Tokens.typeMono, .foregroundColor: NSColor.white]

    private func tag(_ t: String, at p: CGPoint) {
        let z = t.size(withAttributes: Self.text)
        let w = z.width + 2 * Tokens.space2, h = z.height + Tokens.space1
        let x = min(max(p.x, 0), max(bounds.width - w, 0)), y = min(max(p.y, 0), max(bounds.height - h, 0))
        NSColor.black.withAlphaComponent(0.75).setFill()
        NSBezierPath(roundedRect: CGRect(x: x, y: y, width: w, height: h), xRadius: Tokens.space1, yRadius: Tokens.space1).fill()
        t.draw(at: CGPoint(x: x + Tokens.space2, y: y + Tokens.space1 / 2), withAttributes: Self.text)
    }

    private func ruler(_ r: RulerVm) {
        Tokens.colorStatusCritical.setStroke()
        let b = NSBezierPath()
        for g in r.guides + [[r.from, r.to]] where g.count == 2 { b.move(to: local(g[0])); b.line(to: local(g[1])) }
        b.lineWidth = 1
        b.stroke()
        let p = local(r.to)
        if bounds.contains(p) { tag(r.label, at: CGPoint(x: p.x + Tokens.space3, y: p.y + Tokens.space3)) }
    }

    private func loupe(_ l: LoupeVm, _ c: CGContext) {
        let side = CGFloat(l.side * l.zoom)
        let box = CGRect(x: l.x - origin.x, y: l.y - origin.y, width: side, height: side)
        guard bounds.intersects(box), let d = CGDataProvider(data: Data(l.pixels) as CFData),
              let img = CGImage(width: l.side, height: l.side, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: l.side * 4,
                                space: CGColorSpace(name: CGColorSpace.sRGB)!, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
                                provider: d, decode: nil, shouldInterpolate: false, intent: .defaultIntent)
        else { return }
        c.saveGState()
        NSBezierPath(roundedRect: box, xRadius: Tokens.radiusSmall, yRadius: Tokens.radiusSmall).addClip()
        NSColor.black.setFill()
        box.fill()
        c.interpolationQuality = .none
        c.drawTopLeft(img, in: box)
        let z = CGFloat(l.zoom), mid = CGFloat(l.side / 2) * z
        NSColor.white.setStroke()
        NSBezierPath(rect: CGRect(x: box.minX + mid, y: box.minY + mid, width: z, height: z)).stroke()
        c.restoreGState()
        NSColor.white.withAlphaComponent(0.8).setStroke()
        NSBezierPath(roundedRect: box, xRadius: Tokens.radiusSmall, yRadius: Tokens.radiusSmall).stroke()
        tag(l.position, at: CGPoint(x: box.minX, y: box.maxY + 2))
        tag("    " + l.color, at: CGPoint(x: box.minX, y: box.maxY + 24))
        NSColor(rgba: l.swatch).setFill()
        CGRect(x: box.minX + Tokens.space1, y: box.maxY + 28, width: 12, height: 12).fill()
    }
}

/// 지연 캡처의 남은 시간. 포커스를 가져가지 않아 열린 메뉴가 닫히지 않는다. 누르면 취소한다.
final class CaptureCountdown {
    private let bridge: CoreBridge
    private var panel: CapturePanel?
    private let label = NSTextField(labelWithString: "")
    private var escape: EscapeKey?
    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: CountdownVm) {
        guard vm.visible else { panel?.orderOut(nil); panel = nil; escape = nil; return }
        if escape == nil { escape = EscapeKey { [weak self] in self?.bridge.capture("countdown", ["id": "cancel"]) } }
        let side = Tokens.captureCountdownSize
        if panel == nil {
            let p = CapturePanel(level: .screenSaver)
            let v = ClickView { [weak self] in self?.bridge.capture("countdown", ["id": "cancel"]) }
            v.wantsLayer = true
            v.layer?.backgroundColor = NSColor.black.withAlphaComponent(0.6).cgColor
            v.layer?.cornerRadius = side / 2
            label.font = .monospacedDigitSystemFont(ofSize: side / 2, weight: .semibold)
            label.textColor = .white
            label.translatesAutoresizingMaskIntoConstraints = false
            v.addSubview(label)
            NSLayoutConstraint.activate([label.centerXAnchor.constraint(equalTo: v.centerXAnchor), label.centerYAnchor.constraint(equalTo: v.centerYAnchor)])
            p.contentView = v
            panel = p
        }
        label.stringValue = "\(vm.seconds)"
        let r = Geo.toAppKit(vm.area.cg)
        panel?.setFrame(CGRect(x: r.midX - side / 2, y: r.midY - side / 2, width: side, height: side), display: true)
        panel?.orderFrontRegardless()
        if let p = panel { NSAccessibility.post(element: p, notification: .announcementRequested, userInfo: [.announcement: label.stringValue]) }
    }
}

final class ClickView: NSView {
    private let run: () -> Void
    init(_ run: @escaping () -> Void) { self.run = run; super.init(frame: .zero) }
    required init?(coder: NSCoder) { nil }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }
    override func mouseDown(with e: NSEvent) { run() }
}

/// 살아 있는 동안만 Esc를 전역으로 받는다 (FR-CAP-006). 권한이 필요 없고 포커스를 옮기지 않는다.
final class EscapeKey {
    private static let signature: OSType = 0x5843_4553 // XCES
    private let run: () -> Void
    private var key: EventHotKeyRef?
    private var handler: EventHandlerRef?

    init(_ run: @escaping () -> Void) {
        self.run = run
        var spec = EventTypeSpec(eventClass: OSType(kEventClassKeyboard), eventKind: UInt32(kEventHotKeyPressed))
        InstallEventHandler(GetEventDispatcherTarget(), { _, e, me in
            var id = EventHotKeyID()
            GetEventParameter(e, EventParamName(kEventParamDirectObject), EventParamType(typeEventHotKeyID), nil, MemoryLayout<EventHotKeyID>.size, nil, &id)
            guard let me, id.signature == EscapeKey.signature else { return OSStatus(eventNotHandledErr) }
            Unmanaged<EscapeKey>.fromOpaque(me).takeUnretainedValue().run()
            return noErr
        }, 1, &spec, Unmanaged.passUnretained(self).toOpaque(), &handler)
        RegisterEventHotKey(UInt32(kVK_Escape), 0, EventHotKeyID(signature: Self.signature, id: 1), GetEventDispatcherTarget(), 0, &key)
    }
    deinit {
        if let key { UnregisterEventHotKey(key) }
        if let handler { RemoveEventHandler(handler) }
    }
}
