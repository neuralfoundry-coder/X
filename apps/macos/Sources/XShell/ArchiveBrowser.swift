// 압축 파일 탐색 창 (specs/04 §7, FR-ARC-030–036).
// 코어는 보이는 근처의 행만 보낸다. 표를 움직이면 필요한 범위를 다시 달라고 한다.
import AppKit
import UniformTypeIdentifiers

final class ArchiveBrowsers {
    private let bridge: CoreBridge
    private var open: [UInt64: BrowserWindow] = [:]
    private var promises: [UInt64: (Error?) -> Void] = [:]
    private var nextToken: UInt64 = 1

    init(bridge: CoreBridge) { self.bridge = bridge }

    func apply(_ vm: BrowserVm) {
        if !vm.visible {
            open.removeValue(forKey: vm.id)?.dismiss()
        } else if let w = open[vm.id] {
            w.apply(vm)
        } else {
            let w = BrowserWindow(id: vm.id, owner: self) { [bridge] i in bridge.moduleIntent("archive", surface: "browser", json: VM.json(i)) }
            open[vm.id] = w
            w.apply(vm)
            w.show()
        }
    }

    func promise(_ done: @escaping (Error?) -> Void) -> UInt64 {
        nextToken += 1
        promises[nextToken] = done
        return nextToken
    }

    func finished(_ vm: PromiseVm) {
        promises.removeValue(forKey: vm.token)?(vm.ok ? nil : CocoaError(.fileWriteUnknown))
    }
}

/// 메뉴 막대가 없는 앱이라 ⌘F를 창이 직접 받는다.
private final class SearchableWindow: NSWindow {
    var onFind: (() -> Void)?
    override func performKeyEquivalent(with e: NSEvent) -> Bool {
        if e.modifierFlags.intersection(.deviceIndependentFlagsMask) == .command, e.keyCode == 3 {
            onFind?()
            return true
        }
        return sendEditingKey(e) || super.performKeyEquivalent(with: e)
    }
}

private final class EntryTable: NSTableView {
    var onKey: ((NSEvent) -> Bool)?
    override func keyDown(with e: NSEvent) { if onKey?(e) != true { super.keyDown(with: e) } }
}

private final class BrowserWindow: NSObject, NSWindowDelegate, NSTableViewDataSource, NSTableViewDelegate, NSSearchFieldDelegate, NSFilePromiseProviderDelegate {
    private let id: UInt64
    private weak var owner: ArchiveBrowsers?
    private let post: ([String: Any]) -> Void
    private var vm: BrowserVm?
    /// 지금까지 받은 행의 경로. 스크롤로 범위를 벗어난 선택을 잃지 않으려고 둔다.
    private var paths: [Int: String] = [:]
    private var selected: Set<String> = []
    private var applying = false
    private var askedOffset: Int?

    private let window = SearchableWindow(contentRect: NSRect(x: 0, y: 0, width: Tokens.archiveBrowserWidth, height: Tokens.archiveBrowserHeight),
                                  styleMask: [.titled, .closable, .resizable, .miniaturizable], backing: .buffered, defer: false)
    private let table = EntryTable()
    private let scroll = NSScrollView()
    private let search = NSSearchField()
    private let extract = NSButton(title: "", target: nil, action: nil)
    private let extractAll = NSButton(title: "", target: nil, action: nil)
    private let notice = NSTextField(wrappingLabelWithString: "")
    private let status = NSTextField(labelWithString: "")
    private let encodingLabel = NSTextField(labelWithString: "")
    private let encoding = NSPopUpButton()
    private let previewBox = NSStackView()
    private let previewTitle = NSTextField(labelWithString: "")
    private let previewNote = NSTextField(wrappingLabelWithString: "")
    private let previewImage = NSImageView()
    private let previewScroll = NSTextView.scrollableTextView()

    init(id: UInt64, owner: ArchiveBrowsers, post: @escaping ([String: Any]) -> Void) {
        self.id = id
        self.owner = owner
        self.post = post
        super.init()
        build()
    }

    private func send(_ name: String, _ extra: [String: Any] = [:]) {
        post(extra.merging(["id": id, "intent": name]) { a, _ in a })
    }

    private func build() {
        window.isReleasedWhenClosed = false
        window.delegate = self
        window.onFind = { [weak self] in self.map { _ = $0.window.makeFirstResponder($0.search) } }
        search.delegate = self
        extract.target = self
        extract.action = #selector(extractSelected)
        extractAll.target = self
        extractAll.action = #selector(extractEverything)
        encoding.target = self
        encoding.action = #selector(pickEncoding)

        table.dataSource = self
        table.delegate = self
        table.allowsMultipleSelection = true
        table.rowHeight = Tokens.archiveBrowserRowHeight
        table.style = .fullWidth
        table.target = self
        table.doubleAction = #selector(openRow)
        table.setDraggingSourceOperationMask(.copy, forLocal: false)
        table.onKey = { [weak self] e in self?.key(e) ?? false }
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        scroll.contentView.postsBoundsChangedNotifications = true
        NotificationCenter.default.addObserver(self, selector: #selector(scrolled), name: NSView.boundsDidChangeNotification, object: scroll.contentView)

        previewTitle.font = .boldSystemFont(ofSize: NSFont.systemFontSize)
        previewTitle.lineBreakMode = .byTruncatingMiddle
        previewNote.textColor = .secondaryLabelColor
        previewImage.imageScaling = .scaleProportionallyDown
        (previewScroll.documentView as? NSTextView)?.isEditable = false
        (previewScroll.documentView as? NSTextView)?.font = Tokens.typeMono
        previewBox.orientation = .vertical
        previewBox.alignment = .leading
        previewBox.setViews([previewTitle, previewNote, previewImage, previewScroll], in: .top)
        previewBox.isHidden = true

        notice.textColor = Tokens.colorStatusWarning
        status.textColor = .secondaryLabelColor
        status.lineBreakMode = .byTruncatingTail
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let top = NSStackView(views: [search, extract, extractAll])
        let middle = NSStackView(views: [scroll, previewBox])
        middle.alignment = .top
        let spacer = NSView()
        spacer.setContentHuggingPriority(.init(1), for: .horizontal)
        let bottom = NSStackView(views: [status, spacer, encodingLabel, encoding])
        let all = NSStackView(views: [top, notice, middle, bottom])
        all.orientation = .vertical
        all.spacing = Tokens.space2
        all.edgeInsets = NSEdgeInsets(top: Tokens.space3, left: Tokens.space3, bottom: Tokens.space2, right: Tokens.space3)
        window.contentView = all
        NSLayoutConstraint.activate([
            top.widthAnchor.constraint(equalTo: all.widthAnchor, constant: -2 * Tokens.space3),
            middle.widthAnchor.constraint(equalTo: top.widthAnchor),
            bottom.widthAnchor.constraint(equalTo: top.widthAnchor),
            scroll.heightAnchor.constraint(equalTo: middle.heightAnchor),
            previewBox.heightAnchor.constraint(equalTo: middle.heightAnchor),
            previewBox.widthAnchor.constraint(equalToConstant: Tokens.archivePreviewWidth),
            previewImage.widthAnchor.constraint(lessThanOrEqualTo: previewBox.widthAnchor),
            previewScroll.widthAnchor.constraint(equalTo: previewBox.widthAnchor),
        ])
        middle.setContentHuggingPriority(.init(1), for: .vertical)
        scroll.setContentHuggingPriority(.init(1), for: .horizontal)
    }

    func show() {
        window.center()
        NSApp.activate(ignoringOtherApps: true)
        window.makeKeyAndOrderFront(nil)
        window.makeFirstResponder(table)
    }

    func dismiss() {
        window.delegate = nil
        window.close()
    }

    func windowShouldClose(_ sender: NSWindow) -> Bool {
        send("close")
        return false
    }

    // MARK: 뷰 모델 반영

    func apply(_ next: BrowserVm) {
        applying = true
        defer { applying = false }
        let old = vm
        vm = next
        askedOffset = nil
        window.title = next.title
        notice.stringValue = next.notice
        notice.isHidden = next.notice.isEmpty
        search.placeholderString = next.searchLabel
        // 입력하는 동안에는 늦게 온 글자로 덮지 않는다.
        if search.currentEditor() == nil { search.stringValue = next.search }
        extractAll.title = next.extractAll
        extract.title = next.extractSelected
        status.stringValue = next.status
        if old?.columns != next.columns { buildColumns(next.columns) }
        for c in table.tableColumns {
            let sorted = c.identifier.rawValue == next.sort
            table.setIndicatorImage(sorted ? NSImage(named: next.descending ? "NSDescendingSortIndicator" : "NSAscendingSortIndicator") : nil, in: c)
        }

        // 순서가 달라졌으면 모아 둔 경로는 맞지 않는다.
        let moved = next.rows.enumerated().contains { i, r in paths[next.offset + i].map { $0 != r.path } ?? false }
        if old == nil || moved || old?.total != next.total || old?.sort != next.sort || old?.descending != next.descending { paths = [:] }
        for (i, r) in next.rows.enumerated() { paths[next.offset + i] = r.path }
        if old == nil || old?.total != next.total || old?.rows != next.rows {
            table.reloadData()
            table.selectRowIndexes(IndexSet(paths.filter { selected.contains($0.value) }.keys), byExtendingSelection: false)
        }
        updateButtons()

        encodingLabel.stringValue = next.encodingLabel
        encodingLabel.isHidden = next.encodings.isEmpty
        encoding.isHidden = next.encodings.isEmpty
        if old?.encodings != next.encodings {
            encoding.removeAllItems()
            for o in next.encodings {
                encoding.addItem(withTitle: o.label)
                encoding.lastItem?.representedObject = o.value
                encoding.lastItem?.toolTip = o.detail.joined(separator: "\n")
            }
        }
        encoding.selectItem(at: encoding.indexOfItem(withRepresentedObject: next.encoding))
        if old?.preview != next.preview { showPreview(next.preview) }
    }

    private func buildColumns(_ columns: [ColumnVm]) {
        table.tableColumns.forEach(table.removeTableColumn)
        for c in columns {
            let col = NSTableColumn(identifier: NSUserInterfaceItemIdentifier(c.id))
            col.title = c.label
            col.width = c.id == "name" ? Tokens.archiveBrowserWidth * 0.45 : c.id == "modified" ? 130 : c.id == "encrypted" ? 48 : 80
            table.addTableColumn(col)
        }
    }

    private func showPreview(_ p: EntryPreviewVm?) {
        previewBox.isHidden = p == nil
        guard let p else { return }
        previewTitle.stringValue = p.title
        previewNote.stringValue = p.note
        previewNote.isHidden = p.note.isEmpty
        previewImage.image = Self.image(p)
        previewImage.isHidden = previewImage.image == nil
        (previewScroll.documentView as? NSTextView)?.string = p.text
        previewScroll.isHidden = p.text.isEmpty
    }

    /// 워커가 해석한 픽셀만 받는다. 원본 이미지 파일은 여기서 해석하지 않는다 (FR-ARC-070).
    private static func image(_ p: EntryPreviewVm) -> NSImage? {
        guard p.width > 0, p.height > 0, let d = Data(base64Encoded: p.rgba), d.count == p.width * p.height * 4,
              let provider = CGDataProvider(data: d as CFData), let space = CGColorSpace(name: CGColorSpace.sRGB),
              let cg = CGImage(width: p.width, height: p.height, bitsPerComponent: 8, bitsPerPixel: 32, bytesPerRow: p.width * 4,
                               space: space, bitmapInfo: CGBitmapInfo(rawValue: CGImageAlphaInfo.last.rawValue),
                               provider: provider, decode: nil, shouldInterpolate: true, intent: .defaultIntent)
        else { return nil }
        return NSImage(cgImage: cg, size: NSSize(width: p.width, height: p.height))
    }

    // MARK: 표

    private func entry(_ row: Int) -> EntryRowVm? {
        guard let vm, row >= vm.offset, row - vm.offset < vm.rows.count else { return nil }
        return vm.rows[row - vm.offset]
    }

    func numberOfRows(in tableView: NSTableView) -> Int { vm?.total ?? 0 }

    @objc private func scrolled() {
        guard let vm, vm.total > vm.rows.count else { return }
        let visible = table.rows(in: table.visibleRect)
        guard visible.length > 0 else { return }
        let missing = visible.location < vm.offset || visible.location + visible.length > vm.offset + vm.rows.count
        if missing, askedOffset != visible.location {
            askedOffset = visible.location
            send("range", ["offset": visible.location])
        }
    }

    func tableView(_ t: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        guard let column, let e = entry(row) else { return nil }
        let label = NSTextField(labelWithString: "")
        label.lineBreakMode = .byTruncatingMiddle
        switch column.identifier.rawValue {
        case "name":
            label.stringValue = e.name
            let icon = NSImageView(image: Icons.image(e.icon, size: 16) ?? NSImage())
            let arrow = NSButton(image: NSImage(systemSymbolName: e.expanded ? "chevron.down" : "chevron.right", accessibilityDescription: nil) ?? NSImage(),
                                 target: self, action: #selector(toggle(_:)))
            arrow.isBordered = false
            arrow.tag = row
            arrow.alphaValue = e.dir ? 1 : 0
            arrow.isEnabled = e.dir
            var views: [NSView] = [arrow, icon, label]
            if !e.warning.isEmpty {
                let w = NSImageView(image: Icons.image("icon.warning", size: 14) ?? NSImage())
                w.contentTintColor = Tokens.colorStatusWarning
                w.toolTip = e.warning
                w.setAccessibilityLabel(e.warning)
                views.append(w)
            }
            let s = NSStackView(views: views)
            s.spacing = Tokens.space1
            s.edgeInsets.left = CGFloat(min(e.depth, 32)) * Tokens.space4
            return s
        case "size": label.stringValue = e.size; label.alignment = .right
        case "packed": label.stringValue = e.packed; label.alignment = .right
        case "modified": label.stringValue = e.modified
        case "encrypted":
            guard e.encrypted else { return nil }
            let v = NSImageView(image: Icons.image("icon.archive.lock", size: 14) ?? NSImage())
            v.setAccessibilityLabel(column.title)
            return v
        default: break
        }
        return label
    }

    func tableView(_ t: NSTableView, didClick column: NSTableColumn) { send("sort", ["column": column.identifier.rawValue]) }

    func tableViewSelectionDidChange(_ n: Notification) {
        guard !applying else { return }
        selected = Set(table.selectedRowIndexes.compactMap { paths[$0] })
        updateButtons()
        send("select", ["paths": Array(selected)])
    }

    /// 아직 받지 못한 행이 섞인 선택으로는 풀지 않는다. 일부만 풀리고도 다 푼 것처럼 보이기 때문이다.
    private var complete: Bool { !selected.isEmpty && table.selectedRowIndexes.allSatisfy { paths[$0] != nil } }
    private var everything: Bool { (vm?.search.isEmpty ?? false) && table.numberOfRows > 0 && table.selectedRowIndexes.count == table.numberOfRows }
    private func updateButtons() { extract.isEnabled = complete || everything }

    // MARK: 동작

    @objc private func toggle(_ b: NSButton) { if let e = entry(b.tag) { send("toggle", ["path": e.path]) } }
    @objc private func openRow() { if table.clickedRow >= 0, let e = entry(table.clickedRow) { send("open", ["path": e.path]) } }
    @objc private func extractSelected() {
        if everything { send("extract_all") } else if complete { send("extract", ["paths": Array(selected)]) }
    }
    @objc private func extractEverything() { send("extract_all") }
    @objc private func pickEncoding() {
        if let v = encoding.selectedItem?.representedObject as? String { send("encoding", ["value": v]) }
    }

    func controlTextDidChange(_ n: Notification) { send("search", ["text": search.stringValue]) }

    private func key(_ e: NSEvent) -> Bool {
        if e.modifierFlags.contains(.command) { return false }
        let one = table.selectedRow >= 0 ? entry(table.selectedRow) : nil
        switch e.keyCode {
        case 49:  // Space
            guard let one else { return false }
            if vm?.preview?.path == one.path { send("close_preview") } else { send("preview", ["path": one.path]) }
        case 36, 76: extractSelected()  // Return, Enter
        case 123: if let one, one.expanded { send("toggle", ["path": one.path]) }  // ←
        case 124: if let one, one.dir, !one.expanded { send("toggle", ["path": one.path]) }  // →
        default: return false
        }
        return true
    }

    // MARK: 밖으로 끌어내기 (FR-ARC-034). 놓는 순간 그 자리에 푼다.

    func tableView(_ t: NSTableView, pasteboardWriterForRow row: Int) -> NSPasteboardWriting? {
        guard let e = entry(row), e.warning.isEmpty else { return nil }
        let ext = (e.path as NSString).pathExtension
        let type = e.dir ? UTType.folder : (UTType(filenameExtension: ext) ?? .data)
        let p = NSFilePromiseProvider(fileType: type.identifier, delegate: self)
        p.userInfo = e.path
        return p
    }

    func filePromiseProvider(_ p: NSFilePromiseProvider, fileNameForType type: String) -> String {
        ((p.userInfo as? String ?? "") as NSString).lastPathComponent
    }

    func filePromiseProvider(_ p: NSFilePromiseProvider, writePromiseTo url: URL, completionHandler done: @escaping (Error?) -> Void) {
        guard let path = p.userInfo as? String, let owner else { return done(CocoaError(.fileWriteUnknown)) }
        let token = owner.promise(done)
        send("promise", ["token": token, "path": path, "dest": url.path])
    }

    func operationQueue(for p: NSFilePromiseProvider) -> OperationQueue { .main }
}
