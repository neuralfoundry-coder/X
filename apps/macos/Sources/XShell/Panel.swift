// X 패널 (specs/10 §4.7, 06). 타일은 커맨드에 연결된다.
import AppKit
import SwiftUI

final class PanelModel: ObservableObject {
    @Published var vm = PanelVm(visible: false, tiles: [], recent: [])
}

struct PanelView: View {
    @ObservedObject var model: PanelModel
    let run: (TileVm) -> Void
    let settings: () -> Void
    let drop: ([String]) -> Void

    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            HStack {
                Text("X").font(.headline)
                Spacer()
                Button(action: settings) { Image(systemName: "gearshape") }.buttonStyle(.borderless).accessibilityLabel("Settings")
            }
            LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: Tokens.panelTileGap), count: 3), spacing: Tokens.panelTileGap) {
                ForEach(model.vm.tiles) { t in
                    Button { run(t) } label: {
                        VStack(spacing: 4) {
                            Image(nsImage: Icons.image(t.icon, size: 22) ?? NSImage())
                            Text(t.title).font(.caption).lineLimit(1)
                            if !t.subtitle.isEmpty { Text(t.subtitle).font(.caption2).foregroundStyle(.secondary).lineLimit(1) }
                        }
                        .frame(maxWidth: .infinity, minHeight: Tokens.panelTileSize)
                        .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium).fill(t.state == "on" ? Color.accentColor.opacity(0.25) : Color.primary.opacity(0.06)))
                        .opacity(t.state == "unavailable" ? 0.4 : 1)
                    }
                    .buttonStyle(.plain)
                    .modifier(FileDrop(enabled: t.id == "archive", drop: drop))
                    .disabled(t.state == "unavailable")
                    .accessibilityLabel("\(t.title) \(t.subtitle)")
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
}

final class PanelController: NSObject, NSPopoverDelegate {
    private let bridge: CoreBridge
    private let popover = NSPopover()
    private let model = PanelModel()

    init(bridge: CoreBridge) {
        self.bridge = bridge
        super.init()
        popover.behavior = .transient
        popover.animates = false
        popover.delegate = self
        popover.contentViewController = NSHostingController(rootView: PanelView(model: model, run: { [weak bridge] t in
            bridge?.invoke(t.command, argsJson: t.argsJson, origin: "panel")
        }, settings: { [weak bridge] in bridge?.invoke("settings.window.open", origin: "panel") }, drop: { [weak bridge] paths in bridge.map { ArchiveController.drop(paths, bridge: $0) } }))
    }

    func apply(_ vm: PanelVm, anchor: NSStatusBarButton?) {
        model.vm = vm
        if vm.visible, !popover.isShown, let a = anchor {
            popover.show(relativeTo: a.bounds, of: a, preferredEdge: .minY)
            NSApp.activate(ignoringOtherApps: true)
        } else if !vm.visible, popover.isShown {
            popover.performClose(nil)
        }
    }

    func popoverDidClose(_ n: Notification) {
        bridge.panel(visible: false)
    }
}
