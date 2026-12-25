// X 패널 (specs/10 §4.7, 06). 타일은 커맨드에 연결된다.
import AppKit
import SwiftUI

final class PanelModel: ObservableObject {
    @Published var vm = PanelVm(visible: false, tiles: [], recent: [])
    /// 패널 안에 펼친 시트.
    @Published var sheet: SheetModel?
    @Published var menus: [String: MenuVm] = [:]
    /// 방향키로 고른 타일.
    @Published var focused: Int?
}

struct PanelView: View {
    @ObservedObject var model: PanelModel
    let run: (TileVm) -> Void
    let settings: () -> Void
    let pick: (MenuItemVm) -> Void
    let sheetIntent: (SheetVm, String, String) -> Void
    let drop: ([String]) -> Void

    var body: some View {
        if let sheet = model.sheet {
            SheetView(model: sheet, embedded: true, send: sheetIntent)
        } else {
            tiles
        }
    }

    private var tiles: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            HStack {
                Text("X").font(.headline)
                Spacer()
                Button(action: settings) { Image(systemName: "gearshape") }.buttonStyle(.borderless).accessibilityLabel("Settings")
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: Tokens.panelTileGap), count: 3), spacing: Tokens.panelTileGap) {
                ForEach(Array(model.vm.tiles.enumerated()), id: \.element.id) { i, t in
                    Button { run(t) } label: {
                        VStack(spacing: 4) {
                            Image(nsImage: Icons.image(t.icon, size: 22) ?? NSImage())
                            Text(t.title).font(.caption).lineLimit(1)
                            if !t.subtitle.isEmpty { Text(t.subtitle).font(.caption2).foregroundStyle(.secondary).lineLimit(2).multilineTextAlignment(.center) }
                        }
                        .frame(maxWidth: .infinity, minHeight: Tokens.panelTileSize)
                        .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium).fill(fill(t.state)))
                        .overlay(RoundedRectangle(cornerRadius: Tokens.radiusMedium).stroke(Color.accentColor, lineWidth: model.focused == i ? 2 : 0))
                        .opacity(t.state == "unavailable" ? 0.6 : 1)
                    }
                    .buttonStyle(.plain)
                    .modifier(FileDrop(enabled: t.id == "archive", drop: drop))
                    .disabled(t.state == "unavailable")
                    .help(t.subtitle)
                    .accessibilityLabel("\(t.title) \(t.subtitle)")
                }
            }
            ForEach(model.vm.tiles.filter { model.menus[$0.id]?.onTile == true }) { t in
                VStack(alignment: .leading, spacing: Tokens.space1) {
                    Text(t.title).font(.caption).foregroundStyle(.secondary)
                    HStack(spacing: Tokens.space1) {
                        ForEach(model.menus[t.id]?.items ?? [], id: \.self) { a in
                            Button(a.label) { pick(a) }.controlSize(.small).lineLimit(1).fixedSize()
                        }
                    }
                }
            }
            if !model.vm.recent.isEmpty {
                Divider()
                ForEach(model.vm.recent, id: \.self) { Text($0).font(.caption).foregroundStyle(.secondary) }
            }
        }
        .padding(Tokens.space4)
        .frame(width: Tokens.panelWidth)
    }

    private func fill(_ state: String) -> Color {
        switch state {
        case "on": return Color.accentColor.opacity(0.25)
        case "attention": return Color(nsColor: Tokens.colorStatusWarning).opacity(0.25)
        default: return Color.primary.opacity(0.06)
        }
    }
}

final class PanelController: NSObject, NSPopoverDelegate {
    private let bridge: CoreBridge
    private let popover = NSPopover()
    private let model = PanelModel()
    private var keys: Any?

    init(bridge: CoreBridge) {
        self.bridge = bridge
        super.init()
        popover.behavior = .transient
        popover.animates = false
        popover.delegate = self
        popover.contentViewController = NSHostingController(rootView: PanelView(model: model, run: { [weak bridge] t in
            bridge?.invoke(t.command, argsJson: t.argsJson, origin: "panel")
        }, settings: { [weak bridge] in bridge?.invoke("settings.window.open", origin: "panel") }, pick: { [weak bridge] a in
            bridge?.invoke(a.command, argsJson: a.argsJson, origin: "panel")
        }, sheetIntent: { [weak bridge] vm, id, value in
            bridge?.sheet(vm, id: id, value: value)
        }, drop: { [weak bridge] paths in bridge.map { ArchiveController.drop(paths, bridge: $0) } }))
    }

    var isShown: Bool { popover.isShown }
    func apply(_ vm: MenuVm) { model.menus[vm.target] = vm }
    func show(sheet: SheetModel?) { model.sheet = sheet }
    var sheetId: String? { model.sheet?.vm.id }

    /// 방향키로 타일을 옮기고 Return·Space로 실행한다. 시트나 글자 칸에서는 끼어들지 않는다.
    private func key(_ e: NSEvent) -> NSEvent? {
        let n = model.vm.tiles.count
        guard popover.isShown, e.window == popover.contentViewController?.view.window, model.sheet == nil, n > 0 else { return e }
        let step: Int
        switch e.keyCode {
        case 123: step = -1
        case 124: step = 1
        case 125: step = 3
        case 126: step = -3
        case 36, 49:
            guard let i = model.focused, i < n, model.vm.tiles[i].state != "unavailable" else { return e }
            let t = model.vm.tiles[i]
            bridge.invoke(t.command, argsJson: t.argsJson, origin: "panel")
            return nil
        default: return e
        }
        if let i = model.focused {
            if (0..<n).contains(i + step) { model.focused = i + step }
        } else {
            model.focused = 0
        }
        return nil
    }

    func apply(_ vm: PanelVm, anchor: NSView?) {
        model.vm = vm
        if vm.visible, !popover.isShown, let a = anchor {
            popover.show(relativeTo: a.bounds, of: a, preferredEdge: .minY)
            NSApp.activate(ignoringOtherApps: true)
            if keys == nil {
                keys = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] e in self.map { $0.key(e) } ?? e }
            }
        } else if !vm.visible, popover.isShown {
            popover.performClose(nil)
        }
    }

    func popoverDidClose(_ n: Notification) {
        if let k = keys { NSEvent.removeMonitor(k) }
        keys = nil
        model.focused = nil
        model.sheet = nil
        bridge.panel(visible: false)
    }
}
