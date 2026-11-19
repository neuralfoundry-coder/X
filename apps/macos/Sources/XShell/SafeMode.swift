// 안전 모드 화면 (06 안전 모드, FR-SET-103).
import AppKit
import SwiftUI

final class SafeModeModel: ObservableObject { @Published var vm: SafeModeVm? }

struct SafeModeView: View {
    @ObservedObject var model: SafeModeModel
    let bridge: CoreBridge
    var body: some View {
        if let vm = model.vm {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                Label(vm.title, systemImage: "exclamationmark.shield").font(.title2)
                Text(vm.reason)
                if !vm.reverted.isEmpty {
                    Text("되돌린 시스템 변경").bold()
                    ForEach(vm.reverted, id: \.self) { Text("• \($0)").font(.callout) }
                }
                Divider()
                ForEach(vm.modules) { m in
                    HStack {
                        Text(m.title)
                        if m.suspect { Text("의심").font(.caption).foregroundStyle(.orange) }
                        Spacer()
                        Toggle("", isOn: Binding(get: { m.enabled }, set: { bridge.settings(["intent": "set_module_enabled", "module": m.id, "enabled": $0]) })).labelsHidden()
                    }
                }
                HStack {
                    Button("진단 파일 만들기") { bridge.invoke("settings.diagnostics.export", origin: "settings") }
                    Spacer()
                    Button("평소대로 시작") { bridge.invoke("settings.safe-mode.exit", origin: "settings", confirmed: true) }.keyboardShortcut(.defaultAction)
                }
            }
            .padding(Tokens.space6)
            .frame(width: 460)
        }
    }
}

final class SafeModeController {
    private let bridge: CoreBridge
    private let model = SafeModeModel()
    private var window: NSWindow?
    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: SafeModeVm) {
        model.vm = vm
        if vm.visible {
            if window == nil {
                let w = NSWindow(contentViewController: NSHostingController(rootView: SafeModeView(model: model, bridge: bridge)))
                w.title = "X"
                w.styleMask = [.titled, .closable]
                w.isReleasedWhenClosed = false
                w.center()
                window = w
            }
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        } else {
            window?.orderOut(nil)
        }
    }
}
