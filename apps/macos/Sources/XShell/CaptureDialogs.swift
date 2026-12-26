// 캡처의 보통 창: 권한 안내 (FR-CAP-094), QR 결과 (FR-CAP-067), 기록 (FR-CAP-075–080).
import AppKit
import SwiftUI

final class CaptureDialogs: NSObject, NSWindowDelegate {
    private let bridge: CoreBridge
    private var ask: NSWindow?
    private var qr: NSWindow?
    private var list: NSWindow?
    private let model = CaptureHistoryModel()

    init(bridge: CoreBridge) { self.bridge = bridge }

    private func open<V: View>(_ title: String, _ view: V, resizable: Bool = false) -> NSWindow {
        let w = NSWindow(contentViewController: NSHostingController(rootView: view))
        w.title = title
        w.styleMask = resizable ? [.titled, .closable, .resizable] : [.titled, .closable]
        w.isReleasedWhenClosed = false
        w.delegate = self
        w.center()
        w.makeKeyAndOrderFront(nil)
        NSApp.activate(ignoringOtherApps: true)
        return w
    }

    private func drop(_ w: inout NSWindow?) { w?.delegate = nil; w?.close(); w = nil }

    func permission(_ vm: PermissionVm) {
        drop(&ask)
        guard vm.visible else { return }
        ask = open(vm.title, MessageView(title: vm.title, text: vm.body, mono: false, buttons: vm.buttons) { [weak self] id in
            self?.bridge.capture("permission", ["id": id])
        })
        // 커맨드가 답을 기다린다. 다른 창에 가려지면 멈춘 것처럼 보인다.
        ask?.level = .floating
    }

    func code(_ vm: CodeVm) {
        drop(&qr)
        guard vm.visible else { return }
        qr = open("", MessageView(title: "", text: vm.text, mono: true, buttons: vm.buttons) { [weak self] id in
            self?.bridge.capture("code", ["id": id])
        })
    }

    func history(_ vm: HistoryVm) {
        guard vm.visible else { model.vm = nil; model.images = [:]; return drop(&list) }
        model.apply(vm)
        if list == nil {
            model.query = vm.query
            list = open(vm.title, CaptureHistoryView(model: model) { [weak self] in self?.bridge.capture("history", $0) }, resizable: true)
        } else if !(list?.isKeyWindow ?? false) {
            list?.orderFront(nil)
        }
    }

    func windowShouldClose(_ w: NSWindow) -> Bool {
        if w === ask { bridge.capture("permission", ["id": "cancel"]) }
        if w === qr { bridge.capture("code", ["id": "close"]) }
        if w === list { bridge.capture("history", ["action": "close"]) }
        return false
    }
}

private struct MessageView: View {
    let title: String
    let text: String
    let mono: Bool
    let buttons: [ButtonVm]
    let act: (String) -> Void
    var body: some View {
        VStack(alignment: .leading, spacing: Tokens.space3) {
            if !title.isEmpty { Text(title).font(.headline) }
            Text(text).font(mono ? .body.monospaced() : .body).textSelection(.enabled).fixedSize(horizontal: false, vertical: true)
            HStack {
                Spacer()
                ForEach(buttons) { b in Button(b.label) { act(b.id) }.disabled(b.disabled != nil).help(b.disabled ?? "") }
            }
        }
        .padding(Tokens.space6)
        .frame(width: Tokens.captureDialogWidth)
        .onExitCommand { act(mono ? "close" : "cancel") }
    }
}

final class CaptureHistoryModel: ObservableObject {
    @Published var vm: HistoryVm?
    @Published var query = ""
    var images: [UInt64: NSImage] = [:]

    func apply(_ v: HistoryVm) {
        var next: [UInt64: NSImage] = [:]
        for r in v.items.compactMap(\.image) {
            next[r.id] = images[r.id] ?? Frames.image(r).map { NSImage(cgImage: $0, size: CGSize(width: Int(r.w), height: Int(r.h))) }
        }
        images = next
        vm = v
    }
}

private struct CaptureHistoryView: View {
    @ObservedObject var model: CaptureHistoryModel
    let send: ([String: Any]) -> Void

    private func filter(_ action: String, _ options: [[String]], _ now: String) -> some View {
        Picker("", selection: Binding(get: { now }, set: { send(["action": action, "value": $0]) })) {
            ForEach(options.filter { $0.count == 2 }, id: \.self) { Text($0[1]).tag($0[0]) }
        }
        .labelsHidden()
        .fixedSize()
    }

    var body: some View {
        if let vm = model.vm {
            VStack(spacing: Tokens.space2) {
                HStack {
                    TextField(vm.placeholder, text: Binding(get: { model.query }, set: { model.query = $0; send(["action": "query", "value": $0]) }))
                        .textFieldStyle(.roundedBorder)
                    filter("app", vm.apps, vm.app)
                    filter("mode", vm.modes, vm.mode)
                    filter("date", vm.dates, vm.date)
                }
                if let m = vm.message { Spacer(); Text(m).foregroundStyle(.secondary); Spacer() }
                ScrollView {
                    LazyVGrid(columns: [GridItem(.adaptive(minimum: Tokens.captureThumbWidth), spacing: Tokens.space3)], spacing: Tokens.space3) {
                        ForEach(vm.items) { i in card(i) }
                    }
                    if vm.more { Color.clear.frame(height: 1).onAppear { send(["action": "more"]) }.id(vm.items.count) }
                }
            }
            .padding(Tokens.space3)
            .frame(minWidth: Tokens.captureEditorWidth / 2, idealWidth: Tokens.captureEditorWidth, minHeight: Tokens.captureEditorHeight / 2, idealHeight: Tokens.captureEditorHeight)
        }
    }

    private func card(_ i: HistoryItemVm) -> some View {
        VStack(alignment: .leading, spacing: 2) {
            ZStack(alignment: .topTrailing) {
                Image(nsImage: i.image.flatMap { model.images[$0.id] } ?? NSImage())
                    .resizable().scaledToFit()
                    .frame(maxWidth: .infinity).frame(height: Tokens.captureThumbMaxHeight / 1.5)
                    .background(RoundedRectangle(cornerRadius: Tokens.radiusSmall).fill(Color.primary.opacity(0.06)))
                if i.kept { Image(nsImage: Icons.image("icon.capture.keep") ?? NSImage()).padding(4) }
            }
            Text(i.title).font(.caption).lineLimit(1)
            Text(i.subtitle).font(.caption2).foregroundStyle(.secondary).lineLimit(1)
        }
        .contentShape(Rectangle())
        .onTapGesture(count: 2) { send(["id": i.id, "action": i.menu.first?.id ?? "annotate"]) }
        .contextMenu {
            ForEach(i.menu) { b in Button(b.label) { send(["id": i.id, "action": b.id]) }.disabled(b.disabled != nil) }
        }
        .accessibilityElement(children: .combine)
        .accessibilityActions {
            ForEach(i.menu) { b in Button(b.label) { send(["id": i.id, "action": b.id]) } }
        }
    }
}
