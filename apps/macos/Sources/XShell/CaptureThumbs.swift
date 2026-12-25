// 빠른 접근 패널 (FR-CAP-020–024): 구석에 쌓이는 썸네일. 올리면 버튼, 끌면 파일, 옆으로 밀면 닫힘.
import AppKit

final class CaptureThumbs {
    private let bridge: CoreBridge
    private let panel = CapturePanel(level: .statusBar)
    private var cards: [Int64: ThumbCard] = [:]

    init(bridge: CoreBridge) {
        self.bridge = bridge
        panel.contentView = NSView()
    }

    func apply(_ vm: ThumbsVm) {
        let ids = Set(vm.items.map(\.id))
        for (id, c) in cards where !ids.contains(id) { c.removeFromSuperview(); cards[id] = nil }
        guard !vm.items.isEmpty else { return panel.orderOut(nil) }
        let top = vm.corner.hasPrefix("top"), left = vm.corner.hasSuffix("left")
        let w = Tokens.captureThumbWidth, gap = Tokens.space2
        var y: CGFloat = 0
        // 새것이 구석에 가장 가깝다.
        for t in vm.items {
            let isNew = cards[t.id] == nil
            let c = cards[t.id] ?? ThumbCard(id: t.id) { [weak self] a in self?.bridge.capture("thumb", ["id": t.id, "action": a]) }
            cards[t.id] = c
            c.apply(t)
            let h = min(max(w * CGFloat(t.image.h) / CGFloat(max(t.image.w, 1)), Tokens.captureThumbMinHeight), Tokens.captureThumbMaxHeight)
            c.frame = CGRect(x: 0, y: y, width: w, height: h)
            y += h + gap
            if isNew { panel.contentView?.addSubview(c) }
        }
        let total = y - gap
        if top { for c in cards.values { c.frame.origin.y = total - c.frame.maxY } }
        let v = (NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) && !panel.isVisible } ?? panel.screen ?? NSScreen.main)?.visibleFrame ?? .zero
        let m = Tokens.space4
        panel.setFrame(CGRect(x: left ? v.minX + m : v.maxX - w - m, y: top ? v.maxY - total - m : v.minY + m, width: w, height: total), display: true)
        panel.orderFrontRegardless()
    }
}

private final class ThumbCard: NSView, NSDraggingSource {
    private let act: (String) -> Void
    private let id: Int64
    private let slot = FrameSlot()
    private var file: String?
    private let bar = CaptureBar()
    private var down: CGPoint?
    private var swipe: CGFloat = 0

    init(id: Int64, act: @escaping (String) -> Void) {
        self.id = id
        self.act = act
        super.init(frame: .zero)
        wantsLayer = true
        layer?.cornerRadius = Tokens.radiusMedium
        layer?.masksToBounds = true
        layer?.borderWidth = 1
        layer?.borderColor = NSColor.white.withAlphaComponent(0.4).cgColor
        layer?.backgroundColor = NSColor.black.withAlphaComponent(0.6).cgColor
        layer?.contentsGravity = .resizeAspect
        bar.isHidden = true
        addSubview(bar)
        addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: self))
        setAccessibilityElement(true)
        setAccessibilityRole(.group)
    }
    required init?(coder: NSCoder) { nil }

    func apply(_ t: ThumbVm) {
        slot.set(t.image)
        layer?.contents = slot.image
        file = t.file
        bar.set(t.buttons.map { b in VmButton(b) { [weak self] in self?.act(b.id) } })
        setAccessibilityLabel(t.label)
        // 마우스 없이도 모든 동작을 부를 수 있다.
        setAccessibilityCustomActions(t.buttons.filter { $0.disabled == nil }.map { b in
            NSAccessibilityCustomAction(name: b.label) { [weak self] in self?.act(b.id); return true }
        })
        needsLayout = true
    }

    override func layout() {
        super.layout()
        let z = bar.fittingSize
        bar.frame = CGRect(x: (bounds.width - z.width) / 2, y: Tokens.space2, width: z.width, height: z.height)
    }

    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }
    override func mouseEntered(with e: NSEvent) { bar.isHidden = false; act("enter") }
    override func mouseExited(with e: NSEvent) { bar.isHidden = true; act("leave") }
    override func mouseDown(with e: NSEvent) {
        down = e.locationInWindow
        if e.clickCount == 2 { down = nil; act("open") }
    }
    override func mouseUp(with e: NSEvent) { down = nil }
    override func mouseDragged(with e: NSEvent) {
        guard let d = down, hypot(e.locationInWindow.x - d.x, e.locationInWindow.y - d.y) > Tokens.space1, let f = file else { return }
        down = nil
        let item = NSDraggingItem(pasteboardWriter: URL(fileURLWithPath: f) as NSURL)
        item.setDraggingFrame(bounds, contents: slot.image.map { NSImage(cgImage: $0, size: bounds.size) })
        act("dragging")
        beginDraggingSession(with: [item], event: e, source: self)
    }
    override func scrollWheel(with e: NSEvent) {
        if e.phase == .began { swipe = 0 }
        swipe += e.scrollingDeltaX
        if abs(swipe) > bounds.width / 3 { swipe = 0; act("close") }
    }

    func draggingSession(_ s: NSDraggingSession, sourceOperationMaskFor c: NSDraggingContext) -> NSDragOperation { .copy }
    func draggingSession(_ s: NSDraggingSession, endedAt p: NSPoint, operation: NSDragOperation) {
        act(operation.isEmpty ? "drag-end" : "dragged")
    }
}
