// 모듈 공용 시트 (specs/05 §7.2, specs/06 §7). 뷰 모델이 준 순서대로 그리고 조작은 의도로 돌려보낸다.
import AppKit
import SwiftUI

struct SheetTabVm: Codable, Hashable, Identifiable {
    var id: String
    var group: String
    var label: String
    var selected: Bool
    var locked: Bool
}

struct ChartSeriesVm: Codable, Hashable {
    var label: String
    var color: Int
    var faint: Bool
    var segments: [[[Float]]]
}

struct ChartVm: Codable, Hashable {
    var series: [ChartSeriesVm]
    var top: String
    var bottom: String
    var start: String
    var end: String
    var summary: String
}

struct SheetSearchVm: Codable, Hashable { var id: String; var value: String; var placeholder: String }
struct SheetButtonVm: Codable, Hashable, Identifiable { var id: String; var label: String; var destructive: Bool; var saveAs: String? }

struct SheetRowVm: Codable, Hashable, Identifiable {
    var id: String
    var title: String
    var subtitle: String
    var value: String
    var level: String
    var fraction: Float?
    var control: ControlVm?
    var actions: [SheetButtonVm]
}

struct SheetSectionVm: Codable, Hashable { var title: String; var rows: [SheetRowVm] }

struct SheetVm: Codable {
    var id: String
    var visible: Bool
    var anchor: String
    var icon: String
    var title: String
    var value: String
    var subtitle: String
    var level: String
    var command: String
    var tabs: [SheetTabVm]
    var chart: ChartVm?
    var search: SheetSearchVm?
    var sections: [SheetSectionVm]
    var buttons: [SheetButtonVm]
    var note: String
}

struct MenuItemVm: Codable, Hashable { var label: String; var command: String; var argsJson: String; var selected: Bool }
struct MenuVm: Codable { var target: String; var onTile: Bool; var items: [MenuItemVm] }

final class SheetModel: ObservableObject {
    @Published var vm: SheetVm
    init(_ vm: SheetVm) { self.vm = vm }
}

private func levelColor(_ level: String) -> Color {
    switch level {
    case "critical": return Color(nsColor: Tokens.colorStatusCritical)
    case "warning": return Color(nsColor: Tokens.colorStatusWarning)
    default: return .primary
    }
}

private func chartColor(_ n: Int) -> Color {
    switch n {
    case 2: return Color(nsColor: Tokens.colorChart2)
    case 3: return Color(nsColor: Tokens.colorChart3)
    case 4: return Color(nsColor: Tokens.colorChart4)
    default: return Color(nsColor: Tokens.colorChart1)
    }
}

struct ChartView: View {
    let vm: ChartVm

    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space1) {
            ZStack(alignment: .topLeading) {
                Canvas { ctx, size in
                    for y in [0, 0.5, 1] as [CGFloat] {
                        var p = Path()
                        p.move(to: CGPoint(x: 0, y: y * size.height))
                        p.addLine(to: CGPoint(x: size.width, y: y * size.height))
                        ctx.stroke(p, with: .color(.primary.opacity(0.1)), lineWidth: 1)
                    }
                    for s in vm.series {
                        for seg in s.segments {
                            let pts = seg.filter { $0.count == 2 }.map { CGPoint(x: CGFloat($0[0]) * size.width, y: (1 - CGFloat($0[1])) * size.height) }
                            guard let first = pts.first else { continue }
                            let color = chartColor(s.color).opacity(s.faint ? 0.35 : 1)
                            if pts.count == 1 {
                                ctx.fill(Path(ellipseIn: CGRect(x: first.x - 1, y: first.y - 1, width: 2, height: 2)), with: .color(color))
                            } else {
                                var p = Path()
                                p.addLines(pts)
                                ctx.stroke(p, with: .color(color), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
                            }
                        }
                    }
                }
                Text(vm.top).padding(.leading, 2)
                VStack { Spacer(); Text(vm.bottom).padding(.leading, 2) }
            }
            .frame(height: 96)
            HStack { Text(vm.start); Spacer(); Text(vm.end) }
            if vm.series.count > 1 {
                HStack(spacing: Tokens.space2) {
                    ForEach(vm.series, id: \.self) { s in
                        HStack(spacing: Tokens.space1) {
                            Circle().fill(chartColor(s.color).opacity(s.faint ? 0.35 : 1)).frame(width: 6, height: 6)
                            Text(s.label)
                        }
                    }
                }
            }
        }
        .font(.caption2)
        .foregroundStyle(.secondary)
        .accessibilityElement(children: .ignore)
        .accessibilityLabel(vm.summary)
    }
}

/// 고치는 중인 글자. 고치지 않을 때는 뷰 모델의 값을 보인다.
private final class RowDraft: ObservableObject { @Published var text: String? }

struct SheetRowView: View {
    let row: SheetRowVm
    let send: (String, String) -> Void
    @StateObject private var draft = RowDraft()

    var body: some View {
        VStack(alignment: .leading, spacing: 2) {
            HStack(alignment: .firstTextBaseline) {
                VStack(alignment: .leading, spacing: 2) {
                    Text(row.title).lineLimit(2).foregroundStyle(row.value.isEmpty ? levelColor(row.level) : .primary)
                    if !row.subtitle.isEmpty { Text(row.subtitle).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
                }
                Spacer(minLength: Tokens.space2)
                if !row.value.isEmpty { Text(row.value).monospacedDigit().foregroundStyle(levelColor(row.level)).multilineTextAlignment(.trailing) }
                if let c = row.control { control(c) }
                if !row.actions.isEmpty {
                    Menu { actions } label: { Image(systemName: "ellipsis.circle") }
                        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize().accessibilityLabel(row.title)
                }
            }
            if let f = row.fraction {
                ProgressView(value: Double(min(max(f, 0), 1))).progressViewStyle(.linear).tint(row.level == "normal" ? nil : levelColor(row.level))
            }
        }
        .contentShape(Rectangle())
        .contextMenu { actions }
    }

    private var actions: some View {
        ForEach(row.actions) { a in
            Button(a.label, role: a.destructive ? .destructive : nil) { send(a.id, "") }
        }
    }

    private func text(_ c: ControlVm) -> some View {
        TextField("", text: Binding(get: { draft.text ?? c.value?.string ?? "" }, set: { draft.text = $0 }))
            .onSubmit {
                if let t = draft.text { send(row.id, t) }
                draft.text = nil
            }
    }

    @ViewBuilder private func control(_ c: ControlVm) -> some View {
        switch c.kind {
        case "toggle":
            Toggle("", isOn: Binding(get: { c.on ?? false }, set: { send(row.id, $0 ? "true" : "false") }))
                .labelsHidden().toggleStyle(.switch).controlSize(.small).accessibilityLabel(row.title)
        case "number":
            HStack(spacing: Tokens.space1) {
                text(c).frame(width: 64).multilineTextAlignment(.trailing)
                Stepper("", value: Binding(get: { c.value?.number ?? 0 }, set: { send(row.id, AnyCodableValue.number($0).string) }),
                        in: (c.min ?? 0)...(c.max ?? 1e9), step: c.step ?? 1).labelsHidden().accessibilityLabel(row.title)
                if let u = c.unit, !u.isEmpty { Text(u).foregroundStyle(.secondary) }
            }
        case "choice":
            Picker("", selection: Binding(get: { c.value?.string ?? "" }, set: { send(row.id, $0) })) {
                ForEach(c.options ?? [], id: \.self) { o in Text(o.count > 1 ? o[1] : o[0]).tag(o[0]) }
            }.labelsHidden().fixedSize().accessibilityLabel(row.title)
        case "text":
            text(c).frame(width: 130)
        default:
            Text(c.value?.string ?? "").foregroundStyle(.secondary)
        }
    }
}

struct SheetView: View {
    @ObservedObject var model: SheetModel
    let embedded: Bool
    let send: (SheetVm, String, String) -> Void
    @StateObject private var search = TextDraft()

    private var vm: SheetVm { model.vm }
    private func act(_ id: String, _ value: String = "") { send(vm, id, value) }

    /// 묶음이 바뀔 때마다 줄을 바꾼다.
    private var tabGroups: [[SheetTabVm]] {
        var out: [[SheetTabVm]] = []
        for t in vm.tabs {
            if out.last?.last?.group == t.group { out[out.count - 1].append(t) } else { out.append([t]) }
        }
        return out
    }

    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            HStack(spacing: Tokens.space2) {
                if embedded {
                    Button { act("close") } label: { Image(systemName: "chevron.left") }
                        .buttonStyle(.borderless).keyboardShortcut(.cancelAction).accessibilityLabel(vm.title)
                }
                Image(nsImage: Icons.image(vm.icon, size: 18) ?? NSImage())
                Text(vm.title).font(.headline)
                Spacer()
                Text(vm.value).font(.title3.weight(.semibold)).monospacedDigit().foregroundStyle(levelColor(vm.level))
            }
            if !vm.subtitle.isEmpty { Text(vm.subtitle).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
            ForEach(tabGroups, id: \.self) { g in
                HStack(spacing: Tokens.space1) {
                    ForEach(g) { t in
                        Button { act(t.id) } label: {
                            HStack(spacing: 2) {
                                Text(t.label).lineLimit(1)
                                if t.locked { Image(systemName: "lock.fill").font(.caption2) }
                            }
                            .padding(.horizontal, Tokens.space2).padding(.vertical, 2)
                            .background(RoundedRectangle(cornerRadius: Tokens.radiusSmall).fill(t.selected ? Color.accentColor.opacity(0.3) : Color.primary.opacity(0.06)))
                        }
                        .buttonStyle(.plain).font(.caption)
                        .accessibilityAddTraits(t.selected ? .isSelected : [])
                    }
                }
            }
            if let c = vm.chart { ChartView(vm: c) }
            if let s = vm.search {
                TextField(s.placeholder, text: $search.text)
                    .textFieldStyle(.roundedBorder)
                    .onAppear { search.text = s.value }
                    .onChange(of: search.text) { _, v in act(s.id, v) }
            }
            if vm.sections.reduce(0, { $0 + $1.rows.count }) > 9 {
                ScrollView { sections }.frame(height: 380)
            } else {
                sections
            }
            if !vm.buttons.isEmpty {
                // 폭을 넘으면 두 줄로 나눈다.
                ViewThatFits(in: .horizontal) {
                    HStack { buttons }
                    VStack(alignment: .leading) { buttons }
                }
            }
            if !vm.note.isEmpty { Text(vm.note).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
        }
        .padding(Tokens.space4)
        .frame(width: Tokens.panelWidth)
    }

    private var sections: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            ForEach(Array(vm.sections.filter { !$0.rows.isEmpty }.enumerated()), id: \.offset) { _, s in
                VStack(alignment: .leading, spacing: Tokens.space2) {
                    if !s.title.isEmpty { Text(s.title).font(.caption.weight(.semibold)).foregroundStyle(.secondary).accessibilityAddTraits(.isHeader) }
                    ForEach(keyed(s.rows, \.id)) { SheetRowView(row: $0.row, send: act) }
                }
            }
        }
    }

    private var buttons: some View {
        ForEach(vm.buttons) { b in
            Button(b.label, role: b.destructive ? .destructive : nil) { press(b) }.controlSize(.small).fixedSize()
        }
    }

    private func press(_ b: SheetButtonVm) {
        guard let name = b.saveAs else { return act(b.id) }
        let p = NSSavePanel()
        p.nameFieldStringValue = name
        let target = vm
        p.begin { r in if r == .OK, let u = p.url { send(target, b.id, u.path) } }
    }
}

/// 시트를 붙일 곳을 고른다: 열린 패널 안, 상태 항목 아래, 독립 창.
final class SheetController: NSObject, NSPopoverDelegate, NSWindowDelegate {
    private final class Host {
        let model: SheetModel
        var place = ""
        var popover: NSPopover?
        var window: NSWindow?
        init(_ m: SheetModel) { model = m }
    }

    private let bridge: CoreBridge
    private var hosts: [String: Host] = [:]

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: SheetVm, panel: PanelController, status: StatusBarController) {
        guard vm.visible else {
            if panel.sheetId == vm.id { panel.show(sheet: nil) }
            if let h = hosts.removeValue(forKey: vm.id) { dismiss(h) }
            return
        }
        let button = status.button(for: vm.anchor)
        let place = vm.anchor == "panel" && panel.isShown ? "panel" : (button == nil ? "window" : vm.anchor)
        let h = hosts[vm.id] ?? Host(SheetModel(vm))
        h.model.vm = vm
        hosts[vm.id] = h
        if h.place == place {
            h.window?.title = vm.title
            return
        }
        dismiss(h)
        if h.place == "panel" { panel.show(sheet: nil) }
        h.place = place
        if place == "panel" { return panel.show(sheet: h.model) }
        let view = NSHostingController(rootView: SheetView(model: h.model, embedded: false) { [weak bridge] vm, id, v in bridge?.sheet(vm, id: id, value: v) })
        if let button {
            let p = NSPopover()
            p.behavior = .transient
            p.animates = false
            p.delegate = self
            p.contentViewController = view
            h.popover = p
            p.show(relativeTo: button.bounds, of: button, preferredEdge: .minY)
        } else {
            let w = NSWindow(contentViewController: view)
            w.styleMask = [.titled, .closable]
            w.title = vm.title
            w.delegate = self
            w.isReleasedWhenClosed = false
            w.center()
            h.window = w
            w.makeKeyAndOrderFront(nil)
        }
        NSApp.activate(ignoringOtherApps: true)
    }

    /// 코어가 닫으라고 했거나 자리를 옮길 때. 닫힘을 되돌려 보내지 않는다.
    private func dismiss(_ h: Host) {
        h.popover?.delegate = nil
        h.popover?.close()
        h.popover = nil
        h.window?.delegate = nil
        h.window?.close()
        h.window = nil
    }

    private func closed(_ match: (Host) -> Bool) {
        guard let (id, h) = hosts.first(where: { match($0.value) }) else { return }
        hosts[id] = nil
        bridge.sheet(h.model.vm, id: "close")
    }

    func popoverDidClose(_ n: Notification) {
        closed { $0.popover === n.object as? NSPopover }
    }

    func windowWillClose(_ n: Notification) {
        closed { $0.window === n.object as? NSWindow }
    }
}
