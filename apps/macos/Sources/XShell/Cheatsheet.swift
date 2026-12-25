// 키보드 치트시트 (FR-CMD-026). 지금 유효한 단축키를 화면 가운데에 띄운다.
import AppKit
import SwiftUI

final class CheatsheetModel: ObservableObject { @Published var vm: CheatSheetVm? }

struct CheatsheetView: View {
    @ObservedObject var model: CheatsheetModel
    let bridge: CoreBridge
    @StateObject private var search = TextDraft()
    @FocusState private var focused: Bool

    var body: some View {
        if let vm = model.vm {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                Text(vm.title).font(.title2).accessibilityAddTraits(.isHeader)
                TextField(vm.placeholder, text: $search.text)
                    .textFieldStyle(.roundedBorder)
                    .focused($focused)
                    .onChange(of: search.text) { _, v in bridge.settings(["view": "cheatsheet_search", "text": v]) }
                ScrollView {
                    if let e = vm.empty { Text(e).foregroundStyle(.secondary) }
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: Tokens.cheatsheetColumnMin), alignment: .top)], alignment: .leading, spacing: Tokens.space4) {
                        ForEach(vm.groups, id: \.title) { g in
                            VStack(alignment: .leading, spacing: Tokens.space1) {
                                Text(g.title).font(.headline)
                                ForEach(g.rows, id: \.self) { r in row(r) }
                            }
                        }
                    }
                }
            }
            .padding(Tokens.space6)
            .frame(width: Tokens.cheatsheetWidth, height: Tokens.cheatsheetHeight)
            .background(.regularMaterial, in: RoundedRectangle(cornerRadius: Tokens.paletteRadius))
            .onAppear { search.text = vm.query; focused = true }
            .onExitCommand { bridge.settings(["view": "cheatsheet_close"]) }
        }
    }

    private func row(_ r: CheatRowVm) -> some View {
        Button { bridge.settings(["view": "cheatsheet_run", "command": r.command]) } label: {
            HStack {
                Text(r.title).lineLimit(1)
                Spacer()
                Text(r.keys).font(.callout.monospaced()).foregroundStyle(.secondary)
            }
        }
        .buttonStyle(.plain)
        .accessibilityLabel("\(r.title), \(r.keys)")
    }
}

private final class KeyPanel: NSPanel { override var canBecomeKey: Bool { true } }

final class CheatsheetController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private let model = CheatsheetModel()
    private var panel: NSPanel?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: CheatSheetVm) {
        guard vm.visible else {
            model.vm = nil
            panel?.orderOut(nil)
            return
        }
        let fresh = model.vm == nil
        model.vm = vm
        guard fresh else { return }
        let p = panel ?? make()
        panel = p
        let screen = NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) } ?? NSScreen.main
        if let f = screen?.visibleFrame {
            p.setFrameOrigin(NSPoint(x: f.midX - Tokens.cheatsheetWidth / 2, y: f.midY - Tokens.cheatsheetHeight / 2))
        }
        p.makeKeyAndOrderFront(nil)
    }

    private func make() -> NSPanel {
        let p = KeyPanel(contentRect: NSRect(x: 0, y: 0, width: Tokens.cheatsheetWidth, height: Tokens.cheatsheetHeight),
                         styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: false)
        p.level = .floating
        p.isOpaque = false
        p.backgroundColor = .clear
        p.hasShadow = true
        p.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        p.contentView = NSHostingView(rootView: CheatsheetView(model: model, bridge: bridge))
        p.delegate = self
        return p
    }

    func windowDidResignKey(_ n: Notification) {
        if model.vm != nil { bridge.settings(["view": "cheatsheet_close"]) }
    }
}
