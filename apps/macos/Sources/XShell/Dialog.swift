// 코어 화면이 함께 쓰는 창 하나: 온보딩, 가져오기, 백업, 번들, 저장 공간, 진단, 제거 (specs/11).
// 무엇을 보일지는 코어가 정한다. 여기서는 그리고 의도만 돌려준다.
import AppKit
import SwiftUI
import UniformTypeIdentifiers

/// 시트와 안전 모드의 버튼 줄. Return은 주 동작, Esc는 취소다.
struct DialogButtons: View {
    let buttons: [DialogButtonVm]
    let press: (String) -> Void

    var body: some View {
        HStack {
            ForEach(buttons.filter { $0.style != "primary" }) { b in button(b) }
            Spacer()
            ForEach(buttons.filter { $0.style == "primary" }) { b in button(b) }
        }
    }

    @ViewBuilder private func button(_ b: DialogButtonVm) -> some View {
        let v = Button(b.label, role: b.style == "destructive" ? .destructive : nil) { press(b.id) }.disabled(!b.enabled)
        switch b.style {
        case "primary": v.keyboardShortcut(.defaultAction)
        case "cancel": v.keyboardShortcut(.cancelAction)
        default: v
        }
    }
}

final class DialogModel: ObservableObject { @Published var vm: DialogVm? }

struct DialogView: View {
    @ObservedObject var model: DialogModel
    let bridge: CoreBridge

    var body: some View {
        if let vm = model.vm {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                HStack(alignment: .firstTextBaseline) {
                    Text(vm.title).font(.title2).accessibilityAddTraits(.isHeader)
                    Spacer()
                    if let s = vm.step, s.count == 2 { Text("\(s[0]) / \(s[1])").font(.caption).foregroundStyle(.secondary) }
                }
                if !vm.text.isEmpty { Text(vm.text).fixedSize(horizontal: false, vertical: true) }
                if let e = vm.error { Label(e, systemImage: "exclamationmark.triangle").foregroundStyle(.red) }
                if let c = vm.code {
                    ScrollView {
                        Text(c).font(vm.prose == true ? .system(size: 12) : .callout.monospaced()).lineSpacing(vm.prose == true ? 3 : 0).textSelection(.enabled).frame(maxWidth: .infinity, alignment: .leading)
                    }
                    .padding(Tokens.space2)
                    .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium).fill(Color.primary.opacity(0.06)))
                    .frame(minHeight: vm.prose == true ? 340 : 80)
                }
                if !vm.sections.isEmpty {
                    Form {
                        ForEach(Array(vm.sections.enumerated()), id: \.offset) { _, s in
                            Section(s.title) {
                                ForEach(keyed(s.rows, \.key)) { k in
                                    SettingRow(row: k.row, labels: [:], actions: SettingRowActions(set: { set(vm.id, $0, $1) }, run: run, record: record), inset: false)
                                }
                            }
                        }
                    }
                    .formStyle(.grouped)
                }
                DialogButtons(buttons: vm.buttons) { b in
                    // 입력하던 것을 먼저 보낸다. 취소면 버린다.
                    if vm.buttons.first(where: { $0.id == b })?.style == "cancel" { Drafts.shared.discard() } else { Drafts.shared.flush() }
                    bridge.settings(["view": "sheet_button", "id": vm.id, "button": b])
                }
            }
            .padding(Tokens.space6)
            .frame(width: Tokens.dialogWidth)
            .frame(maxHeight: Tokens.dialogMaxHeight)
            .onDrop(of: vm.acceptsDrop ? [.fileURL] : [], isTargeted: nil) { items in
                for i in items {
                    _ = i.loadObject(ofClass: URL.self) { url, _ in
                        guard let url, url.isFileURL else { return }
                        DispatchQueue.main.async { set(vm.id, "drop", VM.toml(url.path)) }
                    }
                }
                return !items.isEmpty
            }
        }
    }

    private func set(_ id: String, _ key: String, _ value: String) {
        bridge.settings(["view": "sheet_value", "id": id, "key": key, "toml_value": value])
    }
    private func record(_ on: Bool) { bridge.settings(["intent": "record_shortcut", "on": on]) }
    private func run(_ command: String, _ args: String) { bridge.invoke(command, argsJson: args, origin: "settings") }
}

final class DialogController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private let model = DialogModel()
    private var window: NSWindow?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: DialogVm) {
        guard vm.visible else {
            // 그사이 다른 시트로 바뀌었으면 닫지 않는다.
            if model.vm?.id == vm.id { model.vm = nil; window?.orderOut(nil) }
            return
        }
        let fresh = model.vm == nil
        model.vm = vm
        if window == nil {
            let host = NSHostingController(rootView: DialogView(model: model, bridge: bridge))
            host.sizingOptions = [.preferredContentSize]
            let w = NSWindow(contentViewController: host)
            w.styleMask = [.titled, .closable]
            w.isReleasedWhenClosed = false
            w.delegate = self
            window = w
        }
        window?.title = vm.title
        // 이미 떠 있으면 내용만 바꾼다. 값이 바뀔 때마다 포커스를 가져가지 않는다.
        if fresh {
            window?.center()
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    func windowWillClose(_ n: Notification) {
        guard let id = model.vm?.id else { return }
        Drafts.shared.discard()
        model.vm = nil
        bridge.settings(["view": "sheet_button", "id": id, "button": "close"])
    }
}
