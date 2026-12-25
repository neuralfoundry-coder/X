// 팔레트 (06 팔레트, specs/01 §7). 숨겨 둔 창을 미리 만들어 둔다 (FR-LAU-001).
import AppKit
import QuickLookThumbnailing

final class PalettePanel: NSPanel {
    override var canBecomeKey: Bool { true }
    override var canBecomeMain: Bool { false }
}

final class PaletteField: NSTextField {
    var onKey: ((NSEvent) -> Bool)?
    override func performKeyEquivalent(with event: NSEvent) -> Bool {
        if onKey?(event) == true { return true }
        return super.performKeyEquivalent(with: event)
    }
}

final class PaletteRowView: NSView {
    let icon = NSImageView()
    let title = NSTextField(labelWithString: "")
    let subtitle = NSTextField(labelWithString: "")
    let accessory = NSTextField(labelWithString: "")
    private var enabled = true
    /// 선택한 줄은 강조색 배경 위에 있으므로 글자와 아이콘을 그에 맞는 색으로 바꾼다.
    var selected = false {
        didSet {
            needsDisplay = true
            let on = NSColor.alternateSelectedControlTextColor
            let body: NSColor = enabled ? .labelColor : .disabledControlTextColor
            let text = NSMutableAttributedString(attributedString: title.attributedStringValue)
            text.addAttribute(.foregroundColor, value: selected ? on.withAlphaComponent(enabled ? 1 : 0.6) : body,
                              range: NSRange(location: 0, length: text.length))
            title.attributedStringValue = text
            subtitle.textColor = selected ? on.withAlphaComponent(0.85) : .secondaryLabelColor
            accessory.textColor = selected ? on.withAlphaComponent(0.85) : .tertiaryLabelColor
            icon.contentTintColor = selected ? on : nil
        }
    }

    init() {
        super.init(frame: .zero)
        wantsLayer = true
        title.font = Tokens.typeBody
        title.lineBreakMode = .byTruncatingTail
        subtitle.font = Tokens.typeCaption
        subtitle.textColor = .secondaryLabelColor
        subtitle.lineBreakMode = .byTruncatingTail
        accessory.font = Tokens.typeCaption
        accessory.textColor = .tertiaryLabelColor
        accessory.alignment = .right
        let texts = NSStackView(views: [title, subtitle])
        texts.orientation = .vertical
        texts.alignment = .leading
        texts.spacing = 0
        texts.setContentHuggingPriority(.defaultLow - 1, for: .horizontal)
        let row = NSStackView(views: [icon, texts, accessory])
        row.spacing = Tokens.space3
        // 기본 배치(gravity areas)는 남는 폭을 뒤에 비워 두어 단축키 표시가 제목 옆에 붙는다.
        row.distribution = .fill
        row.edgeInsets = NSEdgeInsets(top: 0, left: Tokens.space3, bottom: 0, right: Tokens.space3)
        row.translatesAutoresizingMaskIntoConstraints = false
        addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: leadingAnchor),
            row.trailingAnchor.constraint(equalTo: trailingAnchor),
            row.topAnchor.constraint(equalTo: topAnchor),
            row.bottomAnchor.constraint(equalTo: bottomAnchor),
            icon.widthAnchor.constraint(equalToConstant: Tokens.paletteIconSize),
            icon.heightAnchor.constraint(equalToConstant: Tokens.paletteIconSize),
            heightAnchor.constraint(equalToConstant: Tokens.paletteRowHeight),
        ])
        accessory.setContentHuggingPriority(.required, for: .horizontal)
        accessory.setContentCompressionResistancePriority(.required, for: .horizontal)
        setAccessibilityRole(.row)
    }
    required init?(coder: NSCoder) { fatalError() }

    func apply(_ r: RowVm) {
        icon.image = Icons.image(r.icon, size: Tokens.paletteIconSize)
        enabled = r.disabledReason == nil
        let attr = NSMutableAttributedString(string: r.title, attributes: [.font: Tokens.typeBody])
        let chars = Array(r.title.unicodeScalars)
        for h in r.highlight where h.count == 2 {
            let start = Int(h[0]), end = Int(h[1])
            guard start < end, end <= chars.count else { continue }
            let prefix = String(String.UnicodeScalarView(chars[0..<start]))
            let mid = String(String.UnicodeScalarView(chars[start..<end]))
            let loc = (prefix as NSString).length
            attr.addAttribute(.font, value: NSFont.systemFont(ofSize: Tokens.typeBodySize, weight: .bold), range: NSRange(location: loc, length: (mid as NSString).length))
        }
        title.attributedStringValue = attr
        let sub = r.disabledReason ?? r.subtitle
        subtitle.stringValue = sub
        subtitle.isHidden = sub.isEmpty
        accessory.stringValue = [r.shortcut, r.badge, r.source].filter { !$0.isEmpty }.joined(separator: "  ")
        setAccessibilityLabel(r.title + (sub.isEmpty ? "" : ", " + sub))
    }

    override func draw(_ dirtyRect: NSRect) {
        if selected {
            NSColor.selectedContentBackgroundColor.withAlphaComponent(0.9).setFill()
            NSBezierPath(roundedRect: bounds.insetBy(dx: 6, dy: 1), xRadius: Tokens.radiusSmall, yRadius: Tokens.radiusSmall).fill()
        }
    }
}

/// 미리보기: 견본·이미지·본문·정보 (FR-LAU-009, FR-LAU-083). 파일 섬네일은 OS의 별도 프로세스가 만든다.
final class PalettePreviewView: NSStackView {
    private let swatch = NSView()
    private let image = NSImageView()
    private let text = NSTextField(wrappingLabelWithString: "")
    private let meta = NSTextField(wrappingLabelWithString: "")
    private var thumbnailPath: String?
    private var shown: PreviewVm?

    init() {
        super.init(frame: .zero)
        orientation = .vertical
        alignment = .leading
        spacing = Tokens.space2
        edgeInsets = NSEdgeInsets(top: Tokens.space2, left: Tokens.space3, bottom: Tokens.space2, right: Tokens.space3)
        swatch.wantsLayer = true
        swatch.layer?.cornerRadius = Tokens.radiusSmall
        image.imageScaling = .scaleProportionallyDown
        text.font = Tokens.typeMono
        text.maximumNumberOfLines = 14
        text.isSelectable = false
        meta.font = Tokens.typeCaption
        meta.textColor = .secondaryLabelColor
        meta.isSelectable = false
        for v in [swatch, image, text, meta] as [NSView] {
            v.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
            addArrangedSubview(v)
        }
        NSLayoutConstraint.activate([
            swatch.widthAnchor.constraint(equalTo: widthAnchor, constant: -2 * Tokens.space3),
            swatch.heightAnchor.constraint(equalToConstant: Tokens.paletteRowHeight),
            image.heightAnchor.constraint(lessThanOrEqualToConstant: Tokens.paletteRowHeight * 4),
            image.widthAnchor.constraint(lessThanOrEqualTo: widthAnchor, constant: -2 * Tokens.space3),
        ])
    }
    required init?(coder: NSCoder) { fatalError() }

    func apply(_ p: PreviewVm) {
        if p == shown { return }
        shown = p
        let color = p.swatch.flatMap(Icons.color)
        swatch.isHidden = color == nil
        swatch.layer?.backgroundColor = color?.cgColor
        text.stringValue = p.title.isEmpty ? p.body : p.body.isEmpty ? p.title : p.title + "\n\n" + p.body
        text.isHidden = text.stringValue.isEmpty
        meta.stringValue = p.meta.filter { $0.count == 2 }.map { "\($0[0])  \($0[1])" }.joined(separator: "\n")
        meta.isHidden = meta.stringValue.isEmpty
        if let png = p.imagePng {
            setImage(NSImage(data: Data(png)))
        } else if let path = p.thumbnailPath {
            if path != thumbnailPath { loadThumbnail(path) }
        } else {
            setImage(nil)
        }
        thumbnailPath = p.thumbnailPath
    }

    func clear() {
        shown = nil
        thumbnailPath = nil
        setImage(nil)
        text.stringValue = ""
        meta.stringValue = ""
    }

    private func setImage(_ i: NSImage?) {
        image.image = i
        image.isHidden = i == nil
    }

    private func loadThumbnail(_ path: String) {
        setImage(nil)
        let side = Tokens.paletteRowHeight * 4
        let req = QLThumbnailGenerator.Request(fileAt: URL(fileURLWithPath: path), size: CGSize(width: side, height: side),
                                               scale: window?.backingScaleFactor ?? 2, representationTypes: .thumbnail)
        QLThumbnailGenerator.shared.generateBestRepresentation(for: req) { [weak self] rep, _ in
            DispatchQueue.main.async {
                guard let self, self.thumbnailPath == path, let rep else { return }
                self.setImage(rep.nsImage)
            }
        }
    }
}

final class PaletteController: NSObject, NSTextFieldDelegate {
    private let bridge: CoreBridge
    private let panel: PalettePanel
    private let field = PaletteField()
    private let chip = NSTextField(labelWithString: "")
    private let list = NSStackView()
    private let message = NSTextField(labelWithString: "")
    private let footer = NSTextField(labelWithString: "")
    private let preview = PalettePreviewView()
    private var headings: [NSTextField] = []
    private var rowViews: [PaletteRowView] = []
    private var widths: [ObjectIdentifier: NSLayoutConstraint] = [:]
    private var vm: PaletteVm?
    private var generation: UInt64 = 0
    /// 열릴 때 코어가 정한 디스플레이 번호와 윗변. 닫힐 때까지 지킨다.
    private var opened: (display: Int, top: Int)?
    private var previousApp: NSRunningApplication?
    private var heightConstraint: NSLayoutConstraint!

    init(bridge: CoreBridge) {
        self.bridge = bridge
        panel = PalettePanel(contentRect: NSRect(x: 0, y: 0, width: Tokens.paletteWidth, height: 300),
                             styleMask: [.nonactivatingPanel, .fullSizeContentView, .borderless],
                             backing: .buffered, defer: false)
        super.init()
        panel.level = .popUpMenu
        panel.isFloatingPanel = true
        panel.hidesOnDeactivate = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.animationBehavior = .none

        let fx = NSVisualEffectView()
        fx.material = .popover
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = Tokens.paletteRadius
        fx.layer?.masksToBounds = true
        panel.contentView = fx

        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = Tokens.typeInput
        field.delegate = self
        field.cell?.wraps = false
        field.cell?.isScrollable = true
        field.setAccessibilityRole(.comboBox)
        field.onKey = { [weak self] e in self?.keyEquivalent(e) ?? false }
        chip.font = Tokens.typeCaption
        chip.wantsLayer = true
        chip.isHidden = true
        let top = NSStackView(views: [chip, field])
        top.edgeInsets = NSEdgeInsets(top: Tokens.space3, left: Tokens.space4, bottom: Tokens.space3, right: Tokens.space4)
        list.orientation = .vertical
        list.spacing = 0
        list.alignment = .width
        list.setAccessibilityRole(.list)
        message.textColor = .secondaryLabelColor
        message.alignment = .center
        footer.font = Tokens.typeCaption
        footer.textColor = .tertiaryLabelColor
        preview.isHidden = true
        let sep = NSBox(); sep.boxType = .separator
        let body = NSStackView(views: [list, preview])
        body.alignment = .top
        body.distribution = .fill
        // 결과 목록이 남는 폭을 모두 차지한다.
        list.setContentHuggingPriority(.defaultLow - 1, for: .horizontal)
        list.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        preview.setContentHuggingPriority(.required, for: .horizontal)
        let v = NSStackView(views: [top, sep, message, body, footer])
        v.orientation = .vertical
        v.alignment = .width
        v.spacing = Tokens.space1
        v.edgeInsets = NSEdgeInsets(top: 0, left: 0, bottom: Tokens.space2, right: 0)
        v.translatesAutoresizingMaskIntoConstraints = false
        fx.addSubview(v)
        heightConstraint = fx.heightAnchor.constraint(equalToConstant: 120)
        NSLayoutConstraint.activate([
            v.leadingAnchor.constraint(equalTo: fx.leadingAnchor),
            v.trailingAnchor.constraint(equalTo: fx.trailingAnchor),
            v.topAnchor.constraint(equalTo: fx.topAnchor),
            fx.widthAnchor.constraint(equalToConstant: Tokens.paletteWidth),
            preview.widthAnchor.constraint(equalToConstant: Tokens.paletteWidth * 0.42),
            // 폭 정렬만으로는 글자 폭에 머물러 오른쪽에 붙는다. 가운데 정렬이 듣게 폭을 준다.
            message.widthAnchor.constraint(equalTo: v.widthAnchor),
            footer.widthAnchor.constraint(equalTo: v.widthAnchor),
        ])
        footer.alignment = .center
        NotificationCenter.default.addObserver(self, selector: #selector(resigned), name: NSWindow.didResignKeyNotification, object: panel)
    }

    // MARK: 뷰 모델

    func apply(_ vm: PaletteVm) {
        if vm.generation < generation { return }  // 낮은 세대는 버린다
        generation = vm.generation
        self.vm = vm
        if !vm.visible { hide(); return }
        if field.currentEditor() == nil || field.stringValue != vm.query && !isComposing() {
            if field.stringValue != vm.query { field.stringValue = vm.query }
        }
        field.placeholderString = vm.placeholder
        switch vm.mode.mode {
        case "args":
            chip.isHidden = false
            chip.stringValue = " \(vm.mode.chip ?? "") › \(vm.mode.argLabel ?? "") "
        case "sub":
            chip.isHidden = false
            chip.stringValue = " \(vm.mode.title ?? "") "
        default:
            chip.isHidden = true
        }
        let rows = vm.actions ?? vm.rows
        while rowViews.count < rows.count {
            let r = PaletteRowView()
            let click = NSClickGestureRecognizer(target: self, action: #selector(clicked(_:)))
            r.addGestureRecognizer(click)
            rowViews.append(r)
        }
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        // 구획 제목을 첫 행 앞에 넣는다. 창에 다 들어가지 않으면 행을 우선한다.
        var titles: [Int: String] = [:]
        var used = 0
        for s in vm.actions == nil ? vm.sections : [] {
            if !s.title.isEmpty, !s.rows.isEmpty { titles[used] = s.title }
            used += s.rows.count
        }
        let fixed = Tokens.paletteInputHeight + (vm.message == nil ? 0 : 28) + 34
        let headingHeight = Tokens.space4 + Tokens.space1
        if fixed + CGFloat(rows.count) * Tokens.paletteRowHeight + CGFloat(titles.count) * headingHeight > Tokens.paletteMaxHeight {
            titles = [:]
        }
        var nextHeading = 0
        for (i, r) in rows.enumerated() {
            if let t = titles[i] {
                if nextHeading == headings.count { headings.append(makeHeading(headingHeight)) }
                let h = headings[nextHeading]
                nextHeading += 1
                h.stringValue = "   " + t
                list.addArrangedSubview(h)
                h.leadingAnchor.constraint(equalTo: list.leadingAnchor).isActive = true
            }
            let view = rowViews[i]
            view.apply(r)
            view.selected = UInt32(i) == vm.selected
            list.addArrangedSubview(view)
            // 행 폭을 명시한다 (스택 뷰의 폭 정렬만으로는 첫 행이 줄어드는 경우가 있었다).
            let rowWidth = (vm.preview != nil && vm.actions == nil) ? Tokens.paletteWidth * 0.58 : Tokens.paletteWidth
            if let c = widths[ObjectIdentifier(view)] {
                c.constant = rowWidth
            } else {
                view.translatesAutoresizingMaskIntoConstraints = false
                let c = view.widthAnchor.constraint(equalToConstant: rowWidth)
                c.isActive = true
                widths[ObjectIdentifier(view)] = c
            }
        }
        message.stringValue = vm.message ?? ""
        message.isHidden = vm.message == nil
        footer.stringValue = vm.footer.map { "\($0.keys) \($0.label)" }.joined(separator: "    ")
        if let p = vm.preview, vm.actions == nil {
            preview.isHidden = false
            preview.apply(p)
        } else {
            preview.isHidden = true
        }
        let rowsHeight = CGFloat(rows.count) * Tokens.paletteRowHeight + CGFloat(titles.count) * headingHeight
        let previewHeight = preview.isHidden ? 0 : preview.fittingSize.height
        let h = min(Tokens.paletteMaxHeight, fixed + max(rowsHeight, previewHeight))
        // 한 질의 안에서는 창 높이를 줄이지 않는다.
        heightConstraint.isActive = true
        heightConstraint.constant = max(h, panel.isVisible ? heightConstraint.constant : 0)
        if !panel.isVisible { show() } else { reposition() }
    }

    private func makeHeading(_ height: CGFloat) -> NSTextField {
        let t = NSTextField(labelWithString: "")
        t.font = Tokens.typeCaption
        t.textColor = .secondaryLabelColor
        t.heightAnchor.constraint(equalToConstant: height).isActive = true
        return t
    }

    private func isComposing() -> Bool {
        (field.currentEditor() as? NSTextView)?.hasMarkedText() ?? false
    }

    private func show() {
        previousApp = NSWorkspace.shared.frontmostApplication
        opened = nil
        heightConstraint.constant = max(heightConstraint.constant, 120)
        reposition()
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        panel.makeFirstResponder(field)
    }

    /// 자리는 코어가 정한다 (FR-LAU-002). X가 활성화되기 전의 `NSScreen.main`은 활성 창이 있는 디스플레이다.
    private func reposition() {
        let screens = NSScreen.screens
        let rect = { (r: NSRect) -> [String: Int] in
            let c = ScreenSpace.toCocoa(r)  // 위아래를 뒤집는 식은 양쪽이 같다.
            return ["x": Int(c.minX), "y": Int(c.minY), "w": Int(c.width), "h": Int(c.height)]
        }
        let p = ScreenSpace.pointer
        let h = max(panel.contentView!.fittingSize.height, heightConstraint.constant)
        var input: [String: Any] = [
            "displays": screens.map { [rect($0.frame), rect($0.visibleFrame)] },
            "active": screens.firstIndex { $0 == NSScreen.main } ?? 0,
            "pointer": [Int(p.x), Int(p.y)], "on_pointer_display": vm?.onPointerDisplay == true,
            "width": Int(Tokens.paletteWidth), "height": Int(h.rounded(.up)), "top": Double(Tokens.paletteTopRatio),
        ]
        if let o = opened { input["opened"] = [o.display, o.top] }
        guard let out = CoreBridge.calc("palette", input), let f = out["frame"] as? [String: Double],
              let x = f["x"], let y = f["y"], let w = f["w"], let height = f["h"] else { return }
        if let d = out["display"] as? Int, let t = out["top"] as? Int { opened = (d, t) }
        panel.setFrame(ScreenSpace.toCocoa(CGRect(x: x, y: y, width: w, height: height)), display: true)
    }

    private func hide() {
        guard panel.isVisible else { return }
        panel.orderOut(nil)
        heightConstraint.constant = 120
        preview.clear()
        let previous = previousApp
        previousApp = nil
        if vm?.handoff == true {
            // 다른 앱이나 창이 앞으로 온다. 이전 앱을 활성화하면 서로 겨루므로 비켜 준다.
            // 여는 데 실패해 X가 그대로 활성이면 그때 돌려준다.
            DispatchQueue.main.asyncAfter(deadline: .now() + 1) { [weak self] in
                guard let self, !self.panel.isVisible, NSApp.isActive, NSApp.keyWindow == nil else { return }
                previous?.activate()
            }
            return
        }
        // 이전 창으로 포커스를 돌려준다 (FR-LAU-003).
        // 사용자가 다른 앱을 눌러 닫혔으면 X는 이미 비활성이다. 그때 포커스를 뺏지 않는다.
        if NSApp.isActive, let p = previous, p != NSRunningApplication.current { p.activate() }
    }

    @objc private func resigned() {
        if panel.isVisible, vm?.keepOnBlur != true { bridge.palette(["intent": "close"]) }
    }

    @objc private func clicked(_ g: NSClickGestureRecognizer) {
        guard let v = g.view as? PaletteRowView, let i = rowViews.firstIndex(of: v), let vm else { return }
        let rows = vm.actions ?? vm.rows
        guard i < rows.count else { return }
        bridge.palette(["intent": "activate_row", "id": rows[i].id])
    }

    // MARK: 입력 → 의도

    func controlTextDidChange(_ obj: Notification) {
        // 조합 중인 글자도 포함해 보낸다 (FR-LAU-031).
        let text = (field.currentEditor() as? NSTextView)?.string ?? field.stringValue
        bridge.palette(["intent": "query_changed", "text": text, "composing": isComposing()])
    }

    func control(_ control: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool {
        switch sel {
        case #selector(NSResponder.moveUp(_:)): bridge.palette(["intent": "move", "delta": -1]); return true
        case #selector(NSResponder.moveDown(_:)): bridge.palette(["intent": "move", "delta": 1]); return true
        case #selector(NSResponder.insertNewline(_:)):
            // 조합 중 Enter는 확정과 실행을 한 번에 (FR-LAU-036).
            let secondary = NSEvent.modifierFlags.contains(.command)
            bridge.palette(["intent": "activate", "secondary": secondary]); return true
        case #selector(NSResponder.cancelOperation(_:)): bridge.palette(["intent": "back"]); return true
        case #selector(NSResponder.insertTab(_:)): bridge.palette(["intent": "complete"]); return true
        case #selector(NSResponder.insertBacktab(_:)): bridge.palette(["intent": "move", "delta": -1]); return true
        default: return false
        }
    }

    /// 한글 자판에서는 글자가 한글로 오므로 자리(가상 키 코드)로 본다.
    private static let latin: [UInt16: String] = [40: "k", 8: "c", 35: "p", 3: "f"]

    private func keyEquivalent(_ e: NSEvent) -> Bool {
        guard e.modifierFlags.contains(.command), let typed = e.charactersIgnoringModifiers?.lowercased() else { return false }
        let ch = typed.first?.isASCII == true ? typed : Self.latin[e.keyCode] ?? typed
        if e.modifierFlags.contains(.shift), ["c", "p", "f"].contains(ch) {
            bridge.palette(["intent": "shortcut", "key": "⇧" + ch.uppercased()]); return true
        }
        // 입력란에 글이 있으면 ⌘⌫는 글을 지우는 키다.
        if e.keyCode == 51, (field.currentEditor()?.string ?? field.stringValue).isEmpty {
            bridge.palette(["intent": "shortcut", "key": "⌫"]); return true
        }
        if ch == "k" { bridge.palette(["intent": "toggle_actions"]); return true }
        if ch == "," { bridge.invoke("settings.window.open"); bridge.palette(["intent": "close"]); return true }
        if let n = Int(ch), (1...9).contains(n), let vm {
            let rows = vm.actions ?? vm.rows
            if n <= rows.count { bridge.palette(["intent": "activate_row", "id": rows[n - 1].id]); return true }
        }
        if e.keyCode == 36 { bridge.palette(["intent": "activate", "secondary": true]); return true }
        return false
    }
}
