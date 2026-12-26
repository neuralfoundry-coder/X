// X 패널의 모양 (specs/10 §4.7, 05 §7.3). 카드 바탕은 중립색이고 색은 값과 상태에만 쓴다.
import AppKit
import SwiftUI

func seriesColor(_ n: Int) -> Color {
    switch n {
    case 2: return Color(nsColor: Tokens.colorChart2)
    case 3: return Color(nsColor: Tokens.colorChart3)
    case 4: return Color(nsColor: Tokens.colorChart4)
    default: return Color(nsColor: Tokens.colorChart1)
    }
}

/// 패널의 바탕. 팝오버의 유리 효과만으로는 뒤의 글이 비쳐 읽기 어렵다. 화살표까지 덮도록 밖으로 넓힌다.
struct PanelSurface: ViewModifier {
    func body(content: Content) -> some View { content.background(Color(nsColor: Tokens.colorSurfacePanel).padding(-60)) }
}

/// 바탕에서 살짝 뜬 카드.
struct CardSurface: ViewModifier {
    var radius = Tokens.radiusLarge
    var tint: Color?
    func body(content: Content) -> some View {
        let shape = RoundedRectangle(cornerRadius: radius, style: .continuous)
        content
            .background(shape.fill(tint ?? .clear))
            .background(shape.fill(Color(nsColor: Tokens.colorSurfaceCard)).shadow(color: .black.opacity(0.07), radius: 2, y: 1))
            .overlay(shape.strokeBorder(Color.primary.opacity(0.06), lineWidth: 0.5))
    }
}

final class HoverModel: ObservableObject { @Published var on = false }

/// 포인터를 올리면 밝아지고 누르면 살짝 눌리는 카드.
struct CardStyle: ButtonStyle {
    var radius = Tokens.radiusLarge
    var ring = false
    /// 카드 바탕을 깐다. 없으면 `fill`만큼의 옅은 바탕이다.
    var card = true
    /// 0이면 포인터를 올렸을 때만 보인다.
    var fill = 0.0

    func makeBody(configuration: Configuration) -> some View { Face(style: self, configuration: configuration) }

    private struct Face: View {
        let style: CardStyle
        let configuration: ButtonStyleConfiguration
        @StateObject private var hover = HoverModel()
        @Environment(\.isEnabled) private var enabled

        var body: some View {
            let shape = RoundedRectangle(cornerRadius: style.radius, style: .continuous)
            configuration.label
                .background(shape.fill(Color.primary.opacity(style.fill + (hover.on && enabled ? 0.05 : 0))))
                .modifier(OptionalCard(on: style.card, radius: style.radius))
                .overlay(shape.strokeBorder(style.ring ? Color.accentColor : .clear, lineWidth: 2))
                .contentShape(shape)
                .opacity(configuration.isPressed ? 0.7 : 1)
                .onHover { hover.on = $0 }
        }
    }
}

private struct OptionalCard: ViewModifier {
    let on: Bool
    let radius: CGFloat
    @ViewBuilder func body(content: Content) -> some View { if on { content.modifier(CardSurface(radius: radius)) } else { content } }
}

struct IconButton: View {
    let symbol: String
    let label: String
    var active = false
    let action: () -> Void

    var body: some View {
        Button(action: action) {
            Image(systemName: symbol).font(.system(size: 13, weight: .medium))
                .foregroundStyle(active ? Color.accentColor : .secondary)
                .frame(width: 32, height: 32)
        }
        .buttonStyle(CardStyle(radius: Tokens.radiusMedium, card: false))
        .help(label).accessibilityLabel(label)
    }
}

/// 최근 값의 작은 그래프. 오른쪽 끝이 지금이다.
struct Sparkline: View {
    let values: [Float]
    let color: Color
    /// 가로를 채우는 점 수. 덜 모였으면 오른쪽부터 찬다.
    var slots = 40

    var body: some View {
        Canvas { ctx, size in
            let v = values.suffix(slots)
            // 끝점의 동그라미가 잘리지 않게 오른쪽을 비운다.
            let width = size.width - 3
            let step = width / CGFloat(slots - 1)
            let floor = size.height - 1
            var base = Path()
            base.move(to: CGPoint(x: 0, y: floor))
            base.addLine(to: CGPoint(x: size.width, y: floor))
            ctx.stroke(base, with: .color(color.opacity(0.18)), style: StrokeStyle(lineWidth: 1, lineCap: .round))
            guard !v.isEmpty else { return }
            let x0 = width - step * CGFloat(v.count - 1)
            let pts = v.enumerated().map { CGPoint(x: x0 + step * CGFloat($0.offset), y: floor - CGFloat(min(max($0.element, 0), 1)) * (size.height - 4)) }
            var line = Path()
            line.addLines(pts)
            var area = line
            area.addLine(to: CGPoint(x: width, y: floor))
            area.addLine(to: CGPoint(x: x0, y: floor))
            area.closeSubpath()
            ctx.fill(area, with: .linearGradient(Gradient(colors: [color.opacity(0.35), color.opacity(0.02)]), startPoint: .zero, endPoint: CGPoint(x: 0, y: floor)))
            ctx.stroke(line, with: .color(color), style: StrokeStyle(lineWidth: 1.5, lineCap: .round, lineJoin: .round))
            if let p = pts.last { ctx.fill(Path(ellipseIn: CGRect(x: p.x - 2.5, y: p.y - 2.5, width: 5, height: 5)), with: .color(color)) }
        }
        .accessibilityHidden(true)
    }
}

/// 비율을 보이는 고리.
struct RingGauge: View {
    let fraction: Double
    let color: Color
    var body: some View {
        ZStack {
            Circle().stroke(color.opacity(0.18), lineWidth: 5)
            Circle().trim(from: 0, to: min(max(fraction, 0), 1))
                .stroke(color, style: StrokeStyle(lineWidth: 5, lineCap: .round))
                .rotationEffect(.degrees(-90))
        }
        .padding(2.5)
        .accessibilityHidden(true)
    }
}

/// 타일을 구획으로 나눈다. 구획 안의 순서는 사용자가 정한 그대로다.
struct PanelSections {
    static let primaryCount = 6
    var notices: [TileVm] = []
    var heroes: [TileVm] = []
    var primary: [TileVm] = []
    var minor: [TileVm] = []
    var tools: [TileVm] = []

    init(_ tiles: [TileVm], menus: [String: MenuVm]) {
        for t in tiles {
            if t.id.hasPrefix("notice.") { notices.append(t) }
            else if t.metric != nil { if primary.count < Self.primaryCount { primary.append(t) } else { minor.append(t) } }
            else if t.cols > 1 || menus[t.id]?.onTile == true { heroes.append(t) }
            else { tools.append(t) }
        }
    }

    /// 방향키로 다닐 때의 줄.
    var rows: [[TileVm]] {
        func cut(_ l: [TileVm], _ n: Int) -> [[TileVm]] { stride(from: 0, to: l.count, by: n).map { Array(l[$0..<min($0 + n, l.count)]) } }
        return cut(notices, 1) + cut(heroes, 1) + cut(primary, 2) + cut(minor, 3) + cut(tools, 2)
    }
}

struct PanelView: View {
    @ObservedObject var model: PanelModel
    weak var bridge: CoreBridge?
    @StateObject private var search = TextDraft()
    let run: (TileVm) -> Void
    let settings: () -> Void
    let pick: (MenuItemVm) -> Void
    let sheetIntent: (SheetVm, String, String) -> Void
    let drop: ([String]) -> Void

    private var labels: [String: String] { model.vm.labels ?? [:] }
    private var editLabel: String { (model.editing ? labels["done"] : labels["edit_tiles"]) ?? "" }
    private func send(_ intent: [String: Any]) { bridge?.settings(intent) }
    private let gap = Tokens.panelTileGap

    var body: some View {
        if let sheet = model.sheet {
            SheetView(model: sheet, embedded: true, send: sheetIntent)
        } else {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                header
                if model.vm.query?.isEmpty == false { results }
                else if model.editing { editor }
                else { dashboard }
            }
            .padding(Tokens.space4 - 2)
            .frame(width: Tokens.panelWidth)
            .modifier(PanelSurface())
        }
    }

    // MARK: 위쪽

    private var header: some View {
        HStack(spacing: Tokens.space1) {
            HStack(spacing: Tokens.space2 - 2) {
                Image(systemName: "magnifyingglass").font(.system(size: 12, weight: .medium)).foregroundStyle(.secondary)
                TextField(model.vm.placeholder ?? "", text: $search.text)
                    .textFieldStyle(.plain)
                    .onSubmit { if let r = model.vm.results?.first(where: { $0.disabledReason == nil }) { send(["view": "panel_run", "command": r.id]) } }
                    .onChange(of: search.text) { _, v in if v != model.vm.query { send(["view": "panel_search", "text": v]) } }
                    // 패널을 다시 열면 검색란을 비운다.
                    .onChange(of: model.vm.visible) { _, _ in search.text = model.vm.query ?? "" }
            }
            .padding(.horizontal, Tokens.space2 + 2)
            .frame(height: 32)
            .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium, style: .continuous).fill(Color.primary.opacity(0.07)))
            IconButton(symbol: model.editing ? "checkmark" : "slider.horizontal.3", label: editLabel, active: model.editing) { model.editing.toggle() }
            IconButton(symbol: "gearshape", label: labels["settings"] ?? "", action: settings)
        }
    }

    /// 커맨드 검색 결과 (FR-CMD-063).
    @ViewBuilder private var results: some View {
        if let e = model.vm.empty { Text(e).foregroundStyle(.secondary).frame(maxWidth: .infinity, minHeight: 60) }
        VStack(spacing: 2) {
            ForEach(model.vm.results ?? []) { r in
                Button { send(["view": "panel_run", "command": r.id]) } label: {
                    HStack(spacing: Tokens.space2 + 2) {
                        icon(r.icon, 16).foregroundStyle(.secondary).frame(width: 22)
                        VStack(alignment: .leading, spacing: 1) {
                            Text(r.title).lineLimit(1)
                            if let d = r.disabledReason { Text(d).font(.caption).foregroundStyle(.secondary).lineLimit(1) }
                        }
                        Spacer(minLength: Tokens.space2)
                        Text(r.shortcut).font(.caption.monospaced()).foregroundStyle(.tertiary)
                    }
                    .padding(.horizontal, Tokens.space2).padding(.vertical, 7)
                }
                .buttonStyle(CardStyle(radius: Tokens.radiusSmall + 2, card: false))
            }
        }
    }

    // MARK: 대시보드

    @ViewBuilder private var dashboard: some View {
        let s = PanelSections(model.vm.tiles, menus: model.menus)
        ForEach(s.notices) { notice($0) }
        ForEach(s.heroes) { t in
            if let g = model.menus[t.id]?.groups, !g.isEmpty { board(t, g) } else { hero(t) }
        }
        if !s.primary.isEmpty || !s.minor.isEmpty {
            VStack(spacing: gap) {
                grid(s.primary, 2) { metric($0) }
                grid(s.minor, 3) { minor($0) }
            }
        }
        if !s.tools.isEmpty { grid(s.tools, 2) { tool($0) } }
        jobs
        footer
    }

    private func grid<V: View>(_ tiles: [TileVm], _ columns: Int, @ViewBuilder _ cell: @escaping (TileVm) -> V) -> some View {
        LazyVGrid(columns: Array(repeating: GridItem(.flexible(), spacing: gap), count: columns), spacing: gap) {
            ForEach(tiles) { cell($0) }
        }
    }

    private func icon(_ name: String, _ size: CGFloat) -> some View {
        Image(nsImage: Icons.image(name, size: size) ?? NSImage()).renderingMode(.template)
    }

    private func selected(_ t: TileVm) -> Bool { model.focused == t.id || model.vm.focusTile == t.id }

    private func button<V: View>(_ t: TileVm, @ViewBuilder _ label: () -> V) -> some View {
        Button { run(t) } label: { label() }
            .buttonStyle(CardStyle(ring: selected(t)))
            .disabled(t.state == "unavailable")
            .help(t.subtitle)
            .accessibilityLabel("\(t.title) \(t.subtitle)")
    }

    private func tint(_ t: TileVm) -> Color {
        t.state == "attention" ? Color(nsColor: Tokens.colorStatusWarning) : seriesColor(Int(t.metric?.accent ?? 1))
    }

    private func metric(_ t: TileVm) -> some View {
        let m = t.metric!, color = tint(t)
        return button(t) {
            // 제목은 카드 너비를 다 쓴다. 그래프 옆에 두면 긴 이름이 잘린다.
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: 5) {
                    icon(t.icon, 13).foregroundStyle(color).frame(width: 17)
                    Text(t.title).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer(minLength: 0)
                HStack(alignment: .bottom, spacing: Tokens.space2) {
                    VStack(alignment: .leading, spacing: 0) {
                        value(m.value, 22, warn: t.state == "attention")
                        Text(m.note.isEmpty ? " " : m.note).font(.system(size: 10)).foregroundStyle(.secondary).lineLimit(1).minimumScaleFactor(0.8)
                    }
                    Spacer(minLength: 0)
                    if let s = m.series, !s.isEmpty {
                        Sparkline(values: s, color: color).frame(width: 66, height: 40)
                    } else if let f = m.fraction {
                        RingGauge(fraction: Double(f), color: color).frame(width: 42, height: 42)
                    }
                }
            }
            .padding(Tokens.space3)
            .frame(maxWidth: .infinity, alignment: .leading)
            .frame(height: Tokens.panelCardHeight)
        }
    }

    private func value(_ v: String, _ size: CGFloat, warn: Bool) -> some View {
        Text(v).font(.system(size: size, weight: .semibold, design: .rounded)).monospacedDigit()
            .foregroundStyle(warn ? Color(nsColor: Tokens.colorStatusWarning) : .primary)
            .lineLimit(1).minimumScaleFactor(0.6)
    }

    private func minor(_ t: TileVm) -> some View {
        button(t) {
            VStack(alignment: .leading, spacing: 0) {
                HStack(spacing: Tokens.space1) {
                    icon(t.icon, 11).foregroundStyle(tint(t)).frame(width: 14)
                    Text(t.title).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary).lineLimit(1)
                }
                Spacer(minLength: 0)
                value(t.metric?.value ?? "", 16, warn: t.state == "attention")
            }
            .padding(.horizontal, Tokens.space3).padding(.vertical, Tokens.space2 + 1)
            .frame(maxWidth: .infinity, alignment: .leading)
            .frame(height: Tokens.panelMinorHeight)
        }
    }

    /// 켜고 끄는 큰 카드. 빠른 선택을 함께 담는다 (FR-PWR-015).
    /// 그림 단추만 있는 카드. 누르면 바로 실행하고 패널은 그대로 두어 이어서 고를 수 있다.
    private func board(_ t: TileVm, _ groups: [ActionGroupVm]) -> some View {
        VStack(alignment: .leading, spacing: Tokens.space2) {
            HStack(spacing: 5) {
                icon(t.icon, 13).foregroundStyle(Color(nsColor: Tokens.colorBrand)).frame(width: 17)
                Text(t.title).font(.system(size: 11, weight: .medium)).foregroundStyle(.secondary)
            }
            ForEach(groups, id: \.self) { g in
                HStack(spacing: 6) {
                    Text(g.label).font(.system(size: 11)).lineLimit(1).minimumScaleFactor(0.7).frame(width: 58, alignment: .leading)
                    ForEach(g.items, id: \.self) { a in
                        Button { pick(MenuItemVm(label: a.label, command: a.command, argsJson: "", selected: false)) } label: {
                            icon(a.icon, 15).frame(maxWidth: .infinity).frame(height: 28)
                        }
                        .buttonStyle(CardStyle(radius: Tokens.radiusSmall + 2, card: false, fill: 0.06))
                        .help(a.label).accessibilityLabel(a.label)
                    }
                }
            }
        }
        .padding(Tokens.space3)
        .modifier(CardSurface())
        .overlay(RoundedRectangle(cornerRadius: Tokens.radiusLarge, style: .continuous).strokeBorder(selected(t) ? Color.accentColor : .clear, lineWidth: 2))
    }

    private func hero(_ t: TileVm) -> some View {
        let on = t.state == "on" || t.state == "attention"
        let shape = RoundedRectangle(cornerRadius: Tokens.radiusLarge, style: .continuous)
        let brand = Color(nsColor: Tokens.colorBrand)
        return VStack(alignment: .leading, spacing: Tokens.space3) {
            HStack(spacing: Tokens.space3) {
                icon(t.icon, 18).foregroundStyle(on ? Color.white : .secondary)
                    .frame(width: 38, height: 38)
                    .background(Circle().fill(on ? AnyShapeStyle(brand.gradient) : AnyShapeStyle(Color.primary.opacity(0.09))))
                VStack(alignment: .leading, spacing: 2) {
                    Text(t.title).font(.system(size: 13, weight: .semibold))
                    if !t.subtitle.isEmpty { Text(t.subtitle).font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(2) }
                }
                Spacer(minLength: Tokens.space2)
                Toggle("", isOn: Binding(get: { on }, set: { _ in run(t) }))
                    .labelsHidden().toggleStyle(.switch).tint(brand)
                    .disabled(t.state == "unavailable").accessibilityLabel(t.title)
            }
            if let m = model.menus[t.id], m.onTile, !m.items.isEmpty {
                HStack(spacing: 6) {
                    ForEach(m.items, id: \.self) { a in
                        Button { pick(a) } label: {
                            Text(a.label).font(.system(size: 11, weight: .medium)).lineLimit(1).minimumScaleFactor(0.8)
                                .foregroundStyle(a.selected ? brand : .primary)
                                .padding(.horizontal, 2)
                                .frame(maxWidth: .infinity).frame(height: 24)
                        }
                        .buttonStyle(CardStyle(radius: 12, ring: a.selected, card: false, fill: 0.07))
                    }
                }
            }
        }
        .padding(Tokens.space3)
        .modifier(CardSurface(tint: on ? brand.opacity(0.1) : nil))
        .overlay(shape.strokeBorder(selected(t) ? Color.accentColor : on ? brand.opacity(0.3) : .clear, lineWidth: selected(t) ? 2 : 1))
    }

    private func tool(_ t: TileVm) -> some View {
        button(t) {
            HStack(spacing: Tokens.space2 + 2) {
                icon(t.icon, 15).foregroundStyle(t.state == "attention" ? Color(nsColor: Tokens.colorStatusWarning) : .secondary).frame(width: 20)
                VStack(alignment: .leading, spacing: 1) {
                    Text(t.title).font(.system(size: 12, weight: .medium)).lineLimit(1)
                    if !t.subtitle.isEmpty { Text(t.subtitle).font(.system(size: 10)).foregroundStyle(.secondary).lineLimit(1) }
                }
                Spacer(minLength: 0)
            }
            .padding(.horizontal, Tokens.space3)
            .frame(maxWidth: .infinity, alignment: .leading)
            .frame(height: Tokens.panelToolHeight)
            .opacity(t.state == "unavailable" ? 0.5 : 1)
        }
        .modifier(FileDrop(enabled: t.id == "archive", drop: drop))
    }

    private func notice(_ t: TileVm) -> some View {
        let color = Color(nsColor: Tokens.colorStatusWarning)
        return Button { run(t) } label: {
            HStack(spacing: Tokens.space2 + 2) {
                Image(systemName: "exclamationmark.circle.fill").font(.system(size: 15)).foregroundStyle(color)
                VStack(alignment: .leading, spacing: 1) {
                    Text(t.title).font(.system(size: 12, weight: .semibold)).lineLimit(1)
                    if !t.subtitle.isEmpty { Text(t.subtitle).font(.system(size: 11)).foregroundStyle(.secondary).lineLimit(2).multilineTextAlignment(.leading) }
                }
                Spacer(minLength: 0)
                Image(systemName: "chevron.right").font(.system(size: 10, weight: .semibold)).foregroundStyle(.tertiary)
            }
            .padding(.horizontal, Tokens.space3).padding(.vertical, Tokens.space2 + 1)
            .background(RoundedRectangle(cornerRadius: Tokens.radiusLarge, style: .continuous).fill(color.opacity(0.12)))
        }
        .buttonStyle(CardStyle(ring: selected(t)))
        .accessibilityLabel("\(t.title) \(t.subtitle)")
    }

    /// 진행 중인 작업의 막대와 버튼 (FR-ARC-060).
    @ViewBuilder private var jobs: some View {
        ForEach(model.vm.tiles.flatMap { $0.jobs ?? [] }) { j in
            VStack(alignment: .leading, spacing: Tokens.space1 + 2) {
                HStack(spacing: Tokens.space1) {
                    Text(j.title).font(.system(size: 12, weight: .medium)).lineLimit(1).truncationMode(.middle)
                    Spacer()
                    ForEach(j.buttons, id: \.self) { a in
                        Button(a.label) { bridge?.invoke(a.command, argsJson: a.argsJson, origin: "panel") }
                            .controlSize(.small).fixedSize()
                            .accessibilityLabel("\(a.label), \(j.title)")
                    }
                }
                ProgressView(value: j.fraction).accessibilityLabel(j.title)
                Text(j.detail).font(.system(size: 10)).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
            }
            .padding(Tokens.space3)
            .modifier(CardSurface())
        }
    }

    /// 자동화가 한 일이 있을 때만 보인다 (FR-CMD-065).
    @ViewBuilder private var footer: some View {
        if let a = model.vm.automation, !a.isEmpty {
            Button { bridge?.invoke("context.log.show", args: [:], origin: "panel") } label: { line("bolt.fill", a) }
                .buttonStyle(.plain).padding(.horizontal, 2)
        }
    }

    private func line(_ symbol: String, _ text: String) -> some View {
        HStack(spacing: 6) {
            Image(systemName: symbol).font(.system(size: 10))
            Text(text).font(.system(size: 11)).lineLimit(1).truncationMode(.tail)
        }
        .foregroundStyle(.tertiary)
    }

    // MARK: 구성 고치기 (FR-CMD-062). 키보드로도 옮길 수 있게 버튼으로 둔다.

    @ViewBuilder private var editor: some View {
        let all = model.vm.tiles
        VStack(spacing: 0) {
            ForEach(Array(all.enumerated()), id: \.element.id) { i, t in
                if !t.id.hasPrefix("notice.") {
                    HStack(spacing: Tokens.space2 + 2) {
                        icon(t.icon, 14).foregroundStyle(.secondary).frame(width: 20)
                        Text(t.title).font(.system(size: 12)).lineLimit(1)
                        Spacer()
                        Group {
                            Button { send(["view": "panel_tile_move", "id": t.id, "before": all[i - 1].id]) } label: { Image(systemName: "chevron.up") }
                                .disabled(i == 0 || all[i - 1].id.hasPrefix("notice."))
                            Button {
                                var m: [String: Any] = ["view": "panel_tile_move", "id": t.id]
                                if i + 2 < all.count { m["before"] = all[i + 2].id }
                                send(m)
                            } label: { Image(systemName: "chevron.down") }.disabled(i + 1 >= all.count)
                            Button { send(["view": "panel_tile_remove", "id": t.id]) } label: { Image(systemName: "minus.circle.fill").foregroundStyle(.red) }
                                .accessibilityLabel("\(labels["remove_tile"] ?? ""), \(t.title)")
                        }
                        .buttonStyle(.borderless)
                    }
                    .padding(.horizontal, Tokens.space3).frame(height: 34)
                    if i + 1 < all.count { Divider().padding(.leading, 42) }
                }
            }
        }
        .modifier(CardSurface())
        if let more = model.vm.available, !more.isEmpty {
            Menu(labels["add_tile"] ?? "") {
                ForEach(more, id: \.self) { a in
                    Button(a.count > 1 ? a[1] : a[0]) { send(["view": "panel_tile_add", "id": a[0]]) }
                }
            }.fixedSize()
        }
    }
}
