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

/// 행이 돌려주는 의도. 시트에는 되돌리기와 기기별 적용이 없다.
struct SettingRowActions {
    var set: (String, String) -> Void
    var run: (String, String) -> Void
    var reset: ((String) -> Void)?
    var local: ((String, Bool) -> Void)?
    var reveal: ((String) -> Void)?
}

struct SettingRow: View {
    let row: SettingRowVm
    let labels: [String: String]
    let actions: SettingRowActions
    var highlighted = false
    @StateObject private var draft = TextDraft()
    private var text: String {
        get { draft.text }
        nonmutating set { draft.text = newValue }
    }
    private func set(_ key: String, _ value: String) { actions.set(key, value) }

    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            VStack(alignment: .leading, spacing: 2) {
                HStack(spacing: 4) {
                    Text(row.label)
                    if row.pro { Text("Pro").font(.caption2).padding(.horizontal, 4).background(Capsule().stroke()) }
                    if row.modified { Circle().fill(Color.accentColor).frame(width: 6, height: 6).accessibilityLabel(labels["modified"] ?? "") }
                }
                if !row.description.isEmpty { Text(row.description).font(.caption).foregroundStyle(.secondary) }
                let source = row.showKey ? "\(row.key) · \(row.source)" : row.source
                if !source.isEmpty { Text(source).font(.caption2.monospaced()).foregroundStyle(.tertiary).textSelection(.enabled) }
                if let b = row.base { Text("\(labels["base"] ?? ""): \(b)").font(.caption).foregroundStyle(.secondary) }
                if let r = row.disabledReason { Text(r).font(.caption).foregroundStyle(.orange) }
                if let e = row.error { Label(e, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(.red) }
                if let on = row.local, let local = actions.local {
                    Toggle(labels["local"] ?? "", isOn: Binding(get: { on }, set: { local(row.key, $0) })).toggleStyle(.checkbox).font(.caption)
                }
            }
            Spacer()
            control.disabled(row.disabledReason != nil || row.pro).accessibilityLabel(row.label)
            if row.modified, let reset = actions.reset {
                Button { reset(row.key) } label: { Image(systemName: "arrow.uturn.backward") }
                    .buttonStyle(.borderless).help(labels["reset"] ?? "").accessibilityLabel("\(row.label), \(labels["reset"] ?? "")")
            }
        }
        .padding(.vertical, 4)
        .listRowBackground(highlighted ? Color.accentColor.opacity(0.18) : nil)
        .contextMenu {
            if let reveal = actions.reveal {
                Button(labels["copy_key"] ?? "") { copyText(row.key) }
                Button(labels["reveal"] ?? "") { reveal(row.key) }
            }
        }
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
            Picker("", selection: Binding(get: { c.value?.string ?? "" }, set: { set(row.key, VM.toml($0)) })) {
                ForEach(c.options ?? [], id: \.self) { o in Text(o.count > 1 ? o[1] : o[0]).tag(o[0]) }
            }.labelsHidden().frame(width: 180)
        case "shortcut", "text":
            TextField("", text: Binding(get: { text.isEmpty ? (c.value?.string ?? "") : text }, set: { text = $0 }))
                .frame(width: 180).onSubmit { set(row.key, VM.toml(text)); text = "" }.help(c.kind == "shortcut" ? labels["shortcut_hint"] ?? "" : "")
            if let conflict = c.conflict { Text(conflict).font(.caption).foregroundStyle(.red) }
        case "list":
            TextField("", text: Binding(get: { text.isEmpty ? (c.values ?? []).joined(separator: ", ") : text }, set: { text = $0 }))
                .frame(width: 220).onSubmit {
                    let items = text.split(separator: ",").map { VM.toml($0.trimmingCharacters(in: .whitespaces)) }
                    set(row.key, "[\(items.joined(separator: ", "))]"); text = ""
                }
        case "button":
            Button(c.label ?? "", role: c.destructive == true ? .destructive : nil) {
                if let cmd = c.command { actions.run(cmd, c.argsJson ?? "") } else { set(row.key, "true") }
            }
        default:
            Text(c.value?.string ?? "").foregroundStyle(.secondary)
        }
    }
}

func copyText(_ s: String) {
    NSPasteboard.general.clearContents()
    NSPasteboard.general.setString(s, forType: .string)
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    let bridge: CoreBridge
    @StateObject private var search = TextDraft()

    var body: some View {
        if let vm = model.vm {
            let labels = vm.labels ?? [:]
            NavigationSplitView {
                List(selection: Binding(get: { vm.page.id }, set: { if let p = $0 { bridge.settings(["intent": "navigate", "page": p]) } })) {
                    ForEach(vm.nav) { n in
                        if n.groupStart { Divider() }
                        Label(n.title, systemImage: Icons.map[n.icon] ?? "circle").badge(n.badge.isEmpty ? nil : Text(n.badge)).tag(n.id)
                    }
                }
                .navigationSplitViewColumnWidth(Tokens.settingsSidebarWidth)
            } detail: {
                ScrollViewReader { scroll in
                Form {
                    if !vm.search.isEmpty {
                        Section(labels["search"] ?? "") {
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
                                VStack(alignment: .leading) { Text(vm.page.title).font(.headline); Text(vm.page.usage).font(.caption).foregroundStyle(.secondary)
                                    if let s = vm.page.summary, !s.isEmpty { Text(s).font(.caption) }
                                }
                            }.toggleStyle(.switch)
                        }
                    }
                    ForEach(Array(vm.page.errors.enumerated()), id: \.offset) { i, e in
                        HStack {
                            Text(e).foregroundStyle(.red)
                            if let args = vm.page.errorArgs, i < args.count {
                                Spacer()
                                Button(vm.page.errorOpen ?? "") { bridge.invoke("settings.config.edit", argsJson: args[i], origin: "settings") }
                            }
                        }
                    }
                    ForEach(vm.page.availability, id: \.self) { a in
                        Section {
                            HStack {
                                VStack(alignment: .leading) { Text(a.status).bold(); Text(a.reason).font(.caption) }
                                Spacer()
                                if let l = a.remedyLabel, let c = a.remedyCommand { Button(l) { bridge.invoke(c, argsJson: a.remedyArgs ?? "", origin: "settings") } }
                            }
                        }
                    }
                    ForEach(vm.page.sections, id: \.self) { s in
                        Section(s.title) {
                            ForEach(s.rows) { r in
                                SettingRow(row: r, labels: labels, actions: actions, highlighted: r.key == vm.page.highlight).id(r.key)
                            }
                        }
                    }
                    Section {
                        HStack {
                            Button(labels["reveal"] ?? "") { bridge.settings(["intent": "reveal_config"]) }
                            if let l = vm.page.link, !l.isEmpty { Button(labels["copy_link"] ?? "") { copyText(l) } }
                            Spacer()
                            if vm.page.id != "permissions", vm.page.moduleEnabled != nil || !vm.page.sections.isEmpty {
                                Button(labels["reset_section"] ?? "") { bridge.settings(["intent": "reset_section", "section": vm.page.id]) }
                            }
                        }
                    }
                }
                .formStyle(.grouped)
                .navigationTitle(vm.page.title)
                .onChange(of: vm.page.highlight, initial: true) { _, key in
                    if let key { scroll.scrollTo(key, anchor: .center) }
                }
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

extension SettingsView {
    private var actions: SettingRowActions {
        SettingRowActions(
            set: { bridge.settings(["intent": "set_value", "key": $0, "toml_value": $1]) },
            run: { bridge.invoke($0, argsJson: $1, origin: "settings") },
            reset: { bridge.settings(["intent": "reset_key", "key": $0]) },
            local: { bridge.settings(["intent": "set_local", "key": $0, "local": $1]) },
            reveal: { bridge.settings(["intent": "reveal_key", "key": $0]) })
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
                                w.contentViewController = NSHostingController(rootView: SettingsView(model: model, bridge: bridge))
                w.delegate = self
                w.isReleasedWhenClosed = false
                w.setFrameAutosaveName("XSettings")
                w.center()
                window = w
            }
            window?.title = vm.labels?["window"] ?? "X"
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
