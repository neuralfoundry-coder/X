// Finder Sync 확장: Finder의 최상위 컨텍스트 메뉴 (FR-ARC-080).
//
// 메뉴의 항목과 압축 확장자는 번들을 만들 때 Info.plist에 적는다(tools/xtask의 SERVICES, ARCHIVE_TYPES).
// 누르면 본체가 이미 내놓은 같은 이름의 서비스를 부른다. 본체로 가는 새 통로를 만들지 않는다.
import AppKit
import FinderSync
import os

@objc(XFinderSync)
final class XFinderSync: FIFinderSync {
    private struct Item {
        let title: String
        let service: String
        let archive: Bool
    }

    private let types: Set<String>
    private let items: [Item]
    /// 메뉴를 만들 때 고른 것. 누른 순간에 Finder가 돌려주지 않으면 이것을 쓴다.
    private var chosen: [URL] = []
    private let log = Logger(subsystem: "dev.x.agent.finder", category: "menu")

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
        // 새로 뜬 프로세스는 서비스 목록을 아직 읽지 않아 첫 호출이 실패한다. 미리 읽어 둔다.
        NSUpdateDynamicServices()
    }

    override func menu(for kind: FIMenuKind) -> NSMenu? {
        guard kind == .contextualMenuForItems,
              let urls = FIFinderSyncController.default().selectedItemURLs(), !urls.isEmpty else { return nil }
        chosen = urls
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
        let now = FIFinderSyncController.default().selectedItemURLs() ?? []
        let urls = now.isEmpty ? chosen : now
        guard items.indices.contains(sender.tag), !urls.isEmpty else {
            log.error("no item or selection: tag \(sender.tag), \(urls.count) files")
            return NSSound.beep()
        }
        perform(items[sender.tag].service, urls, tries: 5)
    }

    private func perform(_ service: String, _ urls: [URL], tries: Int) {
        let board = NSPasteboard.withUniqueName()
        board.writeObjects(urls as [NSURL])
        let done = NSPerformService(service, board)
        board.releaseGlobally()
        if done { return }
        log.error("service failed: \(service, privacy: .public), \(tries) tries left")
        guard tries > 1 else { return NSSound.beep() }
        NSUpdateDynamicServices()
        DispatchQueue.main.asyncAfter(deadline: .now() + 0.3) { self.perform(service, urls, tries: tries - 1) }
    }
}
