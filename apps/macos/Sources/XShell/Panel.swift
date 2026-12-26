// X 패널 (specs/10 §4.7, 06). 타일은 커맨드에 연결된다.
import AppKit
import SwiftUI

final class PanelModel: ObservableObject {
    @Published var vm = PanelVm(visible: false, tiles: [])
    /// 패널 안에 펼친 시트.
    @Published var sheet: SheetModel?
    @Published var menus: [String: MenuVm] = [:]
    /// 방향키로 고른 타일.
    @Published var focused: String?
    /// 타일 구성을 고치는 중.
    @Published var editing = false
}

/// 메뉴바 아이콘 아래에 뜬 팝오버를 그 자리에 붙들어 둔다.
/// 떠 있는 동안 내용이 커지면 팝오버는 아래쪽을 고정한 채 위로 자라 화면 밖으로 나간다. 크기가 바뀔 때마다 위쪽을 맞춘다.
final class PopoverPin {
    private weak var popover: NSPopover?
    private weak var anchor: NSView?
    private var token: NSObjectProtocol?

    init(_ p: NSPopover) {
        popover = p
        token = NotificationCenter.default.addObserver(forName: NSWindow.didResizeNotification, object: nil, queue: .main) { [weak self] n in
            guard let self, n.object as? NSWindow === self.window else { return }
            self.fix()
            // 크기를 바꾼 쪽이 뒤이어 자리를 다시 정하는 때가 있다.
            DispatchQueue.main.async { [weak self] in self?.fix() }
        }
    }

    deinit { token.map(NotificationCenter.default.removeObserver) }

    private var window: NSWindow? { popover?.isShown == true ? popover?.contentViewController?.view.window : nil }

    func show(from a: NSView) {
        guard let p = popover, let c = p.contentViewController else { return }
        anchor = a
        // 크기를 먼저 정한다. 작게 뜬 뒤 커지면 한 번 튄다.
        c.view.layoutSubtreeIfNeeded()
        p.contentSize = c.view.fittingSize
        p.show(relativeTo: a.bounds, of: a, preferredEdge: .minY)
        fix()
    }

    private func fix() {
        guard let w = window, let a = anchor, let host = a.window else { return }
        let top = host.convertToScreen(a.convert(a.bounds, to: nil)).minY
        if abs(w.frame.maxY - top) > 1 { w.setFrameTopLeftPoint(NSPoint(x: w.frame.minX, y: top)) }
    }
}

final class PanelController: NSObject, NSPopoverDelegate, NSWindowDelegate {
    private let bridge: CoreBridge
    private let popover = NSPopover()
    private lazy var pin = PopoverPin(popover)
    private let model = PanelModel()
    private var keys: Any?
    /// 붙일 아이콘이 없을 때 쓰는 작은 창 (FR-CMD-066).
    private var window: NSWindow?
    private let content: NSHostingController<PanelView>

    init(bridge: CoreBridge) {
        self.bridge = bridge
        content = NSHostingController(rootView: PanelView(model: model, bridge: bridge, run: { [weak bridge] t in
            bridge?.invoke(t.command, argsJson: t.argsJson, origin: "panel")
        }, settings: { [weak bridge] in bridge?.invoke("settings.window.open", origin: "panel") }, pick: { [weak bridge] a in
            bridge?.invoke(a.command, argsJson: a.argsJson, origin: "panel")
        }, sheetIntent: { [weak bridge] vm, id, value in
            bridge?.sheet(vm, id: id, value: value)
        }, drop: { [weak bridge] paths in bridge.map { ArchiveController.drop(paths, bridge: $0) } }))
        super.init()
        popover.behavior = .transient
        popover.animates = false
        popover.delegate = self
        popover.contentViewController = content
    }

    var isShown: Bool { popover.isShown || window?.isVisible == true }
    func apply(_ vm: MenuVm) { model.menus[vm.target] = vm }
    func show(sheet: SheetModel?) { model.sheet = sheet }
    var sheetId: String? { model.sheet?.vm.id }

    /// 방향키로 타일을 옮기고 Return·Space로 실행한다. 시트나 글자 칸에서는 끼어들지 않는다.
    private func key(_ e: NSEvent) -> NSEvent? {
        // 상세에서 Esc는 대시보드로 돌아간다. 팝오버가 먼저 받으면 단축키로 단 뒤로 버튼까지 가지 않는다.
        if e.keyCode == 53, isShown, e.window == content.view.window, let sheet = model.sheet {
            bridge.sheet(sheet.vm, id: "close", value: "")
            return nil
        }
        let rows = PanelSections(model.vm.tiles, menus: model.menus).rows
        guard isShown, e.window == content.view.window, model.sheet == nil, !model.editing, let first = rows.first?.first,
              !(e.window?.firstResponder is NSText) || (model.vm.query ?? "").isEmpty && e.keyCode == 125 else { return e }
        guard [36, 49, 123, 124, 125, 126].contains(e.keyCode) else { return e }
        guard let id = model.focused, let y = rows.firstIndex(where: { $0.contains { $0.id == id } }),
              let x = rows[y].firstIndex(where: { $0.id == id }) else {
            guard ![36, 49].contains(e.keyCode) else { return e }
            // 검색란에서 내려오면 글자 입력을 끝낸다.
            e.window?.makeFirstResponder(nil)
            model.focused = first.id
            return nil
        }
        switch e.keyCode {
        case 36, 49:
            let t = rows[y][x]
            guard t.state != "unavailable" else { return e }
            bridge.invoke(t.command, argsJson: t.argsJson, origin: "panel")
        case 123, 124:
            let flat = rows.flatMap { $0 }, i = flat.firstIndex { $0.id == id }! + (e.keyCode == 123 ? -1 : 1)
            if flat.indices.contains(i) { model.focused = flat[i].id }
        default:
            let to = y + (e.keyCode == 125 ? 1 : -1)
            // 칸 수가 다른 줄로 옮길 때는 가로 위치가 가까운 칸으로 간다.
            if rows.indices.contains(to) { model.focused = rows[to][min(rows[to].count - 1, x * rows[to].count / rows[y].count)].id }
        }
        return nil
    }

    func apply(_ vm: PanelVm, anchor: NSView?) {
        model.vm = vm
        // 그대로 두면 앱 테마가 아니라 메뉴바의 밝기(배경화면)를 따른다. 열린 동안 테마가 바뀌어도 따라간다.
        if popover.appearance?.name != NSApp.effectiveAppearance.name { popover.appearance = NSApp.effectiveAppearance }
        if vm.visible, !isShown {
            if vm.asWindow == true || anchor == nil {
                showWindow()
            } else if let a = anchor {
                if popover.contentViewController == nil { popover.contentViewController = content }
                content.sizingOptions = [.preferredContentSize]
                pin.show(from: a)
            }
            NSApp.activate(ignoringOtherApps: true)
            // 단축키나 커맨드로 열면 팝오버가 키 창이 되지 않아 키보드가 듣지 않을 때가 있다.
            content.view.window?.makeKey()
            if keys == nil {
                keys = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] e in self.map { $0.key(e) } ?? e }
            }
        } else if !vm.visible {
            if popover.isShown { popover.performClose(nil) }
            if window?.isVisible == true { window?.close() }
        }
    }

    private func showWindow() {
        // 같은 화면을 옮겨 쓴다. 뷰 컨트롤러는 한 곳에만 붙을 수 있다.
        popover.contentViewController = nil
        content.sizingOptions = [.preferredContentSize]
        let w = window ?? NSWindow(contentRect: .zero, styleMask: [.titled, .closable, .fullSizeContentView], backing: .buffered, defer: false)
        window = w
        w.isReleasedWhenClosed = false
        w.titleVisibility = .hidden
        w.titlebarAppearsTransparent = true
        w.delegate = self
        w.contentViewController = content
        w.center()
        w.makeKeyAndOrderFront(nil)
    }

    func popoverDidClose(_ n: Notification) { closed() }

    func windowWillClose(_ n: Notification) {
        window?.contentViewController = nil
        closed()
    }

    private func closed() {
        if let k = keys { NSEvent.removeMonitor(k) }
        keys = nil
        model.focused = nil
        model.sheet = nil
        model.editing = false
        bridge.panel(visible: false)
    }
}
