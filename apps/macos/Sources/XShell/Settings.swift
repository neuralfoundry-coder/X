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
            .textFieldStyle(.plain)
            .padding(.horizontal, Tokens.space2).frame(width: width, height: 24)
            .background(RoundedRectangle(cornerRadius: Tokens.radiusSmall, style: .continuous).fill(Color.primary.opacity(0.05)))
            .overlay(RoundedRectangle(cornerRadius: Tokens.radiusSmall, style: .continuous).strokeBorder(Color.primary.opacity(0.1), lineWidth: 0.5))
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
    /// 카드 안에 놓는다. 폼 안에서는 폼이 여백을 준다.
    var inset = true
    @StateObject private var hover = HoverModel()

    private func set(_ key: String, _ value: String) {
        Drafts.shared.flush()
        actions.set(key, value)
    }

    /// 고를 것이 많은 목록은 이름 아래에 넓게 놓는다.
    private var wide: Bool { row.control.kind == "list" && !(row.control.options ?? []).isEmpty }

    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space2) {
            HStack(spacing: Tokens.space3) {
                VStack(alignment: .leading, spacing: 2) {
                    HStack(spacing: 5) {
                        Text(row.label)
                        if row.pro { Text("Pro").font(.caption2).padding(.horizontal, 4).background(Capsule().stroke()) }
                        if row.modified { Circle().fill(Color.accentColor).frame(width: 5, height: 5).help(labels["modified"] ?? "").accessibilityLabel(labels["modified"] ?? "") }
                    }
                    notes
                }
                .fixedSize(horizontal: false, vertical: true)
                Spacer(minLength: Tokens.space3)
                if !wide { control.disabled(row.disabledReason != nil).accessibilityLabel(row.label) }
                if menu { more }
            }
            if wide { control.disabled(row.disabledReason != nil).accessibilityLabel(row.label) }
        }
        .padding(.horizontal, inset ? Tokens.space4 : 0).padding(.vertical, inset ? 10 : 2)
        .frame(minHeight: inset ? 44 : nil)
        .background(highlighted ? Color.accentColor.opacity(0.16) : .clear)
        .contentShape(Rectangle())
        .onHover { hover.on = $0 }
        .contextMenu { if menu { menuItems } }
    }

    @ViewBuilder private var notes: some View {
        if !row.description.isEmpty { Text(row.description).font(.system(size: 11)).foregroundStyle(.secondary) }
        let source = row.showKey ? "\(row.key) · \(row.source)" : row.source
        if !source.isEmpty { Text(source).font(row.showKey ? .caption2.monospaced() : .system(size: 11)).foregroundStyle(row.showKey ? .tertiary : .secondary).textSelection(.enabled) }
        if let b = row.base { Text("\(labels["base"] ?? ""): \(b)").font(.caption).foregroundStyle(.secondary) }
        if row.local == true { Label(labels["local"] ?? "", systemImage: "laptopcomputer").font(.caption2).foregroundStyle(Color.accentColor) }
        if let r = row.disabledReason { Text(r).font(.caption).foregroundStyle(.orange) }
        if let e = row.error { Label(e, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(.red) }
    }

    /// 설정 파일에 있는 값인가. 버튼이나 정보 줄에는 되돌리기와 기기별 적용이 없다.
    private var menu: Bool { row.local != nil && actions.reveal != nil }

    private var more: some View {
        Menu { menuItems } label: { Image(systemName: "ellipsis").foregroundStyle(.secondary).frame(width: 20, height: 20) }
            .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize()
            // 자리는 늘 차지해서 포인터를 올려도 줄이 움직이지 않는다.
            .opacity(hover.on || row.modified ? 1 : 0.25)
            .help(labels["more"] ?? "").accessibilityLabel("\(row.label), \(labels["more"] ?? "")")
    }

    @ViewBuilder private var menuItems: some View {
        if row.modified, let reset = actions.reset { Button(labels["reset"] ?? "") { reset(row.key) } }
        if let on = row.local, let local = actions.local {
            Toggle(labels["local"] ?? "", isOn: Binding(get: { on }, set: { local(row.key, $0) }))
        }
        if let reveal = actions.reveal {
            Divider()
            Button(labels["copy_key"] ?? "") { copyText(row.key) }
            Button(labels["reveal"] ?? "") { reveal(row.key) }
        }
    }

    @ViewBuilder var control: some View {
        let c = row.control
        switch c.kind {
        case "toggle":
            Toggle("", isOn: Binding(get: { c.on ?? false }, set: { set(row.key, $0 ? "true" : "false") })).labelsHidden().toggleStyle(.switch)
        case "number":
            let v = c.value?.number ?? 0, step = c.step ?? 1
            let whole = step >= 1 && v == v.rounded()
            let send = { (n: Double) in set(row.key, whole ? String(Int(n.rounded())) : String((n * 100).rounded() / 100)) }
            HStack(spacing: Tokens.space2) {
                // 끝이 정해진 짧은 범위는 끌어서 고른다.
                if let lo = c.min, let hi = c.max, (hi - lo) / step <= 120 {
                    NumberSlider(value: v, range: lo...hi, step: step, commit: send)
                }
                // 숫자는 비울 수 없다. 비우면 원래 값으로 돌아간다.
                DraftField(value: c.value?.string ?? "", width: 58) { if !$0.isEmpty { actions.set(row.key, $0) } }
                    .multilineTextAlignment(.trailing).monospacedDigit()
                if let u = c.unit, !u.isEmpty { Text(u).foregroundStyle(.secondary) }
                Stepper("", value: Binding(get: { v }, set: send), in: (c.min ?? -1e9)...(c.max ?? 1e9), step: step).labelsHidden()
            }
        case "choice":
            Picker("", selection: Binding(get: { c.value?.string ?? "" }, set: { set(row.key, VM.toml($0)) })) {
                ForEach(c.options ?? [], id: \.self) { o in Text(o.count > 1 ? o[1] : o[0]).tag(o[0]) }
            }.labelsHidden().fixedSize()
        case "text":
            // "10s" 같은 짧은 값에 넓은 칸을 주지 않는다.
            let t = c.value?.string ?? ""
            DraftField(value: t, width: !t.isEmpty && t.count <= 6 ? 84 : Tokens.settingsFieldWidth) { actions.set(row.key, VM.toml($0)) }
        case "shortcut":
            ShortcutField(value: c.value?.string ?? "", hint: labels["shortcut_hint"] ?? "", recording: labels["recording"] ?? "…",
                          pause: actions.record) { set(row.key, VM.toml($0)) }
            if let conflict = c.conflict { Text(conflict).font(.caption).foregroundStyle(.red) }
        case "list" where !(c.options ?? []).isEmpty:
            ChoiceChips(values: c.values ?? [], options: c.options ?? []) { set(row.key, "[\($0.map(VM.toml).joined(separator: ", "))]") }
        case "list":
            DraftField(value: (c.values ?? []).joined(separator: ", "), width: Tokens.settingsFieldWidth) { t in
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
            Text(c.value?.string ?? "").foregroundStyle(.secondary).multilineTextAlignment(.trailing).textSelection(.enabled)
        }
    }
}

final class SliderDraft: ObservableObject { @Published var value: Double? }

/// 끄는 동안에는 보이기만 하고 놓을 때 한 번 보낸다. 설정 파일을 연달아 쓰지 않는다.
struct NumberSlider: View {
    let value: Double
    let range: ClosedRange<Double>
    let step: Double
    let commit: (Double) -> Void
    @StateObject private var draft = SliderDraft()

    var body: some View {
        let v = draft.value ?? value
        HStack(spacing: Tokens.space2) {
            if draft.value != nil { Text(AnyCodableValue.number(v).string).font(.caption).monospacedDigit().foregroundStyle(.secondary) }
            // 눈금 표시가 줄지어 보이지 않도록 걸음은 직접 맞춘다.
            Slider(value: Binding(get: { v }, set: { n in
                let snapped = range.lowerBound + ((n - range.lowerBound) / step).rounded() * step
                draft.value = min(max((snapped * 100).rounded() / 100, range.lowerBound), range.upperBound)
            }), in: range) { editing in
                guard !editing, let n = draft.value else { return }
                draft.value = nil
                if n != value { commit(n) }
            }
            .controlSize(.small).frame(width: 130)
        }
    }
}

/// 여럿을 고르는 칩. 고른 순서를 번호로 보인다.
struct ChoiceChips: View {
    let values: [String]
    let options: [[String]]
    let commit: ([String]) -> Void

    var body: some View {
        LazyVGrid(columns: [GridItem(.adaptive(minimum: 96), spacing: 6)], alignment: .leading, spacing: 6) {
            ForEach(options, id: \.self) { o in
                let at = values.firstIndex(of: o[0])
                Button {
                    commit(at == nil ? values + [o[0]] : values.filter { $0 != o[0] })
                } label: {
                    HStack(spacing: 5) {
                        if let at { Text("\(at + 1)").font(.system(size: 9, weight: .bold)).monospacedDigit().opacity(0.8) }
                        Text(o.last ?? "").font(.system(size: 11, weight: at == nil ? .regular : .medium)).lineLimit(1).minimumScaleFactor(0.8)
                    }
                    .foregroundStyle(at == nil ? Color.primary : .white)
                    .padding(.horizontal, Tokens.space2).frame(maxWidth: .infinity).frame(height: 26)
                    .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium, style: .continuous)
                        .fill(at == nil ? AnyShapeStyle(Color.primary.opacity(0.06)) : AnyShapeStyle(Color(nsColor: Tokens.colorBrandFill))))
                    .contentShape(Rectangle())
                }
                .buttonStyle(.plain)
                .accessibilityAddTraits(at == nil ? [] : .isSelected)
            }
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

/// 화면마다 정해 둔 색. 사이드바와 머리글이 같은 색을 쓴다.
private func pageTint(_ id: String) -> Color {
    switch id {
    case "launcher", "updates": return .blue
    case "window", "sync": return .indigo
    case "menubar", "about": return .teal
    case "archive", "storage": return .orange
    case "monitor", "receipt": return .pink
    case "power", "diagnostics": return .green
    case "input": return .purple
    case "capture": return .red
    case "automation": return Color(nsColor: Tokens.colorBrand)
    case "keymap", "general": return .gray
    case "extensions": return .cyan
    case "permissions", "license": return .blue
    default: return .gray
    }
}

/// 색 바탕의 둥근 아이콘.
private struct PageIcon: View {
    let id: String
    let icon: String
    let size: CGFloat
    var body: some View {
        Image(systemName: Icons.map[icon] ?? "circle")
            .symbolVariant(.fill)
            .font(.system(size: size * 0.52, weight: .semibold)).foregroundStyle(.white)
            .frame(width: size, height: size)
            .background(RoundedRectangle(cornerRadius: size * 0.26, style: .continuous).fill(pageTint(id).gradient))
            .accessibilityHidden(true)
    }
}

private struct SettingsCard<V: View>: View {
    var title = ""
    @ViewBuilder let content: V
    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space2) {
            if !title.isEmpty { Text(title).font(.system(size: 13, weight: .semibold)).padding(.leading, Tokens.space1).accessibilityAddTraits(.isHeader) }
            VStack(spacing: 0) { content }
                .clipShape(RoundedRectangle(cornerRadius: Tokens.radiusLarge, style: .continuous))
                .modifier(CardSurface())
        }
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
                                Label { Text(n.title) } icon: { PageIcon(id: n.id, icon: n.icon, size: 20) }
                                    .badge(n.badge.isEmpty ? nil : Text(n.badge)).tag(n.id)
                            }
                        }
                    }
                }
                .navigationSplitViewColumnWidth(Tokens.settingsSidebarWidth)
            } detail: {
                ScrollViewReader { scroll in
                    ScrollView {
                        VStack(alignment: .leading, spacing: Tokens.space6) {
                            if vm.search.isEmpty { page(vm.page, labels) } else { results(vm, labels) }
                        }
                        .padding(.horizontal, Tokens.space6).padding(.top, Tokens.space2).padding(.bottom, Tokens.space6)
                        .frame(maxWidth: Tokens.settingsContentMax)
                        .frame(maxWidth: .infinity)
                    }
                    .background(Color(nsColor: Tokens.colorSurfaceWindow))
                    .onChange(of: vm.page.highlight, initial: true) { _, key in
                        if let key { scroll.scrollTo(key, anchor: .center) }
                    }
                    // 화면을 옮기면 맨 위부터 본다.
                    .id(vm.page.id)
                }
                .navigationTitle(labels["window"] ?? "X").toolbar(removing: .title)
            }
            .searchable(text: $search.text, placement: .sidebar, prompt: Text(labels["search"] ?? ""))
            .onChange(of: search.text) { _, v in bridge.settings(["intent": "search", "text": v]) }
            .frame(minWidth: Tokens.settingsWidth, minHeight: Tokens.settingsHeight)
        } else {
            ProgressView().frame(width: 300, height: 200)
        }
    }

    // MARK: 화면

    @ViewBuilder private func page(_ p: SettingsPageVm, _ labels: [String: String]) -> some View {
        header(p)
        if !p.errors.isEmpty {
            SettingsCard {
                ForEach(Array(p.errors.enumerated()), id: \.offset) { i, e in
                    HStack {
                        Label(e, systemImage: "exclamationmark.triangle.fill").foregroundStyle(.red)
                        Spacer()
                        if let args = p.errorArgs, i < args.count {
                            Button(p.errorOpen ?? "") { bridge.invoke("settings.config.edit", argsJson: args[i], origin: "settings") }
                        }
                    }
                    .padding(Tokens.space4)
                }
            }
        }
        // 막힌 것만 카드로 보인다. 되는 것은 머리글의 표식으로 충분하다.
        ForEach(p.availability.filter { $0.ok != true || $0.remedyCommand != nil }, id: \.self) { a in
            SettingsCard {
                HStack(spacing: Tokens.space3) {
                    Image(systemName: a.ok == true ? "checkmark.circle.fill" : "exclamationmark.circle.fill")
                        .font(.system(size: 18)).foregroundStyle(a.ok == true ? Color(nsColor: Tokens.colorStatusOk) : Color(nsColor: Tokens.colorStatusWarning))
                    VStack(alignment: .leading, spacing: 2) {
                        Text(a.status).fontWeight(.medium)
                        if !a.reason.isEmpty { Text(a.reason).font(.system(size: 11)).foregroundStyle(.secondary) }
                    }
                    Spacer()
                    if let l = a.remedyLabel, let c = a.remedyCommand { Button(l) { bridge.invoke(c, argsJson: a.remedyArgs ?? "", origin: "settings") } }
                }
                .padding(.horizontal, Tokens.space4).padding(.vertical, Tokens.space3)
            }
        }
        ForEach(Array(p.sections.filter { !$0.rows.isEmpty }.enumerated()), id: \.offset) { _, s in
            SettingsCard(title: s.title) {
                ForEach(Array(keyed(s.rows, \.key).enumerated()), id: \.element.id) { i, k in
                    if i > 0 { Divider().padding(.leading, Tokens.space4) }
                    SettingRow(row: k.row, labels: labels, actions: actions, highlighted: k.row.key == p.highlight).id(k.id)
                }
            }
        }
        HStack(spacing: Tokens.space2) {
            Button(labels["reveal"] ?? "") { bridge.settings(["intent": "reveal_config"]) }
            if let l = p.link, !l.isEmpty { Button(labels["copy_link"] ?? "") { copyText(l) } }
            Spacer()
            if p.id != "permissions", p.moduleEnabled != nil || !p.sections.isEmpty {
                Button(labels["reset_section"] ?? "") { bridge.settings(["intent": "reset_section", "section": p.id]) }
            }
        }
        .buttonStyle(.link).font(.system(size: 11))
        .padding(.horizontal, Tokens.space1)
    }

    private func header(_ p: SettingsPageVm) -> some View {
        HStack(spacing: Tokens.space4) {
            PageIcon(id: p.id, icon: p.icon ?? "", size: 48)
            VStack(alignment: .leading, spacing: 3) {
                Text(p.title).font(.system(size: 20, weight: .bold)).accessibilityAddTraits(.isHeader)
                if let a = p.about, !a.isEmpty { Text(a).foregroundStyle(.secondary) }
                if !p.usage.isEmpty {
                    HStack(spacing: 5) {
                        if let s = p.summary, !s.isEmpty {
                            let ok = !p.availability.contains { $0.ok != true }
                            Circle().fill(Color(nsColor: ok ? Tokens.colorStatusOk : Tokens.colorStatusWarning)).frame(width: 6, height: 6).help(s).accessibilityLabel(s)
                        }
                        Text(p.usage).lineLimit(1).minimumScaleFactor(0.85)
                    }
                    .font(.system(size: 11)).foregroundStyle(.secondary)
                }
            }
            Spacer()
            if let on = p.moduleEnabled {
                Toggle("", isOn: Binding(get: { on }, set: { bridge.settings(["intent": "set_module_enabled", "module": p.id, "enabled": $0]) }))
                    .toggleStyle(.switch).controlSize(.large).labelsHidden().accessibilityLabel(p.title)
            }
        }
        .padding(Tokens.space4)
        .background(
            RoundedRectangle(cornerRadius: Tokens.radiusLarge, style: .continuous)
                .fill(LinearGradient(colors: [pageTint(p.id).opacity(0.16), pageTint(p.id).opacity(0.04)], startPoint: .topLeading, endPoint: .bottomTrailing)))
        .modifier(CardSurface())
    }

    private func results(_ vm: SettingsVm, _ labels: [String: String]) -> some View {
        SettingsCard(title: labels["search"] ?? "") {
            ForEach(Array(vm.searchResults.enumerated()), id: \.element.id) { i, r in
                if i > 0 { Divider().padding(.leading, Tokens.space4) }
                Button { bridge.settings(["intent": "navigate", "page": r.id]) } label: {
                    HStack {
                        VStack(alignment: .leading, spacing: 2) { Text(r.title); Text(r.subtitle).font(.system(size: 11)).foregroundStyle(.secondary) }
                        Spacer()
                        Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold)).foregroundStyle(.tertiary)
                    }
                    .padding(.horizontal, Tokens.space4).padding(.vertical, 9)
                    .contentShape(Rectangle())
                }
                .buttonStyle(CardStyle(radius: 0, card: false))
            }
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
