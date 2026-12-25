// 메뉴바: X 아이콘 하나 + 모듈 위젯 (07 §6 상태 항목 호스트, specs/05 §7).
import AppKit

final class WidgetView: NSView {
    var vm: StatusItemVm? { didSet { invalidateIntrinsicContentSize(); needsDisplay = true } }

    override var intrinsicContentSize: NSSize {
        guard let vm else { return NSSize(width: 20, height: 22) }
        let text = vm.text as NSString
        let tw = text.size(withAttributes: [.font: font]).width
        switch vm.style {
        case "sparkline": return NSSize(width: Tokens.widgetSparklineWidth + 6 + tw, height: 22)
        case "bar": return NSSize(width: Tokens.widgetBarWidth + 6 + tw, height: 22)
        case "icon": return NSSize(width: 22, height: 22)
        default: return NSSize(width: tw + 4, height: 22)
        }
    }

    private var font: NSFont { NSFont.monospacedDigitSystemFont(ofSize: Tokens.typeWidgetSize, weight: .medium) }

    private var color: NSColor {
        switch vm?.level { case "critical": return Tokens.colorStatusCritical; case "warning": return Tokens.colorStatusWarning; default: return .labelColor }
    }

    override func draw(_ r: NSRect) {
        guard let vm else { return }
        var x: CGFloat = 2
        let h = bounds.height
        switch vm.style {
        case "sparkline":
            let w = Tokens.widgetSparklineWidth
            let path = NSBezierPath()
            let pts = vm.series.suffix(30)
            for (i, v) in pts.enumerated() {
                let px = x + CGFloat(i) / CGFloat(max(pts.count - 1, 1)) * w
                let py = 4 + CGFloat(min(max(v, 0), 1)) * (h - 8)
                if i == 0 { path.move(to: NSPoint(x: px, y: py)) } else { path.line(to: NSPoint(x: px, y: py)) }
            }
            color.setStroke()
            path.lineWidth = 1.2
            path.stroke()
            x += w + 4
        case "bar":
            let w = Tokens.widgetBarWidth
            NSColor.tertiaryLabelColor.setFill()
            NSBezierPath(roundedRect: NSRect(x: x, y: 4, width: w, height: h - 8), xRadius: 2, yRadius: 2).fill()
            color.setFill()
            let f = CGFloat(min(max(vm.fraction ?? 0, 0), 1))
            NSBezierPath(roundedRect: NSRect(x: x, y: 4, width: w, height: (h - 8) * f), xRadius: 2, yRadius: 2).fill()
            x += w + 4
        case "icon":
            Icons.image(vm.icon, size: 16)?.draw(in: NSRect(x: 3, y: 3, width: 16, height: 16))
            return
        default: break
        }
        let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        let s = vm.text as NSString
        let size = s.size(withAttributes: attrs)
        s.draw(at: NSPoint(x: x, y: (h - size.height) / 2), withAttributes: attrs)
    }
}

final class StatusBarController: NSObject, NSMenuDelegate {
    private let bridge: CoreBridge
    private let main = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private var widgets: [String: (NSStatusItem, WidgetView)] = [:]
    private var commands: [String: (id: String, args: String)] = [:]
    /// 지금 놓인 위젯 순서 (왼쪽 → 오른쪽).
    private var order: [String] = []
    private var fallbackAnchor: NSWindow?

    /// X 패널을 붙일 곳. X 아이콘을 감췄으면 위젯, 위젯도 없으면 메뉴바 오른쪽 끝 (FR-MNB-004).
    var panelAnchor: NSView? {
        if main.isVisible { return main.button }
        if let b = widgets.values.first?.0.button { return b }
        let w = fallbackAnchor ?? NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: false)
        fallbackAnchor = w
        w.isReleasedWhenClosed = false
        w.ignoresMouseEvents = true
        w.alphaValue = 0
        let area = NSScreen.main?.visibleFrame ?? .zero
        w.setFrame(NSRect(x: area.maxX - 40, y: area.maxY, width: 1, height: 1), display: false)
        w.orderFrontRegardless()
        return w.contentView
    }

    private var labels: [String: String] = [:]

    init(bridge: CoreBridge) {
        self.bridge = bridge
        super.init()
        main.button?.image = Icons.image("icon.x", size: 18)
        main.button?.image?.isTemplate = true
        main.button?.target = self
        main.button?.action = #selector(mainClicked(_:))
        main.button?.sendAction(on: [.leftMouseUp, .rightMouseUp])
        main.button?.setAccessibilityLabel("X")
        // OS가 X 아이콘을 가렸는지 알린다 (FR-MNB-006). 판단과 안내는 코어가 한다.
        NotificationCenter.default.addObserver(forName: NSWindow.didChangeOcclusionStateNotification, object: nil, queue: .main) { [weak self] n in
            guard let self, let w = self.main.button?.window, n.object as? NSWindow === w else { return }
            // 화면이 꺼졌거나 잠겼을 때도 가려진 것으로 나온다. 그때는 알리지 않는다.
            let session = CGSessionCopyCurrentDictionary() as? [String: Any]
            let away = CGDisplayIsAsleep(CGMainDisplayID()) != 0 || session?["CGSSessionScreenIsLocked"] as? Bool == true
            self.bridge.settings(["intent": "status_icon", "visible": away || !self.main.isVisible || w.occlusionState.contains(.visible)])
        }
    }

    @objc private func mainClicked(_ sender: NSStatusBarButton) {
        if NSApp.currentEvent?.type == .rightMouseUp {
            let menu = NSMenu()
            menu.addItem(withTitle: labels["palette"] ?? "Palette", action: #selector(openPalette), keyEquivalent: "").target = self
            menu.addItem(withTitle: labels["settings"] ?? "Settings…", action: #selector(openSettings), keyEquivalent: ",").target = self
            menu.addItem(.separator())
            menu.addItem(withTitle: labels["resume_input"] ?? "Resume", action: #selector(resume), keyEquivalent: "").target = self
            menu.addItem(.separator())
            menu.addItem(withTitle: labels["quit"] ?? "Quit", action: #selector(quit), keyEquivalent: "q").target = self
            main.menu = menu
            main.button?.performClick(nil)
            main.menu = nil
        } else {
            bridge.invoke("command.panel.toggle", origin: "panel")
        }
    }

    @objc private func openPalette() { bridge.invoke("launcher.palette.toggle", origin: "panel") }
    @objc private func openSettings() { bridge.invoke("settings.window.open", origin: "panel") }
    @objc private func resume() { bridge.invoke("input.transform.resume", origin: "panel") }
    @objc private func quit() { bridge.invoke("settings.app.quit", origin: "panel", confirmed: true) }

    func apply(_ vm: StatusItemsVm) {
        labels = vm.labels ?? [:]
        let symbol = vm.mainIcon.isEmpty ? "icon.x" : vm.mainIcon
        main.button?.image = Icons.image(symbol, size: 18)
        main.button?.image?.isTemplate = true
        main.button?.toolTip = vm.mainBadge.isEmpty ? "X" : "X · \(vm.mainBadge)"
        if main.isVisible != vm.mainVisible { main.isVisible = vm.mainVisible }
        // 새 항목은 언제나 왼쪽 끝에 생긴다. 그래서 오른쪽부터 만들고, 남은 것의 순서가 다르면 모두 다시 만든다.
        let want = vm.items.map { $0.id }
        let kept = order.filter(want.contains)
        let ids = Array(want.suffix(kept.count)) == kept ? Set(want) : []
        order = want
        for (id, (item, _)) in widgets where !ids.contains(id) {
            NSStatusBar.system.removeStatusItem(item)
            widgets[id] = nil
        }
        for w in vm.items.reversed() {
            if widgets[w.id] == nil {
                let item = NSStatusBar.system.statusItem(withLength: NSStatusItem.variableLength)
                let view = WidgetView()
                view.translatesAutoresizingMaskIntoConstraints = false
                item.button?.addSubview(view)
                if let b = item.button {
                    NSLayoutConstraint.activate([
                        view.leadingAnchor.constraint(equalTo: b.leadingAnchor),
                        view.trailingAnchor.constraint(equalTo: b.trailingAnchor),
                        view.topAnchor.constraint(equalTo: b.topAnchor),
                        view.bottomAnchor.constraint(equalTo: b.bottomAnchor),
                    ])
                    b.target = self
                    b.action = #selector(widgetClicked(_:))
                    b.identifier = NSUserInterfaceItemIdentifier(w.id)
                }
                widgets[w.id] = (item, view)
            }
            let (item, view) = widgets[w.id]!
            if view.vm != w {
                view.vm = w
                item.length = view.intrinsicContentSize.width
                item.button?.toolTip = w.tooltip
                item.button?.setAccessibilityLabel(w.tooltip.isEmpty ? w.text : w.tooltip)
            }
            commands[w.id] = (w.command, w.argsJson)
        }
    }

    @objc private func widgetClicked(_ sender: NSStatusBarButton) {
        guard let id = sender.identifier?.rawValue, let cmd = commands[id], !cmd.id.isEmpty else { return }
        bridge.invoke(cmd.id, argsJson: cmd.args, origin: "panel")
    }
}
