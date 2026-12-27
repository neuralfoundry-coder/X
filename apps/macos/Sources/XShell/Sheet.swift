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
    var icon: String?
    var check: Bool?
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
    var wide: Bool?
}

struct MenuItemVm: Codable, Hashable { var label: String; var command: String; var argsJson: String; var selected: Bool }
struct MenuVm: Codable { var target: String; var onTile: Bool; var items: [MenuItemVm]; var groups: [ActionGroupVm]? }
struct ActionGroupVm: Codable, Hashable { var label: String; var items: [IconActionVm] }
struct IconActionVm: Codable, Hashable { var icon: String; var label: String; var command: String }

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
                        ctx.stroke(p, with: .color(.primary.opacity(y == 1 ? 0.14 : 0.08)), style: StrokeStyle(lineWidth: 1, dash: y == 1 ? [] : [2, 4]))
                    }
                    for s in vm.series {
                        for seg in s.segments {
                            let pts = seg.filter { $0.count == 2 }.map { CGPoint(x: CGFloat($0[0]) * size.width, y: (1 - CGFloat($0[1])) * size.height) }
                            guard let first = pts.first else { continue }
                            let color = seriesColor(s.color).opacity(s.faint ? 0.35 : 1)
                            if pts.count == 1 {
                                ctx.fill(Path(ellipseIn: CGRect(x: first.x - 1, y: first.y - 1, width: 2, height: 2)), with: .color(color))
                            } else {
                                var p = Path()
                                p.addLines(pts)
                                if !s.faint, let last = pts.last {
                                    var area = p
                                    area.addLine(to: CGPoint(x: last.x, y: size.height))
                                    area.addLine(to: CGPoint(x: first.x, y: size.height))
                                    area.closeSubpath()
                                    ctx.fill(area, with: .linearGradient(Gradient(colors: [color.opacity(0.28), color.opacity(0.01)]), startPoint: .zero, endPoint: CGPoint(x: 0, y: size.height)))
                                }
                                ctx.stroke(p, with: .color(color), style: StrokeStyle(lineWidth: 1.5, lineJoin: .round))
                            }
                        }
                    }
                }
                Text(vm.top).padding(.leading, 2)
                VStack { Spacer(); Text(vm.bottom).padding(.leading, 2) }
            }
            .frame(height: 120)
            HStack { Text(vm.start); Spacer(); Text(vm.end) }
            if vm.series.count > 1 {
                HStack(spacing: Tokens.space2) {
                    ForEach(vm.series, id: \.self) { s in
                        HStack(spacing: Tokens.space1) {
                            Circle().fill(seriesColor(s.color).opacity(s.faint ? 0.35 : 1)).frame(width: 6, height: 6)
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
                if let on = row.check {
                    Toggle("", isOn: Binding(get: { on }, set: { send(row.id, $0 ? "true" : "false") }))
                        .toggleStyle(.checkbox).labelsHidden().accessibilityLabel(row.title)
                }
                if let i = row.icon, !i.isEmpty {
                    Image(nsImage: Icons.image(i, size: 18) ?? NSImage()).alignmentGuide(.firstTextBaseline) { $0[.bottom] - 4 }
                }
                VStack(alignment: .leading, spacing: 2) {
                    Text(row.title).lineLimit(2).foregroundStyle(row.value.isEmpty ? levelColor(row.level) : .primary)
                    if !row.subtitle.isEmpty { Text(row.subtitle).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
                }
                Spacer(minLength: Tokens.space2)
                if !row.value.isEmpty { Text(row.value).monospacedDigit().foregroundStyle(levelColor(row.level)).multilineTextAlignment(.trailing) }
                if let c = row.control, !wide(c) { control(c) }
                if !row.actions.isEmpty {
                    Menu { actions } label: { Image(systemName: "ellipsis.circle") }
                        .menuStyle(.borderlessButton).menuIndicator(.hidden).fixedSize().accessibilityLabel(row.title)
                }
            }
            if let c = row.control, wide(c) { control(c).frame(maxWidth: .infinity).padding(.top, 2) }
            if let f = row.fraction {
                ProgressView(value: Double(min(max(f, 0), 1))).progressViewStyle(.linear).tint(row.level == "normal" ? nil : levelColor(row.level))
            }
        }
        .contentShape(Rectangle())
        // 확인란이 있는 줄은 어디를 눌러도 고른다.
        .modifier(PickOnTap(on: row.check) { send(row.id, $0 ? "true" : "false") })
        .contextMenu { actions }
    }

    /// 펼친 선택지 셋은 옆에 두면 제목이 잘린다. 아래 줄에 둔다.
    private func wide(_ c: ControlVm) -> Bool { c.kind == "choice" && (c.options ?? []).count == 3 }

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
        case "choice" where (c.options ?? []).count <= 3:
            // 몇 개뿐이면 모두 펼쳐 한 번에 고르게 한다.
            Picker("", selection: Binding(get: { c.value?.string ?? "" }, set: { send(row.id, $0) })) {
                ForEach(c.options ?? [], id: \.self) { o in Text(o.count > 1 ? o[1] : o[0]).tag(o[0]) }
            }.pickerStyle(.segmented).labelsHidden().fixedSize().accessibilityLabel(row.title)
        case "button":
            Button(c.label ?? "") { send(row.id, "") }.controlSize(.small)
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

private struct PickOnTap: ViewModifier {
    let on: Bool?
    let set: (Bool) -> Void
    func body(content: Content) -> some View {
        if let on { content.onTapGesture { set(!on) } } else { content }
    }
}

/// 스크롤 영역의 위아래 끝을 흐린다.
private struct EdgeFade: View {
    let height: CGFloat
    var body: some View {
        VStack(spacing: 0) {
            LinearGradient(colors: [.clear, .black], startPoint: .top, endPoint: .bottom).frame(height: height)
            Color.black
            LinearGradient(colors: [.black, .clear], startPoint: .top, endPoint: .bottom).frame(height: height)
        }
    }
}

struct SheetView: View {
    @ObservedObject var model: SheetModel
    let embedded: Bool
    let send: (SheetVm, String, String) -> Void
    @StateObject private var search = TextDraft()

    private var vm: SheetVm { model.vm }
    private var wide: Bool { vm.wide ?? false }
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
                    IconButton(symbol: "chevron.left", label: vm.title) { act("close") }
                        .keyboardShortcut(.cancelAction).padding(.leading, -6)
                }
                Image(nsImage: Icons.image(vm.icon, size: 16) ?? NSImage()).renderingMode(.template).foregroundStyle(.secondary)
                Text(vm.title).font(.system(size: 14, weight: .semibold))
                Spacer()
                Text(vm.value).font(.system(size: 22, weight: .semibold, design: .rounded)).monospacedDigit().foregroundStyle(levelColor(vm.level))
            }
            if !vm.subtitle.isEmpty { Text(vm.subtitle).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
            ForEach(tabGroups, id: \.self) { g in
                HStack(spacing: 2) {
                    ForEach(g) { t in
                        Button { act(t.id) } label: {
                            HStack(spacing: 2) {
                                Text(t.label).lineLimit(1)
                                if t.locked { Image(systemName: "lock.fill").font(.caption2) }
                            }
                            .minimumScaleFactor(0.8)
                            .foregroundStyle(t.selected ? .primary : .secondary)
                            .padding(.horizontal, 6).frame(maxWidth: .infinity).frame(height: 22)
                            .background(RoundedRectangle(cornerRadius: Tokens.radiusSmall, style: .continuous)
                                .fill(Color.primary.opacity(t.selected ? 0.13 : 0)))
                            .contentShape(Rectangle())
                        }
                        .buttonStyle(.plain).font(.system(size: 11, weight: t.selected ? .semibold : .regular))
                        .accessibilityAddTraits(t.selected ? .isSelected : [])
                    }
                }
                .padding(2)
                .background(RoundedRectangle(cornerRadius: Tokens.radiusSmall + 2, style: .continuous).fill(Color.primary.opacity(0.06)))
            }
            if let c = vm.chart { ChartView(vm: c).padding(Tokens.space3).modifier(CardSurface()) }
            if let s = vm.search {
                TextField(s.placeholder, text: $search.text)
                    .textFieldStyle(.roundedBorder)
                    .onAppear { search.text = s.value }
                    .onChange(of: search.text) { _, v in act(s.id, v) }
            }
            if wide || vm.sections.reduce(0, { $0 + $1.rows.count }) > 9 {
                // 넘치는 줄이 위아래의 카드와 단추에 닿기 전에 흐려져 사라진다. 스크롤 막대는 카드 밖에 둔다.
                ScrollView { sections.padding(.vertical, Tokens.space3).padding(.horizontal, 2) }
                    // 넓은 화면은 결과 수가 바뀌어도 창 크기가 흔들리지 않는다.
                    .frame(height: wide ? 400 : 380)
                    .mask(EdgeFade(height: Tokens.space3))
                    .padding(.vertical, -Tokens.space2).padding(.horizontal, -2)
            } else {
                sections
            }
            if !vm.buttons.isEmpty {
                // 폭을 넘으면 두 칸씩 놓는다.
                ViewThatFits(in: .horizontal) {
                    HStack { buttons }
                    LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: Tokens.space2), count: 2), spacing: Tokens.space2) { wideButtons }
                }
            }
            if !vm.note.isEmpty { Text(vm.note).font(.caption).foregroundStyle(.secondary).fixedSize(horizontal: false, vertical: true) }
        }
        .padding(Tokens.space4)
        .frame(width: wide ? Tokens.panelWidth * 1.8 : Tokens.panelWidth)
        .modifier(PanelSurface())
        // 따로 뜬 화면은 Esc로 닫는다. 패널 안에서는 뒤로 버튼이 받는다.
        .background { if !embedded { Button("") { act("close") }.keyboardShortcut(.cancelAction).opacity(0).accessibilityHidden(true) } }
    }

    private var sections: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            ForEach(Array(vm.sections.filter { !$0.rows.isEmpty }.enumerated()), id: \.offset) { _, s in
                VStack(alignment: .leading, spacing: Tokens.space2) {
                    if !s.title.isEmpty { Text(s.title).font(.system(size: 11, weight: .semibold)).foregroundStyle(.secondary).padding(.leading, 2).accessibilityAddTraits(.isHeader) }
                    VStack(alignment: .leading, spacing: 0) {
                        ForEach(Array(keyed(s.rows, \.id).enumerated()), id: \.element.id) { i, k in
                            if i > 0 { Divider().padding(.leading, Tokens.space3) }
                            SheetRowView(row: k.row, send: act).padding(.horizontal, Tokens.space3).padding(.vertical, 7)
                        }
                    }
                    .modifier(CardSurface())
                }
            }
        }
    }

    private var buttons: some View {
        ForEach(vm.buttons) { b in
            Button(b.label, role: b.destructive ? .destructive : nil) { press(b) }.controlSize(.small).fixedSize()
        }
    }

    private var wideButtons: some View {
        ForEach(vm.buttons) { b in
            Button(role: b.destructive ? .destructive : nil) { press(b) } label: { Text(b.label).lineLimit(1).minimumScaleFactor(0.8).frame(maxWidth: .infinity) }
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
        var pin: PopoverPin?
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
            p.appearance = NSApp.effectiveAppearance
            view.sizingOptions = [.preferredContentSize]
            let pin = PopoverPin(p)
            h.pin = pin
            pin.show(from: button)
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
        h.pin = nil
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
