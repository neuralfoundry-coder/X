// 압축 모듈로 들어오는 파일: 끌어다 놓기, Finder 서비스 메뉴, 문서 열기 (FR-ARC-080–082).
// 무엇을 할지는 코어가 정한다. 여기서는 경로와 동작 이름만 넘긴다.
import AppKit
import SwiftUI

final class ArchiveController: NSObject {
    let bridge: CoreBridge
    private lazy var dialogs = ArchiveDialogs(bridge: bridge)
    private lazy var jobs = ArchiveJobs(bridge: bridge)
    private lazy var browsers = ArchiveBrowsers(bridge: bridge)
    private lazy var services = ArchiveServices(archive: self)
    private var statusDrop: StatusDrop?

    init(bridge: CoreBridge) { self.bridge = bridge }

    func attach(statusButton: NSStatusBarButton?) {
        NSApp.servicesProvider = services
        guard let w = statusButton?.window else { return }
        let d = StatusDrop(bridge: bridge)
        w.registerForDraggedTypes([.fileURL])
        w.delegate = d
        statusDrop = d
    }

    func send(_ paths: [String], action: String) {
        if !paths.isEmpty { bridge.moduleIntent("archive", surface: "files", json: VM.json(["paths": paths, "action": action])) }
    }

    static func drop(_ paths: [String], bridge: CoreBridge) {
        guard !paths.isEmpty else { return }
        let option = NSEvent.modifierFlags.contains(.option)
        bridge.moduleIntent("archive", surface: "files", json: VM.json(["paths": paths, "action": "drop", "option": option]))
    }

    func route(_ kind: String, _ json: String) {
        switch kind {
        case "archive_dialog": if let vm = VM.decode(ArchiveDialogVm.self, json) { dialogs.apply(vm) }
        case "archive_pick": if let vm = VM.decode(PickVm.self, json) { dialogs.pick(vm) }
        case "archive_jobs": if let vm = VM.decode(JobsVm.self, json) { jobs.apply(vm) }
        case "archive_browser": if let vm = VM.decode(BrowserVm.self, json) { browsers.apply(vm) }
        case "archive_promise": if let vm = VM.decode(PromiseVm.self, json) { browsers.finished(vm) }
        default: NSLog("X: 알 수 없는 뷰 \(kind)")
        }
    }
}

private func filePaths(_ p: NSPasteboard) -> [String] {
    let urls = p.readObjects(forClasses: [NSURL.self], options: [.urlReadingFileURLsOnly: true]) as? [URL] ?? []
    return urls.map { $0.path }
}

/// 메뉴바 아이콘에 놓기. 상태 항목의 창은 끌기 이벤트를 대리자에게 넘긴다.
private final class StatusDrop: NSObject, NSWindowDelegate, NSDraggingDestination {
    private weak var bridge: CoreBridge?
    init(bridge: CoreBridge) { self.bridge = bridge }

    func draggingEntered(_ s: NSDraggingInfo) -> NSDragOperation { filePaths(s.draggingPasteboard).isEmpty ? [] : .copy }

    func performDragOperation(_ s: NSDraggingInfo) -> Bool {
        let paths = filePaths(s.draggingPasteboard)
        guard let bridge, !paths.isEmpty else { return false }
        ArchiveController.drop(paths, bridge: bridge)
        return true
    }
}

/// X 패널의 압축 타일에 놓기.
struct FileDrop: ViewModifier {
    let enabled: Bool
    let drop: ([String]) -> Void
    func body(content: Content) -> some View {
        if enabled {
            content.dropDestination(for: URL.self) { urls, _ in
                let paths = urls.filter { $0.isFileURL }.map { $0.path }
                drop(paths)
                return !paths.isEmpty
            }
        } else {
            content
        }
    }
}

/// Info.plist의 `NSServices`가 부르는 셀렉터 (tools/xtask의 SERVICES와 같아야 한다).
final class ArchiveServices: NSObject {
    typealias ServiceError = AutoreleasingUnsafeMutablePointer<NSString>
    private weak var archive: ArchiveController?
    init(archive: ArchiveController) { self.archive = archive }

    private func run(_ p: NSPasteboard, _ id: String) { archive?.send(filePaths(p), action: id) }

    @objc func archiveSmart(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.extract.smart") }
    @objc func archiveHere(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.extract.here") }
    @objc func archiveTo(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.extract.to") }
    @objc func archiveBrowse(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.browse.open") }
    @objc func archiveQuick(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.create.quick") }
    @objc func archiveCustom(_ p: NSPasteboard, userData: String, error: ServiceError) { run(p, "archive.create.custom") }
}
