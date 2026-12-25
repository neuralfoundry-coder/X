import AppKit
import Carbon

final class AppDelegate: NSObject, NSApplicationDelegate {
    let bridge = CoreBridge()
    lazy var palette = PaletteController(bridge: bridge)
    lazy var hud = HudController(bridge: bridge)
    lazy var status = StatusBarController(bridge: bridge)
    lazy var panel = PanelController(bridge: bridge)
    lazy var sheets = SheetController(bridge: bridge)
    lazy var settings = SettingsController(bridge: bridge)
    lazy var capture = CaptureController(bridge: bridge)
    lazy var menubar = MenubarController(bridge: bridge)
    lazy var safeMode = SafeModeController(bridge: bridge)
    lazy var dialog = DialogController(bridge: bridge)
    lazy var cheatsheet = CheatsheetController(bridge: bridge)
    lazy var archive = ArchiveController(bridge: bridge)
    lazy var context = ContextController(bridge: bridge)
    lazy var overlay = OverlayController(bridge: bridge)

    private var termSource: DispatchSourceSignal?
    /// 코어가 뜨기 전에 받은 URL. nil이면 이미 떠 있다.
    private var pendingURLs: [IncomingURL]? = []

    /// URL로 실행되면 이벤트가 didFinishLaunching보다 먼저 온다. 그래서 여기서 등록한다.
    func applicationWillFinishLaunching(_ n: Notification) {
        NSAppleEventManager.shared().setEventHandler(self, andSelector: #selector(handleURL(_:reply:)),
                                                     forEventClass: AEEventClass(kInternetEventClass),
                                                     andEventID: AEEventID(kAEGetURL))
    }

    func applicationDidFinishLaunching(_ n: Notification) {
        if handOffToLaunchd(urls: pendingURLs ?? []) { exit(0) }
        bridge.router = self
        // SIGTERM(로그아웃, 설치 프로그램, pkill)은 정상 종료로 처리한다. 크래시로 세지 않는다.
        signal(SIGTERM, SIG_IGN)
        let src = DispatchSource.makeSignalSource(signal: SIGTERM, queue: .main)
        src.setEventHandler { [weak self] in
            self?.bridge.shutdown()
            exit(0)
        }
        src.resume()
        termSource = src
        archive.attach(statusButton: status.mainButton)
        bridge.start()
        // 자판 배열이 바뀌면 단축키의 물리 키를 다시 계산한다.
        DistributedNotificationCenter.default().addObserver(
            forName: Notification.Name(kTISNotifySelectedKeyboardInputSourceChanged as String), object: nil, queue: .main
        ) { [weak self] _ in self?.bridge.settings(["view": "key_layout_changed"]) }
        let urls = pendingURLs ?? []
        pendingURLs = nil
        urls.filter { filePath($0) == nil }.forEach(open(_:))
        archive.send(urls.compactMap(filePath), action: "open")
    }

    /// Finder에서 두 번 누른 압축 파일 (FR-ARC-081). `x://` 링크는 위의 이벤트 처리기가 받는다.
    func application(_ application: NSApplication, open urls: [URL]) {
        let files = urls.filter { $0.isFileURL }
        if pendingURLs != nil {
            pendingURLs?.append(contentsOf: files.map { IncomingURL(link: $0.absoluteString, source: "file") })
        } else {
            archive.send(files.map { $0.path }, action: "open")
        }
    }

    private func filePath(_ u: IncomingURL) -> String? {
        URL(string: u.link).flatMap { $0.isFileURL ? $0.path : nil }
    }

    func applicationWillTerminate(_ n: Notification) {
        bridge.shutdown()
    }

    /// `x://run/<id>?k=v` (FR-CMD-014), `x://settings/<path>` (FR-SET-052)
    @objc func handleURL(_ event: NSAppleEventDescriptor, reply: NSAppleEventDescriptor) {
        guard let s = event.paramDescriptor(forKeyword: keyDirectObject)?.stringValue else { return }
        let u = IncomingURL(link: s, source: urlSource(event))
        if pendingURLs != nil { pendingURLs?.append(u) } else { open(u) }
    }

    private func open(_ incoming: IncomingURL) {
        // 물러난 사본이 넘겨준 문서.
        if let p = filePath(incoming) { return archive.send([p], action: "open") }
        guard let url = URLComponents(string: incoming.link) else { return }
        switch url.host {
        case "run":
            let id = url.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            var args: [String: Any] = [:]
            for q in url.queryItems ?? [] { args[q.name] = q.value ?? "" }
            bridge.invoke(id, args: args, origin: "url:" + incoming.source)
        case "import":
            // 밖에서 온 링크다. 받을지는 코어가 묻고, 받은 뒤에도 미리보기를 거친다 (FR-SET-070).
            guard let link = url.queryItems?.first(where: { $0.name == "url" })?.value else { return }
            bridge.invoke("settings.bundle.import", args: ["url": link], origin: "url:" + incoming.source)
        case "settings":
            var path = url.path.trimmingCharacters(in: CharacterSet(charactersIn: "/"))
            // `x://settings/search?q=말`은 찾는 말을 함께 넘긴다.
            if path == "search", let q = url.queryItems?.first(where: { $0.name == "q" })?.value { path += "?q=" + q }
            bridge.invoke("settings.window.open", args: ["path": path], origin: "settings")
        default: break
        }
    }
}

extension AppDelegate: ViewRouter {
    func route(kind: String, json: String) {
        switch kind {
        case "palette": if let vm = VM.decode(PaletteVm.self, json) { palette.apply(vm) }
        case "hud": if let vm = VM.decode(HudVm.self, json) { hud.show(vm) }
        case "status_items": if let vm = VM.decode(StatusItemsVm.self, json) { status.apply(vm) }
        case "panel": if let vm = VM.decode(PanelVm.self, json) { panel.apply(vm, anchor: status.panelAnchor) }
        case "settings": if let vm = VM.decode(SettingsVm.self, json) { settings.apply(vm) }
        case "safe_mode": if let vm = VM.decode(SafeModeVm.self, json) { safeMode.apply(vm) }
        case "dialog": if let vm = VM.decode(DialogVm.self, json) { dialog.apply(vm) }
        case "cheatsheet": if let vm = VM.decode(CheatSheetVm.self, json) { cheatsheet.apply(vm) }
        case let k where k.hasPrefix("archive_"): archive.route(k, json)
        case "sheet": if let vm = VM.decode(SheetVm.self, json) { sheets.apply(vm, panel: panel, status: status) }
        case "runner": if let vm = VM.decode(RunnerVm.self, json) { status.apply(vm) }
        case "actions":
            if let vm = VM.decode(MenuVm.self, json) {
                status.apply(vm)
                panel.apply(vm)
            }
        case "context": context.apply(json: json)
        case "context_override": if let vm = VM.decode(OverrideVm.self, json) { context.ask(vm) }
        case "request": if let r = VM.decode(ShellRequest.self, json) { handle(r) }
        case let k where k.hasPrefix("capture."): capture.route(k, json)
        case let k where k.hasPrefix("overlay."): overlay.apply(kind: k, json: json)
        case let k where k.hasPrefix("menubar."): menubar.route(kind: k, json: json)
        default: NSLog("X: 알 수 없는 뷰 \(kind)")
        }
    }

    private func handle(_ r: ShellRequest) {
        switch r.request {
        case "open_url": if let u = r.url, let url = URL(string: u) { NSWorkspace.shared.open(url) }
        case "edit_file":
            // 줄로 가는 방법을 아는 편집기는 코어가 먼저 연다. 여기는 파일만 연다.
            guard let p = r.path else { return }
            let file = URL(fileURLWithPath: p)
            let editor = NSWorkspace.shared.urlForApplication(toOpen: file)
                ?? NSWorkspace.shared.urlForApplication(withBundleIdentifier: "com.apple.TextEdit")
            if let editor { NSWorkspace.shared.open([file], withApplicationAt: editor, configuration: NSWorkspace.OpenConfiguration()) }
        case "reveal_file": if let p = r.path { NSWorkspace.shared.activateFileViewerSelecting([URL(fileURLWithPath: p)]) }
        case "open_permission_settings", "request_permission":
            let anchor: String
            switch r.permission {
            case "input-monitoring": anchor = "Privacy_ListenEvent"
            case "screen-recording": anchor = "Privacy_ScreenCapture"
            case "microphone": anchor = "Privacy_Microphone"
            case "camera": anchor = "Privacy_Camera"
            case "location": anchor = "Privacy_LocationServices"
            default: anchor = "Privacy_Accessibility"
            }
            if let url = URL(string: "x-apple.systempreferences:com.apple.preference.security?\(anchor)") { NSWorkspace.shared.open(url) }
        case "set_theme":
            switch r.theme {
            case "light": NSApp.appearance = NSAppearance(named: .aqua)
            case "dark": NSApp.appearance = NSAppearance(named: .darkAqua)
            default: NSApp.appearance = nil
            }
        case "quit": NSApp.terminate(nil)
        case "quit_for_good":
            // 등록을 지우면 launchd가 이 프로세스를 끝내므로 정리를 먼저 마친다.
            bridge.shutdown()
            unregisterAgent()
            exit(0)
        case "restart":
            bridge.shutdown()
            if launchedByLaunchd {
                // launchd가 곧바로 다시 띄운다 (KeepAlive: 비정상 종료 시 재시작).
                exit(75)
            }
            let task = Process()
            task.executableURL = URL(fileURLWithPath: "/bin/sh")
            task.arguments = ["-c", "sleep 0.5; open -b \(bundleID)"]
            try? task.run()
            NSApp.terminate(nil)
        default: break
        }
    }
}
