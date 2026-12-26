// 압축 모듈이 묻는 창, 폴더 고르기, 작업 진행 창 (specs/04 §7).
// 칸과 버튼은 코어가 준 대로 그리고, 누른 버튼과 값을 돌려주기만 한다.
import AppKit
import SwiftUI

/// 메뉴 막대가 없는 앱이라 붙여넣기 같은 편집 단축키를 창이 직접 보낸다. 암호를 붙여 넣을 때 필요하다.
func sendEditingKey(_ e: NSEvent) -> Bool {
    guard e.modifierFlags.intersection([.command, .option, .control, .shift]) == .command else { return false }
    let action: Selector
    // 두벌식 상태에서도 같은 자리의 키로 통하게 물리 키로 본다.
    switch e.keyCode {
    case 0: action = #selector(NSText.selectAll(_:))
    case 7: action = #selector(NSText.cut(_:))
    case 8: action = #selector(NSText.copy(_:))
    case 9: action = #selector(NSText.paste(_:))
    default: return false
    }
    return NSApp.sendAction(action, to: nil, from: nil)
}

private final class DialogPanel: NSPanel {
    override func performKeyEquivalent(with e: NSEvent) -> Bool { sendEditingKey(e) || super.performKeyEquivalent(with: e) }
}

private final class ArchiveDialogModel: ObservableObject {
    @Published var vm: ArchiveDialogVm
    @Published var values: [String: String] = [:]

    init(_ vm: ArchiveDialogVm) {
        self.vm = vm
        apply(vm)
    }

    func apply(_ next: ArchiveDialogVm) {
        var v: [String: String] = [:]
        for f in next.fields {
            // 암호는 코어가 되돌려 보내지 않는다. 입력하던 것을 그대로 둔다.
            v[f.id] = f.kind == "secure" ? (values[f.id] ?? "") : f.value
        }
        values = v
        vm = next
    }
}

private struct ArchiveDialogView: View {
    @ObservedObject var model: ArchiveDialogModel
    let send: (String) -> Void

    private func bind(_ f: ArchiveFieldVm) -> Binding<String> {
        Binding(get: { model.values[f.id] ?? "" }, set: {
            guard model.values[f.id] != $0 else { return }
            model.values[f.id] = $0
            if f.live { send("") }
        })
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            if !model.vm.message.isEmpty { Text(model.vm.message).fixedSize(horizontal: false, vertical: true) }
            if model.vm.fields.count > 12 {
                ScrollView { fields }.frame(maxHeight: Tokens.archiveJobsHeight)
            } else {
                fields
            }
            if !model.vm.error.isEmpty {
                Text(model.vm.error).font(.callout).foregroundStyle(Color(nsColor: Tokens.colorStatusCritical))
                    .fixedSize(horizontal: false, vertical: true)
            }
            HStack {
                Spacer()
                ForEach(model.vm.buttons) { b in
                    if b.cancel {
                        Button(b.label) { send(b.id) }.keyboardShortcut(.cancelAction)
                    } else if b.default {
                        Button(b.label) { send(b.id) }.keyboardShortcut(.defaultAction)
                    } else {
                        Button(b.label) { send(b.id) }
                    }
                }
            }
        }
        .padding(Tokens.space4)
        .frame(width: Tokens.archiveDialogWidth)
    }

    private var fields: some View {
        VStack(alignment: .leading, spacing: Tokens.space2) { ForEach(model.vm.fields) { field($0) } }
    }

    @ViewBuilder private func field(_ f: ArchiveFieldVm) -> some View {
        switch f.kind {
        case "secure": LabeledContent(f.label) { SecureField("", text: bind(f)).accessibilityLabel(f.label) }
        case "text": LabeledContent(f.label) { TextField("", text: bind(f)).accessibilityLabel(f.label) }
        case "toggle":
            Toggle(f.label, isOn: Binding(get: { model.values[f.id] == "true" }, set: { bind(f).wrappedValue = $0 ? "true" : "false" }))
        case "choice":
            Picker(f.label, selection: bind(f)) {
                if !f.options.contains(where: { $0.value == model.values[f.id] }) { Text("—").tag(model.values[f.id] ?? "") }
                ForEach(f.options, id: \.value) { Text($0.label).tag($0.value) }
            }
        case "radio":
            Text(f.label).font(.headline)
            ForEach(f.options, id: \.value) { o in
                Button { bind(f).wrappedValue = o.value } label: {
                    HStack(alignment: .firstTextBaseline) {
                        Image(systemName: model.values[f.id] == o.value ? "largecircle.fill.circle" : "circle")
                        VStack(alignment: .leading, spacing: 2) {
                            Text(o.label)
                            ForEach(Array(o.detail.enumerated()), id: \.offset) { _, d in
                                Text(d).font(.callout).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
                            }
                        }
                        Spacer()
                    }
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(model.values[f.id] == o.value ? .isSelected : [])
            }
        default:
            if f.label.isEmpty {
                Text(f.value).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true)
            } else {
                LabeledContent(f.label) { Text(f.value).lineLimit(1).truncationMode(.middle).foregroundStyle(.secondary) }
            }
        }
    }
}

final class ArchiveDialogs: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private var open: [UInt64: (NSWindow, ArchiveDialogModel)] = [:]

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: ArchiveDialogVm) {
        guard vm.visible else {
            if let (w, m) = open.removeValue(forKey: vm.id) {
                // 입력한 암호를 들고 있지 않는다.
                m.values = [:]
                w.delegate = nil
                w.close()
            }
            return
        }
        if let (_, m) = open[vm.id] { return m.apply(vm) }
        let model = ArchiveDialogModel(vm)
        let id = vm.id
        let host = NSHostingController(rootView: ArchiveDialogView(model: model) { [weak self, weak model] button in
            self?.reply(id, button: button, values: model?.values ?? [:])
        })
        host.sizingOptions = [.preferredContentSize]
        let w = DialogPanel(contentViewController: host)
        w.styleMask = [.titled, .closable]
        w.title = vm.title
        w.level = .floating
        w.hidesOnDeactivate = false
        w.isReleasedWhenClosed = false
        w.delegate = self
        w.center()
        open[id] = (w, model)
        NSApp.activate(ignoringOtherApps: true)
        w.makeKeyAndOrderFront(nil)
    }

    private func reply(_ id: UInt64, button: String, values: [String: String]) {
        bridge.moduleIntent("archive", surface: "dialog", json: VM.json(["id": id, "button": button, "values": values]))
    }

    /// 닫기 단추는 취소와 같다. 창은 코어의 답이 오면 닫는다.
    func windowShouldClose(_ sender: NSWindow) -> Bool {
        if let (id, (_, m)) = open.first(where: { $0.value.0 === sender }), let c = m.vm.buttons.first(where: { $0.cancel }) {
            reply(id, button: c.id, values: [:])
        }
        return false
    }

    // 폴더·파일 고르기 (FR-ARC-012)
    func pick(_ vm: PickVm) {
        let p = NSOpenPanel()
        p.message = vm.title
        p.prompt = vm.button
        p.canChooseDirectories = true
        p.canChooseFiles = !vm.folder
        p.allowsMultipleSelection = !vm.folder
        p.canCreateDirectories = vm.folder
        p.treatsFilePackagesAsDirectories = false
        if !vm.start.isEmpty { p.directoryURL = URL(fileURLWithPath: vm.start) }
        let recent = RecentFolders(panel: p, paths: vm.recent)
        if !vm.recent.isEmpty { p.accessoryView = recent.view(label: vm.recentLabel); p.isAccessoryViewDisclosed = true }
        NSApp.activate(ignoringOtherApps: true)
        p.begin { [bridge] r in
            _ = recent
            let paths = r == .OK ? p.urls.map { $0.path } : []
            bridge.moduleIntent("archive", surface: "pick", json: VM.json(["id": vm.id, "paths": paths]))
        }
    }
}

private final class RecentFolders: NSObject {
    private weak var panel: NSOpenPanel?
    private let paths: [String]
    init(panel: NSOpenPanel, paths: [String]) { self.panel = panel; self.paths = paths }

    func view(label: String) -> NSView {
        let pop = NSPopUpButton(frame: .zero, pullsDown: true)
        pop.addItem(withTitle: label)
        for p in paths {
            pop.addItem(withTitle: (p as NSString).abbreviatingWithTildeInPath)
        }
        pop.target = self
        pop.action = #selector(choose(_:))
        let row = NSStackView(views: [pop])
        row.edgeInsets = NSEdgeInsets(top: Tokens.space2, left: Tokens.space4, bottom: Tokens.space2, right: Tokens.space4)
        return row
    }

    @objc private func choose(_ s: NSPopUpButton) {
        let i = s.indexOfSelectedItem - 1
        if paths.indices.contains(i) { panel?.directoryURL = URL(fileURLWithPath: paths[i]) }
    }
}

// 작업 진행 창 (FR-ARC-060)

private final class JobsModel: ObservableObject { @Published var vm = JobsVm(show: false, title: "", empty: "", jobs: []) }

private struct JobsView: View {
    @ObservedObject var model: JobsModel
    let run: (ActionVm) -> Void

    var body: some View {
        Group {
            if model.vm.jobs.isEmpty {
                Text(model.vm.empty).foregroundStyle(.secondary).frame(maxWidth: .infinity, maxHeight: .infinity)
            } else {
                List(model.vm.jobs) { j in
                    HStack(alignment: .top, spacing: Tokens.space3) {
                        Image(nsImage: Icons.image(j.icon, size: 22) ?? NSImage())
                        VStack(alignment: .leading, spacing: Tokens.space1) {
                            Text(j.title).lineLimit(1).truncationMode(.middle)
                            if j.running {
                                if let f = j.fraction { ProgressView(value: Double(f)) } else { ProgressView().progressViewStyle(.linear) }
                            }
                            Text(j.detail).font(.caption).monospacedDigit().foregroundStyle(.secondary).lineLimit(2)
                            if !j.notes.isEmpty {
                                DisclosureGroup("\(j.notes.count)") {
                                    ForEach(Array(j.notes.enumerated()), id: \.offset) { _, n in
                                        Text(n).font(.caption).textSelection(.enabled)
                                    }
                                }
                                .font(.caption)
                            }
                        }
                        Spacer()
                        ForEach(j.buttons, id: \.self) { b in Button(b.label) { run(b) }.controlSize(.small) }
                    }
                    .accessibilityElement(children: .contain)
                }
            }
        }
        .frame(minWidth: Tokens.archiveJobsWidth, minHeight: Tokens.archiveJobsHeight)
    }
}

final class ArchiveJobs: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private let model = JobsModel()
    private var window: NSWindow?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: JobsVm) {
        model.vm = vm
        guard vm.show else { return }
        if window == nil {
            let host = NSHostingController(rootView: JobsView(model: model) { [bridge] a in bridge.invoke(action: a, origin: "panel") })
            let w = NSWindow(contentViewController: host)
            w.styleMask = [.titled, .closable, .resizable]
            w.isReleasedWhenClosed = false
            w.delegate = self
            w.center()
            window = w
        }
        window?.title = vm.title
        // 저절로 뜰 수도 있으므로 다른 앱의 입력을 가로채지 않는다.
        window?.orderFrontRegardless()
    }

    func windowWillClose(_ n: Notification) { bridge.moduleIntent("archive", surface: "jobs", json: VM.json(["intent": "closed"])) }
}
