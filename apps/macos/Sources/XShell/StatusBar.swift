// 메뉴바: X 아이콘 하나 + 모듈 위젯 (07 §6 상태 항목 호스트, specs/05 §7).
import AppKit

final class WidgetView: NSView {
    var vm: StatusItemVm? { didSet { invalidateIntrinsicContentSize(); needsDisplay = true } }

    override var intrinsicContentSize: NSSize {
        guard let vm else { return NSSize(width: 20, height: 22) }
        let text = vm.text as NSString
        let tw = max(text.size(withAttributes: [.font: font]).width, (vm.text2 as NSString).size(withAttributes: [.font: font]).width)
        switch vm.style {
        case "sparkline": return NSSize(width: Tokens.widgetSparklineWidth + 6 + tw, height: 22)
        case "bar": return NSSize(width: Tokens.widgetBarWidth + 6 + tw, height: 22)
        case "icon": return NSSize(width: 22, height: 22)
        case "label": return NSSize(width: 27 + tw, height: 22)
        default: return NSSize(width: tw + 4, height: 22)
        }
    }

    /// 두 줄이면 메뉴바 높이에 맞게 줄인다 (FR-MON-031).
    private var font: NSFont {
        let two = !(vm?.text2.isEmpty ?? true)
        return NSFont.monospacedDigitSystemFont(ofSize: two ? Tokens.typeWidgetSize - 2 : Tokens.typeWidgetSize, weight: .medium)
    }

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
        case "icon", "label":
            // 템플릿 이미지를 직접 그리면 늘 검다. 메뉴바 글자색으로 칠한다.
            guard let img = Icons.image(vm.icon, size: 16), let c = NSGraphicsContext.current?.cgContext else { return }
            let label = vm.style == "label"
            let side: CGFloat = label ? 21 : 16
            let k = min(side / max(img.size.width, 1), 16 / max(img.size.height, 1))
            let (w, ih) = (img.size.width * k, img.size.height * k)
            let box = NSRect(x: label ? x : (bounds.width - w) / 2, y: (h - ih) / 2, width: w, height: ih)
            c.beginTransparencyLayer(auxiliaryInfo: nil)
            img.draw(in: box)
            if img.isTemplate || vm.icon.hasPrefix("icon.") {
                color.setFill()
                box.fill(using: .sourceAtop)
            }
            c.endTransparencyLayer()
            guard label else { return }
            x += side + 3
        default: break
        }
        let attrs: [NSAttributedString.Key: Any] = [.font: font, .foregroundColor: color]
        let s = vm.text as NSString
        let size = s.size(withAttributes: attrs)
        if vm.text2.isEmpty {
            s.draw(at: NSPoint(x: x, y: (h - size.height) / 2), withAttributes: attrs)
        } else {
            s.draw(at: NSPoint(x: x, y: h / 2 - 1), withAttributes: attrs)
            (vm.text2 as NSString).draw(at: NSPoint(x: x, y: h / 2 - size.height + 1), withAttributes: attrs)
        }
    }
}

final class StatusBarController: NSObject, NSMenuDelegate {
    private let bridge: CoreBridge
    private let main = NSStatusBar.system.statusItem(withLength: NSStatusItem.squareLength)
    private var widgets: [String: (NSStatusItem, WidgetView)] = [:]
    private var commands: [String: (id: String, args: String)] = [:]
    private var menus: [String: MenuVm] = [:]
    private lazy var runner = RunnerHost(button: main.button)
    private var mainIcon = "icon.x"
    private var drawnIcon: String?
    /// 켜진 상태를 차례로 보인다 (FR-MNB-007).
    private lazy var cycle = CycleHost(button: main.button, runner: runner)
    /// 지금 놓인 위젯 순서 (왼쪽 → 오른쪽).
    private var order: [String] = []
    private var fallbackAnchor: NSWindow?

    /// 압축 파일을 끌어다 놓는 곳 (FR-ARC-082).
    var mainButton: NSStatusBarButton? { main.button }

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
    /// 시트를 붙일 상태 항목.
    func button(for id: String) -> NSStatusBarButton? { widgets[id]?.0.button }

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
        cycle.changed = { [weak self] in self?.drawMain() }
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
        mainIcon = vm.mainIcon.isEmpty ? "icon.x" : vm.mainIcon
        cycle.set(vm.mainCycle ?? [], every: Double(vm.mainCycleMs ?? 0) / 1000)
        let tip = vm.mainBadge.isEmpty ? "X" : "X · \(vm.mainBadge)"
        if main.button?.toolTip != tip { main.button?.toolTip = tip }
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
                    b.sendAction(on: [.leftMouseUp, .rightMouseUp])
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
        guard let id = sender.identifier?.rawValue else { return }
        if NSApp.currentEvent?.type == .rightMouseUp, let vm = menus[id], let item = widgets[id]?.0 {
            let menu = NSMenu()
            for a in vm.items {
                let m = menu.addItem(withTitle: a.label, action: #selector(menuPicked(_:)), keyEquivalent: "")
                m.target = self
                m.state = a.selected ? .on : .off
                m.representedObject = a
            }
            item.menu = menu
            sender.performClick(nil)
            item.menu = nil
            return
        }
        guard let cmd = commands[id], !cmd.id.isEmpty else { return }
        bridge.invoke(cmd.id, argsJson: cmd.args, origin: "panel")
    }

    @objc private func menuPicked(_ sender: NSMenuItem) {
        guard let a = sender.representedObject as? MenuItemVm else { return }
        bridge.invoke(a.command, argsJson: a.argsJson, origin: "panel")
    }

    func apply(_ vm: MenuVm) { menus[vm.target] = vm }

    /// 애니메이션은 평소 아이콘 자리에만 나온다. 경고나 "깨어 있음" 표시가 먼저다.
    func apply(_ vm: RunnerVm) {
        runner.vm = vm
        cycle.update()
    }

    private func drawMain() {
        let run = runner.vm.active && (cycle.active || mainIcon == "icon.x")
        runner.shown = run
        let length = cycle.active ? cycle.width + 6 : NSStatusItem.squareLength
        if main.length != length { main.length = length }
        // 버튼을 건드리면 메뉴바가 항목을 통째로 다시 그린다. 바뀔 때만 건드린다.
        let shown = run || cycle.active ? "" : mainIcon
        guard shown != drawnIcon else { return }
        drawnIcon = shown
        main.button?.image = shown.isEmpty ? nil : Icons.image(shown, size: 18)
        main.button?.image?.isTemplate = true
    }
}
