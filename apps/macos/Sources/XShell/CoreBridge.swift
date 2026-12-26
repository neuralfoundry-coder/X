// 코어(UniFFI) 연결. 코어 → 셸 콜백은 임의 스레드에서 오므로 메인 스레드로 옮긴다 (07 §8.2 원칙 4).
import AppKit

protocol ViewRouter: AnyObject { func route(kind: String, json: String) }

final class CallbackSink: ShellCallbacks, @unchecked Sendable {
    weak var bridge: CoreBridge?
    func onView(kind: String, json: String) {
        DispatchQueue.main.async { [weak self] in self?.bridge?.router?.route(kind: kind, json: json) }
    }
}

final class CoreBridge {
    weak var router: ViewRouter?
    private var core: XCore?
    private let sink = CallbackSink()

    func start() {
        sink.bridge = self
        let lang = Locale.preferredLanguages.first ?? "ko"
        core = XCore(callbacks: sink, lang: lang)
    }

    func shutdown() { core?.shutdown() }

    /// 셸 → 코어 호출은 블로킹하지 않고 즉시 반환한다.
    func invoke(_ id: String, args: [String: Any] = [:], origin: String = "palette", confirmed: Bool = false) {
        core?.invoke(command: id, argsJson: VM.json(args), originName: origin, confirmed: confirmed)
    }

    func invoke(action: ActionVm, origin: String = "hud") {
        core?.invoke(command: action.command, argsJson: action.argsJson.isEmpty ? "{}" : action.argsJson, originName: origin, confirmed: false)
    }

    /// 타일·위젯처럼 뷰 모델이 준 커맨드와 인자를 그대로 부른다.
    func invoke(_ id: String, argsJson: String, origin: String) {
        core?.invoke(command: id, argsJson: argsJson.isEmpty ? "{}" : argsJson, originName: origin, confirmed: false)
    }

    /// 시트에서 한 일을 그 시트의 커맨드로 돌려보낸다.
    func sheet(_ vm: SheetVm, id: String, value: String = "") {
        guard !vm.command.isEmpty else { return }
        invoke(vm.command, args: ["sheet": vm.id, "id": id, "value": value], origin: "panel")
    }

    func palette(_ intent: [String: Any]) { core?.paletteIntent(json: VM.json(intent)) }
    func settings(_ intent: [String: Any]) { core?.settingsIntent(json: VM.json(intent)) }
    /// 모듈이 띄운 화면의 입력을 그 모듈에 돌려준다.
    func moduleIntent(_ module: String, surface: String, json: String) { core?.moduleIntent(module: module, surface: surface, json: json) }
    /// 화면을 그릴 때 바로 필요한 순수 계산. 위치를 정하는 규칙은 코어에만 둔다.
    static func calc(_ op: String, _ input: [String: Any]) -> [String: Any]? {
        let out = shellCalc(op: op, json: VM.json(input))
        return (try? JSONSerialization.jsonObject(with: Data(out.utf8))) as? [String: Any]
    }
    func panel(visible: Bool) { core?.panel(visible: visible) }
}
