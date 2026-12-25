// 설정 창 (specs/11 §7, 06). 스키마에서 만든 뷰 모델을 그대로 그린다 (FR-SET-054).
import AppKit
import SwiftUI

final class SettingsModel: ObservableObject {
    @Published var vm: SettingsVm?
}

/// 입력 중인 글자. SDK 27의 `@State`는 매크로인데 그 플러그인이 Command Line Tools에 없어
/// Xcode 없이 빌드할 수 없다. 그래서 `@StateObject`로 둔다.
final class TextDraft: ObservableObject {
    @Published var text = ""
}

struct SettingRow: View {
    let row: SettingRowVm
    let set: (String, String) -> Void
    let reset: (String) -> Void
    var run: (String) -> Void = { _ in }
    @StateObject private var draft = TextDraft()
    private var text: String {
        get { draft.text }
        nonmutating set { draft.text = newValue }
    }

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 4) {
                    Text(row.label)
                    if row.pro { Text("Pro").font(.caption2).padding(.horizontal, 4).background(Capsule().stroke()) }
                    if row.modified { Circle().fill(Color.accentColor).frame(width: 6, height: 6).accessibilityLabel("modified") }
                }
                if !row.description.isEmpty { Text(row.description).font(.caption).foregroundStyle(.secondary) }
                Text(row.showKey ? "\(row.key) · \(row.source)" : row.source).font(.caption2.monospaced()).foregroundStyle(.tertiary).textSelection(.enabled)
                if let r = row.disabledReason { Text(r).font(.caption).foregroundStyle(.orange) }
            }
            Spacer()
            control.disabled(row.disabledReason != nil || row.pro)
            if row.modified {
                Button { reset(row.key) } label: { Image(systemName: "arrow.uturn.backward") }.buttonStyle(.borderless).help("기본값으로")
            }
        }
        .padding(.vertical, 4)
        .contextMenu { Button("설정 키 복사") { NSPasteboard.general.clearContents(); NSPasteboard.general.setString(row.key, forType: .string) } }
    }

    @ViewBuilder var control: some View {
        let c = row.control
        switch c.kind {
        case "toggle":
            Toggle("", isOn: Binding(get: { c.on ?? false }, set: { set(row.key, $0 ? "true" : "false") })).labelsHidden().toggleStyle(.switch)
        case "number":
            let v = c.value?.number ?? 0
            HStack {
                TextField("", text: Binding(get: { text.isEmpty ? (c.value?.string ?? "") : text }, set: { text = $0 }))
                    .frame(width: 70).onSubmit { set(row.key, text); text = "" }
                Stepper("", value: Binding(get: { v }, set: { nv in
                    let isInt = (c.step ?? 1) >= 1 && v == v.rounded()
                    set(row.key, isInt ? String(Int(nv)) : String(nv))
                }), in: (c.min ?? -1e9)...(c.max ?? 1e9), step: c.step ?? 1).labelsHidden()
                if let u = c.unit, !u.isEmpty { Text(u).foregroundStyle(.secondary) }
            }
        case "choice":
            Picker("", selection: Binding(get: { c.value?.string ?? "" }, set: { set(row.key, "\"\($0)\"") })) {
                ForEach(c.options ?? [], id: \.self) { o in Text(o.count > 1 ? o[1] : o[0]).tag(o[0]) }
            }.labelsHidden().frame(width: 180)
        case "shortcut", "text":
            TextField("", text: Binding(get: { text.isEmpty ? (c.value?.string ?? "") : text }, set: { text = $0 }))
                .frame(width: 180).onSubmit { set(row.key, "\"\(text.replacingOccurrences(of: "\"", with: "\\\""))\""); text = "" }
            if let conflict = c.conflict { Text(conflict).font(.caption).foregroundStyle(.red) }
        case "list":
            TextField("", text: Binding(get: { text.isEmpty ? (c.values ?? []).joined(separator: ", ") : text }, set: { text = $0 }))
                .frame(width: 220).onSubmit {
                    let items = text.split(separator: ",").map { "\"\($0.trimmingCharacters(in: .whitespaces))\"" }
                    set(row.key, "[\(items.joined(separator: ", "))]"); text = ""
                }
        case "button":
            Button(c.label ?? "") { run(c.command ?? "") }
        default:
            Text(c.value?.string ?? "").foregroundStyle(.secondary)
        }
    }
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    let bridge: CoreBridge
    @StateObject private var search = TextDraft()

    var body: some View {
        if let vm = model.vm {
            NavigationSplitView {
                List(selection: Binding(get: { vm.page.id }, set: { if let p = $0 { bridge.settings(["intent": "navigate", "page": p]) } })) {
                    ForEach(vm.nav) { n in
                        if n.groupStart { Divider() }
                        Label(n.title, systemImage: Icons.map[n.icon] ?? "circle").badge(n.badge.isEmpty ? nil : Text(n.badge)).tag(n.id)
                    }
                }
                .navigationSplitViewColumnWidth(Tokens.settingsSidebarWidth)
            } detail: {
                ScrollViewReader { proxy in
                Form {
                    if !vm.search.isEmpty {
                        Section("검색") {
                            ForEach(vm.searchResults) { r in
                                Button { bridge.settings(["intent": "navigate", "page": r.id]) } label: {
                                    VStack(alignment: .leading) { Text(r.title); Text(r.subtitle).font(.caption).foregroundStyle(.secondary) }
                                }.buttonStyle(.plain)
                            }
                        }
                    }
                    if let on = vm.page.moduleEnabled {
                        Section {
                            Toggle(isOn: Binding(get: { on }, set: { bridge.settings(["intent": "set_module_enabled", "module": vm.page.id, "enabled": $0]) })) {
                                VStack(alignment: .leading) { Text(vm.page.title).font(.headline); Text(vm.page.usage).font(.caption).foregroundStyle(.secondary) }
                            }.toggleStyle(.switch)
                        }
                    }
                    ForEach(vm.page.errors, id: \.self) { e in Text(e).foregroundStyle(.red) }
                    ForEach(vm.page.availability, id: \.self) { a in
                        Section {
                            HStack {
                                VStack(alignment: .leading) { Text(a.status).bold(); Text(a.reason).font(.caption) }
                                Spacer()
                                if let l = a.remedyLabel, let c = a.remedyCommand { Button(l) { bridge.invoke(c, origin: "settings") } }
                            }
                        }
                    }
                    ForEach(vm.page.sections, id: \.self) { s in
                        Section(s.title) {
                            ForEach(s.rows) { r in
                                SettingRow(row: r, set: { k, v in bridge.settings(["intent": "set_value", "key": k, "toml_value": v]) },
                                           reset: { k in bridge.settings(["intent": "reset_key", "key": k]) },
                                           run: { bridge.invoke($0, origin: "settings") })
                                    .id(r.key)
                                    .listRowBackground(r.key == vm.focus ? Color.accentColor.opacity(0.15) : nil)
                            }
                        }
                    }
                    Section {
                        HStack {
                            Button("설정 파일에서 보기") { bridge.settings(["intent": "reveal_config"]) }
                            Spacer()
                            if vm.page.id != "permissions", vm.page.moduleEnabled != nil || !vm.page.sections.isEmpty {
                                Button("이 구획 기본값으로 되돌리기") { bridge.settings(["intent": "reset_section", "section": vm.page.id]) }
                            }
                        }
                    }
                }
                .formStyle(.grouped)
                .navigationTitle(vm.page.title)
                // 팔레트에서 고른 설정으로 옮긴다 (FR-LAU-049).
                .onAppear { if let f = vm.focus { proxy.scrollTo(f, anchor: .center) } }
                .onChange(of: vm.focus) { _, f in if let f { proxy.scrollTo(f, anchor: .center) } }
                }
            }
            .searchable(text: $search.text, placement: .sidebar)
            .onChange(of: search.text) { _, v in bridge.settings(["intent": "search", "text": v]) }
            .frame(minWidth: Tokens.settingsWidth, minHeight: Tokens.settingsHeight)
        } else {
            ProgressView().frame(width: 300, height: 200)
        }
    }
}

final class SettingsController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private let model = SettingsModel()
    private var window: NSWindow?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: SettingsVm) {
        model.vm = vm
        if vm.visible {
            if window == nil {
                let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: Tokens.settingsWidth, height: Tokens.settingsHeight),
                                 styleMask: [.titled, .closable, .resizable, .miniaturizable, .fullSizeContentView], backing: .buffered, defer: false)
                w.title = "X 설정"
                w.contentViewController = NSHostingController(rootView: SettingsView(model: model, bridge: bridge))
                w.delegate = self
                w.isReleasedWhenClosed = false
                w.setFrameAutosaveName("XSettings")
                w.center()
                window = w
            }
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        } else {
            window?.orderOut(nil)
        }
    }

    func windowWillClose(_ n: Notification) {
        bridge.settings(["intent": "close"])
    }
}
