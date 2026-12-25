// 화면 위에 그리는 것들 (specs/02 §7): 놓을 자리 미리보기, 방사형 메뉴, 격자 편집기, 한 번 묻는 질문.
// 코어가 미리 계산한 표를 포인터와 대조해 그리고, 고른 것을 표에 적힌 커맨드로 돌려준다.
import AppKit

struct RectVm: Decodable, Equatable {
    let x: Int, y: Int, w: Int, h: Int
    var cg: CGRect { CGRect(x: x, y: y, width: w, height: h) }
}

struct OverlayZoneVm: Decodable {
    let id: Int
    let layer: String
    let trigger: RectVm
    let preview: RectVm
    let dwellMs: Int
    let outline: Bool
    let label: String
    let command: String
}

struct ZoneTableVm: Decodable {
    let generation: UInt64
    let zones: [OverlayZoneVm]
    let modifiers: [String]
    let motion: String
}

struct DragSessionVm: Decodable {
    let generation: UInt64
    let phase: String
    let command: String
}

struct RadialItemVm: Decodable {
    let title: String
    let icon: String
    let preview: RectVm?
    let enabled: Bool
}

struct RadialVm: Decodable {
    let visible: Bool
    let generation: UInt64
    let items: [RadialItemVm]
    let deadZone: Int
    let hold: Bool
    let commit: Bool
    let motion: String
    let cancelLabel: String
    let chooseCommand: String
    let sizeCommand: String
}

struct GridLabelsVm: Decodable {
    let title, hint, name, columns, rows, gap, gapOuter, delete, save, cancel: String
}

struct GridEditorVm: Decodable {
    let visible: Bool
    let name: String
    let display: String
    let area: RectVm
    let columns, rows, maxColumns, maxRows, gap, gapOuter, maxGap: Int
    let zones: [[Int]]
    let labels: GridLabelsVm
    let saveCommand: String
}

struct PromptChoiceVm: Decodable {
    let label: String
    let detail: String
    let command: String
    let argsJson: String
}

struct PromptVm: Decodable {
    let visible: Bool
    let title: String
    let body: String
    let choices: [PromptChoiceVm]
}

/// 코어 좌표(왼쪽 위 원점)와 AppKit 좌표(왼쪽 아래 원점) 사이.
enum ScreenSpace {
    static func toCocoa(_ r: CGRect) -> NSRect {
        let h = NSScreen.screens.first?.frame.height ?? 0
        return NSRect(x: r.minX, y: h - r.maxY, width: r.width, height: r.height)
    }
    static var pointer: CGPoint { CGEvent(source: nil)?.location ?? .zero }
    static func screen(for r: NSRect) -> NSScreen? {
        NSScreen.screens.max { a, b in area(a.frame.intersection(r)) < area(b.frame.intersection(r)) }
    }
    private static func area(_ r: NSRect) -> CGFloat { r.isNull ? 0 : r.width * r.height }
}

enum Motion {
    static func reduced(_ pref: String) -> Bool {
        pref == "reduced" || (pref != "full" && NSWorkspace.shared.accessibilityDisplayShouldReduceMotion)
    }
    static func seconds(_ ms: CGFloat) -> CFTimeInterval { CFTimeInterval(ms / 1000) }
}

/// 디스플레이 갱신마다 부른다. 필요할 때만 돈다.
final class FrameTicker: NSObject {
    private var link: CADisplayLink?
    private let tick: () -> Void
    init(_ tick: @escaping () -> Void) { self.tick = tick }
    func start() {
        guard link == nil else { return }
        link = NSScreen.main?.displayLink(target: self, selector: #selector(fire))
        link?.add(to: .main, forMode: .common)
    }
    func stop() { link?.invalidate(); link = nil }
    @objc private func fire() { tick() }
}

/// 디스플레이마다 하나씩 두는 투명 창. 클릭을 통과시키고 화면 내용을 읽지 않는다.
private final class PreviewSurface {
    let panel: NSPanel
    private let box = CALayer()
    private var outlines: [CALayer] = []
    private(set) var target: NSRect?
    private var token = 0

    init(screen: NSScreen) {
        panel = NSPanel(contentRect: screen.frame, styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        panel.level = .statusBar
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = false
        panel.ignoresMouseEvents = true
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .stationary, .ignoresCycle]
        let v = NSView(frame: NSRect(origin: .zero, size: screen.frame.size))
        v.wantsLayer = true
        panel.contentView = v
        panel.setFrame(screen.frame, display: false)
        box.opacity = 0
        v.layer?.addSublayer(box)
    }

    private func style(_ l: CALayer, alpha: CGFloat) {
        let solid = NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency
        panel.effectiveAppearance.performAsCurrentDrawingAppearance {
            l.backgroundColor = solid ? nil : NSColor.controlAccentColor.withAlphaComponent(alpha).cgColor
            l.borderColor = NSColor.controlAccentColor.cgColor
        }
        l.borderWidth = Tokens.overlayBorder
        l.cornerRadius = Tokens.overlayRadius
    }

    private func local(_ r: NSRect) -> CGRect { r.offsetBy(dx: -panel.frame.minX, dy: -panel.frame.minY) }

    private func animate(_ ms: CGFloat, _ f: () -> Void, done: (() -> Void)? = nil) {
        CATransaction.begin()
        CATransaction.setAnimationDuration(Motion.seconds(ms))
        CATransaction.setAnimationTimingFunction(CAMediaTimingFunction(name: .easeOut))
        CATransaction.setCompletionBlock(done)
        f()
        CATransaction.commit()
    }

    private func place(_ r: CGRect, opacity: Float? = nil) {
        CATransaction.begin()
        CATransaction.setDisableActions(true)
        box.frame = r
        if let o = opacity { box.opacity = o }
        CATransaction.commit()
    }

    /// `from`은 처음 나타날 때 자라나기 시작하는 자리.
    func show(_ r: NSRect, from: NSRect, reduced: Bool) {
        guard target != r else { return }
        token += 1
        style(box, alpha: Tokens.overlayFillAlpha)
        let to = local(r)
        if target == nil {
            place(reduced ? to : local(from), opacity: 0)
            panel.orderFrontRegardless()
            // 시작 자리를 먼저 그려야 거기서부터 움직인다.
            CATransaction.flush()
            animate(Tokens.overlayEnterMs, { box.frame = to; box.opacity = 1 })
        } else if reduced {
            place(to, opacity: 0)
            CATransaction.flush()
            animate(Tokens.overlayMoveMs, { box.opacity = 1 })
        } else {
            animate(Tokens.overlayMoveMs, { box.frame = to; box.opacity = 1 })
        }
        target = r
    }

    func hide() {
        guard target != nil else { return closeIfIdle() }
        target = nil
        token += 1
        let mine = token
        animate(Tokens.overlayExitMs, { box.opacity = 0 }, done: { [weak self] in
            if self?.token == mine { self?.closeIfIdle() }
        })
    }

    func setOutlines(_ rects: [NSRect]) {
        outlines.forEach { $0.removeFromSuperlayer() }
        outlines = rects.map { r in
            let l = CALayer()
            style(l, alpha: Tokens.overlayOutlineAlpha)
            l.frame = local(r)
            panel.contentView?.layer?.insertSublayer(l, below: box)
            return l
        }
        if rects.isEmpty { closeIfIdle() } else { panel.orderFrontRegardless() }
    }

    private func closeIfIdle() {
        if target == nil && outlines.isEmpty { panel.orderOut(nil) }
    }
}

/// 미리보기 표시. 드래그 스냅과 방사형 메뉴가 함께 쓴다.
final class PreviewHost {
    private var surfaces: [NSNumber: PreviewSurface] = [:]
    private var current: NSNumber?

    private static func key(_ s: NSScreen) -> NSNumber {
        s.deviceDescription[NSDeviceDescriptionKey("NSScreenNumber")] as? NSNumber ?? 0
    }

    private func surface(_ s: NSScreen) -> PreviewSurface {
        let k = Self.key(s)
        if let x = surfaces[k], x.panel.frame == s.frame { return x }
        surfaces[k]?.panel.orderOut(nil)
        let x = PreviewSurface(screen: s)
        surfaces[k] = x
        return x
    }

    func show(_ rect: CGRect, from: CGRect, reduced: Bool) {
        let r = ScreenSpace.toCocoa(rect)
        guard let s = ScreenSpace.screen(for: r) else { return }
        let k = Self.key(s)
        if let c = current, c != k { surfaces[c]?.hide() }
        current = k
        surface(s).show(r, from: ScreenSpace.toCocoa(from), reduced: reduced)
    }

    func hide() {
        if let c = current { surfaces[c]?.hide() }
        current = nil
    }

    func outlines(_ rects: [CGRect]) {
        let all = rects.map(ScreenSpace.toCocoa)
        for s in NSScreen.screens { surface(s).setOutlines(all.filter { ScreenSpace.screen(for: $0) == s }) }
    }

    /// 디스플레이 구성이 바뀌면 옛 창을 버린다.
    func reset() {
        surfaces.values.forEach { $0.panel.orderOut(nil) }
        surfaces = [:]
        current = nil
    }
}

final class OverlayController {
    private let bridge: CoreBridge
    private let host = PreviewHost()
    private lazy var radial = RadialController(bridge: bridge, host: host)
    private lazy var grid = GridEditorController(bridge: bridge)
    private lazy var prompt = PromptController(bridge: bridge)
    private lazy var ticker = FrameTicker { [weak self] in self?.track() }
    private var table: ZoneTableVm?
    private var session: DragSessionVm?
    private var shown: OverlayZoneVm?
    private var candidate: (id: Int, since: CFTimeInterval)?
    private var outlined = false

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(kind: String, json: String) {
        switch kind {
        case "overlay.zones":
            if let vm = VM.decode(ZoneTableVm.self, json) { end(); host.reset(); table = vm }
        case "overlay.session": if let vm = VM.decode(DragSessionVm.self, json) { apply(vm) }
        case "overlay.radial": if let vm = VM.decode(RadialVm.self, json) { radial.apply(vm) }
        case "overlay.grid": if let vm = VM.decode(GridEditorVm.self, json) { grid.apply(vm) }
        case "overlay.prompt": if let vm = VM.decode(PromptVm.self, json) { prompt.apply(vm) }
        default: NSLog("X: 알 수 없는 뷰 \(kind)")
        }
    }

    private func apply(_ vm: DragSessionVm) {
        guard vm.generation == table?.generation else { return end() }
        switch vm.phase {
        case "begin":
            session = vm
            ticker.start()
        case "release":
            guard session != nil else { return }
            track()
            var args: [String: Any] = ["generation": vm.generation]
            if let z = shown { args["zone"] = z.id }
            bridge.invoke(shown?.command ?? vm.command, args: args, origin: "hud")
            end()
        default: end()
        }
    }

    private func end() {
        session = nil
        ticker.stop()
        shown = nil
        candidate = nil
        host.hide()
        if outlined { host.outlines([]); outlined = false }
    }

    private static func held(_ names: [String]) -> Bool {
        let flags = NSEvent.modifierFlags
        let map: [String: NSEvent.ModifierFlags] = ["shift": .shift, "ctrl": .control, "alt": .option, "cmd": .command]
        return !names.isEmpty && names.allSatisfy { map[$0].map(flags.contains) ?? false }
    }

    /// 프레임마다: 포인터가 든 첫 영역. 코어를 부르지 않는다.
    private func track() {
        guard session != nil, let table else { return }
        let p = ScreenSpace.pointer
        let modified = table.zones.contains { $0.layer == "modifier" } && Self.held(table.modifiers)
        if modified != outlined {
            outlined = modified
            host.outlines(modified ? table.zones.filter(\.outline).map(\.preview.cg) : [])
        }
        let layer = modified ? "modifier" : "base"
        let hit = table.zones.first { $0.layer == layer && $0.trigger.cg.contains(p) }
        guard let hit else {
            candidate = nil
            if shown != nil { shown = nil; host.hide() }
            return
        }
        let now = CACurrentMediaTime()
        if candidate?.id != hit.id { candidate = (hit.id, now) }
        let waited = (now - (candidate?.since ?? now)) * 1000
        if waited < Double(hit.dwellMs) {
            if shown != nil, shown?.id != hit.id { shown = nil; host.hide() }
            return
        }
        guard shown?.id != hit.id else { return }
        shown = hit
        host.show(hit.preview.cg, from: hit.trigger.cg, reduced: Motion.reduced(table.motion))
        NSAccessibility.post(element: NSApp as Any, notification: .announcementRequested, userInfo: [.announcement: hit.label])
    }
}

// ───────────────────────────── 방사형 메뉴 ─────────────────────────────

/// 앱을 활성화하지 않고 키를 받는 패널.
class KeyPanel: NSPanel {
    var onCancel: (() -> Void)?
    override var canBecomeKey: Bool { true }
    override func cancelOperation(_ sender: Any?) { onCancel?() }
}

final class RadialView: NSView {
    var vm: RadialVm?
    var selected: Int?
    var onClick: (() -> Void)?
    var onScroll: ((Int) -> Void)?
    private var wheel: CGFloat = 0

    override func mouseDown(with e: NSEvent) { onClick?() }
    override func keyDown(with e: NSEvent) {
        if e.keyCode == 36 || e.keyCode == 76 { onClick?() } else { super.keyDown(with: e) }
    }
    override var acceptsFirstResponder: Bool { true }
    override func scrollWheel(with e: NSEvent) {
        if !e.hasPreciseScrollingDeltas {
            if e.scrollingDeltaY != 0 { onScroll?(e.scrollingDeltaY < 0 ? 1 : -1) }
            return
        }
        wheel += e.scrollingDeltaY
        let step = Tokens.space6
        while abs(wheel) >= step { onScroll?(wheel < 0 ? 1 : -1); wheel -= wheel < 0 ? -step : step }
    }

    override func draw(_ dirty: NSRect) {
        guard let vm else { return }
        let c = NSPoint(x: bounds.midX, y: bounds.midY)
        let r = Tokens.radialRadius
        NSColor.windowBackgroundColor.withAlphaComponent(NSWorkspace.shared.accessibilityDisplayShouldReduceTransparency ? 1 : 0.92).setFill()
        NSBezierPath(ovalIn: NSRect(x: c.x - r, y: c.y - r, width: r * 2, height: r * 2)).fill()
        let n = max(vm.items.count, 1)
        for (i, item) in vm.items.enumerated() where item.enabled {
            // 항목은 오른쪽에서 시계 방향이고 AppKit의 각은 반시계 방향이다.
            let mid = -360.0 * CGFloat(i) / CGFloat(n)
            if i == selected {
                let half = 180.0 / CGFloat(n)
                let wedge = NSBezierPath()
                wedge.appendArc(withCenter: c, radius: r, startAngle: mid - half, endAngle: mid + half)
                wedge.appendArc(withCenter: c, radius: CGFloat(vm.deadZone), startAngle: mid + half, endAngle: mid - half, clockwise: true)
                wedge.close()
                NSColor.controlAccentColor.withAlphaComponent(Tokens.overlayFillAlpha).setFill()
                wedge.fill()
            }
            let a = mid * .pi / 180
            let d = r - Tokens.radialItemSize / 2 - Tokens.space1
            let p = NSPoint(x: c.x + cos(a) * d, y: c.y + sin(a) * d)
            let s = Tokens.radialIconSize
            if let img = Icons.image(item.icon, size: s) {
                let tinted = img.isTemplate ? img.withSymbolConfiguration(.init(paletteColors: [.labelColor])) ?? img : img
                tinted.draw(in: NSRect(x: p.x - s / 2, y: p.y - s / 2, width: s, height: s))
            }
        }
        let title = selected.flatMap { vm.items.indices.contains($0) ? vm.items[$0].title : nil } ?? vm.cancelLabel
        let text = NSAttributedString(string: title, attributes: [.font: Tokens.typeCaption, .foregroundColor: NSColor.labelColor])
        let size = text.size()
        text.draw(at: NSPoint(x: c.x - size.width / 2, y: c.y - size.height / 2))
    }
}

final class RadialController {
    private let bridge: CoreBridge
    private let host: PreviewHost
    private var panel: KeyPanel?
    private let view = RadialView()
    private lazy var ticker = FrameTicker { [weak self] in self?.track() }
    private var center = CGPoint.zero
    /// 열 때 누르고 있던 수식키. 비어 있으면 클릭으로 고른다.
    private var held: NSEvent.ModifierFlags = []
    private static let watched: NSEvent.ModifierFlags = [.control, .option, .command, .shift]

    init(bridge: CoreBridge, host: PreviewHost) {
        self.bridge = bridge
        self.host = host
        view.onClick = { [weak self] in self?.choose() }
        view.onScroll = { [weak self] d in
            guard let vm = self?.view.vm else { return }
            self?.bridge.invoke(vm.sizeCommand, args: ["generation": vm.generation, "delta": d], origin: "hud")
        }
    }

    func apply(_ vm: RadialVm) {
        guard vm.visible else { return close() }
        let reopened = panel != nil && view.vm?.generation == vm.generation
        view.vm = vm
        view.needsDisplay = true
        // 크기만 바뀐 것이면 메뉴는 그대로 두고 미리보기만 새로 그린다.
        if reopened { return vm.commit ? choose() : preview() }
        close()
        view.vm = vm
        view.selected = nil
        center = ScreenSpace.pointer
        held = vm.hold ? NSEvent.modifierFlags.intersection(Self.watched) : []
        let r = Tokens.radialRadius
        let f = ScreenSpace.toCocoa(CGRect(x: center.x - r, y: center.y - r, width: r * 2, height: r * 2))
        let p = KeyPanel(contentRect: f, styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        p.level = .popUpMenu
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true
        p.isReleasedWhenClosed = false
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        p.contentView = view
        p.onCancel = { [weak self] in self?.finish(nil) }
        p.setFrame(f, display: true)
        p.makeKeyAndOrderFront(nil)
        p.makeFirstResponder(view)
        panel = p
        // 메뉴가 뜨기 전에 이미 뗐다. 고른 방향이 없으므로 취소다.
        if vm.hold, held.isEmpty { return finish(nil) }
        ticker.start()
    }

    private func track() {
        guard let vm = view.vm, panel != nil else { return }
        let p = ScreenSpace.pointer
        let (dx, dy) = (p.x - center.x, p.y - center.y)
        var sel: Int?
        if hypot(dx, dy) >= CGFloat(vm.deadZone), !vm.items.isEmpty {
            let n = vm.items.count
            let i = Int((atan2(dy, dx) / (2 * .pi) * CGFloat(n)).rounded())
            sel = ((i % n) + n) % n
            if !vm.items[sel!].enabled { sel = nil }
        }
        if sel != view.selected {
            view.selected = sel
            view.needsDisplay = true
            preview()
            let say = sel.map { vm.items[$0].title } ?? vm.cancelLabel
            NSAccessibility.post(element: view, notification: .announcementRequested, userInfo: [.announcement: say])
        }
        if !held.isEmpty, !NSEvent.modifierFlags.contains(held) { choose() }
    }

    private func preview() {
        guard let vm = view.vm else { return }
        guard let i = view.selected, vm.items.indices.contains(i), let r = vm.items[i].preview?.cg else { return host.hide() }
        host.show(r, from: r.insetBy(dx: r.width / 8, dy: r.height / 8), reduced: Motion.reduced(vm.motion))
    }

    private func choose() { finish(view.selected) }

    private func finish(_ item: Int?) {
        guard let vm = view.vm, panel != nil else { return }
        close()
        var args: [String: Any] = ["generation": vm.generation]
        if let item { args["item"] = item }
        bridge.invoke(vm.chooseCommand, args: args, origin: "hud")
    }

    private func close() {
        guard let p = panel else { return }
        ticker.stop()
        panel = nil
        p.orderOut(nil)
        host.hide()
    }
}

// ───────────────────────────── 격자 편집기 ─────────────────────────────

/// 칸 단위 영역. 편집 중 상태이고 저장할 때 코어가 검증한다.
private struct Cells: Equatable {
    var c: Int, r: Int, w: Int, h: Int
}

private final class GridView: NSView {
    var columns = 1 { didSet { clip() } }
    var rows = 1 { didSet { clip() } }
    var gap: CGFloat = 0 { didSet { needsDisplay = true } }
    var outer: CGFloat = 0 { didSet { needsDisplay = true } }
    var zones: [Cells] = [] { didSet { needsDisplay = true; onChange?() } }
    var selected: Int? { didSet { needsDisplay = true; onChange?() } }
    var onChange: (() -> Void)?

    private struct Edges { var left = false, right = false, top = false, bottom = false }
    private enum Drag { case none, new(c: Int, r: Int, at: NSPoint, on: Int?), edge(Int, Edges) }
    private var drag = Drag.none

    override var isFlipped: Bool { true }
    override var acceptsFirstResponder: Bool { true }
    override func acceptsFirstMouse(for e: NSEvent?) -> Bool { true }

    /// 격자가 줄면 밖으로 나간 부분을 자른다.
    private func clip() {
        zones = zones.compactMap { z in
            guard z.c < columns, z.r < rows else { return nil }
            return Cells(c: z.c, r: z.r, w: min(z.w, columns - z.c), h: min(z.h, rows - z.r))
        }
        if let s = selected, s >= zones.count { selected = nil }
    }

    func rect(_ z: (c: Int, r: Int, w: Int, h: Int)) -> NSRect {
        let a = bounds.insetBy(dx: outer, dy: outer)
        let cw = (a.width - gap * CGFloat(columns - 1)) / CGFloat(columns)
        let ch = (a.height - gap * CGFloat(rows - 1)) / CGFloat(rows)
        return NSRect(x: a.minX + CGFloat(z.c) * (cw + gap), y: a.minY + CGFloat(z.r) * (ch + gap),
                      width: cw * CGFloat(z.w) + gap * CGFloat(z.w - 1), height: ch * CGFloat(z.h) + gap * CGFloat(z.h - 1))
    }
    private func rect(_ z: Cells) -> NSRect { rect((z.c, z.r, z.w, z.h)) }

    private func cell(_ p: NSPoint) -> (Int, Int) {
        let c = Int(p.x / max(bounds.width, 1) * CGFloat(columns)), r = Int(p.y / max(bounds.height, 1) * CGFloat(rows))
        return (min(max(c, 0), columns - 1), min(max(r, 0), rows - 1))
    }

    private func edges(at p: NSPoint) -> (Int, Edges)? {
        let h = Tokens.gridEditorHandle
        for (i, z) in zones.enumerated().reversed() {
            let f = rect(z)
            guard f.insetBy(dx: -h, dy: -h).contains(p) else { continue }
            let e = Edges(left: abs(p.x - f.minX) <= h, right: abs(p.x - f.maxX) <= h, top: abs(p.y - f.minY) <= h, bottom: abs(p.y - f.maxY) <= h)
            if e.left || e.right || e.top || e.bottom { return (i, e) }
        }
        return nil
    }

    override func mouseDown(with e: NSEvent) {
        window?.makeFirstResponder(self)
        let p = convert(e.locationInWindow, from: nil)
        if let (i, side) = edges(at: p) { selected = i; drag = .edge(i, side); return }
        let on = zones.lastIndex { rect($0).contains(p) }
        selected = on
        let (c, r) = cell(p)
        drag = .new(c: c, r: r, at: p, on: on)
    }

    override func mouseDragged(with e: NSEvent) {
        let p = convert(e.locationInWindow, from: nil)
        let (c, r) = cell(p)
        switch drag {
        case .none: break
        case let .new(c0, r0, at, _):
            // 누르기만 하면 고르기, 끌면 새 영역이다.
            guard hypot(p.x - at.x, p.y - at.y) >= Tokens.space1 else { return }
            let z = Cells(c: min(c, c0), r: min(r, r0), w: abs(c - c0) + 1, h: abs(r - r0) + 1)
            if case .new(_, _, _, nil) = drag, let s = selected, s == zones.count - 1 { zones[s] = z } else {
                zones.append(z)
                selected = zones.count - 1
                drag = .new(c: c0, r: r0, at: at, on: nil)
            }
        case let .edge(i, side):
            guard zones.indices.contains(i) else { return }
            var z = zones[i]
            if side.left { let end = z.c + z.w; z.c = min(c, end - 1); z.w = end - z.c } else if side.right { z.w = max(c - z.c + 1, 1) }
            if side.top { let end = z.r + z.h; z.r = min(r, end - 1); z.h = end - z.r } else if side.bottom { z.h = max(r - z.r + 1, 1) }
            if z != zones[i] { zones[i] = z }
        }
    }

    override func mouseUp(with e: NSEvent) { drag = .none }

    override func keyDown(with e: NSEvent) {
        if e.keyCode == 51 || e.keyCode == 117 { removeSelected() } else { super.keyDown(with: e) }
    }

    func removeSelected() {
        guard let s = selected, zones.indices.contains(s) else { return }
        selected = nil
        zones.remove(at: s)
    }

    override func draw(_ dirty: NSRect) {
        Tokens.colorOverlayDim.setFill()
        bounds.fill()
        NSColor.separatorColor.setStroke()
        for c in 0..<columns { for r in 0..<rows { NSBezierPath(rect: rect((c, r, 1, 1))).stroke() } }
        for (i, z) in zones.enumerated() {
            let f = rect(z)
            let path = NSBezierPath(roundedRect: f, xRadius: Tokens.overlayRadius, yRadius: Tokens.overlayRadius)
            Tokens.colorOverlayZone.setFill()
            path.fill()
            (i == selected ? NSColor.controlAccentColor : NSColor.secondaryLabelColor).setStroke()
            path.lineWidth = i == selected ? 3 : Tokens.overlayBorder
            path.stroke()
            let t = NSAttributedString(string: "\(i + 1)", attributes: [.font: Tokens.typeInput, .foregroundColor: NSColor.white])
            t.draw(at: NSPoint(x: f.midX - t.size().width / 2, y: f.midY - t.size().height / 2))
        }
    }
}

/// 값이 보이는 증감 단추.
private final class StepField: NSStackView {
    private let value = NSTextField(labelWithString: "")
    private let stepper = NSStepper()
    private var changed: ((Int) -> Void)?
    var intValue: Int { stepper.integerValue }

    convenience init(_ label: String, _ v: Int, _ range: ClosedRange<Int>, _ f: @escaping (Int) -> Void) {
        self.init(frame: .zero)
        spacing = Tokens.space1
        stepper.minValue = Double(range.lowerBound)
        stepper.maxValue = Double(range.upperBound)
        stepper.integerValue = v
        stepper.valueWraps = false
        stepper.setAccessibilityLabel(label)
        stepper.target = self
        stepper.action = #selector(step)
        value.stringValue = "\(v)"
        changed = f
        [NSTextField(labelWithString: label), value, stepper].forEach(addArrangedSubview)
    }

    @objc private func step() {
        value.stringValue = "\(intValue)"
        changed?(intValue)
    }
}

final class GridEditorController: NSObject, NSTextFieldDelegate {
    private let bridge: CoreBridge
    private var panel: KeyPanel?
    private var grid: GridView?
    private var vm: GridEditorVm?
    private let name = NSTextField(string: "")
    private var saveButton: NSButton?
    private var deleteButton: NSButton?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: GridEditorVm) {
        close()
        guard vm.visible else { return }
        self.vm = vm
        let f = ScreenSpace.toCocoa(vm.area.cg)
        let p = KeyPanel(contentRect: f, styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        p.level = .floating
        p.isOpaque = false
        p.backgroundColor = .clear
        p.isReleasedWhenClosed = false
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary]
        p.onCancel = { [weak self] in self?.close() }
        let g = GridView(frame: NSRect(origin: .zero, size: f.size))
        g.columns = vm.columns
        g.rows = vm.rows
        g.gap = CGFloat(vm.gap)
        g.outer = CGFloat(vm.gapOuter)
        g.zones = vm.zones.filter { $0.count == 4 }.map { Cells(c: $0[0], r: $0[1], w: $0[2], h: $0[3]) }
        g.onChange = { [weak self] in self?.refresh() }
        g.setAccessibilityLabel(vm.labels.title)
        g.setAccessibilityHelp(vm.labels.hint)
        g.autoresizingMask = [.width, .height]
        let root = NSView(frame: g.frame)
        root.addSubview(g)
        root.addSubview(toolbar(vm, g, in: root))
        p.contentView = root
        p.setFrame(f, display: true)
        p.makeKeyAndOrderFront(nil)
        p.makeFirstResponder(g)
        panel = p
        grid = g
        refresh()
    }

    private func toolbar(_ vm: GridEditorVm, _ g: GridView, in root: NSView) -> NSView {
        let l = vm.labels
        name.stringValue = vm.name
        name.placeholderString = l.name
        name.setAccessibilityLabel(l.name)
        name.delegate = self
        name.widthAnchor.constraint(equalToConstant: Tokens.gridEditorFieldWidth).isActive = true
        gapField = StepField(l.gap, vm.gap, 0...vm.maxGap) { g.gap = CGFloat($0) }
        outerField = StepField(l.gapOuter, vm.gapOuter, 0...vm.maxGap) { g.outer = CGFloat($0) }
        let del = NSButton(title: l.delete, target: self, action: #selector(removeZone))
        let save = NSButton(title: l.save, target: self, action: #selector(saveSet))
        save.keyEquivalent = "\r"
        deleteButton = del
        saveButton = save
        let row = NSStackView(views: [
            name,
            StepField(l.columns, vm.columns, 1...vm.maxColumns) { g.columns = $0 },
            StepField(l.rows, vm.rows, 1...vm.maxRows) { g.rows = $0 },
            gapField!, outerField!, del,
            NSButton(title: l.cancel, target: self, action: #selector(cancel)), save,
        ])
        row.spacing = Tokens.space3
        let hint = NSTextField(wrappingLabelWithString: l.hint)
        hint.font = Tokens.typeCaption
        hint.textColor = .secondaryLabelColor
        let col = NSStackView(views: [row, hint])
        col.orientation = .vertical
        col.alignment = .leading
        col.spacing = Tokens.space2
        col.edgeInsets = NSEdgeInsets(top: Tokens.space3, left: Tokens.space4, bottom: Tokens.space3, right: Tokens.space4)
        let fx = NSVisualEffectView()
        fx.material = .hudWindow
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = Tokens.radiusLarge
        fx.layer?.masksToBounds = true
        col.translatesAutoresizingMaskIntoConstraints = false
        fx.addSubview(col)
        NSLayoutConstraint.activate([
            col.leadingAnchor.constraint(equalTo: fx.leadingAnchor), col.trailingAnchor.constraint(equalTo: fx.trailingAnchor),
            col.topAnchor.constraint(equalTo: fx.topAnchor), col.bottomAnchor.constraint(equalTo: fx.bottomAnchor),
        ])
        let s = fx.fittingSize
        fx.frame = NSRect(x: (root.bounds.width - s.width) / 2, y: root.bounds.height - s.height - Tokens.space6, width: s.width, height: s.height)
        fx.autoresizingMask = [.minXMargin, .maxXMargin, .minYMargin]
        return fx
    }
    private var gapField: StepField?
    private var outerField: StepField?

    private func refresh() {
        deleteButton?.isEnabled = grid?.selected != nil
        saveButton?.isEnabled = grid?.zones.isEmpty == false && !name.stringValue.trimmingCharacters(in: .whitespaces).isEmpty
    }

    func controlTextDidChange(_ n: Notification) { refresh() }

    @objc private func removeZone() { grid?.removeSelected() }
    @objc private func cancel() { close() }

    @objc private func saveSet() {
        guard let vm, let g = grid else { return }
        let def: [String: Any] = [
            "name": name.stringValue, "columns": g.columns, "rows": g.rows,
            "zones": g.zones.map { [$0.c, $0.r, $0.w, $0.h] },
            "gap": gapField?.intValue ?? vm.gap, "gap_outer": outerField?.intValue ?? vm.gapOuter,
        ]
        close()
        bridge.invoke(vm.saveCommand, args: ["definition": VM.json(def), "display": vm.display], origin: "hud")
    }

    private func close() {
        panel?.orderOut(nil)
        panel = nil
        grid = nil
        vm = nil
    }
}

// ───────────────────────────── 한 번 묻는 질문 ─────────────────────────────

final class PromptController: NSObject {
    private let bridge: CoreBridge
    private var window: NSWindow?
    private var choices: [PromptChoiceVm] = []

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: PromptVm) {
        window?.orderOut(nil)
        window = nil
        guard vm.visible else { return }
        choices = vm.choices
        let title = NSTextField(wrappingLabelWithString: vm.title)
        title.font = Tokens.typeTitle
        let body = NSTextField(wrappingLabelWithString: vm.body)
        var views: [NSView] = [title, body]
        for (i, c) in vm.choices.enumerated() {
            let b = NSButton(title: c.label, target: self, action: #selector(pick(_:)))
            b.tag = i
            let d = NSTextField(wrappingLabelWithString: c.detail)
            d.font = Tokens.typeCaption
            d.textColor = .secondaryLabelColor
            b.setAccessibilityHelp(c.detail)
            views += [b, d]
        }
        let col = NSStackView(views: views)
        col.orientation = .vertical
        col.alignment = .leading
        col.spacing = Tokens.space2
        let pad = Tokens.space6
        col.edgeInsets = NSEdgeInsets(top: pad, left: pad, bottom: pad, right: pad)
        for v in views where v is NSTextField { v.widthAnchor.constraint(equalToConstant: Tokens.promptWidth - pad * 2).isActive = true }
        let w = NSWindow(contentRect: NSRect(origin: .zero, size: col.fittingSize), styleMask: [.titled, .closable], backing: .buffered, defer: false)
        w.title = vm.title
        w.titleVisibility = .hidden
        w.contentView = col
        w.level = .floating
        w.isReleasedWhenClosed = false
        w.center()
        // 하던 일을 끊지 않도록 앱을 활성화하지 않고 띄운다.
        w.orderFrontRegardless()
        window = w
    }

    @objc private func pick(_ b: NSButton) {
        window?.orderOut(nil)
        window = nil
        guard choices.indices.contains(b.tag) else { return }
        bridge.invoke(choices[b.tag].command, argsJson: choices[b.tag].argsJson, origin: "hud")
    }
}
