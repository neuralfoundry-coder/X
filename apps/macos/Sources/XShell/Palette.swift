// 팔레트 (06 팔레트, specs/01 §7). 숨겨 둔 창을 미리 만들어 둔다 (FR-LAU-001).
import AppKit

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
    var selected = false { didSet { needsDisplay = true } }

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
        let attr = NSMutableAttributedString(string: r.title, attributes: [.font: Tokens.typeBody, .foregroundColor: r.disabledReason == nil ? NSColor.labelColor : NSColor.disabledControlTextColor])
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

final class PaletteController: NSObject, NSTextFieldDelegate {
    private let bridge: CoreBridge
    private let panel: PalettePanel
    private let field = PaletteField()
    private let chip = NSTextField(labelWithString: "")
    private let list = NSStackView()
    private let message = NSTextField(labelWithString: "")
    private let footer = NSTextField(labelWithString: "")
    private let preview = NSTextField(wrappingLabelWithString: "")
    private var rowViews: [PaletteRowView] = []
    private var widths: [ObjectIdentifier: NSLayoutConstraint] = [:]
    private var vm: PaletteVm?
    private var generation: UInt64 = 0
    private var screen: NSScreen?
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
        preview.font = Tokens.typeMono
        preview.isHidden = true
        preview.maximumNumberOfLines = 18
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
        for (i, r) in rows.enumerated() {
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
            preview.stringValue = p.title.isEmpty ? p.body : p.title + "\n\n" + p.body
        } else {
            preview.isHidden = true
        }
        let rowsHeight = CGFloat(rows.count) * Tokens.paletteRowHeight
        let h = min(Tokens.paletteMaxHeight, Tokens.paletteInputHeight + rowsHeight + (vm.message == nil ? 0 : 28) + 34)
        // 한 질의 안에서는 창 높이를 줄이지 않는다.
        heightConstraint.isActive = true
        heightConstraint.constant = max(h, panel.isVisible ? heightConstraint.constant : 0)
        if !panel.isVisible { show() } else { reposition(keepTop: true) }
    }

    private func isComposing() -> Bool {
        (field.currentEditor() as? NSTextView)?.hasMarkedText() ?? false
    }

    private func show() {
        previousApp = NSWorkspace.shared.frontmostApplication
        // X가 활성화되기 전의 NSScreen.main은 활성 창이 있는 디스플레이다. 열려 있는 동안 바꾸지 않는다.
        screen = NSScreen.main
        if vm?.onPointerDisplay == true, let s = NSScreen.screens.first(where: { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) }) {
            screen = s
        }
        heightConstraint.constant = max(heightConstraint.constant, 120)
        reposition(keepTop: false)
        panel.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        panel.makeFirstResponder(field)
    }

    /// 활성 창이 있는 디스플레이 가운데, 위에서 1/4 (FR-LAU-002).
    private func reposition(keepTop: Bool) {
        guard let screen = screen ?? NSScreen.main ?? NSScreen.screens.first else { return }
        let size = panel.contentView!.fittingSize
        let vf = screen.visibleFrame
        let w = Tokens.paletteWidth
        let h = max(size.height, heightConstraint.constant)
        let topY = keepTop ? panel.frame.maxY : vf.maxY - vf.height * Tokens.paletteTopRatio
        panel.setFrame(NSRect(x: vf.midX - w / 2, y: topY - h, width: w, height: h), display: true)
    }

    private func hide() {
        guard panel.isVisible else { return }
        panel.orderOut(nil)
        heightConstraint.constant = 120
        // 이전 창으로 포커스를 돌려준다 (FR-LAU-003).
        // 사용자가 다른 앱을 눌러 닫혔으면 X는 이미 비활성이다. 그때 포커스를 뺏지 않는다.
        if NSApp.isActive, let p = previousApp, p != NSRunningApplication.current { p.activate() }
        previousApp = nil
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
        case #selector(NSResponder.insertTab(_:)): bridge.palette(["intent": "move", "delta": 1]); return true
        case #selector(NSResponder.insertBacktab(_:)): bridge.palette(["intent": "move", "delta": -1]); return true
        default: return false
        }
    }

    private func keyEquivalent(_ e: NSEvent) -> Bool {
        guard e.modifierFlags.contains(.command), let ch = e.charactersIgnoringModifiers else { return false }
        if ch == "k" { bridge.palette(["intent": "toggle_actions"]); return true }
        if ch == "," { bridge.invoke("settings.window.open"); bridge.palette(["intent": "close"]); return true }
        if let n = Int(ch), (1...9).contains(n), let vm, n <= vm.rows.count {
            bridge.palette(["intent": "activate_row", "id": vm.rows[n - 1].id]); return true
        }
        if e.keyCode == 36 { bridge.palette(["intent": "activate", "secondary": true]); return true }
        return false
    }
}
