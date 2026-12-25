// 주석 편집기 (FR-CAP-030–038). 문서는 코어가 가지고, 여기서는 그리기 명령을 그리고 입력을 돌려준다.
import AppKit

final class EditorWindow: NSWindow {
    var onCommand: ((NSEvent) -> Bool)?
    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        guard e.modifierFlags.contains(.command) else { return super.performKeyEquivalent(with: e) }
        // 메뉴 막대가 없는 앱이라 글자 입력 중의 편집 단축키를 직접 넘긴다.
        if let t = firstResponder as? NSText {
            switch Keys.name(e) {
            case "c": t.copy(nil)
            case "x": t.cut(nil)
            case "v": t.paste(nil)
            case "a": t.selectAll(nil)
            case "z": e.modifierFlags.contains(.shift) ? t.undoManager?.redo() : t.undoManager?.undo()
            default: return onCommand?(e) == true
            }
            return true
        }
        return onCommand?(e) == true || super.performKeyEquivalent(with: e)
    }
}

final class CaptureEditorController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private var window: EditorWindow?
    private let canvas = EditorCanvas()
    private let scroll = NSScrollView()
    private let tools = NSStackView(), style = NSStackView(), actions = NSStackView()
    private let status = NSTextField(labelWithString: "")
    private let suggestion = NSTextField(labelWithString: "")
    private let acceptAll = NSButton(title: "", target: nil, action: nil)
    private let zoomLabel = NSTextField(labelWithString: "")
    private let width = NSSlider()
    private let fonts = NSPopUpButton()
    private var fontNames: [String] = []
    private var shape = ""
    private var picking = false

    init(bridge: CoreBridge) { self.bridge = bridge }

    private func send(_ intent: String, _ extra: [String: Any] = [:]) {
        bridge.capture("editor", ["intent": intent].merging(extra) { a, _ in a })
    }

    func apply(_ vm: CaptureEditorVm) {
        guard vm.visible else {
            if picking { NSColorPanel.shared.close(); picking = false }
            window?.delegate = nil
            window?.close()
            window = nil
            canvas.clear()
            shape = ""
            return
        }
        let isNew = window == nil
        if isNew { build() }
        window?.title = vm.title
        canvas.apply(vm)
        rebuild(vm)
        status.stringValue = vm.status
        suggestion.stringValue = vm.suggestionLabel ?? ""
        acceptAll.title = vm.acceptAll
        acceptAll.isHidden = vm.suggestions.isEmpty
        if isNew {
            window?.layoutIfNeeded()
            fit()
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
            window?.makeFirstResponder(canvas)
            canvas.syncInput()
        }
        zoomed()
    }

    private func build() {
        let w = EditorWindow(contentRect: CGRect(x: 0, y: 0, width: Tokens.captureEditorWidth, height: Tokens.captureEditorHeight),
                             styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
        w.isReleasedWhenClosed = false
        w.delegate = self
        w.contentMinSize = CGSize(width: Tokens.captureEditorWidth / 2, height: Tokens.captureEditorHeight / 2)
        w.onCommand = { [weak self] e in self?.command(e) ?? false }
        canvas.send = { [weak self] i, x in self?.send(i, x) }
        scroll.documentView = canvas
        scroll.hasVerticalScroller = true
        scroll.hasHorizontalScroller = true
        scroll.allowsMagnification = true
        scroll.minMagnification = 0.05
        scroll.maxMagnification = 16
        scroll.contentView = CenteringClip()
        scroll.contentView.drawsBackground = true
        scroll.documentView = canvas
        NotificationCenter.default.addObserver(self, selector: #selector(zoomed), name: NSScrollView.didEndLiveMagnifyNotification, object: scroll)
        width.target = self
        width.action = #selector(setWidth)
        width.isContinuous = false
        width.widthAnchor.constraint(equalToConstant: Tokens.captureThumbWidth / 2).isActive = true
        fonts.target = self
        fonts.action = #selector(setFont)
        fonts.widthAnchor.constraint(lessThanOrEqualToConstant: Tokens.captureThumbWidth).isActive = true
        acceptAll.target = self
        acceptAll.action = #selector(acceptEvery)
        acceptAll.bezelStyle = .inline
        for l in [status, suggestion, zoomLabel] { l.font = Tokens.typeCaption; l.textColor = .secondaryLabelColor }
        for s in [tools, style, actions] { s.spacing = Tokens.space1 }
        let top = NSStackView(views: [tools, NSView(), actions])
        let bottom = NSStackView(views: [status, zoomLabel, NSView(), suggestion, acceptAll])
        let all = NSStackView(views: [top, style, scroll, bottom])
        all.orientation = .vertical
        all.alignment = .leading
        all.spacing = Tokens.space1
        all.edgeInsets = NSEdgeInsets(top: Tokens.space1, left: 0, bottom: Tokens.space1, right: 0)
        let pad = NSEdgeInsets(top: 0, left: Tokens.space2, bottom: 0, right: Tokens.space2)
        for r in [top, style, bottom] { r.edgeInsets = pad }
        w.contentView = all
        for r in [top, scroll, bottom] { r.widthAnchor.constraint(equalTo: all.widthAnchor).isActive = true }
        scroll.setContentHuggingPriority(.defaultLow, for: .vertical)
        w.center()
        window = w
    }

    /// 버튼 구성이 바뀔 때만 다시 만든다. 끄는 동안 매번 만들지 않는다.
    private func rebuild(_ vm: CaptureEditorVm) {
        width.minValue = vm.widthRange.first ?? 1
        width.maxValue = vm.widthRange.last ?? 1
        width.doubleValue = vm.width
        width.toolTip = vm.widthLabel
        width.setAccessibilityLabel(vm.widthLabel)
        let now = "\((vm.tools + vm.options + vm.actions).hashValue)|\(vm.colors)|\(vm.color)|\(vm.font)|\(vm.fonts.count)"
        guard now != shape else { return }
        shape = now
        func fill(_ s: NSStackView, _ v: [NSView]) {
            s.arrangedSubviews.forEach { $0.removeFromSuperview() }
            v.forEach(s.addArrangedSubview)
        }
        fill(tools, vm.tools.map { b in VmButton(b) { [weak self] in self?.pick("tool", b.id) } })
        fill(actions, vm.actions.map { b in VmButton(b) { [weak self] in self?.pick("action", b.id) } })
        var row: [NSView] = vm.colors.map { c in
            Swatch(c, on: c == vm.color) { [weak self] in self?.send("color", ["color": c.map(Int.init)]) }
        }
        let well = NSColorWell(style: .minimal)
        well.color = NSColor(rgba: vm.color)
        well.target = self
        well.action = #selector(setColor(_:))
        row += [well, width]
        if !vm.fonts.isEmpty {
            if fontNames != vm.fonts {
                fontNames = vm.fonts
                fonts.removeAllItems()
                // 빈 이름은 시스템 글꼴이다.
                vm.fonts.forEach { fonts.menu?.addItem(withTitle: $0.isEmpty ? NSFont.systemFont(ofSize: 0).displayName ?? "System" : $0, action: nil, keyEquivalent: "") }
            }
            fonts.selectItem(at: vm.fonts.firstIndex(of: vm.font) ?? 0)
            row.append(fonts)
        }
        row += vm.options.map { b in VmButton(b) { [weak self] in self?.pick("option", b.id) } }
        fill(style, row)
    }

    private func pick(_ intent: String, _ id: String) {
        canvas.commitText()
        send(intent, ["id": id])
        window?.makeFirstResponder(canvas)
    }

    private func command(_ e: NSEvent) -> Bool {
        let k = Keys.name(e)
        switch k {
        case "=", "+": zoom(scroll.magnification * 1.25)
        case "-": zoom(scroll.magnification / 1.25)
        case "0": fit()
        case "z", "d", "[", "]", "c", "s", "w":
            canvas.commitText()
            send("key", ["key": k, "shift": e.modifierFlags.contains(.shift), "command": true])
        default: return false
        }
        return true
    }

    private func zoom(_ m: CGFloat) { scroll.magnification = m; zoomed() }
    private func fit() {
        let v = scroll.contentSize, c = canvas.frame.size
        guard c.width > 0, c.height > 0, v.width > 0 else { return }
        // 처음에는 화면에서 본 크기를 넘지 않게 맞춘다.
        zoom(min(v.width / c.width, v.height / c.height, 1 / (window?.backingScaleFactor ?? 2)))
    }
    @objc private func zoomed() {
        zoomLabel.stringValue = "\(Int((scroll.magnification * (window?.backingScaleFactor ?? 2) * 100).rounded()))%"
        canvas.needsDisplay = true
    }

    @objc private func setWidth() { send("width", ["value": width.doubleValue]) }
    @objc private func setFont() {
        let i = fonts.indexOfSelectedItem
        if fontNames.indices.contains(i) { send("font", ["name": fontNames[i]]) }
    }
    @objc private func setColor(_ w: NSColorWell) { picking = true; send("color", ["color": w.color.rgba]) }
    @objc private func acceptEvery() { send("accept_all") }

    func windowShouldClose(_ w: NSWindow) -> Bool {
        canvas.commitText()
        send("close")
        return false
    }
}

/// 이미지가 창보다 작으면 가운데 둔다.
private final class CenteringClip: NSClipView {
    override func constrainBoundsRect(_ b: NSRect) -> NSRect {
        var r = super.constrainBoundsRect(b)
        guard let d = documentView?.frame else { return r }
        if d.width < r.width { r.origin.x = (d.width - r.width) / 2 }
        if d.height < r.height { r.origin.y = (d.height - r.height) / 2 }
        return r
    }
}

private final class Swatch: NSButton {
    private var run: (() -> Void)?
    private var color = NSColor.black
    private var on = false
    convenience init(_ c: [UInt8], on: Bool, run: @escaping () -> Void) {
        self.init(frame: .zero)
        self.run = run
        self.on = on
        color = NSColor(rgba: c)
        title = ""
        isBordered = false
        target = self
        action = #selector(tap)
        let side = Tokens.captureSwatch
        widthAnchor.constraint(equalToConstant: side).isActive = true
        heightAnchor.constraint(equalToConstant: side).isActive = true
        let hex = c.prefix(3).map { String(format: "%02X", $0) }.joined()
        toolTip = "#\(hex)"
        setAccessibilityLabel("#\(hex)")
        if on { setAccessibilityValue("1") }
    }
    @objc private func tap() { run?() }
    override func draw(_ r: NSRect) {
        let p = NSBezierPath(ovalIn: bounds.insetBy(dx: 3, dy: 3))
        color.setFill()
        p.fill()
        NSColor.separatorColor.setStroke()
        p.stroke()
        if on {
            NSColor.controlAccentColor.setStroke()
            let o = NSBezierPath(ovalIn: bounds.insetBy(dx: 1, dy: 1))
            o.lineWidth = 1.5
            o.stroke()
        }
    }
}

/// 1 pt = 원본 1픽셀. 배율은 스크롤 뷰가 맡는다.
private final class EditorCanvas: NSView, NSTextViewDelegate {
    var send: ((String, [String: Any]) -> Void)?
    private var vm: CaptureEditorVm?
    private let slot = FrameSlot()
    private var patches: [UInt64: CGImage] = [:]
    private var input: NSTextView?
    private var token: UInt64?

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    private var origin: CGPoint { vm?.crop.cg.origin ?? .zero }
    private var zoom: CGFloat { max(enclosingScrollView?.magnification ?? 1, 0.01) }

    func clear() { input?.removeFromSuperview(); input = nil; token = nil; vm = nil; patches = [:]; slot.set(nil) }

    func apply(_ v: CaptureEditorVm) {
        vm = v
        slot.set(v.image)
        let used = v.prims.compactMap { $0.op == "patch" ? $0.image : nil }
        patches = Dictionary(used.compactMap { r in (patches[r.id] ?? Frames.image(r)).map { (r.id, $0) } }, uniquingKeysWith: { a, _ in a })
        let size = v.crop.cg.size
        if frame.size != size { setFrameSize(size) }
        syncInput()
        setAccessibilityLabel(v.title)
        setAccessibilityValue(v.status)
        needsDisplay = true
    }

    // ───────── 글자 입력 (IME를 위해 NSTextView를 쓴다) ─────────

    func syncInput() {
        guard let t = vm?.textInput else {
            if input != nil { input?.removeFromSuperview(); input = nil; token = nil; window?.makeFirstResponder(self) }
            return
        }
        let font = Self.font(t.font, t.size, t.bold)
        if token != t.token {
            input?.removeFromSuperview()
            let v = NSTextView(frame: .zero)
            v.isRichText = false
            v.drawsBackground = false
            v.allowsUndo = true
            v.textContainerInset = .zero
            v.textContainer?.lineFragmentPadding = 0
            v.textContainer?.widthTracksTextView = false
            v.textContainer?.size = CGSize(width: CGFloat.greatestFiniteMagnitude, height: .greatestFiniteMagnitude)
            v.isHorizontallyResizable = true
            v.delegate = self
            v.string = t.text
            addSubview(v)
            input = v
            token = t.token
        }
        guard let v = input else { return }
        v.font = font
        v.textColor = NSColor(rgba: t.color)
        v.insertionPointColor = NSColor(rgba: t.color)
        v.minSize = CGSize(width: t.size, height: font.ascender - font.descender)
        v.setFrameOrigin(CGPoint(x: t.x - origin.x, y: t.y - origin.y))
        v.sizeToFit()
        if window?.firstResponder !== v { window?.makeFirstResponder(v); v.selectAll(nil) }
    }

    func commitText() {
        guard let v = input, let t = token else { return }
        token = nil
        input = nil
        let s = v.string
        v.removeFromSuperview()
        send?("text", ["token": t, "text": s])
    }

    func textView(_ v: NSTextView, doCommandBy s: Selector) -> Bool {
        // Esc는 확정, Return은 줄바꿈, ⌘Return도 확정.
        if s == #selector(NSResponder.cancelOperation(_:)) || NSApp.currentEvent.map({ Keys.name($0) == "enter" && $0.modifierFlags.contains(.command) }) == true {
            commitText()
            window?.makeFirstResponder(self)
            return true
        }
        return false
    }

    // ───────── 입력 ─────────

    private func at(_ e: NSEvent) -> [String: Any] {
        let p = convert(e.locationInWindow, from: nil)
        return ["x": p.x + origin.x, "y": p.y + origin.y, "shift": e.modifierFlags.contains(.shift)]
    }
    override func mouseDown(with e: NSEvent) {
        commitText()
        window?.makeFirstResponder(self)
        let p = convert(e.locationInWindow, from: nil)
        if let s = vm?.suggestions.first(where: { local($0.rect).contains(p) }) { send?("accept_suggestion", ["id": s.id]); return }
        send?("down", at(e).merging(["clicks": e.clickCount, "zoom": Double(zoom)]) { a, _ in a })
    }
    override func mouseDragged(with e: NSEvent) { autoscroll(with: e); send?("drag", at(e)) }
    override func mouseUp(with e: NSEvent) { send?("up", [:]) }
    override func keyDown(with e: NSEvent) {
        let k = Keys.name(e)
        if k.isEmpty { return super.keyDown(with: e) }
        send?("key", ["key": k, "shift": e.modifierFlags.contains(.shift), "command": false])
    }

    // ───────── 그리기 ─────────

    private func local(_ r: CaptureRectVm) -> CGRect { r.cg.offsetBy(dx: -origin.x, dy: -origin.y) }

    /// 내보낼 때 코어가 쓰는 글꼴 고르기와 같다 (x-pal-macos capture/image.rs).
    static func font(_ name: String, _ size: Double, _ bold: Bool) -> NSFont {
        let sys = bold ? NSFont.boldSystemFont(ofSize: size) : NSFont.systemFont(ofSize: size)
        if name.isEmpty { return sys }
        var d = NSFontDescriptor().withFamily(name)
        if bold { d = d.withSymbolicTraits(.bold) }
        return NSFont(descriptor: d, size: size) ?? sys
    }

    override func draw(_ dirty: NSRect) {
        guard let c = NSGraphicsContext.current?.cgContext, let vm else { return }
        let o = origin
        c.saveGState()
        c.clip(to: bounds)
        c.translateBy(x: -o.x, y: -o.y)
        if let img = slot.image { c.drawTopLeft(img, in: CGRect(x: 0, y: 0, width: img.width, height: img.height)) }
        for p in vm.prims { draw(p, c) }
        c.restoreGState()
        let px = 1 / zoom
        if let r = vm.selection { box(local(r), NSColor.controlAccentColor, px, dash: false) }
        for s in vm.suggestions { box(local(s.rect), Tokens.colorStatusWarning, 2 * px, dash: true) }
        if let r = vm.cropDraft.map(local) {
            let dim = NSBezierPath(rect: bounds)
            dim.appendRect(r)
            dim.windingRule = .evenOdd
            Tokens.colorOverlayDim.setFill()
            dim.fill()
            box(r, .white, px, dash: false)
        }
        let h = Tokens.captureHandle * px
        for q in vm.handles where q.count == 2 {
            let b = NSBezierPath(ovalIn: CGRect(x: q[0] - o.x - h / 2, y: q[1] - o.y - h / 2, width: h, height: h))
            b.lineWidth = px
            NSColor.white.setFill()
            NSColor.controlAccentColor.setStroke()
            b.fill()
            b.stroke()
        }
    }

    private func box(_ r: CGRect, _ color: NSColor, _ w: CGFloat, dash: Bool) {
        let b = NSBezierPath(rect: r)
        b.lineWidth = w
        if dash { b.setLineDash([4 * w, 3 * w], count: 2, phase: 0) }
        color.setStroke()
        b.stroke()
    }

    private func draw(_ p: PrimVm, _ c: CGContext) {
        switch p.op {
        case "path":
            let path = CGMutablePath()
            for k in p.cmds ?? [] {
                switch k {
                case .move(let a): path.move(to: a)
                case .line(let a): path.addLine(to: a)
                case .curve(let a, let b, let e): path.addCurve(to: e, control1: a, control2: b)
                case .close: path.closeSubpath()
                }
            }
            c.saveGState()
            if p.multiply == true { c.setBlendMode(.multiply) }
            c.setLineCap(.round)
            c.setLineJoin(.round)
            if let f = p.fill { c.addPath(path); c.setFillColor(NSColor(rgba: f).cgColor); c.fillPath() }
            if let s = p.stroke {
                c.addPath(path)
                c.setStrokeColor(NSColor(rgba: s).cgColor)
                c.setLineWidth(p.width ?? 1)
                c.strokePath()
            }
            c.restoreGState()
        case "text":
            (p.text ?? "").draw(at: CGPoint(x: p.x ?? 0, y: p.y ?? 0), withAttributes: [
                .font: Self.font(p.font ?? "", p.size ?? 13, p.bold ?? false), .foregroundColor: NSColor(rgba: p.color ?? []),
            ])
        case "patch":
            if let r = p.rect, let i = p.image, let img = patches[i.id] {
                c.saveGState()
                c.interpolationQuality = .none
                c.drawTopLeft(img, in: r.cg)
                c.restoreGState()
            }
        default: break
        }
    }
}
