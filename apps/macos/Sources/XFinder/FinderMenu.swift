// Finder Sync 확장: Finder의 최상위 컨텍스트 메뉴 (FR-ARC-080).
//
// 메뉴의 항목과 압축 확장자는 번들을 만들 때 Info.plist에 적는다(tools/xtask의 SERVICES, ARCHIVE_TYPES).
// 누르면 본체가 이미 내놓은 같은 이름의 서비스를 부른다. 본체로 가는 새 통로를 만들지 않는다.
import AppKit
import FinderSync

@objc(XFinderSync)
final class XFinderSync: FIFinderSync {
    private struct Item {
        let title: String
        let service: String
        let archive: Bool
    }

    private let types: Set<String>
    private let items: [Item]

    override init() {
        let info = Bundle.main.infoDictionary ?? [:]
        types = Set(info["XArchiveTypes"] as? [String] ?? [])
        let lang = Bundle.main.preferredLocalizations.first ?? "en"
        items = (info["XMenu"] as? [[String: Any]] ?? []).compactMap { d in
            guard let service = d["en"] as? String else { return nil }
            return Item(title: d[lang] as? String ?? service, service: service, archive: d["archive"] as? Bool ?? false)
        }
        super.init()
        FIFinderSyncController.default().directoryURLs = [URL(fileURLWithPath: "/")]
    }

    override func menu(for kind: FIMenuKind) -> NSMenu? {
        guard kind == .contextualMenuForItems,
              let urls = FIFinderSyncController.default().selectedItemURLs(), !urls.isEmpty else { return nil }
        let archives = urls.allSatisfy { types.contains($0.pathExtension.lowercased()) }
        let menu = NSMenu()
        for (i, item) in items.enumerated() where item.archive == archives {
            let m = menu.addItem(withTitle: item.title, action: #selector(run(_:)), keyEquivalent: "")
            // Finder는 메뉴를 복사해 보이므로 `representedObject`가 남지 않는다. 번호로 찾는다.
            m.tag = i
        }
        return menu
    }

    @objc private func run(_ sender: NSMenuItem) {
        guard items.indices.contains(sender.tag), let urls = FIFinderSyncController.default().selectedItemURLs() else { return }
        let board = NSPasteboard.withUniqueName()
        board.writeObjects(urls as [NSURL])
        if !NSPerformService(items[sender.tag].service, board) { NSSound.beep() }
        board.releaseGlobally()
    }
}
