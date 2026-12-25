// 자동화 창 (specs/09 §7): 규칙·편집기·프로필·기록·시뮬레이터·갤러리.
// 뷰 모델을 그대로 그리고 `op`을 돌려보낸다. 판단은 코어가 한다.
import AppKit
import SwiftUI

final class ContextModel: ObservableObject {
    @Published var vm: ContextVm?
    private let bridge: CoreBridge
    /// 아직 보내지 않은 글자. 다른 일을 하기 전에 먼저 보낸다.
    private var pending: [ObjectIdentifier: () -> Void] = [:]

    init(bridge: CoreBridge) { self.bridge = bridge }

    func hold(_ owner: AnyObject, _ commit: @escaping () -> Void) { pending[ObjectIdentifier(owner)] = commit }
    func drop(_ owner: AnyObject) { pending[ObjectIdentifier(owner)] = nil }

    func send(_ op: String, id: String = "", key: String = "", index: Int = 0, value: String = "") {
        let waiting = pending
        pending = [:]
        waiting.values.forEach { $0() }
        bridge.settings(["intent": "context", "op": op, "id": id, "key": key, "index": index, "value": value])
    }

    /// 버튼을 누른다. 확인, 이름, 파일 경로가 필요하면 먼저 받는다.
    func press(_ b: OpVm) {
        var value = ""
        if !b.confirm.isEmpty || !b.prompt.isEmpty {
            let a = NSAlert()
            a.messageText = b.confirm.isEmpty ? b.prompt : b.confirm
            let ok = a.addButton(withTitle: b.label)
            ok.hasDestructiveAction = b.destructive
            a.addButton(withTitle: vm?.cancelLabel ?? "")
            let field = NSTextField(frame: NSRect(x: 0, y: 0, width: Tokens.settingsSidebarWidth, height: Tokens.space6))
            if !b.prompt.isEmpty {
                a.accessoryView = field
                a.window.initialFirstResponder = field
            }
            guard a.runModal() == .alertFirstButtonReturn else { return }
            value = field.stringValue
        }
        if b.op == "export_file" {
            let p = NSSavePanel()
            p.nameFieldStringValue = "x-automation.toml"
            guard p.runModal() == .OK, let u = p.url else { return }
            value = u.path
        } else if b.op == "import_file" {
            let p = NSOpenPanel()
            p.allowsMultipleSelection = false
            guard p.runModal() == .OK, let u = p.url else { return }
            value = u.path
        }
        send(b.op, id: b.id, value: value)
    }
}

/// 고치는 동안의 글자. nil이면 뷰 모델의 값을 보인다.
final class ContextDraft: ObservableObject { @Published var text: String? }

/// 입력을 마치면(Return, 초점 이동, 다른 버튼) 한 번 보내는 글자 칸.
struct ContextField: View {
    let value: String
    var placeholder = ""
    var label = ""
    var mono = false
    let model: ContextModel
    let commit: (String) -> Void
    @StateObject private var draft = ContextDraft()

    private func finish() {
        model.drop(draft)
        guard let t = draft.text else { return }
        draft.text = nil
        if t != value { commit(t) }
    }

    var body: some View {
        TextField(placeholder, text: Binding(get: { draft.text ?? value }, set: { t in
            guard t != draft.text ?? value else { return }
            draft.text = t
            model.hold(draft, finish)
        }), onEditingChanged: { editing in if !editing { finish() } }, onCommit: finish)
            .labelsHidden()
            .textFieldStyle(.roundedBorder)
            .font(.system(size: Tokens.typeBodySize, design: mono ? .monospaced : .default))
            .accessibilityLabel(label)
            .onDisappear { model.drop(draft) }
    }
}

private struct ChoicePicker: View {
    let label: String
    let value: String
    let options: [ChoiceVm]
    let pick: (String) -> Void
    var body: some View {
        Picker(label, selection: Binding(get: { value }, set: pick)) {
            // 목록에 없는 값도 보인다. 고르지 않은 것처럼 보이면 안 된다.
            if !options.contains(where: { $0.id == value }) { Text(value).tag(value) }
            ForEach(options) { o in Text(o.label).tag(o.id) }
        }.labelsHidden().accessibilityLabel(label).fixedSize()
    }
}

/// 값 제안. 고르면 칸에 채운다.
private struct Suggestions: View {
    let options: [ChoiceVm]
    let label: String
    let pick: (String) -> Void
    var body: some View {
        if !options.isEmpty {
            Menu {
                ForEach(options) { o in Button(o.detail.isEmpty ? o.label : "\(o.label) (\(o.detail))") { pick(o.id) } }
            } label: { Image(systemName: "list.bullet") }
                .menuStyle(.borderlessButton).fixedSize().accessibilityLabel(label)
        }
    }
}

private struct ErrorText: View {
    let text: String?
    var body: some View {
        if let t = text { Text(t).font(.caption).foregroundStyle(Color(nsColor: Tokens.colorStatusCritical)) }
    }
}

private struct OpButtons: View {
    let buttons: [OpVm]
    let model: ContextModel
    var body: some View {
        HStack(spacing: Tokens.space2) {
            ForEach(buttons, id: \.self) { b in
                Button(b.label, role: b.destructive ? .destructive : nil) { model.press(b) }
            }
        }.controlSize(.small)
    }
}

/// 상태 표시. 색만으로 구분하지 않도록 늘 글자와 함께 쓴다.
private func symbol(_ state: String) -> (String, NSColor) {
    switch state {
    case "applied", "ok", "true": return ("checkmark.circle.fill", Tokens.colorStatusOk)
    case "needs_approval", "signal_unavailable", "module_off", "tier_limit", "loop_paused", "partial", "unknown":
        return ("exclamationmark.triangle", Tokens.colorStatusWarning)
    case "error", "failed": return ("xmark.octagon", Tokens.colorStatusCritical)
    default: return ("circle", .secondaryLabelColor)
    }
}

private struct StateLabel: View {
    let state: String
    let label: String
    var body: some View {
        let s = symbol(state)
        Label(label, systemImage: s.0).font(.caption).foregroundStyle(Color(nsColor: s.1))
    }
}

struct ContextView: View {
    @ObservedObject var model: ContextModel

    var body: some View {
        if let vm = model.vm {
            VStack(alignment: .leading, spacing: 0) {
                VStack(alignment: .leading, spacing: Tokens.space2) {
                    Picker(vm.title, selection: Binding(get: { vm.tab }, set: { model.send("tab", value: $0) })) {
                        ForEach(vm.tabs) { t in Text(t.label).tag(t.id) }
                    }.pickerStyle(.segmented).labelsHidden()
                    if let b = vm.banner { Label(b, systemImage: "exclamationmark.triangle").foregroundStyle(Color(nsColor: Tokens.colorStatusWarning)) }
                    if let m = vm.message { Label(m, systemImage: "info.circle").textSelection(.enabled) }
                    if !vm.buttons.isEmpty { OpButtons(buttons: vm.buttons, model: model) }
                }.padding(Tokens.space4)
                Divider()
                ScrollView {
                    LazyVStack(alignment: .leading, spacing: Tokens.space3) {
                        if let e = vm.empty { Text(e).foregroundStyle(.secondary) }
                        if let ed = vm.editor {
                            RuleEditorView(vm: ed, model: model)
                        } else {
                            ForEach(vm.rules) { RuleRow(row: $0, model: model) }
                        }
                        ForEach(vm.profiles) { ProfileRow(row: $0, model: model) }
                        if let l = vm.log { LogView(vm: l, model: model) }
                        if let s = vm.simulator { SimulatorView(vm: s, model: model) }
                        ForEach(vm.gallery) { TemplateRow(row: $0, model: model) }
                    }
                    .padding(Tokens.space4)
                    .frame(maxWidth: .infinity, alignment: .leading)
                }
                if let ed = vm.editor {
                    Divider()
                    HStack {
                        Spacer()
                        Button(ed.cancelLabel) { model.send("ed_cancel") }.keyboardShortcut(.cancelAction)
                        // 저장할 수 있는지는 보내지 않은 글자까지 받은 코어가 정한다. 이유는 위에 있다.
                        Button(ed.saveLabel) { model.send("ed_save") }.keyboardShortcut("s")
                    }.padding(Tokens.space4)
                }
            }
            .frame(minWidth: Tokens.settingsWidth, minHeight: Tokens.settingsHeight)
        }
    }
}

private struct RuleRow: View {
    let row: RuleRowVm
    let model: ContextModel
    var body: some View {
        GroupBox {
            HStack(alignment: .top) {
                VStack(alignment: .leading, spacing: Tokens.space1) {
                    HStack { Text(row.name).bold(); StateLabel(state: row.state, label: row.stateLabel) }
                    if !row.condition.isEmpty { Text(row.condition).font(.callout) }
                    ForEach(Array(row.actions.enumerated()), id: \.offset) { Text("→ \($0.element)").font(.callout) }
                    if let r = row.reason { Text(r).font(.caption).foregroundStyle(Color(nsColor: Tokens.colorStatusWarning)) }
                    if !row.lastRun.isEmpty { Text(row.lastRun).font(.caption).foregroundStyle(.secondary) }
                    OpButtons(buttons: row.buttons, model: model)
                }
                Spacer()
                Toggle(row.name, isOn: Binding(get: { row.enabled }, set: { model.send("set_rule", id: row.id, value: $0 ? "true" : "false") }))
                    .labelsHidden().toggleStyle(.switch)
            }.padding(Tokens.space1)
        }
        .accessibilityElement(children: .contain)
        .accessibilityLabel(row.accessibility)
    }
}

private struct ProfileRow: View {
    let row: ProfileRowVm
    let model: ContextModel
    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: Tokens.space1) {
                HStack { Text(row.name).bold(); StateLabel(state: row.active ? "applied" : "idle", label: row.stateLabel) }
                if let r = row.reason { Text(r).font(.caption).foregroundStyle(.secondary) }
                ForEach(row.settings, id: \.self) { Text($0).font(.system(size: Tokens.typeMonoSize, design: .monospaced)).textSelection(.enabled) }
                OpButtons(buttons: row.buttons, model: model)
            }.frame(maxWidth: .infinity, alignment: .leading).padding(Tokens.space1)
        }
    }
}

// ───────────────────────────── 편집기 ─────────────────────────────

private struct RuleEditorView: View {
    let vm: RuleEditorVm
    let model: ContextModel
    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space4) {
            Text(vm.title).font(.headline)
            ForEach(vm.errors, id: \.self) { ErrorText(text: $0) }
            ForEach(vm.warnings, id: \.self) { w in
                Label(w, systemImage: "exclamationmark.triangle").font(.caption).foregroundStyle(Color(nsColor: Tokens.colorStatusWarning))
            }
            ForEach(vm.conditions, id: \.key) { ConditionEditor(vm: $0, signals: vm.signals, model: model) }
            OpButtons(buttons: [vm.nameLayout], model: model)
            ActionList(title: vm.actionsLabel, key: "do", actions: vm.actions, editor: vm, model: model)
            if let ex = vm.exits { ActionList(title: vm.exitsLabel, key: "exit", actions: ex, editor: vm, model: model) }
            GroupBox {
                VStack(alignment: .leading, spacing: Tokens.space2) {
                    ForEach(vm.fields, id: \.key) { f in
                        FieldRow(field: f, model: model) { model.send("ed_field", key: f.key, value: $0) }
                    }
                }.padding(Tokens.space1)
            }
        }
    }
}

private struct FieldRow: View {
    let field: FieldVm
    let model: ContextModel
    let set: (String) -> Void
    var body: some View {
        HStack(alignment: .firstTextBaseline) {
            Text(field.label).frame(width: Tokens.settingsSidebarWidth, alignment: .leading)
            switch field.control {
            case "toggle":
                Toggle(field.label, isOn: Binding(get: { field.value == "true" }, set: { set($0 ? "true" : "false") })).labelsHidden()
            case "choice":
                ChoicePicker(label: field.label, value: field.value, options: field.options, pick: set)
            default:
                ContextField(value: field.value, label: field.label, model: model, commit: set)
                Suggestions(options: field.options, label: field.label, pick: set)
            }
            ErrorText(text: field.error)
        }
    }
}

private struct ConditionEditor: View {
    let vm: ConditionVm
    let signals: [ChoiceVm]
    let model: ContextModel
    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: Tokens.space2) {
                HStack {
                    Text(vm.label).bold()
                    if !vm.asText, vm.cards.count > 1 {
                        ChoicePicker(label: vm.label, value: vm.join, options: vm.joins) { model.send("ed_join", key: vm.key, value: $0) }
                    }
                    Spacer()
                    if vm.canUseCards { Button(vm.toggleLabel) { model.send("ed_toggle_text", key: vm.key) }.controlSize(.small) }
                }
                if vm.asText {
                    ContextField(value: vm.text, label: vm.label, mono: true, model: model) { model.send("ed_text", key: vm.key, value: $0) }
                } else {
                    ForEach(Array(vm.cards.enumerated()), id: \.offset) { i, c in card(i, c) }
                    Menu(vm.addLabel) {
                        ForEach(signals) { s in
                            Button(s.detail.isEmpty ? s.label : "\(s.label) (\(s.detail))") { model.send("ed_add_card", key: vm.key, value: s.id) }
                                .disabled(!s.enabled)
                        }
                    }.fixedSize()
                }
                ErrorText(text: vm.error)
            }.padding(Tokens.space1)
        }
    }

    private func card(_ i: Int, _ c: CardVm) -> some View {
        VStack(alignment: .leading, spacing: Tokens.space1) {
            HStack {
                Toggle(c.negateLabel, isOn: Binding(get: { c.negated }, set: { _ in model.send("ed_card_negate", key: vm.key, index: i) }))
                    .toggleStyle(.button).controlSize(.small)
                ChoicePicker(label: c.signalLabel, value: c.signal, options: signals) { model.send("ed_card_signal", key: vm.key, index: i, value: $0) }
                if !c.ops.isEmpty {
                    ChoicePicker(label: c.signalLabel, value: c.op, options: c.ops) { model.send("ed_card_op", key: vm.key, index: i, value: $0) }
                }
                if c.hasValue {
                    ContextField(value: c.value, label: c.signalLabel, model: model) { model.send("ed_card_value", key: vm.key, index: i, value: $0) }
                    Suggestions(options: c.suggestions, label: c.signalLabel) { model.send("ed_card_value", key: vm.key, index: i, value: $0) }
                }
                Button { model.send("ed_remove_card", key: vm.key, index: i) } label: { Image(systemName: "minus.circle") }
                    .buttonStyle(.borderless).accessibilityLabel("− \(c.signalLabel)")
            }
            if !c.current.isEmpty { Text(c.current).font(.caption).foregroundStyle(.secondary) }
        }
    }
}

private struct ActionList: View {
    let title: String
    let key: String
    let actions: [ActionEditVm]
    let editor: RuleEditorVm
    let model: ContextModel
    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                Text(title).bold()
                ForEach(Array(actions.enumerated()), id: \.offset) { i, a in action(i, a) }
                Menu(editor.addActionLabel) {
                    ForEach(editor.commands) { c in Button(c.label) { model.send("ed_add_action", key: key, value: c.id) } }
                }.fixedSize()
            }.frame(maxWidth: .infinity, alignment: .leading).padding(Tokens.space1)
        }
    }

    private func action(_ i: Int, _ a: ActionEditVm) -> some View {
        VStack(alignment: .leading, spacing: Tokens.space1) {
            HStack {
                Text("\(i + 1). \(a.title)")
                Spacer()
                if !a.exits.isEmpty {
                    ChoicePicker(label: a.title, value: a.onExit, options: a.exits) { model.send("ed_action_exit", key: key, index: i, value: $0) }
                }
                Button { model.send("ed_move_action", key: key, index: i, value: "up") } label: { Image(systemName: "arrow.up") }
                    .disabled(i == 0).accessibilityLabel("↑ \(a.title)")
                Button { model.send("ed_move_action", key: key, index: i, value: "down") } label: { Image(systemName: "arrow.down") }
                    .disabled(i == actions.count - 1).accessibilityLabel("↓ \(a.title)")
                Button { model.send("ed_remove_action", key: key, index: i) } label: { Image(systemName: "minus.circle") }
                    .accessibilityLabel("− \(a.title)")
            }.buttonStyle(.borderless)
            ErrorText(text: a.reason)
            ForEach(a.args, id: \.name) { arg in
                let set = { (v: String) in model.send("ed_action_arg", id: arg.name, key: key, index: i, value: v) }
                HStack(alignment: .firstTextBaseline) {
                    Text(arg.required ? "\(arg.label) *" : arg.label).font(.callout).frame(width: Tokens.settingsSidebarWidth, alignment: .leading)
                    switch arg.control {
                    case "bool":
                        Toggle(arg.label, isOn: Binding(get: { arg.value == "true" }, set: { set($0 ? "true" : "false") })).labelsHidden()
                    case "choice":
                        ChoicePicker(label: arg.label, value: arg.value, options: arg.options, pick: set)
                    default:
                        ContextField(value: arg.value, placeholder: arg.placeholder, label: arg.label, model: model, commit: set)
                        Suggestions(options: arg.options, label: arg.label, pick: set)
                    }
                    ErrorText(text: arg.error)
                }
            }
            ForEach(a.notes, id: \.self) { Text($0).font(.caption).foregroundStyle(.secondary) }
        }
    }
}

// ───────────────────────────── 기록, 시뮬레이터, 갤러리 ─────────────────────────────

private struct LogView: View {
    let vm: RuleLogVm
    let model: ContextModel
    var body: some View {
        HStack {
            ChoicePicker(label: "", value: vm.rule, options: vm.rules) { model.send("log_rule", value: $0) }
            ChoicePicker(label: "", value: vm.event, options: vm.events) { model.send("log_event", value: $0) }
        }
        ForEach(vm.items) { i in
            DisclosureGroup {
                VStack(alignment: .leading, spacing: Tokens.space1) {
                    ForEach(Array(i.details.enumerated()), id: \.offset) { Text($0.element).font(.callout).textSelection(.enabled) }
                }.frame(maxWidth: .infinity, alignment: .leading)
            } label: {
                HStack {
                    Text(i.time).font(.caption.monospacedDigit()).foregroundStyle(.secondary)
                    Text(i.title)
                    StateLabel(state: i.status, label: i.summary)
                }
            }
        }
    }
}

private struct SimulatorView: View {
    let vm: SimulatorVm
    let model: ContextModel
    var body: some View {
        GroupBox {
            LazyVStack(alignment: .leading, spacing: Tokens.space2) {
                ForEach(vm.signals) { s in
                    HStack {
                        VStack(alignment: .leading) {
                            Text(s.label).bold(s.isVirtual)
                            Text(s.id).font(.caption2.monospaced()).foregroundStyle(.tertiary)
                        }.frame(width: Tokens.panelWidth, alignment: .leading)
                        Text(s.current).font(.callout).foregroundStyle(s.available ? .primary : .secondary)
                        Spacer()
                        ContextField(value: s.value, label: s.label, model: model) { model.send("sim_value", id: s.id, value: $0) }
                            .frame(width: Tokens.settingsSidebarWidth)
                        Suggestions(options: s.options, label: s.label) { model.send("sim_value", id: s.id, value: $0) }
                    }
                }
            }.padding(Tokens.space1)
        }
        ForEach(vm.rules) { r in
            GroupBox {
                VStack(alignment: .leading, spacing: Tokens.space1) {
                    HStack { Text(r.name).bold(); StateLabel(state: r.result, label: r.resultLabel); Spacer(); Text(r.outcome).bold(r.runs) }
                    ForEach(Array(r.parts.enumerated()), id: \.offset) { _, p in
                        HStack {
                            Text(p.text).font(.system(size: Tokens.typeMonoSize, design: .monospaced))
                            StateLabel(state: p.result, label: p.resultLabel)
                            Text(p.current).font(.caption).foregroundStyle(.secondary)
                        }.padding(.leading, CGFloat(p.depth) * Tokens.space4)
                    }
                }.frame(maxWidth: .infinity, alignment: .leading).padding(Tokens.space1)
            }
        }
    }
}

private struct TemplateRow: View {
    let row: TemplateVm
    let model: ContextModel
    var body: some View {
        GroupBox {
            VStack(alignment: .leading, spacing: Tokens.space2) {
                Text(row.title).bold()
                Text(row.description).font(.callout).foregroundStyle(.secondary)
                ForEach(row.slots, id: \.key) { f in
                    FieldRow(field: f, model: model) { model.send("fill", key: f.key, value: $0) }
                }
                if let r = row.reason { Text(r).font(.caption).foregroundStyle(Color(nsColor: Tokens.colorStatusWarning)) }
                Button(row.addLabel) { model.send("add_template", id: row.id) }.disabled(!row.enabled)
            }.frame(maxWidth: .infinity, alignment: .leading).padding(Tokens.space1)
        }
    }
}

// ───────────────────────────── 창 ─────────────────────────────

final class ContextController: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private let model: ContextModel
    private var window: NSWindow?

    init(bridge: CoreBridge) {
        self.bridge = bridge
        model = ContextModel(bridge: bridge)
    }

    func apply(json: String) {
        guard let v = VM.decode(ContextVisibility.self, json) else { return }
        guard v.visible else {
            window?.orderOut(nil)
            model.vm = nil
            return
        }
        guard let vm = VM.decode(ContextVm.self, json) else { return }
        // 신호가 바뀔 때마다 다시 그리므로 처음 열 때만 앞으로 가져온다.
        let opening = model.vm == nil
        model.vm = vm
        if window == nil {
            let w = NSWindow(contentRect: NSRect(x: 0, y: 0, width: Tokens.settingsWidth, height: Tokens.settingsHeight),
                             styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
            w.contentViewController = NSHostingController(rootView: ContextView(model: model))
            w.delegate = self
            w.isReleasedWhenClosed = false
            w.setFrameAutosaveName("XAutomation")
            w.center()
            window = w
        }
        window?.title = vm.title
        if opening {
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    /// 프로필이 정한 값을 바꿀 때의 선택 (FR-CTX-047).
    func ask(_ vm: OverrideVm) {
        let a = NSAlert()
        a.messageText = vm.title
        a.informativeText = vm.message
        vm.choices.forEach { a.addButton(withTitle: $0.label) }
        a.addButton(withTitle: vm.cancelLabel).keyEquivalent = "\u{1b}"
        let i = a.runModal().rawValue - NSApplication.ModalResponse.alertFirstButtonReturn.rawValue
        guard vm.choices.indices.contains(i) else { return }
        bridge.settings(["intent": "context", "op": "override", "key": vm.key, "id": vm.choices[i].id, "value": vm.tomlValue])
    }

    func windowWillClose(_ n: Notification) { model.send("close") }
}
