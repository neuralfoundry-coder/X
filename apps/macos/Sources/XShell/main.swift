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

if Bundle.main.bundleURL.pathExtension == "app" {
    if launchedByLaunchd {
        // 직접 연 사본이 물러날 때까지 잠깐 기다린다 (시작 시 한 번).
        var waited = 0
        while !otherInstances().isEmpty && waited < 30 { usleep(100_000); waited += 1 }
        if !otherInstances().isEmpty { exit(0) }
    } else {
        if !otherInstances().isEmpty { exit(0) }
        func kickstart() -> Bool {
            let p = Process()
            p.executableURL = URL(fileURLWithPath: "/bin/launchctl")
            p.arguments = ["kickstart", "gui/\(getuid())/\(bundleID)"]
            p.standardError = FileHandle.nullDevice
            p.standardOutput = FileHandle.nullDevice
            guard (try? p.run()) != nil else { return false }
            p.waitUntilExit()
            return p.terminationStatus == 0
        }
        let agent = SMAppService.agent(plistName: "\(bundleID).plist")
        if agent.status != .enabled { try? agent.register() }
        if agent.status == .enabled {
            if kickstart() { exit(0) }
            // 등록은 돼 있는데 launchd에 작업이 없다: 다시 등록한다.
            try? agent.unregister()
            try? agent.register()
            if agent.status == .enabled && kickstart() { exit(0) }
        }
        // 등록할 수 없으면(승인 대기 등) 이 사본이 직접 돈다.
    }
}

let app = NSApplication.shared
let delegate = AppDelegate()
app.delegate = delegate
app.setActivationPolicy(.accessory)
app.run()
