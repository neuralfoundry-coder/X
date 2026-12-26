// X 셸 진입점. 상주 메뉴바 앱(LSUIElement)이다.
//
// 인스턴스 규칙: 크래시 재시작(07 §3.3)은 launchd(KeepAlive)가 맡으므로 실제로 도는 것은
// launchd가 띄운 사본 하나다. 사용자가 직접 연 사본은 LaunchAgent를 등록·기동하고 물러난다.
import AppKit
import ServiceManagement

let bundleID = Bundle.main.bundleIdentifier ?? "dev.x.agent"
let launchedByLaunchd = ProcessInfo.processInfo.environment["XPC_SERVICE_NAME"] == bundleID

func otherInstances() -> [NSRunningApplication] {
    NSRunningApplication.runningApplications(withBundleIdentifier: bundleID).filter { $0 != NSRunningApplication.current }
}

/// 받은 URL을 떠 있는 사본에 넘긴다.
private let sourceKeyword = AEKeyword(0x5873_7263)  // 'Xsrc'

struct IncomingURL { var link: String; var source: String }

/// URL을 보낸 앱의 번들 ID. 다른 X 사본이 넘겨준 것이면 그 사본이 적은 원래 출처를 쓴다.
func urlSource(_ event: NSAppleEventDescriptor) -> String {
    let pid = event.attributeDescriptor(forKeyword: AEKeyword(keySenderPIDAttr))?.int32Value ?? 0
    let sender = NSRunningApplication(processIdentifier: pid)?.bundleIdentifier
    if sender == bundleID, let s = event.paramDescriptor(forKeyword: sourceKeyword)?.stringValue { return s }
    return sender ?? "unknown"
}

private func forward(_ urls: [IncomingURL], to pid: pid_t) {
    for u in urls {
        let e = NSAppleEventDescriptor(eventClass: AEEventClass(kInternetEventClass), eventID: AEEventID(kAEGetURL),
                                       targetDescriptor: NSAppleEventDescriptor(processIdentifier: pid),
                                       returnID: AEReturnID(kAutoGenerateReturnID),
                                       transactionID: AETransactionID(kAnyTransactionID))
        e.setParam(NSAppleEventDescriptor(string: u.link), forKeyword: keyDirectObject)
        e.setParam(NSAppleEventDescriptor(string: u.source), forKeyword: sourceKeyword)
        do { _ = try e.sendEvent(options: [.noReply], timeout: 5) } catch { NSLog("X: URL 전달 실패 \(error)") }
    }
}

private func kickstart() -> Bool {
    let p = Process()
    p.executableURL = URL(fileURLWithPath: "/bin/launchctl")
    p.arguments = ["kickstart", "gui/\(getuid())/\(bundleID)"]
    p.standardError = FileHandle.nullDevice
    p.standardOutput = FileHandle.nullDevice
    guard (try? p.run()) != nil else { return false }
    p.waitUntilExit()
    return p.terminationStatus == 0
}

/// 크래시 재시작을 맡는 LaunchAgent. 로그인 시 실행은 이것이 아니라 `SMAppService.mainApp`이 맡는다.
private let agentService = SMAppService.agent(plistName: "\(bundleID).plist")

func unregisterAgent() {
    do { try agentService.unregister() } catch { NSLog("X: 에이전트 등록을 지우지 못함 \(error)") }
}

/// 사용자가 직접 연 사본이면 launchd 사본에 URL을 넘기고 true. 이 사본이 계속 돌아야 하면 false.
func handOffToLaunchd(urls: [IncomingURL]) -> Bool {
    guard Bundle.main.bundleURL.pathExtension == "app", !launchedByLaunchd else { return false }
    if let other = otherInstances().first {
        forward(urls, to: other.processIdentifier)
        return true
    }
    let agent = agentService
    if agent.status != .enabled { try? agent.register() }
    var started = agent.status == .enabled && kickstart()
    if agent.status == .enabled && !started {
        // 등록은 돼 있는데 launchd에 작업이 없다: 다시 등록한다.
        try? agent.unregister()
        try? agent.register()
        started = agent.status == .enabled && kickstart()
    }
    // 등록할 수 없으면(승인 대기 등) 이 사본이 직접 돈다.
    guard started else { return false }
    if !urls.isEmpty {
        var waited = 0
        while otherInstances().isEmpty && waited < 30 { usleep(100_000); waited += 1 }
        if let other = otherInstances().first { forward(urls, to: other.processIdentifier) }
    }
    return true
}

if Bundle.main.bundleURL.pathExtension == "app", launchedByLaunchd {
    // 직접 연 사본이 물러날 때까지 잠깐 기다린다 (시작 시 한 번).
    var waited = 0
    while !otherInstances().isEmpty && waited < 50 { usleep(100_000); waited += 1 }
    if !otherInstances().isEmpty { exit(0) }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
