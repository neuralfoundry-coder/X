// HUD (05 HUD). 포커스를 가져가지 않고, 쌓지 않고 내용을 바꾼다. 마우스를 올리면 유지한다.
import AppKit

final class HudController {
    private let bridge: CoreBridge
    private let panel: NSPanel
    private let icon = NSImageView()
    private let label = NSTextField(labelWithString: "")
    private let button = NSButton(title: "", target: nil, action: nil)
    private let secondButton = NSButton(title: "", target: nil, action: nil)
    private let bar = NSProgressIndicator()
    private var action: ActionVm?
    private var secondary: ActionVm?
    private var hideWork: DispatchWorkItem?
    private var tracking: NSTrackingArea?
    private var hovering = false
    /// 진행 중임을 한 번 읽었다. 보고마다 다시 읽지 않는다.
    private var announced = false

    init(bridge: CoreBridge) {
        self.bridge = bridge
        panel = NSPanel(contentRect: NSRect(x: 0, y: 0, width: 260, height: Tokens.hudHeight),
                        styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.ignoresMouseEvents = false
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient, .ignoresCycle]
        let fx = NSVisualEffectView()
        fx.material = .hudWindow
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = Tokens.hudRadius
        fx.layer?.masksToBounds = true
        panel.contentView = fx
        label.font = Tokens.typeBody
        bar.style = .bar
        bar.controlSize = .small
        bar.minValue = 0
        bar.maxValue = 1
        bar.widthAnchor.constraint(equalToConstant: Tokens.hudMinWidth / 2).isActive = true
        button.bezelStyle = .push
        button.controlSize = .small
        button.target = self
        button.action = #selector(tap)
        secondButton.bezelStyle = .push
        secondButton.controlSize = .small
        secondButton.target = self
        secondButton.action = #selector(tapSecond)
        let row = NSStackView(views: [icon, label, bar, button, secondButton])
        row.spacing = Tokens.space2
        row.edgeInsets = NSEdgeInsets(top: Tokens.space2, left: Tokens.space4, bottom: Tokens.space2, right: Tokens.space4)
        row.translatesAutoresizingMaskIntoConstraints = false
        fx.addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: fx.leadingAnchor),
            row.trailingAnchor.constraint(equalTo: fx.trailingAnchor),
            row.topAnchor.constraint(equalTo: fx.topAnchor),
            row.bottomAnchor.constraint(equalTo: fx.bottomAnchor),
        ])
        let area = NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self, userInfo: nil)
        fx.addTrackingArea(area)
    }

    @objc func mouseEntered(_ e: NSEvent) { hovering = true; hideWork?.cancel() }
    @objc func mouseExited(_ e: NSEvent) { hovering = false; schedule(1500) }

    func show(_ vm: HudVm) {
        let tint: NSColor
        switch vm.kind {
        case "success": tint = Tokens.colorStatusOk
        case "warning": tint = Tokens.colorStatusWarning
        case "error": tint = Tokens.colorStatusCritical
        default: tint = .labelColor
        }
        icon.image = Icons.image(vm.icon, size: 18)
        icon.contentTintColor = tint
        label.stringValue = vm.text
        // 진행률 (FR-CMD-034). 비율을 모르면 도는 막대로 보인다.
        bar.isHidden = vm.kind != "progress"
        bar.isIndeterminate = vm.progress == nil
        if let p = vm.progress { bar.doubleValue = Double(p) }
        if !bar.isHidden && bar.isIndeterminate { bar.startAnimation(nil) } else { bar.stopAnimation(nil) }
        action = vm.action
        button.isHidden = vm.action == nil
        button.title = vm.action?.label ?? ""
        secondary = vm.secondary
        secondButton.isHidden = vm.secondary == nil
        secondButton.title = vm.secondary?.label ?? ""
        let size = panel.contentView!.fittingSize
        let screen = NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) } ?? NSScreen.main!
        let w = max(Tokens.hudMinWidth, size.width)
        let f = NSRect(x: screen.visibleFrame.midX - w / 2, y: screen.visibleFrame.minY + Tokens.hudBottomOffset, width: w, height: Tokens.hudHeight)
        panel.setFrame(f, display: true)
        panel.orderFrontRegardless()
        if vm.kind != "progress" || !announced { NSAccessibility.post(element: panel, notification: .announcementRequested, userInfo: [.announcement: vm.text]) }
        announced = vm.kind == "progress"
        schedule(Int(vm.durationMs))
    }

    private func schedule(_ ms: Int) {
        hideWork?.cancel()
        let w = DispatchWorkItem { [weak self] in if self?.hovering == false { self?.panel.orderOut(nil) } }
        hideWork = w
        DispatchQueue.main.asyncAfter(deadline: .now() + .milliseconds(max(ms, 800)), execute: w)
    }

    @objc private func tapSecond() {
        if let a = secondary { bridge.invoke(action: a) }
        panel.orderOut(nil)
    }

    @objc private func tap() {
        if let a = action { bridge.invoke(action: a) }
        panel.orderOut(nil)
    }
}
