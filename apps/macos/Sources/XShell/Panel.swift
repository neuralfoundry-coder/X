// X 패널 (specs/10 §4.7, 06). 타일은 커맨드에 연결된다.
import AppKit
import SwiftUI

final class PanelModel: ObservableObject {
    @Published var vm = PanelVm(visible: false, tiles: [], recent: [])
    /// 패널 안에 펼친 시트.
    @Published var sheet: SheetModel?
    @Published var menus: [String: MenuVm] = [:]
    /// 방향키로 고른 타일.
    @Published var focused: Int?
    /// 타일 구성을 고치는 중.
    @Published var editing = false
}

private struct TileSpan: LayoutValueKey { static let defaultValue = (cols: 1, rows: 1) }

private extension View {
    func tileSpan(cols: Int, rows: Int) -> some View { layoutValue(key: TileSpan.self, value: (cols, rows)) }
}

/// 1×1, 2×1, 2×2 타일을 왼쪽 위부터 빈칸에 채운다 (FR-CMD-061).
struct TileGrid: Layout {
    let columns: Int
    let gap: CGFloat
    let rowHeight: CGFloat

    private func place(_ subviews: Subviews) -> (cells: [(col: Int, row: Int, cols: Int, rows: Int)], rows: Int) {
        var used = Set<Int>()
        var cells: [(col: Int, row: Int, cols: Int, rows: Int)] = []
        var bottom = 0
        for v in subviews {
            let span = v[TileSpan.self]
            let (w, h) = (min(max(span.cols, 1), columns), max(span.rows, 1))
            var at = 0
            while true {
                let (r, c) = (at / columns, at % columns)
                let need = (r..<r + h).flatMap { y in (c..<c + w).map { y * columns + $0 } }
                if c + w <= columns, used.isDisjoint(with: need) {
                    used.formUnion(need)
                    cells.append((c, r, w, h))
                    bottom = max(bottom, r + h)
                    break
                }
                at += 1
            }
        }
        return (cells, bottom)
    }

    func sizeThatFits(proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) -> CGSize {
        let rows = CGFloat(place(subviews).rows)
        return CGSize(width: proposal.width ?? Tokens.panelWidth, height: max(rows * (rowHeight + gap) - gap, 0))
    }

    func placeSubviews(in bounds: CGRect, proposal: ProposedViewSize, subviews: Subviews, cache: inout ()) {
        let unit = (bounds.width - gap * CGFloat(columns - 1)) / CGFloat(columns)
        for (v, c) in zip(subviews, place(subviews).cells) {
            let size = ProposedViewSize(width: unit * CGFloat(c.cols) + gap * CGFloat(c.cols - 1),
                                        height: rowHeight * CGFloat(c.rows) + gap * CGFloat(c.rows - 1))
            v.place(at: CGPoint(x: bounds.minX + CGFloat(c.col) * (unit + gap), y: bounds.minY + CGFloat(c.row) * (rowHeight + gap)), proposal: size)
        }
    }
}

struct PanelView: View {
    static let columns = 3
    @ObservedObject var model: PanelModel
    weak var bridge: CoreBridge?
    @StateObject private var search = TextDraft()
    let run: (TileVm) -> Void
    let settings: () -> Void
    let pick: (MenuItemVm) -> Void
    let sheetIntent: (SheetVm, String, String) -> Void
    let drop: ([String]) -> Void

    var body: some View {
        if let sheet = model.sheet {
            SheetView(model: sheet, embedded: true, send: sheetIntent)
        } else {
            tiles
        }
    }

    private var labels: [String: String] { model.vm.labels ?? [:] }

    private var tiles: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            HStack {
                TextField(model.vm.placeholder ?? "", text: $search.text)
                    .textFieldStyle(.roundedBorder)
                    .onSubmit { if let r = model.vm.results?.first(where: { $0.disabledReason == nil }) { send(["view": "panel_run", "command": r.id]) } }
                    .onChange(of: search.text) { _, v in if v != model.vm.query { send(["view": "panel_search", "text": v]) } }
                    // 패널을 다시 열면 검색란을 비운다.
                    .onChange(of: model.vm.visible) { _, _ in search.text = model.vm.query ?? "" }
                Button { model.editing.toggle() } label: { Image(systemName: model.editing ? "checkmark" : "square.grid.2x2") }
                    .buttonStyle(.borderless).help(editLabel).accessibilityLabel(editLabel)
                Button(action: settings) { Image(systemName: "gearshape") }
                    .buttonStyle(.borderless).help(labels["settings"] ?? "").accessibilityLabel(labels["settings"] ?? "")
            }
            if model.vm.query?.isEmpty == false { results } else { grid }
            if let a = model.vm.automation, !a.isEmpty {
                Divider()
                Button { bridge?.invoke("context.log.show", args: [:], origin: "panel") } label: {
                    Label(a, systemImage: "bolt").font(.caption).lineLimit(1)
                }.buttonStyle(.plain)
            }
            if !model.vm.recent.isEmpty {
                Divider()
                ForEach(model.vm.recent, id: \.self) { Text($0).font(.caption).foregroundStyle(.secondary) }
            }
        }
        .padding(Tokens.space4)
        .frame(width: Tokens.panelWidth)
    }

    private var editLabel: String { (model.editing ? labels["done"] : labels["edit_tiles"]) ?? "" }
    private func send(_ intent: [String: Any]) { bridge?.settings(intent) }

    /// 커맨드 검색 결과 (FR-CMD-063).
    @ViewBuilder private var results: some View {
        if let e = model.vm.empty { Text(e).foregroundStyle(.secondary) }
        ForEach(model.vm.results ?? []) { r in
            Button { send(["view": "panel_run", "command": r.id]) } label: {
                HStack {
                    Image(nsImage: Icons.image(r.icon, size: 18) ?? NSImage())
                    VStack(alignment: .leading) {
                        Text(r.title).lineLimit(1)
                        if let d = r.disabledReason { Text(d).font(.caption).foregroundStyle(.secondary) }
                    }
                    Spacer()
                    Text(r.shortcut).font(.caption.monospaced()).foregroundStyle(.secondary)
                }
            }
            .buttonStyle(.plain)
        }
    }

    @ViewBuilder private var grid: some View {
            TileGrid(columns: PanelView.columns, gap: Tokens.panelTileGap, rowHeight: Tokens.panelTileSize) {
                ForEach(Array(model.vm.tiles.enumerated()), id: \.element.id) { i, t in
                    Button { run(t) } label: {
                        VStack(spacing: 4) {
                            Image(nsImage: Icons.image(t.icon, size: 22) ?? NSImage())
                            Text(t.title).font(.caption).lineLimit(1)
                            if !t.subtitle.isEmpty { Text(t.subtitle).font(.caption2).foregroundStyle(.secondary).lineLimit(2).multilineTextAlignment(.center) }
                        }
                        .frame(maxWidth: .infinity, maxHeight: .infinity)
                        .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium).fill(fill(t.state)))
                        .overlay(RoundedRectangle(cornerRadius: Tokens.radiusMedium)
                            .stroke(Color.accentColor, lineWidth: model.focused == i || model.vm.focusTile == t.id ? 2 : 0))
                        .overlay(alignment: .bottomTrailing) {
                            // 누르면 상세가 열리는 타일 (FR-CMD-061).
                            if t.detail == true, !model.editing {
                                Image(systemName: "chevron.right").font(.caption2).foregroundStyle(.secondary)
                                    .padding(Tokens.space1).accessibilityHidden(true)
                            }
                        }
                        .opacity(t.state == "unavailable" ? 0.6 : 1)
                    }
                    .buttonStyle(.plain)
                    .modifier(FileDrop(enabled: t.id == "archive" && !model.editing, drop: drop))
                    .disabled(t.state == "unavailable" || model.editing)
                    .help(t.subtitle)
                    .accessibilityLabel("\(t.title) \(t.subtitle)")
                    .overlay(alignment: .topTrailing) { if model.editing, !t.id.hasPrefix("notice.") { editor(i, t) } }
                    .tileSpan(cols: Int(t.cols), rows: Int(t.rows))
                }
            }
            if model.editing, let more = model.vm.available, !more.isEmpty {
                Menu(labels["add_tile"] ?? "") {
                    ForEach(more, id: \.self) { a in
                        Button(a.count > 1 ? a[1] : a[0]) { send(["view": "panel_tile_add", "id": a[0]]) }
                    }
                }.fixedSize()
            }
            tileMenus
            tileJobs
    }

    /// 진행 중인 작업의 막대와 버튼 (FR-ARC-060).
    @ViewBuilder private var tileJobs: some View {
        ForEach(model.vm.tiles.flatMap { $0.jobs ?? [] }) { j in
            VStack(alignment: .leading, spacing: Tokens.space1) {
                HStack(spacing: Tokens.space1) {
                    Text(j.title).font(.caption).lineLimit(1).truncationMode(.middle)
                    Spacer()
                    ForEach(j.buttons, id: \.self) { a in
                        Button(a.label) { bridge?.invoke(a.command, argsJson: a.argsJson, origin: "panel") }
                            .controlSize(.small).fixedSize()
                            .accessibilityLabel("\(a.label), \(j.title)")
                    }
                }
                ProgressView(value: j.fraction).accessibilityLabel(j.title)
                Text(j.detail).font(.caption2).foregroundStyle(.secondary).lineLimit(1).truncationMode(.middle)
            }
        }
    }

    /// 타일 구성 편집 (FR-CMD-062). 키보드로도 옮길 수 있게 버튼으로 둔다.
    private func editor(_ i: Int, _ t: TileVm) -> some View {
        let all = model.vm.tiles
        return HStack(spacing: 2) {
            Button { send(["view": "panel_tile_move", "id": t.id, "before": all[i - 1].id]) } label: { Image(systemName: "chevron.left") }
                .disabled(i == 0 || all[i - 1].id.hasPrefix("notice."))
            Button {
                var m: [String: Any] = ["view": "panel_tile_move", "id": t.id]
                if i + 2 < all.count { m["before"] = all[i + 2].id }
                send(m)
            } label: { Image(systemName: "chevron.right") }.disabled(i + 1 >= all.count)
            Button { send(["view": "panel_tile_remove", "id": t.id]) } label: { Image(systemName: "minus.circle.fill") }
                .accessibilityLabel("\(labels["remove_tile"] ?? ""), \(t.title)")
        }
        .buttonStyle(.borderless)
        .controlSize(.small)
        .padding(2)
    }

    @ViewBuilder private var tileMenus: some View {
            ForEach(model.vm.tiles.filter { model.menus[$0.id]?.onTile == true }) { t in
                VStack(alignment: .leading, spacing: Tokens.space1) {
                    Text(t.title).font(.caption).foregroundStyle(.secondary)
                    HStack(spacing: Tokens.space1) {
                        ForEach(model.menus[t.id]?.items ?? [], id: \.self) { a in
                            Button(a.label) { pick(a) }.controlSize(.small).lineLimit(1).fixedSize()
                        }
                    }
                }
            }
    }

    private func fill(_ state: String) -> Color {
        switch state {
        case "on": return Color.accentColor.opacity(0.25)
        case "attention": return Color(nsColor: Tokens.colorStatusWarning).opacity(0.25)
        default: return Color.primary.opacity(0.06)
        }
    }
}

final class PanelController: NSObject, NSPopoverDelegate, NSWindowDelegate {
    private let bridge: CoreBridge
    private let popover = NSPopover()
    private let model = PanelModel()
    private var keys: Any?
    /// 붙일 아이콘이 없을 때 쓰는 작은 창 (FR-CMD-066).
    private var window: NSWindow?
    private let content: NSHostingController<PanelView>

    init(bridge: CoreBridge) {
        self.bridge = bridge
        content = NSHostingController(rootView: PanelView(model: model, bridge: bridge, run: { [weak bridge] t in
            bridge?.invoke(t.command, argsJson: t.argsJson, origin: "panel")
        }, settings: { [weak bridge] in bridge?.invoke("settings.window.open", origin: "panel") }, pick: { [weak bridge] a in
            bridge?.invoke(a.command, argsJson: a.argsJson, origin: "panel")
        }, sheetIntent: { [weak bridge] vm, id, value in
            bridge?.sheet(vm, id: id, value: value)
        }, drop: { [weak bridge] paths in bridge.map { ArchiveController.drop(paths, bridge: $0) } }))
        super.init()
        popover.behavior = .transient
        popover.animates = false
        popover.delegate = self
        popover.contentViewController = content
        NotificationCenter.default.addObserver(self, selector: #selector(resized(_:)), name: NSWindow.didResizeNotification, object: nil)
    }

    /// 떠 있는 동안 내용이 커지거나 줄면 다시 아이콘 바로 아래에 붙인다.
    @objc private func resized(_ n: Notification) {
        guard popover.isShown, n.object as? NSWindow === content.view.window else { return }
        DispatchQueue.main.async { [weak self] in
            guard let self, self.popover.isShown else { return }
            self.popover.positioningRect = self.popover.positioningRect
        }
    }

    var isShown: Bool { popover.isShown || window?.isVisible == true }
    func apply(_ vm: MenuVm) { model.menus[vm.target] = vm }
    func show(sheet: SheetModel?) { model.sheet = sheet }
    var sheetId: String? { model.sheet?.vm.id }

    /// 방향키로 타일을 옮기고 Return·Space로 실행한다. 시트나 글자 칸에서는 끼어들지 않는다.
    private func key(_ e: NSEvent) -> NSEvent? {
        let n = model.vm.tiles.count
        guard isShown, e.window == content.view.window, model.sheet == nil, !model.editing, n > 0,
              !(e.window?.firstResponder is NSText) || (model.vm.query ?? "").isEmpty && e.keyCode == 125 else { return e }
        let step: Int
        switch e.keyCode {
        case 123: step = -1
        case 124: step = 1
        case 125: step = PanelView.columns
        case 126: step = -PanelView.columns
        case 36, 49:
            guard let i = model.focused, i < n, model.vm.tiles[i].state != "unavailable" else { return e }
            let t = model.vm.tiles[i]
            bridge.invoke(t.command, argsJson: t.argsJson, origin: "panel")
            return nil
        default: return e
        }
        if let i = model.focused {
            if (0..<n).contains(i + step) { model.focused = i + step }
        } else {
            // 검색란에서 내려오면 글자 입력을 끝낸다.
            e.window?.makeFirstResponder(nil)
            model.focused = 0
        }
        return nil
    }

    func apply(_ vm: PanelVm, anchor: NSView?) {
        model.vm = vm
        if vm.visible, !isShown {
            if vm.asWindow == true || anchor == nil {
                showWindow()
            } else if let a = anchor {
                if popover.contentViewController == nil { popover.contentViewController = content }
                // 이전 크기로 뜬 뒤 내용이 커지면 팝오버가 위로 자라 화면 밖으로 나간다. 크기를 먼저 정한다.
                content.sizingOptions = [.preferredContentSize]
                content.view.layoutSubtreeIfNeeded()
                popover.contentSize = content.sizeThatFits(in: NSSize(width: 10_000, height: 10_000))
                popover.show(relativeTo: a.bounds, of: a, preferredEdge: .minY)
            }
            NSApp.activate(ignoringOtherApps: true)
            if keys == nil {
                keys = NSEvent.addLocalMonitorForEvents(matching: .keyDown) { [weak self] e in self.map { $0.key(e) } ?? e }
            }
        } else if !vm.visible {
            if popover.isShown { popover.performClose(nil) }
            if window?.isVisible == true { window?.close() }
        }
    }

    private func showWindow() {
        // 같은 화면을 옮겨 쓴다. 뷰 컨트롤러는 한 곳에만 붙을 수 있다.
        popover.contentViewController = nil
        content.sizingOptions = [.preferredContentSize]
        let w = window ?? NSWindow(contentRect: .zero, styleMask: [.titled, .closable, .fullSizeContentView], backing: .buffered, defer: false)
        window = w
        w.isReleasedWhenClosed = false
        w.titleVisibility = .hidden
        w.titlebarAppearsTransparent = true
        w.delegate = self
        w.contentViewController = content
        w.center()
        w.makeKeyAndOrderFront(nil)
    }

    func popoverDidClose(_ n: Notification) { closed() }

    func windowWillClose(_ n: Notification) {
        window?.contentViewController = nil
        closed()
    }

    private func closed() {
        if let k = keys { NSEvent.removeMonitor(k) }
        keys = nil
        model.focused = nil
        model.sheet = nil
        model.editing = false
        bridge.panel(visible: false)
    }
}
