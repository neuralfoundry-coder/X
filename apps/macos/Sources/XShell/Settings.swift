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

/// 고치는 중인 칸. 버튼을 눌러도 macOS의 입력란은 초점을 잃지 않으므로, 다른 일을 하기 전에 여기서 마저 보낸다.
final class Drafts {
    static let shared = Drafts()
    private var open: [ObjectIdentifier: () -> Void] = [:]
    func hold(_ d: FieldDraft, _ finish: @escaping () -> Void) { open[ObjectIdentifier(d)] = finish }
    func drop(_ d: FieldDraft) { open[ObjectIdentifier(d)] = nil }
    func flush() { open.values.forEach { $0() } }
    func discard() { open = [:] }
}

/// nil이면 고치지 않은 것이고, 빈 글자는 비운 것이다.
final class FieldDraft: ObservableObject { @Published var text: String? }

/// Return, 초점 이동, 다른 버튼 가운데 먼저 오는 것에서 한 번 보낸다. 고치지 않았으면 보내지 않는다.
struct DraftField: View {
    let value: String
    let width: CGFloat
    let commit: (String) -> Void
    @StateObject private var draft = FieldDraft()

    private func finish() {
        Drafts.shared.drop(draft)
        guard let t = draft.text else { return }
        draft.text = nil
        if t != value { commit(t) }
    }

    var body: some View {
        TextField("", text: Binding(get: { draft.text ?? value }, set: { t in
            guard t != draft.text ?? value else { return }
            draft.text = t
            Drafts.shared.hold(draft, finish)
        }), onEditingChanged: { editing in if !editing { finish() } }, onCommit: finish)
            .frame(width: width)
            .onDisappear { Drafts.shared.drop(draft) }
    }
}

/// 누른 조합을 받는 칸 (FR-CMD-020). 받는 동안에는 코어가 전역 단축키를 멈춘다.
/// Esc는 그만두기, Delete는 비우기다.
final class ShortcutRecorder: ObservableObject {
    @Published private(set) var on = false
    private static weak var active: ShortcutRecorder?
    private var monitor: Any?
    private var resigned: Any?
    private var pause: ((Bool) -> Void)?

    func start(pause: @escaping (Bool) -> Void, done: @escaping (String) -> Void) {
        Self.active?.stop()
        Self.active = self
        self.pause = pause
        on = true
        pause(true)
        monitor = NSEvent.addLocalMonitorForEvents(matching: [.keyDown, .otherMouseDown]) { [weak self] e in
            guard let self else { return e }
            let mods = ChordKeys.mods(e)
            if e.type == .keyDown, mods.isEmpty, e.keyCode == 53 { self.stop(); return nil }
            if e.type == .keyDown, mods.isEmpty, e.keyCode == 51 || e.keyCode == 117 { self.stop(); done(""); return nil }
            guard let key = e.type == .keyDown ? ChordKeys.names[e.keyCode] : "Mouse\(e.buttonNumber + 1)" else { return nil }
            self.stop()
            done(mods + key)
            return nil
        }
        // 다른 앱으로 가면 단축키가 멈춘 채로 남지 않게 그만둔다.
        resigned = NotificationCenter.default.addObserver(forName: NSWindow.didResignKeyNotification, object: nil, queue: .main) { [weak self] _ in
            self?.stop()
        }
    }

    func stop() {
        guard on else { return }
        on = false
        if let m = monitor { NSEvent.removeMonitor(m) }
        if let r = resigned { NotificationCenter.default.removeObserver(r) }
        (monitor, resigned) = (nil, nil)
        pause?(false)
        pause = nil
    }

    deinit { stop() }
}

/// 자판 배열과 상관없이 글쇠 위치로 설정 파일 표기를 얻는다 (x-pal-macos의 keymap.rs와 같은 표).
enum ChordKeys {
    static let names: [UInt16: String] = [
        0: "A", 1: "S", 2: "D", 3: "F", 4: "H", 5: "G", 6: "Z", 7: "X", 8: "C", 9: "V",
        11: "B", 12: "Q", 13: "W", 14: "E", 15: "R", 16: "Y", 17: "T", 18: "1", 19: "2", 20: "3",
        21: "4", 22: "6", 23: "5", 24: "=", 25: "9", 26: "7", 27: "-", 28: "8", 29: "0", 30: "]",
        31: "O", 32: "U", 33: "[", 34: "I", 35: "P", 36: "Enter", 37: "L", 38: "J", 39: "'", 40: "K",
        41: ";", 42: "\\", 43: ",", 44: "/", 45: "N", 46: "M", 47: ".", 48: "Tab", 49: "Space", 50: "`",
        51: "Backspace", 53: "Esc", 64: "F17", 79: "F18", 80: "F19", 90: "F20", 96: "F5", 97: "F6", 98: "F7", 99: "F3",
        100: "F8", 101: "F9", 103: "F11", 105: "F13", 106: "F16", 107: "F14", 109: "F10", 111: "F12", 113: "F15", 115: "Home",
        116: "PageUp", 117: "Delete", 118: "F4", 119: "End", 120: "F2", 121: "PageDown", 122: "F1", 123: "Left", 124: "Right", 125: "Down",
        126: "Up", 76: "Enter",
    ]
    static func mods(_ e: NSEvent) -> String {
        let all: [(NSEvent.ModifierFlags, String)] = [(.command, "Cmd"), (.control, "Ctrl"), (.option, "Alt"), (.shift, "Shift")]
        return all.filter { e.modifierFlags.contains($0.0) }.map { $0.1 + "+" }.joined()
    }
}

struct ShortcutField: View {
    let value: String
    let hint: String
    let recording: String
    let pause: (Bool) -> Void
    let commit: (String) -> Void
    @StateObject private var recorder = ShortcutRecorder()

    var body: some View {
        Button {
            if recorder.on { recorder.stop() } else { recorder.start(pause: pause) { if $0 != value { commit($0) } } }
        } label: {
            Text(recorder.on ? recording : (value.isEmpty ? "—" : value)).lineLimit(1).frame(width: 160)
        }
        .help(hint)
        .accessibilityValue(recorder.on ? recording : value)
        .accessibilityHint(hint)
        .onDisappear { recorder.stop() }
    }
}

/// 행이 돌려주는 의도. 시트에는 되돌리기와 기기별 적용이 없다.
struct SettingRowActions {
    var set: (String, String) -> Void
    var run: (String, String) -> Void
    var reset: ((String) -> Void)?
    var local: ((String, Bool) -> Void)?
    var reveal: ((String) -> Void)?
    /// 단축키를 받는 동안 전역 단축키를 멈춘다.
    var record: (Bool) -> Void
}

struct SettingRow: View {
    let row: SettingRowVm
    let labels: [String: String]
    let actions: SettingRowActions
    var highlighted = false
    private func set(_ key: String, _ value: String) {
        Drafts.shared.flush()
        actions.set(key, value)
    }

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
                // 숫자는 비울 수 없다. 비우면 원래 값으로 돌아간다.
                DraftField(value: c.value?.string ?? "", width: 70) { if !$0.isEmpty { actions.set(row.key, $0) } }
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
        case "text":
            DraftField(value: c.value?.string ?? "", width: 180) { actions.set(row.key, VM.toml($0)) }
        case "shortcut":
            ShortcutField(value: c.value?.string ?? "", hint: labels["shortcut_hint"] ?? "", recording: labels["recording"] ?? "…",
                          pause: actions.record) { set(row.key, VM.toml($0)) }
            if let conflict = c.conflict { Text(conflict).font(.caption).foregroundStyle(.red) }
        case "list":
            DraftField(value: (c.values ?? []).joined(separator: ", "), width: 220) { t in
                let items = t.split(separator: ",").map { $0.trimmingCharacters(in: .whitespaces) }.filter { !$0.isEmpty }
                actions.set(row.key, "[\(items.map(VM.toml).joined(separator: ", "))]")
            }
        case "button":
            Button(c.label ?? "", role: c.destructive == true ? .destructive : nil) {
                if let cmd = c.command {
                    Drafts.shared.flush()
                    actions.run(cmd, c.argsJson ?? "")
                } else { set(row.key, "true") }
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

private func navGroups(_ nav: [NavItemVm]) -> [[NavItemVm]] {
    nav.reduce(into: []) { out, n in
        if out.isEmpty || n.groupStart { out.append([n]) } else { out[out.count - 1].append(n) }
    }
}

struct SettingsView: View {
    @ObservedObject var model: SettingsModel
    let bridge: CoreBridge
    @StateObject private var search = TextDraft()

    var body: some View {
        if let vm = model.vm {
            let labels = vm.labels ?? [:]
            NavigationSplitView {
                List(selection: Binding(get: { vm.page.id }, set: { if let p = $0 { Drafts.shared.flush(); bridge.settings(["intent": "navigate", "page": p]) } })) {
                    // 구분선을 줄과 한 칸에 두면 선택 배경이 구분선까지 덮는다. 묶음마다 구획으로 나눈다.
                    ForEach(navGroups(vm.nav), id: \.first?.id) { g in
                        Section {
                            ForEach(g) { n in
                                Label(n.title, systemImage: Icons.map[n.icon] ?? "circle").badge(n.badge.isEmpty ? nil : Text(n.badge)).tag(n.id)
                            }
                        }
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
                    ForEach(Array(vm.page.sections.enumerated()), id: \.offset) { _, s in
                        Section(s.title) {
                            ForEach(keyed(s.rows, \.key)) { k in
                                SettingRow(row: k.row, labels: labels, actions: actions, highlighted: k.row.key == vm.page.highlight).id(k.id)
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
            reveal: { bridge.settings(["intent": "reveal_key", "key": $0]) },
            record: { bridge.settings(["intent": "record_shortcut", "on": $0]) })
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
        Drafts.shared.flush()
        bridge.settings(["intent": "close"])
    }
}
