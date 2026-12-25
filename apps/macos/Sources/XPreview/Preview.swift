// Quick Look 확장: 압축 파일의 목록을 보인다 (FR-ARC-083).
//
// 시스템이 띄우는 별도 프로세스고 App Sandbox 안에서 돈다. 목록은 Rust가 읽고 여기서는 그리기만 한다.
import AppKit
import QuickLookUI
import XPreviewFFI

private struct Row: Decodable {
    let path: String
    let dir: Bool
    let size: UInt64?
    let modified: Int64?
    let locked: Bool
}

private struct Summary: Decodable {
    let format: String
    let entries: UInt64
    let bytes: UInt64
}

private struct Listing: Decodable {
    var error: String?
    var summary: Summary?
    var rows: [Row]
}

private func read(_ url: URL) -> Listing? {
    // 압축 파일은 믿을 수 없는 입력이다. 격리되지 않은 채로 실행됐으면 열지 않는다.
    guard ProcessInfo.processInfo.environment["APP_SANDBOX_CONTAINER_ID"] != nil,
          let file = try? FileHandle(forReadingFrom: url) else { return nil }
    let lang = Bundle.main.preferredLocalizations.first ?? "en"
    guard let s = x_preview_list(file.fileDescriptor, url.lastPathComponent, lang) else { return nil }
    defer { x_preview_free(s) }
    return try? JSONDecoder().decode(Listing.self, from: Data(bytes: s, count: strlen(s)))
}

@objc(XPreviewController)
final class XPreviewController: NSViewController, QLPreviewingController, NSTableViewDataSource, NSTableViewDelegate {
    private var rows: [Row] = []
    private let table = NSTableView()
    private let status = NSTextField(labelWithString: "")
    private let bytes = ByteCountFormatter()
    private let dates: DateFormatter = {
        let f = DateFormatter()
        f.dateStyle = .short
        f.timeStyle = .short
        return f
    }()

    override func loadView() {
        // 글자 대신 모양으로 알 수 있는 칸이라 머리글은 두지 않는다.
        for (id, width) in [("path", 380.0), ("size", 90.0), ("modified", 150.0)] {
            let c = NSTableColumn(identifier: .init(id))
            c.width = width
            table.addTableColumn(c)
        }
        table.headerView = nil
        table.columnAutoresizingStyle = .firstColumnOnlyAutoresizingStyle
        table.usesAlternatingRowBackgroundColors = true
        table.dataSource = self
        table.delegate = self
        let scroll = NSScrollView()
        scroll.documentView = table
        scroll.hasVerticalScroller = true
        status.lineBreakMode = .byTruncatingMiddle
        status.textColor = .secondaryLabelColor
        status.setContentCompressionResistancePriority(.defaultLow, for: .horizontal)
        let stack = NSStackView(views: [scroll, status])
        stack.orientation = .vertical
        stack.edgeInsets = NSEdgeInsets(top: 0, left: 0, bottom: 8, right: 0)
        view = stack
        preferredContentSize = NSSize(width: 640, height: 420)
    }

    func preparePreviewOfFile(at url: URL, completionHandler handler: @escaping (Error?) -> Void) {
        DispatchQueue.global(qos: .userInitiated).async {
            let listing = read(url)
            DispatchQueue.main.async {
                guard let listing else { return handler(CocoaError(.fileReadUnknown)) }
                self.show(listing)
                handler(nil)
            }
        }
    }

    private func show(_ l: Listing) {
        rows = l.rows
        if let s = l.summary {
            let parts = [s.format, "\(s.entries)", bytes.string(fromByteCount: Int64(clamping: s.bytes))]
            status.stringValue = parts.joined(separator: " · ")
        }
        if let e = l.error { status.stringValue = e }
        table.reloadData()
    }

    func numberOfRows(in tableView: NSTableView) -> Int { rows.count }

    func tableView(_ tableView: NSTableView, viewFor column: NSTableColumn?, row: Int) -> NSView? {
        let r = rows[row]
        let text: String
        switch column?.identifier.rawValue {
        case "path": text = (r.locked ? "🔒 " : "") + r.path + (r.dir && !r.path.hasSuffix("/") ? "/" : "")
        case "size": text = r.dir ? "" : r.size.map { bytes.string(fromByteCount: Int64(clamping: $0)) } ?? ""
        default: text = r.modified.map { dates.string(from: Date(timeIntervalSince1970: TimeInterval($0))) } ?? ""
        }
        let label = NSTextField(labelWithString: text)
        label.lineBreakMode = .byTruncatingMiddle
        if column?.identifier.rawValue == "size" { label.alignment = .right }
        return label
    }
}
