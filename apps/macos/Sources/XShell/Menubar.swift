// 메뉴바 모듈의 화면: 보조 바, 항목 검색, 구역 편집기, 동의, 꾸미기 레이어 (specs/03 §7).
// 무엇을 보일지는 모두 코어가 정한다. 여기서는 그리고, 사용자의 동작을 그대로 돌려보낸다.
import AppKit
import SwiftUI
import UniformTypeIdentifiers

// ───────────── 뷰 모델 (x-viewmodel/src/menubar.rs) ─────────────

struct FrameVm: Codable, Hashable {
    var x: Int, y: Int, w: Int, h: Int

    /// 전역 왼쪽 위 원점 → AppKit(왼쪽 아래 원점).
    var appKit: NSRect {
        let h0 = NSScreen.screens.first?.frame.height ?? 0
        return NSRect(x: CGFloat(x), y: h0 - CGFloat(y + h), width: CGFloat(w), height: CGFloat(h))
    }
}

struct BarItemVm: Codable, Hashable, Identifiable {
    var id: String
    var title: String
    var appName: String
    var appId: String
    var imagePng: [UInt8]?
}

struct SecondaryBarVm: Codable { var visible: Bool; var anchor: FrameVm; var items: [BarItemVm]; var empty: String }

struct ItemSearchVm: Codable {
    var visible: Bool
    var query: String
    var placeholder: String
    var rows: [RowVm]
    var selected: Int
    var message: String
    var hint: String
}

struct EditorItemVm: Codable, Hashable, Identifiable {
    var id: String
    var title: String
    var appName: String
    var appId: String
    var imagePng: [UInt8]?
    var locked: Bool
    var note: String
}

struct EditorZoneVm: Codable, Hashable, Identifiable { var id: String; var title: String; var empty: String; var items: [EditorItemVm] }

struct EditorVm: Codable {
    var visible: Bool
    var title: String
    var state: String
    var detail: String
    /// (이름, 커맨드)
    var action: [String]?
    var zones: [EditorZoneVm]
    var editable: Bool
    var note: String
    var shortcutLabel: String
}

struct ConsentVm: Codable {
    var visible: Bool
    var kind: String
    var title: String
    var body: [String]
    var accept: String
    var decline: String
    var osSettings: String
}

struct LayerVm: Codable, Hashable {
    var display: String
    var frame: FrameVm
    var segments: [FrameVm]
    var radius: CGFloat
    var tint: [String]
    var opacity: CGFloat
    var borderColor: String
    var borderWidth: CGFloat
    var shadow: Bool
}

struct AppearanceVm: Codable { var layers: [LayerVm] }

// ───────────── 공용 ─────────────

private func itemImage(appId: String, png: [UInt8]?, size: CGFloat) -> NSImage {
    // 빈 식별자는 X 자신의 아이콘이다.
    if appId.isEmpty { return Icons.image("icon.x", size: size) ?? NSImage() }
    if let png, let img = NSImage(data: Data(png)) { return img }
    if let url = NSWorkspace.shared.urlForApplication(withBundleIdentifier: appId) {
        let img = NSWorkspace.shared.icon(forFile: url.path)
        img.size = NSSize(width: size, height: size)
        return img
    }
    return Icons.image("icon.app", size: size) ?? NSImage()
}

final class MenubarController {
    private let bridge: CoreBridge
    private lazy var bar = SecondaryBar(send: sender("menubar.bar"))
    private lazy var search = ItemSearch(send: sender("menubar.search"))
    private lazy var editor = SectionEditor(send: sender("menubar.editor"), run: run)
    private lazy var consent = ConsentWindow(send: sender("menubar.consent"), run: run)
    private let appearance = AppearanceLayers()

    init(bridge: CoreBridge) { self.bridge = bridge }

    private func sender(_ surface: String) -> ([String: Any]) -> Void {
        { [weak bridge] payload in
            bridge?.settings(["intent": "module", "module": "menubar", "surface": surface, "payload": payload])
        }
    }

    private lazy var run: (String) -> Void = { [weak bridge] id in bridge?.invoke(id, origin: "settings") }

    func route(kind: String, json: String) {
        switch kind {
        case "menubar.bar": if let vm = VM.decode(SecondaryBarVm.self, json) { bar.apply(vm) }
        case "menubar.search": if let vm = VM.decode(ItemSearchVm.self, json) { search.apply(vm) }
        case "menubar.editor": if let vm = VM.decode(EditorVm.self, json) { editor.apply(vm) }
        case "menubar.consent": if let vm = VM.decode(ConsentVm.self, json) { consent.apply(vm) }
        case "menubar.appearance": if let vm = VM.decode(AppearanceVm.self, json) { appearance.apply(vm.layers) }
        default: NSLog("X: 알 수 없는 뷰 \(kind)")
        }
    }
}

// ───────────── 보조 바 (FR-MNB-040–044) ─────────────

/// 왼쪽·오른쪽·⌥ 클릭을 구분해 알리는 항목 하나.
private final class BarItemView: NSView {
    private let vm: BarItemVm
    private let click: (String) -> Void
    private let image: NSImage
    private let label: NSString

    init(vm: BarItemVm, click: @escaping (String) -> Void) {
        self.vm = vm
        self.click = click
        image = itemImage(appId: vm.appId, png: vm.imagePng, size: 18)
        // 항목 그림이 없으면 앱 아이콘만으로는 같은 앱의 항목을 구분할 수 없어 제목을 함께 쓴다.
        label = (vm.imagePng == nil ? vm.title : "") as NSString
        super.init(frame: .zero)
        toolTip = vm.title == vm.appName ? vm.title : "\(vm.title) — \(vm.appName)"
        setAccessibilityElement(true)
        setAccessibilityRole(.button)
        setAccessibilityLabel(toolTip)
    }
    required init?(coder: NSCoder) { fatalError() }

    private var attrs: [NSAttributedString.Key: Any] {
        let p = NSMutableParagraphStyle()
        p.lineBreakMode = .byTruncatingTail
        return [.font: Tokens.typeCaption, .foregroundColor: NSColor.labelColor, .paragraphStyle: p]
    }

    private var textWidth: CGFloat { label.length == 0 ? 0 : min(ceil(label.size(withAttributes: attrs).width), 120) + Tokens.space2 }
    private var imageWidth: CGFloat { 18 * max(image.size.width / max(image.size.height, 1), 1) }

    override var intrinsicContentSize: NSSize { NSSize(width: imageWidth + textWidth + Tokens.space3, height: 26) }

    override func draw(_ r: NSRect) {
        let y = (bounds.height - 18) / 2
        image.draw(in: NSRect(x: Tokens.space3 / 2, y: y, width: imageWidth, height: 18))
        if label.length > 0 {
            let h = label.size(withAttributes: attrs).height
            label.draw(in: NSRect(x: Tokens.space3 / 2 + imageWidth + Tokens.space2, y: (bounds.height - h) / 2,
                                  width: textWidth - Tokens.space2, height: h), withAttributes: attrs)
        }
    }

    override func acceptsFirstMouse(for event: NSEvent?) -> Bool { true }
    override func mouseUp(with e: NSEvent) {
        guard bounds.contains(convert(e.locationInWindow, from: nil)) else { return }
        click(e.modifierFlags.contains(.option) ? "alt-left" : "left")
    }
    override func rightMouseUp(with e: NSEvent) { click("right") }
    override func accessibilityPerformPress() -> Bool { click("left"); return true }
    override func accessibilityPerformShowMenu() -> Bool { click("right"); return true }
}

private final class HoverView: NSVisualEffectView {
    var onHover: ((Bool) -> Void)?
    override func mouseEntered(with e: NSEvent) { onHover?(true) }
    override func mouseExited(with e: NSEvent) { onHover?(false) }
}

final class SecondaryBar {
    private let send: ([String: Any]) -> Void
    private let panel: NSPanel
    private let fx = HoverView()
    private let row = NSStackView()
    private var shown: [BarItemVm]?
    private var monitors: [Any] = []

    init(send: @escaping ([String: Any]) -> Void) {
        self.send = send
        // 비활성 패널이라 앞 앱의 포커스와 키 입력을 건드리지 않는다 (FR-MNB-044).
        panel = NSPanel(contentRect: .zero, styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: true)
        panel.level = .statusBar
        panel.becomesKeyOnlyIfNeeded = true
        panel.hidesOnDeactivate = false
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.animationBehavior = .none
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient, .ignoresCycle]
        fx.material = .menu
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = Tokens.radiusMedium
        fx.layer?.masksToBounds = true
        fx.onHover = { [weak self] on in self?.send(["action": "hover", "on": on]) }
        fx.addTrackingArea(NSTrackingArea(rect: .zero, options: [.mouseEnteredAndExited, .activeAlways, .inVisibleRect], owner: fx, userInfo: nil))
        row.spacing = 0
        row.edgeInsets = NSEdgeInsets(top: 4, left: Tokens.space2, bottom: 4, right: Tokens.space2)
        row.translatesAutoresizingMaskIntoConstraints = false
        fx.addSubview(row)
        NSLayoutConstraint.activate([
            row.leadingAnchor.constraint(equalTo: fx.leadingAnchor), row.trailingAnchor.constraint(equalTo: fx.trailingAnchor),
            row.topAnchor.constraint(equalTo: fx.topAnchor), row.bottomAnchor.constraint(equalTo: fx.bottomAnchor),
        ])
        panel.contentView = fx
    }

    func apply(_ vm: SecondaryBarVm) {
        guard vm.visible else {
            panel.orderOut(nil)
            monitors.forEach(NSEvent.removeMonitor)
            monitors = []
            return
        }
        if shown != vm.items {
            shown = vm.items
            row.arrangedSubviews.forEach { $0.removeFromSuperview() }
            for i in vm.items {
                row.addArrangedSubview(BarItemView(vm: i) { [weak self] b in self?.send(["action": "activate", "id": i.id, "button": b]) })
            }
            if vm.items.isEmpty {
                let l = NSTextField(labelWithString: vm.empty)
                l.font = Tokens.typeCaption
                l.textColor = .secondaryLabelColor
                row.addArrangedSubview(l)
            }
        }
        let bar = vm.anchor.appKit
        let size = fx.fittingSize
        let w = min(size.width, max(bar.width - Tokens.space4, 0))
        panel.setFrame(NSRect(x: bar.maxX - w - Tokens.space2, y: bar.minY - size.height - 2, width: w, height: size.height), display: true)
        panel.orderFrontRegardless()
        if monitors.isEmpty { watch() }
    }

    /// 바깥 클릭과 Esc. 전역 감시는 이벤트를 받기만 하고 막지 않는다.
    private func watch() {
        let close: (NSEvent) -> Void = { [weak self] e in
            if e.type == .keyDown && e.keyCode != 53 { return }
            self?.send(["action": "close"])
        }
        if let m = NSEvent.addGlobalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown], handler: close) { monitors.append(m) }
        if let m = NSEvent.addLocalMonitorForEvents(matching: [.leftMouseDown, .rightMouseDown, .keyDown], handler: { [weak self] e in
            if e.window !== self?.panel { close(e) }
            return e
        }) { monitors.append(m) }
    }
}

// ───────────── 항목 검색 (FR-MNB-050) ─────────────

final class ItemSearch: NSObject, NSTextFieldDelegate, NSWindowDelegate {
    private let send: ([String: Any]) -> Void
    private let panel: PalettePanel
    private let field = NSTextField()
    private let list = NSStackView()
    private let message = NSTextField(labelWithString: "")
    private let hint = NSTextField(labelWithString: "")
    private var open = false

    init(send: @escaping ([String: Any]) -> Void) {
        self.send = send
        panel = PalettePanel(contentRect: NSRect(x: 0, y: 0, width: Tokens.paletteWidth, height: 200),
                             styleMask: [.nonactivatingPanel, .borderless], backing: .buffered, defer: true)
        super.init()
        panel.level = .popUpMenu
        panel.hidesOnDeactivate = false
        panel.isOpaque = false
        panel.backgroundColor = .clear
        panel.hasShadow = true
        panel.animationBehavior = .none
        panel.collectionBehavior = [.canJoinAllSpaces, .fullScreenAuxiliary, .transient]
        panel.delegate = self
        let fx = NSVisualEffectView()
        fx.material = .popover
        fx.state = .active
        fx.wantsLayer = true
        fx.layer?.cornerRadius = Tokens.paletteRadius
        fx.layer?.masksToBounds = true
        field.isBordered = false
        field.drawsBackground = false
        field.focusRingType = .none
        field.font = Tokens.typeInput
        field.delegate = self
        for l in [message, hint] {
            l.font = Tokens.typeCaption
            l.textColor = .secondaryLabelColor
        }
        list.orientation = .vertical
        list.spacing = 0
        let all = NSStackView(views: [field, list, message, hint])
        all.orientation = .vertical
        all.alignment = .leading
        all.spacing = Tokens.space2
        all.edgeInsets = NSEdgeInsets(top: Tokens.space4, left: Tokens.space4, bottom: Tokens.space3, right: Tokens.space4)
        all.translatesAutoresizingMaskIntoConstraints = false
        fx.addSubview(all)
        NSLayoutConstraint.activate([
            all.leadingAnchor.constraint(equalTo: fx.leadingAnchor), all.trailingAnchor.constraint(equalTo: fx.trailingAnchor),
            all.topAnchor.constraint(equalTo: fx.topAnchor), all.bottomAnchor.constraint(equalTo: fx.bottomAnchor),
            fx.widthAnchor.constraint(equalToConstant: Tokens.paletteWidth),
            field.widthAnchor.constraint(equalToConstant: Tokens.paletteWidth - Tokens.space4 * 2),
            list.widthAnchor.constraint(equalTo: field.widthAnchor),
        ])
        panel.contentView = fx
    }

    func apply(_ vm: ItemSearchVm) {
        guard vm.visible else {
            open = false
            panel.orderOut(nil)
            return
        }
        // 조합 중인 글자를 덮어쓰지 않는다.
        if !open { field.stringValue = vm.query }
        field.placeholderString = vm.placeholder
        list.arrangedSubviews.forEach { $0.removeFromSuperview() }
        for (i, r) in vm.rows.enumerated() {
            let v = PaletteRowView()
            v.apply(r)
            v.selected = i == vm.selected
            list.addArrangedSubview(v)
            v.widthAnchor.constraint(equalTo: list.widthAnchor).isActive = true
            v.addGestureRecognizer(RowClick { [weak self] in self?.send(["action": "activate", "id": r.id, "button": "left"]) })
        }
        message.stringValue = vm.message
        message.isHidden = vm.message.isEmpty
        hint.stringValue = vm.hint
        let size = panel.contentView!.fittingSize
        let screen = NSScreen.screens.first { NSMouseInRect(NSEvent.mouseLocation, $0.frame, false) } ?? NSScreen.main
        let area = screen?.visibleFrame ?? .zero
        let top = open ? panel.frame.maxY : area.maxY - area.height * 0.2
        let x = open ? panel.frame.minX : area.midX - size.width / 2
        panel.setFrame(NSRect(x: x, y: top - size.height, width: size.width, height: size.height), display: true)
        if !open {
            open = true
            panel.makeKeyAndOrderFront(nil)
            panel.makeFirstResponder(field)
        }
    }

    func controlTextDidChange(_ n: Notification) { send(["action": "query", "text": field.stringValue]) }

    func control(_ c: NSControl, textView: NSTextView, doCommandBy sel: Selector) -> Bool {
        if textView.hasMarkedText() { return false }
        switch sel {
        case #selector(NSResponder.moveDown(_:)): send(["action": "move", "delta": 1])
        case #selector(NSResponder.moveUp(_:)): send(["action": "move", "delta": -1])
        case #selector(NSResponder.cancelOperation(_:)): send(["action": "close"])
        case #selector(NSResponder.insertNewline(_:)), #selector(NSResponder.insertNewlineIgnoringFieldEditor(_:)):
            let f = NSApp.currentEvent?.modifierFlags ?? []
            send(["action": "submit", "button": f.contains(.option) ? "alt-left" : f.contains(.command) ? "right" : "left"])
        default: return false
        }
        return true
    }

    func windowDidResignKey(_ n: Notification) { if open { send(["action": "close"]) } }
}

private final class RowClick: NSClickGestureRecognizer {
    private let run: () -> Void
    init(_ run: @escaping () -> Void) {
        self.run = run
        super.init(target: nil, action: nil)
        target = self
        action = #selector(fire)
    }
    required init?(coder: NSCoder) { fatalError() }
    @objc private func fire() { run() }
}

// ───────────── 구역 편집기 (FR-MNB-023, 026, 054, 056) ─────────────

final class EditorModel: ObservableObject {
    @Published var vm: EditorVm?
    /// 단축키를 입력하는 중인 항목.
    @Published var binding: String?
    @Published var chord = ""
}

private struct EditorItemView: View {
    let item: EditorItemVm
    let zone: EditorZoneVm
    let index: Int
    let vm: EditorVm
    @ObservedObject var model: EditorModel
    let send: ([String: Any]) -> Void

    var body: some View {
        HStack(spacing: Tokens.space3) {
            Image(nsImage: itemImage(appId: item.appId, png: item.imagePng, size: 18))
            VStack(alignment: .leading, spacing: 0) {
                Text(item.title).lineLimit(1)
                if item.appName != item.title { Text(item.appName).font(.caption).foregroundStyle(.secondary) }
            }
            if !item.note.isEmpty { Text(item.note).font(.caption).foregroundStyle(.secondary).lineLimit(2) }
            Spacer()
            if item.locked {
                Image(systemName: "lock.fill").foregroundStyle(.secondary).accessibilityLabel(item.note)
            } else if model.binding == item.id {
                TextField("Ctrl+Alt+V", text: $model.chord)
                    .frame(width: 140)
                    .onSubmit {
                        send(["action": "shortcut", "id": item.id, "chord": model.chord])
                        model.binding = nil
                    }
            } else {
                Button(vm.shortcutLabel) { model.chord = ""; model.binding = item.id }.controlSize(.small)
            }
        }
        .padding(.vertical, 4)
        .padding(.horizontal, Tokens.space3)
        .contentShape(Rectangle())
        .contextMenu {
            // 끌기를 쓰지 못하는 사용자를 위한 같은 동작.
            if vm.editable && !item.locked {
                ForEach(vm.zones.filter { $0.id != zone.id }) { z in
                    Button(z.title) { send(["action": "place", "id": item.id, "section": z.id, "index": z.items.count]) }
                }
            }
        }
        .modifier(Draggable(id: vm.editable && !item.locked ? item.id : nil))
        .onDrop(of: [UTType.plainText], isTargeted: nil) { place($0, zone.id, index, vm.editable, send) }
    }
}

private struct Draggable: ViewModifier {
    let id: String?
    func body(content: Content) -> some View {
        if let id { content.onDrag { NSItemProvider(object: id as NSString) } } else { content }
    }
}

private func place(_ p: [NSItemProvider], _ zone: String, _ index: Int, _ editable: Bool, _ send: @escaping ([String: Any]) -> Void) -> Bool {
    guard editable, let first = p.first else { return false }
    _ = first.loadObject(ofClass: NSString.self) { s, _ in
        guard let id = s as? String else { return }
        DispatchQueue.main.async { send(["action": "place", "id": id, "section": zone, "index": index]) }
    }
    return true
}

private struct EditorView: View {
    @ObservedObject var model: EditorModel
    let send: ([String: Any]) -> Void
    let run: (String) -> Void

    var body: some View {
        if let vm = model.vm {
            VStack(alignment: .leading, spacing: Tokens.space3) {
                HStack {
                    VStack(alignment: .leading) {
                        Text(vm.state).font(.headline)
                        if !vm.detail.isEmpty { Text(vm.detail).font(.callout).foregroundStyle(.secondary) }
                    }
                    Spacer()
                    if let a = vm.action, a.count == 2 { Button(a[0]) { run(a[1]) } }
                }
                if !vm.note.isEmpty { Text(vm.note).font(.callout).foregroundStyle(.secondary) }
                ScrollView {
                    VStack(alignment: .leading, spacing: Tokens.space4) {
                        ForEach(vm.zones) { z in
                            VStack(alignment: .leading, spacing: 4) {
                                Text(z.title).bold()
                                VStack(spacing: 0) {
                                    if z.items.isEmpty { Text(z.empty).font(.caption).foregroundStyle(.secondary).padding(Tokens.space3) }
                                    ForEach(Array(z.items.enumerated()), id: \.element.id) { i, item in
                                        EditorItemView(item: item, zone: z, index: i, vm: vm, model: model, send: send)
                                    }
                                }
                                .frame(maxWidth: .infinity, minHeight: 36)
                                .background(RoundedRectangle(cornerRadius: Tokens.radiusMedium).fill(Color.primary.opacity(0.06)))
                                .onDrop(of: [UTType.plainText], isTargeted: nil) { place($0, z.id, z.items.count, vm.editable, send) }
                            }
                        }
                    }
                }
            }
            .padding(Tokens.space6)
            .frame(minWidth: 520, minHeight: 420)
        }
    }
}

final class SectionEditor: NSObject, NSWindowDelegate {
    private let send: ([String: Any]) -> Void
    private let run: (String) -> Void
    private let model = EditorModel()
    private var window: NSWindow?

    init(send: @escaping ([String: Any]) -> Void, run: @escaping (String) -> Void) {
        self.send = send
        self.run = run
    }

    func apply(_ vm: EditorVm) {
        guard vm.visible else {
            window?.orderOut(nil)
            return
        }
        model.vm = vm
        if window == nil {
            let w = NSWindow(contentViewController: NSHostingController(rootView: EditorView(model: model, send: send, run: run)))
            w.styleMask = [.titled, .closable, .resizable]
            w.isReleasedWhenClosed = false
            w.delegate = self
            w.center()
            window = w
        }
        window?.title = vm.title
        // 항목이 바뀔 때마다 새 뷰가 온다. 이미 열려 있으면 앞으로 꺼내지 않는다.
        if window?.isVisible == false {
            window?.makeKeyAndOrderFront(nil)
            NSApp.activate(ignoringOtherApps: true)
        }
    }

    func windowWillClose(_ n: Notification) { send(["action": "close"]) }
}

// ───────────── 동의 (FR-MNB-013, 084) ─────────────

final class ConsentWindow {
    private let send: ([String: Any]) -> Void
    private let run: (String) -> Void
    private var alert: NSAlert?

    init(send: @escaping ([String: Any]) -> Void, run: @escaping (String) -> Void) {
        self.send = send
        self.run = run
    }

    func apply(_ vm: ConsentVm) {
        guard vm.visible, alert == nil else { return }
        let a = NSAlert()
        a.messageText = vm.title
        a.informativeText = vm.body.joined(separator: "\n\n")
        a.addButton(withTitle: vm.accept)
        a.addButton(withTitle: vm.decline).keyEquivalent = "\u{1b}"
        a.addButton(withTitle: vm.osSettings)
        // 무심코 Return을 눌러 켜지지 않게 한다.
        a.buttons[0].keyEquivalent = ""
        alert = a
        // 코어 콜백 처리 중에 모달을 돌리지 않는다.
        DispatchQueue.main.async { [self] in
            NSApp.activate(ignoringOtherApps: true)
            let r = a.runModal()
            alert = nil
            send(["action": "consent", "kind": vm.kind, "accept": r == .alertFirstButtonReturn])
            if r == .alertThirdButtonReturn { run("menubar.system.open-settings") }
        }
    }
}

// ───────────── 꾸미기 레이어 (FR-MNB-060–063) ─────────────

private extension NSColor {
    convenience init(hex: String) {
        let v = UInt32(hex.trimmingCharacters(in: CharacterSet(charactersIn: "#")), radix: 16) ?? 0
        self.init(srgbRed: CGFloat(v >> 16 & 255) / 255, green: CGFloat(v >> 8 & 255) / 255, blue: CGFloat(v & 255) / 255, alpha: 1)
    }
}

private final class LayerView: NSView {
    var vm: LayerVm? { didSet { needsDisplay = true } }

    override func draw(_ r: NSRect) {
        guard let vm else { return }
        let colors = vm.tint.map { NSColor(hex: $0).withAlphaComponent(vm.opacity) }
        for s in vm.segments {
            let inset = vm.borderWidth / 2
            let local = NSRect(x: CGFloat(s.x - vm.frame.x), y: bounds.height - CGFloat(s.y - vm.frame.y + s.h), width: CGFloat(s.w), height: CGFloat(s.h))
                .insetBy(dx: inset, dy: inset)
            let path = NSBezierPath(roundedRect: local, xRadius: vm.radius, yRadius: vm.radius)
            NSGraphicsContext.saveGraphicsState()
            if vm.shadow {
                let sh = NSShadow()
                sh.shadowBlurRadius = 4
                sh.shadowOffset = NSSize(width: 0, height: -1)
                sh.shadowColor = NSColor.black.withAlphaComponent(0.35)
                sh.set()
            }
            if colors.count == 2, let g = NSGradient(starting: colors[0], ending: colors[1]) {
                g.draw(in: path, angle: 0)
            } else {
                (colors.first ?? .clear).setFill()
                path.fill()
            }
            NSGraphicsContext.restoreGraphicsState()
            if vm.borderWidth > 0 {
                NSColor(hex: vm.borderColor).setStroke()
                path.lineWidth = vm.borderWidth
                path.stroke()
            }
        }
    }
}

final class AppearanceLayers {
    private var windows: [String: (NSWindow, LayerView)] = [:]

    func apply(_ layers: [LayerVm]) {
        let ids = Set(layers.map { $0.display })
        for (id, (w, _)) in windows where !ids.contains(id) {
            w.orderOut(nil)
            windows[id] = nil
        }
        for l in layers {
            let (w, v) = windows[l.display] ?? make()
            windows[l.display] = (w, v)
            v.vm = l
            w.setFrame(l.frame.appKit, display: true)
            w.orderFrontRegardless()
        }
    }

    private func make() -> (NSWindow, LayerView) {
        let w = NSWindow(contentRect: .zero, styleMask: .borderless, backing: .buffered, defer: true)
        // 메뉴바 바로 아래에 깔고 클릭은 언제나 통과시킨다 (FR-MNB-063).
        w.level = NSWindow.Level(rawValue: NSWindow.Level.mainMenu.rawValue - 1)
        w.ignoresMouseEvents = true
        w.isOpaque = false
        w.backgroundColor = .clear
        w.hasShadow = false
        w.isReleasedWhenClosed = false
        w.animationBehavior = .none
        w.setAccessibilityElement(false)
        // 전체 화면 공간에는 들어가지 않는다.
        w.collectionBehavior = [.canJoinAllSpaces, .stationary, .ignoresCycle, .fullScreenNone]
        let v = LayerView()
        w.contentView = v
        return (w, v)
    }
}
